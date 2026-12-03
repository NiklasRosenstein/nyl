//! `plan` and `reconcile` of one environment.
//!
//! Contract: [Execution](../../../../../design/orchestration-core.md#execution),
//! [Planning](../../../../../design/orchestration-core.md#planning),
//! [Runs and leases](../../../../../design/orchestration-core.md#runs-and-leases),
//! and [Transition commits](../../../../../design/orchestration-core.md#transition-commits).
//!
//! A reconcile takes the lease, chooses S (`rules::sources`), checks its
//! reachability, checks out a pinned worktree of S, renders the units
//! (`SourceRenderer`), builds desired documents (`rules::desired`), the graph
//! (`rules::graph`), and resolves references in dependency order
//! (`rules::references`), asking each ready unit's driver for its key inputs
//! (`rules::execution_key`). With `--detect-drift`, the run then checks the
//! current units for drift under its own lease ([`detect`]) and selection
//! reads the fresh records. Then waves: select ready units
//! (`rules::selection`), execute them in parallel up to the concurrency
//! limit on scoped threads, each in its concurrency slot's worktree
//! ([`slots`]) and its own temp dir ([`execute`]), write a
//! checkpoint per finished unit on the run ref, and re-resolve at the same S.
//! When nothing is ready it writes one fenced transition commit per changed
//! state ref, rendered from the report, releases the lease, and deletes the
//! run ref. A reconcile that changes nothing writes nothing. A plan does the
//! resolution and calls driver `plan` for ready units; it never takes the
//! lease and writes nothing.
//!
//! Driver calls run on threads that are not inside an async runtime, so a
//! driver may block on its own runtime (as `FakePublication` does to render):
//! the whole operation runs on a scoped thread of its own, and executions on
//! further scoped threads.
//!
//! A run whose lease was lost, or that hit a store failure (a lease update,
//! run record, or transition commit) after a unit's checkpoint was written,
//! keeps its run ref, marked finished, so executed units' results are not
//! lost; every other run deletes it and releases the lease, including runs
//! that change nothing and runs whose units failed.
//!
//! Takeover ([`crate::rules::takeover`]): after the snapshot the run reads
//! the run refs left by runs before it, overlays the desired documents of
//! units they created on the snapshot it renders against (so their uids are
//! reused), imports their checkpoints after each resolution until nothing
//! new is imported, records units it creates on its run ref before starting
//! them, and, once its transition commit landed (or it released without
//! changes), deletes the leftover run refs or retires them to evidence refs.
//!
//! Cancellation ([`Cancellation`], "Runs and leases" item 7): once
//! cancelled, the run starts no unit, checkpoints the units that finish
//! (units still running become `uncertain`), keeps its run ref marked
//! finished, releases the lease, and writes no transition commit
//! (`NYL-RUN-CANCELLED`, exit 4).

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use nyl_core::orchestration::codes::{Code, Finding};
use nyl_core::orchestration::driver::{
    Driver, DriverOperation, DriverSet, ExecutionContext, KeyInputs, Outcome, ResolutionContext, Supported, ToolRunner,
};
use nyl_core::orchestration::ids::{
    CommitId, EnvironmentName, ExecutionKey, PromotionPathName, RunId, UnitAddress, UnitName,
};
use nyl_core::orchestration::ports::{
    Checkpoint, CommitIdentity, EnvironmentSnapshot, OperatorPrompt, RenderedSource, SourceRenderer, SourceRepository,
    SourceResolver, StateError, TransitionChanges,
};
use nyl_core::orchestration::promotion::PromotionRecord;
use nyl_core::orchestration::state::{
    ApprovalRecord, ArtifactDigest, ArtifactDocument, ArtifactUnit, BlockedReason, Condition, DesiredUnit, Lifecycle,
    ObservedUnit, Operation, Readiness, Receipt, Run, RunKind, StateLocation, StateV1,
};
use nyl_core::orchestration::state::{Attestation, ObservationRecord};
use nyl_core::orchestration::time::{Duration, Timestamp};
use nyl_core::resources::environment::Environment;
use nyl_core::resources::units::OutputDeclaration;
use serde_json::{json, Map, Value};

use super::lease::{self, HeldLease};
use super::peers::Peers;
use super::{store_error, Context};
use crate::fault::{FaultAction, FaultPoint};
use crate::rules::desired::{
    adopt_tombstone, desire, hold_pending, same_pending, DesireInputs, Desired, LifecycleOutcome, LifecycleWrite,
};
use crate::rules::drift;
use crate::rules::execution_key::{execution_key, stored_fingerprint, KeyMaterial};
use crate::rules::freshness::{receipt_is_current, same_incarnation};
use crate::rules::graph::{extract, topological_order};
use crate::rules::observed_values;
use crate::rules::peers::{Need, Problem};
use crate::rules::references::{resolve_unit, ReferenceView};
use crate::rules::selection::{batches, local_approve, select, Candidates, Skipped};
use crate::rules::sources::{
    effective_commit, pin_refs, pin_source_fields, root_local_paths, run_source_refs, source_request, source_revisions,
    unreachable, unsupported_source, SourceRequest,
};
use crate::rules::takeover::{self, ImportInputs, Leftovers};
use crate::rules::teardown::TeardownOptions;
use crate::rules::unit_state::{receipt_state, unit_state};
use crate::run_report::{BlockedBy, EnvironmentRunReport, ReportKind, RunReport, UnitReport, UnitState};
use crate::transition::Trailers;
pub use cancel::{Cancellation, SIGINT, SIGTERM};
use execute::{execute_batch, Execution};
use nyl_core::orchestration::progress::UnitResult;
use slots::Slots;

mod cancel;
mod detect;
mod execute;
mod incarnations;
mod observe;
mod plan;
mod reconcile;
pub(crate) mod slots;
mod teardown;
pub(crate) mod wait;

use plan::plan_into;
pub(super) use reconcile::Signals;
use reconcile::{adopt_tombstones, kind_change_warning, reconcile_environment, selection_view, Ending, Reconcile};

/// Default number of units a wave runs at once.
pub const DEFAULT_CONCURRENCY: usize = 4;

/// What a run uses beyond the state store, clock, and identifiers.
pub struct RunContext<'a> {
    pub base: &'a Context<'a>,
    pub sources: &'a dyn SourceResolver,
    pub renderer: &'a dyn SourceRenderer,
    /// The instances of EnvironmentTemplates the run knows from state: the
    /// environment itself when it is one. Renders across environments include them.
    pub instances: &'a nyl_core::orchestration::instance::Instances,
    pub drivers: &'a DriverSet,
    pub tools: &'a dyn ToolRunner,
    /// Live unit events; absent for callers that only consume the final report.
    pub progress: Option<&'a dyn nyl_core::orchestration::progress::ProgressObserver>,
    /// A directory this invocation owns: pinned worktrees and per-execution
    /// temp dirs are created beneath it.
    pub workspace: &'a Path,
    /// A snapshot of the whole process environment, read once by the command
    /// line, never by the shell. The shell admits from it only `PATH` and
    /// each unit's declared `env.passthrough` into that unit's
    /// `ExecutionContext.env`/`ResolutionContext.env`; nothing else reaches a
    /// driver. Secret values are resolved separately, only for execution.
    pub process_env: &'a BTreeMap<String, String>,
    /// Project secrets, admitted only by the unit's explicit env.secrets.
    pub secrets: Option<&'a dyn nyl_core::orchestration::ports::SecretProvider>,
    /// Who authors commits drivers write, such as publication commits, with the
    /// clock's time: the identity the command line resolved for state
    /// commits. `None` for `plan`, which writes nothing.
    pub commit_identity: Option<&'a CommitIdentity>,
    /// The terminal of a run waiting on a teardown, when stdin is one: Enter
    /// confirms the removal.
    pub prompt: Option<&'a dyn OperatorPrompt>,
    /// Verifies the signature of a `record: source` block whose Environment
    /// sets `promotion.verify`; without it such a block is refused.
    pub promotion_blocks: Option<&'a dyn nyl_core::orchestration::ports::PromotionBlockVerifier>,
}

/// Which operation runs on the shared run path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RunMode {
    /// `nyl reconcile` (and `nyl plan`).
    #[default]
    Reconcile,
    /// `nyl recover -e <env>` importing a broken lease's run: operation
    /// `recover`, nothing executes, then the optional `--unit` action
    /// applies in the same commit. It writes no run record: its one
    /// transition commit is all it writes, and if it crashes the broken
    /// run's refs stay for the next import. Contract:
    /// [Recovery](../../../../../design/orchestration-core.md#recovery), "Importing a broken run".
    Recover { unit: Option<super::recover::RecoverUnit> },
    /// `nyl teardown` (and `nyl plan --teardown`): operation `teardown`,
    /// acting on the stored desired documents. Contract:
    /// [Deletion](../../../../../design/orchestration-core.md#deletion), "Explicit teardown".
    Teardown { target: TeardownTarget },
}

impl RunMode {
    /// The operation the run records in its lease, run ref, and commit.
    pub fn operation(&self) -> Operation {
        match self {
            Self::Reconcile => Operation::Reconcile,
            Self::Recover { .. } => Operation::Recover,
            Self::Teardown { .. } => Operation::Teardown,
        }
    }

    /// Whether the run executes or tears down units; a recover import does not.
    pub fn executes(&self) -> bool {
        !matches!(self, Self::Recover { .. })
    }

    /// Whether the run writes a run record (run ref and checkpoints): every
    /// mode that executes; a recover import writes only its transition commit.
    pub fn writes_run_record(&self) -> bool {
        self.executes()
    }

    /// Whether the run writes lifecycle changes (omission, return,
    /// retention, release, kind change, teardown progress): reconcile and
    /// teardown do; a recover import writes only what the import itself
    /// changes (receipts, conditions, adopted documents and uids).
    pub fn writes_lifecycle(&self) -> bool {
        !matches!(self, Self::Recover { .. })
    }

    /// The report kind of a run in this mode.
    pub fn report_kind(&self) -> ReportKind {
        match self {
            Self::Teardown { .. } => ReportKind::TeardownReport,
            Self::Reconcile | Self::Recover { .. } => ReportKind::ReconcileReport,
        }
    }
}

/// What `nyl teardown` tears down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TeardownTarget {
    /// `--unit <u>…`.
    Units(BTreeSet<UnitName>),
    /// `--all`: every unit, dependents first; kinds that cannot tear down,
    /// `deletionPolicy: Retain` units, and retained tombstones are released
    /// (resources kept), and units still in the ownership set are held
    /// afterwards, without an incarnation. Held units only record the
    /// request.
    All,
}

/// The lifecycle options of a run. Contract:
/// [Deletion](../../../../../design/orchestration-core.md#deletion),
/// [Execution](../../../../../design/orchestration-core.md#execution)
/// (`--leaving`), and [Kubernetes publication
/// unit](../../../../../design/orchestration-core.md#kubernetes-publication-unit)
/// (`--confirm-removed`, `--allow-incomplete`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // Independent command-line switches.
pub struct LifecycleOptions {
    /// `--allow-teardown`: omission and kind-change teardowns proceed.
    pub allow_teardown: bool,
    /// `--allow-dependents`: tear down units retained tombstones cite.
    pub allow_dependents: bool,
    /// `--allow-incomplete`: proceed despite unmet readiness requirements
    /// or an unfinished teardown wait, recorded with a condition.
    pub allow_incomplete: bool,
    /// `reconcile --leaving`: act only on units outside the ownership set.
    pub leaving: bool,
    /// `teardown --confirm-removed`: the operator confirms a publication's removal.
    pub confirm_removed: bool,
    /// The removal of an expired instance, decided on this `expiresAt`: its
    /// teardowns are caused by expiry (`DeletionReason::Expired`), start only
    /// with `allow_teardown`, and are refused when the record's expiry is no
    /// longer this one ([`crate::rules::expiry::guard_removal`]).
    pub expired: Option<nyl_core::orchestration::time::Timestamp>,
    /// `teardown --hold`: hold the units after their teardown, in the same
    /// operation ("tear down, then hold").
    pub hold: bool,
}

/// One `plan` or `reconcile` of one environment.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)] // Independent command-line switches next to the run's own facts.
pub struct RunRequest {
    /// Selected environments whose source/state preflight failed.
    pub unavailable: BTreeSet<EnvironmentName>,
    /// Declared locations that could not be resolved; references and teardown fail closed.
    pub environment_errors: BTreeMap<EnvironmentName, Finding>,
    /// Producer units that preceding environment plans would change; preview values never become inputs.
    pub planned: BTreeMap<EnvironmentName, BTreeSet<UnitName>>,
    /// Declared environments and their state locations; producer snapshots are read lazily once.
    pub environments: BTreeMap<EnvironmentName, StateLocation>,
    /// The entries of `environments` that are instances of EnvironmentTemplates
    /// and no declared Environment. Instances are consumers only: they are
    /// found by the checks across environments (fencing, `exec`, the
    /// protection of producers) but never read as a producer, so a reference
    /// to one is refused (`NYL-REFERENCE-INSTANCE-PRODUCER`).
    pub instances: BTreeSet<EnvironmentName>,
    pub environment: EnvironmentName,
    /// The Environment as the entry worktree declares it, with group
    /// defaults applied: the source of `source`, `state`, `protectedRefs`,
    /// `allowUnprotectedSource`, and `admission`.
    pub entry: Environment,
    pub location: StateLocation,
    /// The entry worktree's commit, S when `source` is omitted.
    pub entry_commit: CommitId,
    /// Whether `entry_commit` is an instance's recorded source commit, because the run is not entered from the instance's own source.
    pub source_recorded: bool,
    /// Worktree-rooted directory of the entry `nyl.toml`, to locate the
    /// project at S.
    pub entry_project_dir: String,
    /// `--unit`/`--units`; `None` executes every ready unit.
    pub units: Option<BTreeSet<UnitName>>,
    pub concurrency: usize,
    /// Invocation approvals and their recorded identity.
    pub approvals: crate::rules::approval::Approvals,
    /// `--source <rev>`.
    pub source_override: Option<String>,
    /// An explicit working-file snapshot; state publication is unchanged.
    pub worktree_source: Option<nyl_core::orchestration::ports::WorktreeSnapshot>,
    /// `--wait-lease`.
    pub wait: Option<Duration>,
    /// Optional execution approvals for a local run.
    pub local: Option<super::local::LocalRun>,
    /// Set by the command line's SIGINT/SIGTERM handler; never set by
    /// default. Contract: [Runs and leases](../../../../../design/orchestration-core.md#runs-and-leases), item 7.
    pub cancellation: Cancellation,
    /// The operation on the run path.
    pub mode: RunMode,
    pub lifecycle: LifecycleOptions,
    /// `reconcile --unit <u>… --reapply`: the named units execute again
    /// although their receipts are current; requires `units` and `reason`.
    /// Contract: [Drift](../../../../../design/orchestration-core.md#drift).
    pub reapply: bool,
    /// `reconcile --detect-drift`: before it selects units, the run checks
    /// the current receipts selection leaves current for drift, under its own
    /// lease, and selects the units that came back `drifted` by the one
    /// selection rule. Contract:
    /// [Drift](../../../../../design/orchestration-core.md#drift).
    pub detect_drift: bool,
    /// `--fail-fast` (`reconcile`, `teardown`): after the first failure,
    /// uncertain outcome, or approval wait, start no further unit; the run
    /// still checkpoints what finished and writes its transition commit.
    /// By default the run continues with every unit that does not depend
    /// on one that stopped. Contract:
    /// [Execution](../../../../../design/orchestration-core.md#execution).
    pub fail_fast: bool,
    /// `--reason` of an operator action (`--reapply`, `teardown`, `recover`),
    /// recorded as `Nyl-Reason` next to `Nyl-Requested-By`.
    pub reason: Option<String>,
    /// The prefix of the keep refs of an instance's source commits, which
    /// `state delete` removes with the instance's state; `None` for a
    /// declared environment and unless the template sets `keepSource: true`.
    pub keep_prefix: Option<String>,
    /// The PromotionPaths the project declares: a `record: source` block is
    /// checked against the path it names.
    pub promotion_paths: Vec<nyl_core::resources::promotion::PromotionPath>,
}

impl RunRequest {
    /// Whether the run is an operator action that records `Nyl-Requested-By`
    /// and `Nyl-Reason`: a teardown, a recover import, or a reapply.
    pub fn requested(&self) -> bool {
        !matches!(self.mode, RunMode::Reconcile) || self.reapply
    }

    /// The units `--reapply` forces: the `--unit` names, or none.
    pub fn reapply_units(&self) -> BTreeSet<UnitName> {
        match (&self.units, self.reapply) {
            (Some(units), true) => units.clone(),
            _ => BTreeSet::new(),
        }
    }
}

/// `nyl plan -e <env>`.
pub fn plan(context: &RunContext<'_>, request: &RunRequest) -> RunReport {
    let environment = off_runtime(|| {
        let session = Session::new(context, request);
        let mut report = EnvironmentRunReport::new(request.environment.clone());
        plan_into(&session, &mut report);
        session.clean();
        report.finish(ReportKind::PlanReport);
        report
    });
    let mut report = RunReport::new(ReportKind::PlanReport);
    report.environments.push(environment);
    report
}

/// The teardown requirements the environment's units do not meet, as
/// `plan` would warn about them, and what an unattended removal would wait
/// for, without a report of anything else: what
/// `nyl state init --template` shows, because every instance is torn down
/// some day. The units render at the request's source and resolve against
/// the environment's state; nothing is written. The findings are the
/// drivers' own, shown unchanged. `Err` holds why the units could not be
/// resolved, so a caller can say the readiness is unchecked.
///
/// Contract: [Kubernetes publication unit](../../../../../design/orchestration-core.md#kubernetes-publication-unit),
/// teardown readiness.
pub fn teardown_readiness_preview(
    context: &RunContext<'_>,
    request: &RunRequest,
) -> Result<Vec<Finding>, Vec<Finding>> {
    off_runtime(|| {
        let session = Session::new(context, request);
        let preview = || -> Result<Vec<Finding>, Vec<Finding>> {
            let snapshot = context
                .base
                .store
                .snapshot(&request.location)
                .map_err(|error| vec![store_error(&request.environment, &error)])?;
            let prepared = session.prepare(&snapshot)?;
            let held_view: BTreeMap<UnitName, DesiredUnit> = prepared
                .desired
                .held
                .iter()
                .map(|(name, held)| (name.clone(), held.stored.clone()))
                .collect();
            let produced = BTreeSet::new();
            let resolved = session.resolve(
                &prepared,
                &Evidence {
                    observed: &snapshot.observed,
                    artifacts: &snapshot.artifacts,
                    attestations: &snapshot.attestations,
                    observations: &snapshot.observations,
                    observed_commit: snapshot.tips.observed.as_ref(),
                    run: None,
                    produced_in_run: &produced,
                    previous: &snapshot.desired,
                    promotions: &prepared.promotions,
                },
                &held_view,
            );
            let mut findings = crate::rules::teardown::readiness_warnings(context.drivers, resolved.units.values());
            findings.extend(crate::rules::teardown::unattended_warnings(
                context.drivers,
                resolved.units.values(),
            ));
            Ok(findings)
        };
        let result = preview();
        session.clean();
        result
    })
}

/// `nyl reconcile -e <env>`.
pub fn reconcile(context: &RunContext<'_>, request: &RunRequest) -> RunReport {
    let environment = off_runtime(|| {
        let session = Session::new(context, request);
        let mut report = reconcile_environment(&session);
        session.clean();
        if request.local.is_some() {
            super::local::finish_local_report(&mut report, request);
        }
        report
    });
    let mut report = RunReport::new(request.mode.report_kind());
    report.environments.push(environment);
    report
}

/// Run `body` on a scoped thread of its own, outside any async runtime the
/// caller may be in.
pub(crate) fn off_runtime<T: Send>(body: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| join(scope.spawn(body)))
}

/// The value of a scoped thread, resuming its panic.
pub(crate) fn join<T>(handle: std::thread::ScopedJoinHandle<'_, T>) -> T {
    match handle.join() {
        Ok(value) => value,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

/// A new directory `<prefix>-<n>` beneath the workspace, for one operation.
pub(crate) fn fresh_directory(workspace: &Path, prefix: &str) -> PathBuf {
    let mut index = 0usize;
    loop {
        let candidate = workspace.join(format!("{prefix}-{index}"));
        if !candidate.exists() {
            return candidate;
        }
        index += 1;
    }
}

impl RunContext<'_> {
    /// The workspace's render cache, shared by the invocation's runs.
    pub(crate) fn cache_dir(&self) -> PathBuf {
        self.workspace.join("cache")
    }
}

// ---------------------------------------------------------------------------
// Session: one operation's caches and workspace

/// One plan or reconcile: its workspace and the Git reads it caches, so a
/// run resolves each revision and checks each pin once, and never reads a
/// revision's tip twice.
struct Session<'r, 'a> {
    context: &'r RunContext<'a>,
    request: &'r RunRequest,
    /// Whether other units' incarnations still exist in their environments'
    /// state, for drivers that fence resources by owner.
    incarnations: incarnations::StateIncarnations<'r>,
    /// This operation's own directory beneath the workspace.
    directory: PathBuf,
    default_branch: OnceCell<Result<String, Finding>>,
    revisions: RefCell<BTreeMap<(SourceRepository, String), CommitId>>,
    pins: RefCell<BTreeSet<(SourceRepository, CommitId, String)>>,
    /// Read-only worktrees of effective commits, for key inputs.
    worktrees: RefCell<BTreeMap<CommitId, PathBuf>>,
    /// Key inputs per unit, by the resolved spec and commit they were read for.
    keys: RefCell<BTreeMap<UnitName, (Value, CommitId, KeyInputs)>>,
    executions: RefCell<usize>,
    approval_keys: RefCell<Option<BTreeMap<UnitName, Option<nyl_core::orchestration::ids::ExecutionKey>>>>,
    environments: RefCell<BTreeMap<EnvironmentName, EnvironmentSnapshot>>,
    /// One reusable worktree per concurrency slot.
    slots: Slots,
    /// The deadline of the lease a reconcile holds, which bounds every
    /// resolution deadline; `None` for a plan, which holds no lease.
    lease_deadline: Cell<Option<Timestamp>>,
}

/// What preparing a run produced: S, its rendering, and the desired
/// documents before references are resolved.
struct Prepared {
    source_commit: CommitId,
    rendered: RenderedSource,
    desired: Desired,
    order: Vec<UnitName>,
    /// The PromotionRecords the environment's source and `$fromPromotion`
    /// bindings read: its state's, or with `record: source` the block in
    /// its source ([`crate::rules::sources::promotion_records`]).
    promotions: BTreeMap<PromotionPathName, PromotionRecord>,
}

/// One resolution pass over the ownership set.
struct Resolved {
    /// The units the run may execute: held units are left out.
    units: BTreeMap<UnitName, DesiredUnit>,
    /// The effective commit of every unit with an execution key.
    commits: BTreeMap<UnitName, CommitId>,
    /// Resolution errors, per unit.
    errors: BTreeMap<UnitName, Vec<Finding>>,
    /// Held units of the ownership set as source would resolve them, for
    /// the `hold.pending` their documents record; never executed or written.
    shadow: BTreeMap<UnitName, DesiredUnit>,
}

/// What resolution reads besides the desired documents.
struct Evidence<'e> {
    observed: &'e BTreeMap<UnitName, ObservedUnit>,
    artifacts: &'e BTreeMap<UnitName, BTreeMap<String, ArtifactDocument>>,
    attestations: &'e BTreeMap<UnitName, BTreeMap<String, Attestation>>,
    observations: &'e BTreeMap<UnitName, ObservationRecord>,
    observed_commit: Option<&'e CommitId>,
    run: Option<&'e RunId>,
    produced_in_run: &'e BTreeSet<UnitName>,
    previous: &'e BTreeMap<UnitName, DesiredUnit>,
    /// The PromotionRecords `$fromPromotion` bindings read.
    promotions: &'e BTreeMap<
        nyl_core::orchestration::ids::PromotionPathName,
        nyl_core::orchestration::promotion::PromotionRecord,
    >,
}

impl<'r, 'a> Session<'r, 'a> {
    fn approvals(&self, units: &BTreeMap<UnitName, DesiredUnit>) -> BTreeMap<UnitName, ApprovalRecord> {
        let initial = self.approval_keys.borrow();
        let keys = units
            .iter()
            .map(|(name, unit)| (name.clone(), unit.execution_key.clone()))
            .collect();
        self.request.approvals.records(initial.as_ref().unwrap_or(&keys), units)
    }

    fn new(context: &'r RunContext<'a>, request: &'r RunRequest) -> Self {
        let directory = fresh_directory(context.workspace, "session");
        let slots = Slots::new(&directory);
        Self {
            context,
            request,
            incarnations: incarnations::StateIncarnations::over(context.base.store, Peers::of(request)),
            directory,
            default_branch: OnceCell::new(),
            revisions: RefCell::new(BTreeMap::new()),
            pins: RefCell::new(BTreeSet::new()),
            worktrees: RefCell::new(BTreeMap::new()),
            keys: RefCell::new(BTreeMap::new()),
            approval_keys: RefCell::new(None),
            executions: RefCell::new(0),
            environments: RefCell::new(BTreeMap::new()),
            slots,
            lease_deadline: Cell::new(None),
        }
    }

    /// Read declared consumers once, without taking their leases. Stored specs,
    /// including held and retained ones, protect producers throughout teardown.
    ///
    /// Any environment may hold a consumer, so every other environment is
    /// required ([`Need::Required`]) when a unit is leaving: one that cannot
    /// be read is an error and nothing leaves. With no unit leaving
    /// (`leaving` is false), nothing needs the consumers, and no other
    /// environment is read.
    fn external_dependents(
        &self,
        desired: &BTreeMap<UnitName, DesiredUnit>,
        leaving: bool,
    ) -> Result<BTreeMap<UnitName, Vec<String>>, Finding> {
        let mut dependents: BTreeMap<UnitName, Vec<String>> = BTreeMap::new();
        if !leaving {
            return Ok(dependents);
        }
        let peers = Peers::of(self.request);
        // An environment whose own preflight failed in this invocation has no
        // usable state here (a reference to it reads an empty snapshot), so
        // its consumers cannot be seen.
        if let Some(environment) = self
            .request
            .unavailable
            .iter()
            .find(|environment| *environment != self.environment())
        {
            return Err(Finding::new(
                Code::StateUnavailable,
                format!(
                    "the state of {environment} was not read because its own preflight failed in this invocation, so its consumers of a leaving unit cannot be checked"
                ),
                format!(
                    "fix {environment} (`nyl validate` reports an invalid declaration), or run this environment on its own"
                ),
            ));
        }
        for environment in peers.others(self.environment()) {
            if !self.environments.borrow().contains_key(environment) {
                let snapshot = peers
                    .read(self.base().store, environment, Need::Required)
                    .map_err(Problem::into_finding)?;
                self.environments.borrow_mut().insert(environment.clone(), snapshot);
            }
            let environments = self.environments.borrow();
            for (consumer, unit) in &environments[environment].desired {
                let mut referenced = BTreeSet::new();
                // A stored reference that does not parse could hide a
                // consumer, so nothing leaves until it is fixed.
                let stored = nyl_core::bindings::unit_references("", &unit.spec).map_err(|issues| {
                    Finding::new(
                        Code::ReferenceInvalid,
                        format!(
                            "the stored spec of unit {consumer} of {environment} holds references that do not parse, so its producers in {} are unknown: {}",
                            self.environment(),
                            issues.join("; ")
                        ),
                        format!(
                            "fix the references in source and run `nyl reconcile -e {environment}`; state written by Nyl 0.7 is re-created with `nyl state init --fresh`"
                        ),
                    )
                })?;
                for reference in stored {
                    if reference.source.environment.as_deref() == Some(self.environment().as_str()) {
                        if let Ok(name) = UnitName::new(reference.source.unit) {
                            referenced.insert(name);
                        }
                    }
                }
                if let Ok(entries) = crate::rules::references::depends_on(&unit.spec) {
                    for entry in entries {
                        if entry.environment() == Some(self.environment().as_str()) {
                            if let Ok(name) = UnitName::new(entry.unit()) {
                                referenced.insert(name);
                            }
                        }
                    }
                }
                for producer in referenced.into_iter().filter(|name| desired.contains_key(name)) {
                    dependents
                        .entry(producer)
                        .or_default()
                        .push(format!("{environment}/{consumer}"));
                }
            }
        }
        Ok(dependents)
    }

    fn environment(&self) -> &EnvironmentName {
        &self.request.environment
    }

    fn base(&self) -> &Context<'a> {
        self.context.base
    }

    /// Remove every worktree and temp dir of this operation.
    fn clean(&self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }

    /// A new directory for one execution or plan of `unit`.
    fn execution_directory(&self, unit: &UnitName) -> PathBuf {
        let mut count = self.executions.borrow_mut();
        *count += 1;
        self.directory.join(format!("exec-{count}-{unit}"))
    }

    /// The repository's default branch, read only when `protectedRefs` is
    /// not set, and once.
    fn default_branch(&self) -> Result<String, Finding> {
        if self
            .request
            .entry
            .spec
            .protected_refs
            .as_ref()
            .is_some_and(|refs| !refs.is_empty())
        {
            // Unused: the effective protected refs are the declared ones.
            return Ok(String::new());
        }
        self.default_branch
            .get_or_init(|| {
                self.context
                    .sources
                    .default_branch(&SourceRepository::This)
                    .map_err(|error| {
                        Finding::new(
                            Code::SourceUnavailable,
                            format!("cannot read the default branch of this repository: {error}"),
                            "set protectedRefs on the Environment, or fetch the repository's origin/HEAD",
                        )
                    })
            })
            .clone()
    }

    /// Check that `commit` is reachable from `refs`.
    fn check_reachable(&self, commit: &CommitId, refs: &[String]) -> Result<(), Finding> {
        match self
            .context
            .sources
            .reachable_from(&SourceRepository::This, commit, refs)
        {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err(unreachable(commit, refs)),
            Err(error) => Err(source_unavailable(&format!(
                "cannot check whether commit {commit} is reachable: {error}"
            ))),
        }
    }

    /// Check a locked commit against [`pin_refs`], which
    /// `allowUnprotectedSource` never waives; once per commit and revision.
    fn check_pin(&self, commit: &CommitId, revision: &str) -> Result<(), Finding> {
        self.check_source_pin(&SourceRepository::This, commit, revision)
    }

    fn check_source_pin(
        &self,
        repository: &SourceRepository,
        commit: &CommitId,
        revision: &str,
    ) -> Result<(), Finding> {
        let key = (repository.clone(), commit.clone(), revision.to_owned());
        if self.pins.borrow().contains(&key) {
            return Ok(());
        }
        let default = if *repository == SourceRepository::This {
            self.default_branch()?
        } else {
            self.context
                .sources
                .default_branch(repository)
                .map_err(|error| source_unavailable(&error.to_string()))?
        };
        let refs = pin_refs(&self.request.entry, &default, Some(revision));
        match self.context.sources.reachable_from(repository, commit, &refs) {
            Ok(Some(_)) => {}
            Ok(None) => return Err(unreachable(commit, &refs)),
            Err(error) => return Err(source_unavailable(&error.to_string())),
        }
        self.pins.borrow_mut().insert(key);
        Ok(())
    }

    fn resolve_revision(&self, revision: &str) -> Result<CommitId, Finding> {
        self.resolve_source_revision(&SourceRepository::This, revision)
    }

    fn resolve_source_revision(&self, repository: &SourceRepository, revision: &str) -> Result<CommitId, Finding> {
        let key = (repository.clone(), revision.to_owned());
        if let Some(commit) = self.revisions.borrow().get(&key) {
            return Ok(commit.clone());
        }
        let commit = self
            .context
            .sources
            .resolve_revision(repository, revision)
            .map_err(|error| source_unavailable(&format!("cannot resolve revision {revision:?}: {error}")))?;
        self.revisions.borrow_mut().insert(key, commit.clone());
        Ok(commit)
    }

    fn resolve_source_locks(
        &self,
        locks: &[crate::rules::sources::SourceLock],
    ) -> Result<BTreeMap<(SourceRepository, String), CommitId>, Finding> {
        let mut revisions = BTreeMap::new();
        for lock in locks {
            let commit = if let Some(commit) = &lock.commit {
                self.check_source_pin(&lock.repository, commit, &lock.revision)?;
                commit.clone()
            } else {
                let commit = self.resolve_source_revision(&lock.repository, &lock.revision)?;
                revisions.insert((lock.repository.clone(), lock.revision.clone()), commit.clone());
                commit
            };
            if self
                .context
                .sources
                .is_worktree_snapshot(&commit)
                .map_err(|error| source_unavailable(&error.to_string()))?
            {
                return Err(source_unavailable("explicit unit source revisions cannot select worktree snapshots; pin committed source or use an unpinned local path with --worktree"));
            }
        }
        Ok(revisions)
    }

    /// A read-only worktree of `commit` for key inputs, created once.
    fn resolution_worktree(&self, commit: &CommitId) -> Result<PathBuf, Finding> {
        if let Some(path) = self.worktrees.borrow().get(commit) {
            return Ok(path.clone());
        }
        let path = self.directory.join(format!("source-{commit}"));
        self.checkout(commit, &path)?;
        self.worktrees.borrow_mut().insert(commit.clone(), path.clone());
        Ok(path)
    }

    fn checkout(&self, commit: &CommitId, path: &Path) -> Result<(), Finding> {
        std::fs::create_dir_all(path)
            .map_err(|error| source_unavailable(&format!("cannot create the worktree {}: {error}", path.display())))?;
        self.context
            .sources
            .worktree(&SourceRepository::This, commit, path)
            .map_err(|error| source_unavailable(&format!("cannot check out commit {commit}: {error}")))
    }

    /// S: chosen by the source rules, resolved, and checked for
    /// reachability. An Environment `source.revision`+`commit` lock is also
    /// checked against [`pin_refs`].
    fn source_commit(
        &self,
        promotions: &BTreeMap<PromotionPathName, PromotionRecord>,
    ) -> Result<(SourceRequest, CommitId), Finding> {
        if let Some(snapshot) = &self.request.worktree_source {
            if self.request.source_override.is_some() {
                return Err(source_unavailable("--worktree and --source are mutually exclusive"));
            }
            if !self
                .context
                .sources
                .is_worktree_snapshot(&snapshot.commit)
                .map_err(|error| source_unavailable(&error.to_string()))?
            {
                return Err(source_unavailable("the worktree source is not an archived snapshot"));
            }
            return Ok((SourceRequest::Worktree(snapshot.clone()), snapshot.commit.clone()));
        }
        let entry = &self.request.entry;
        if let Some(finding) = unsupported_source(entry) {
            return Err(finding);
        }
        let request = source_request(
            entry,
            &self.request.entry_commit,
            self.request.source_override.as_deref(),
            self.request.source_recorded,
            promotions,
        )?;
        let commit = match &request {
            SourceRequest::Worktree(snapshot) => snapshot.commit.clone(),
            SourceRequest::Entry(commit)
            | SourceRequest::Recorded(commit)
            | SourceRequest::Promotion { commit, .. } => commit.clone(),
            SourceRequest::Revision(revision) | SourceRequest::Override(revision) => self.resolve_revision(revision)?,
            SourceRequest::Commit { revision, commit } => {
                self.check_pin(commit, revision)?;
                commit.clone()
            }
        };
        if self
            .context
            .sources
            .is_worktree_snapshot(&commit)
            .map_err(|error| source_unavailable(&error.to_string()))?
        {
            return Err(source_unavailable(
                "a worktree snapshot requires --worktree; select committed source for an ordinary run",
            ));
        }
        if entry.spec.allow_unprotected_source != Some(true) {
            let default = self.default_branch()?;
            if let Some(refs) = run_source_refs(entry, &default) {
                self.check_reachable(&commit, &refs)?;
            }
        }
        Ok((request, commit))
    }

    /// The records the run reads, through the one function every entry
    /// point that resolves an environment shares
    /// ([`crate::shell::promote::environment_promotions`]).
    fn promotions(
        &self,
        snapshot: &EnvironmentSnapshot,
    ) -> Result<BTreeMap<PromotionPathName, PromotionRecord>, Finding> {
        crate::shell::promote::environment_promotions(
            self.base().store,
            &|environment, path| {
                crate::shell::promote::source_location(
                    &self.request.environments,
                    &self.request.environment_errors,
                    environment,
                    path,
                )
                .cloned()
            },
            &self.request.promotion_paths,
            (&self.request.entry, self.context.promotion_blocks),
            snapshot,
        )
    }

    /// Choose S, render it, and build the desired documents and graph.
    fn prepare(&self, snapshot: &EnvironmentSnapshot) -> Result<Prepared, Vec<Finding>> {
        let promotions = self.promotions(snapshot).map_err(|finding| vec![finding])?;
        let (request, source_commit) = self.source_commit(&promotions).map_err(|finding| vec![finding])?;
        let worktree = self
            .resolution_worktree(&source_commit)
            .map_err(|finding| vec![finding])?;
        let mut rendered = self
            .context
            .renderer
            .render(&worktree, self.environment(), &source_commit)
            .map_err(|error| vec![source_unavailable(&error.to_string())])?;
        crate::rules::desired::apply_instance_policy(&mut rendered, self.context.drivers);
        let environment_spec = environment_spec(&rendered.environment, &self.request.entry);
        let desired = desire(
            &DesireInputs {
                source: &rendered,
                environment_spec: &environment_spec,
                source_choice: request.choice(),
                snapshot,
                drivers: self.context.drivers,
            },
            &mut || self.base().ids.uid(),
        );
        let mut errors = desired.errors.clone();
        if request.choice().is_worktree() {
            for (name, unit) in &rendered.units {
                let Some(spec) = unit
                    .spec
                    .as_ref()
                    .filter(|spec| spec.get("enabled").and_then(Value::as_bool) != Some(false))
                else {
                    continue;
                };
                if unit.selected
                    && self
                        .context
                        .drivers
                        .get(&unit.envelope.api_version, &unit.envelope.kind)
                        .is_some_and(|driver| driver.capabilities(spec).requires_committed_source)
                {
                    errors.push(source_unavailable(&format!(
                        "unit {name} requires committed source; commit the source and reconcile without --worktree"
                    )));
                }
            }
        }
        for name in self.request.approvals.units.keys() {
            if !desired.units.contains_key(name)
                && !desired.held.contains_key(name)
                && !snapshot.desired.contains_key(name)
            {
                errors.push(Finding::new(
                    Code::ApprovalInvalid,
                    format!("--approve {name} names no unit in this environment"),
                    "name an existing unit",
                ));
            }
        }
        if let Some(named) = &self.request.units {
            let known = |unit: &UnitName| desired.units.contains_key(unit) || desired.held.contains_key(unit);
            for unit in named.iter().filter(|unit| !known(unit)) {
                errors.push(Finding::new(
                    Code::UnitUnknown,
                    format!(
                        "--unit {unit} names no unit of the ownership set of {}",
                        self.environment()
                    ),
                    format!(
                        "list the environment's units with `nyl get units -e {}`",
                        self.environment()
                    ),
                ));
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        // Held units of the ownership set are nodes too, as source renders
        // them, so their consumers' references are checked and ordered.
        let mut nodes = desired.units.clone();
        for (name, held) in &desired.held {
            if let Some(rendered) = &held.rendered {
                nodes.insert(name.clone(), rendered.clone());
            }
        }
        let graph = extract(self.environment(), &source_commit, &nodes)?;
        let order = topological_order(&graph);
        Ok(Prepared {
            source_commit,
            rendered,
            desired,
            order,
            promotions,
        })
    }

    /// Cache producer snapshots once; a preflight-failed selected producer supplies no evidence.
    ///
    /// The producers a unit's references name are required
    /// ([`Need::Required`]): one whose declaration cannot be used or whose
    /// state cannot be read is an error of the run, and so is a reference to an
    /// instance. Each producer that failed is in the second result, so its
    /// consumers report that error instead of an undeclared environment.
    fn read_environments(&self, prepared: &Prepared) -> (Vec<Finding>, BTreeSet<EnvironmentName>) {
        let peers = Peers::of(self.request);
        let mut errors = Vec::new();
        let mut failed = BTreeSet::new();
        for unit in prepared.desired.units.values() {
            for environment in crate::rules::multi_environment::dependencies(&unit.spec) {
                if environment == *self.environment() || self.environments.borrow().contains_key(&environment) {
                    continue;
                }
                // Each consumer of an instance is named in its own error.
                if self.request.instances.contains(&environment) {
                    errors.push(crate::rules::multi_environment::instance_producer_finding(
                        &format!("unit {}", unit.unit.name),
                        &environment,
                    ));
                    failed.insert(environment);
                    continue;
                }
                // A producer is read, and fails, once per run.
                if failed.contains(&environment) {
                    continue;
                }
                if self.request.unavailable.contains(&environment) {
                    self.environments
                        .borrow_mut()
                        .insert(environment, EnvironmentSnapshot::default());
                    continue;
                }
                // An environment nobody declares is the reference's own error.
                if !peers.knows(&environment) {
                    continue;
                }
                match peers.read(self.base().store, &environment, Need::Required) {
                    Ok(snapshot) => {
                        self.environments.borrow_mut().insert(environment, snapshot);
                    }
                    Err(problem) => {
                        errors.push(problem.into_finding());
                        failed.insert(environment);
                    }
                }
            }
        }
        (errors, failed)
    }

    /// Include held producers, preserving their frozen documents and marker declarations.
    fn resolution_units(
        prepared: &Prepared,
        held: &BTreeMap<UnitName, DesiredUnit>,
    ) -> BTreeMap<UnitName, DesiredUnit> {
        let mut units = prepared.desired.units.clone();
        units.extend(held.iter().map(|(name, unit)| {
            // A held unit without an incarnation (a marker included) declares
            // what source renders for it but has no receipt, so its
            // consumers' references are valid and stay blocked.
            let declared = match prepared.desired.held.get(name).and_then(|held| held.rendered.as_ref()) {
                Some(rendered) if unit.unit.uid.is_none() => {
                    let mut rendered = rendered.clone();
                    rendered.unit.uid = None;
                    rendered
                }
                _ => unit.clone(),
            };
            (name.clone(), declared)
        }));
        units
    }

    /// Resolve every unit in dependency order against `evidence`. Held
    /// units resolve as `held` stores them: consumers read their receipts,
    /// and their rendering is resolved only in the shadow, for
    /// `hold.pending`. Fenced units stay blocked without an execution key.
    #[allow(clippy::too_many_lines)] // One dependency-ordered pass computes held shadows and executable documents.
    fn resolve(
        &self,
        prepared: &Prepared,
        evidence: &Evidence<'_>,
        held: &BTreeMap<UnitName, DesiredUnit>,
    ) -> Resolved {
        let (external_errors, failed_producers) = self.read_environments(prepared);
        // A producer that could not be read has no snapshot to resolve from:
        // it resolves as one with no units, so its consumers' own errors are
        // their own, and the producer's error (in `external_errors`) says why
        // the run stops. The cache itself never holds that stand-in.
        let cached = self.environments.borrow();
        let stand_ins;
        let external = if failed_producers.is_empty() {
            &*cached
        } else {
            let mut merged = cached.clone();
            for producer in &failed_producers {
                merged.entry(producer.clone()).or_default();
            }
            stand_ins = merged;
            &stand_ins
        };
        let mut units = Self::resolution_units(prepared, held);
        // Path-less promotion bindings of a promoted environment read only the paths that supply its source.
        let source_paths = serde_json::to_value(&self.request.entry.spec)
            .ok()
            .and_then(|spec| crate::rules::sources::promoted_source_paths(&spec));
        let mut commits = BTreeMap::new();
        let mut errors: BTreeMap<UnitName, Vec<Finding>> = BTreeMap::new();
        let mut shadow = BTreeMap::new();
        for name in &prepared.order {
            if !external_errors.is_empty() {
                errors.insert(name.clone(), external_errors.clone());
            }
            let (mut unit, in_shadow) = if held.contains_key(name) {
                match prepared.desired.held.get(name).and_then(|held| held.rendered.as_ref()) {
                    Some(rendered) => (rendered.clone(), true),
                    None => continue,
                }
            } else {
                match prepared.desired.units.get(name) {
                    Some(unit) => (unit.clone(), false),
                    None => continue,
                }
            };
            let resolution = {
                let view = ReferenceView {
                    environments: external,
                    environment: self.environment(),
                    desired: &units,
                    observed: evidence.observed,
                    artifacts: evidence.artifacts,
                    attestations: evidence.attestations,
                    observations: evidence.observations,
                    now: self.base().clock.now(),
                    observed_commit: evidence.observed_commit,
                    run: evidence.run,
                    produced_in_run: evidence.produced_in_run,
                    previous: evidence.previous,
                    promotions: evidence.promotions,
                    source_paths: source_paths.as_ref(),
                };
                resolve_unit(&view, &unit)
            };
            let mut resolution = resolution;
            let planned_reasons = crate::rules::multi_environment::blocked_references(
                &unit.spec,
                &self.request.planned,
                &self.request.unavailable,
            );
            if !planned_reasons.is_empty() {
                if let Readiness::Blocked { reasons } = &mut resolution.readiness {
                    reasons.extend(planned_reasons);
                } else {
                    resolution.readiness = Readiness::Blocked {
                        reasons: planned_reasons,
                    };
                }
                resolution.resolved_spec = None;
            }
            unit.provenance = resolution.provenance;
            unit.readiness = resolution.readiness;
            if !resolution.errors.is_empty() && !in_shadow {
                // The unit's own errors join the producers' errors, never replace them.
                errors
                    .entry(name.clone())
                    .or_default()
                    .extend(resolution.errors.iter().map(|error| {
                        Finding::new(error.code, format!("unit {name}: {}", error.message), error.fix.clone())
                    }));
            }
            let fenced = prepared.desired.fenced.contains(name);
            if let (Some(mut spec), true, false) = (resolution.resolved_spec, resolution.errors.is_empty(), fenced) {
                match self.key(
                    name,
                    &unit,
                    &mut spec,
                    &prepared.source_commit,
                    &prepared.rendered.project_dir,
                    &prepared.rendered.repositories,
                ) {
                    Ok(keyed) => {
                        unit.attestations = keyed.attestations;
                        unit.execution_key = Some(keyed.key);
                        unit.fingerprint = keyed.fingerprint;
                        unit.resolved_spec = Some(spec);
                        if !in_shadow {
                            commits.insert(name.clone(), keyed.commit);
                        }
                    }
                    Err(finding) if !in_shadow => errors.entry(name.clone()).or_default().push(finding),
                    Err(_) => {}
                }
            }
            if fenced {
                // It waits for the old incarnation, whatever its references say.
                unit.readiness = prepared.desired.units[name].readiness.clone();
            }
            if in_shadow {
                shadow.insert(name.clone(), unit);
            } else {
                units.insert(name.clone(), unit);
            }
        }
        for name in held.keys() {
            units.remove(name);
        }
        Resolved {
            units,
            commits,
            errors,
            shadow,
        }
    }

    /// Pin the unit's Git source fields in `spec`, root its other local path
    /// fields at the worktree, check them out, and compute its execution key.
    #[allow(clippy::too_many_lines)] // One resolution owns its source checks and execution-key inputs.
    fn key(
        &self,
        name: &UnitName,
        unit: &DesiredUnit,
        spec: &mut Value,
        source_commit: &CommitId,
        project_dir: &str,
        repositories: &BTreeMap<String, String>,
    ) -> Result<Keyed, Finding> {
        let driver = self
            .context
            .drivers
            .get(&unit.unit.api_version, &unit.unit.kind)
            .ok_or_else(|| {
                Finding::new(
                    Code::UnitKindUnknown,
                    format!("unit {name} has kind {} which no driver serves", unit.unit.kind),
                    "use a unit kind Nyl provides",
                )
            })?;
        let invalid = |message: String| {
            Finding::new(
                Code::UnitInvalid,
                format!("unit {name}: {message}"),
                "correct the unit's Git source fields",
            )
        };
        let fields = driver.source_fields(spec);
        crate::rules::sources::resolve_repository_refs(spec, &fields, repositories).map_err(invalid)?;
        let locks = source_revisions(spec, &fields).map_err(invalid)?;
        let revisions = self.resolve_source_locks(&locks)?;
        pin_source_fields(spec, &fields, project_dir, source_commit, &revisions).map_err(invalid)?;
        let primary_remote = fields
            .first()
            .and_then(|field| crate::rules::sources::git_source(spec, field).ok().flatten())
            .is_some_and(|source| source.is_remote());
        root_local_paths(
            spec,
            &driver.local_path_fields(spec),
            if primary_remote { "/" } else { project_dir },
        )
        .map_err(invalid)?;
        let commit = effective_commit(spec, &fields, source_commit).map_err(invalid)?;
        crate::shell::sources::validate_local_inputs(self.context.sources, driver, spec, source_commit, None)
            .map_err(invalid)?;

        let cached = self
            .keys
            .borrow()
            .get(name)
            .filter(|(cached_spec, cached_commit, _)| cached_spec == spec && *cached_commit == commit)
            .map(|(_, _, inputs)| inputs.clone());
        let inputs = if let Some(inputs) = cached {
            inputs
        } else {
            let worktree = self.resolution_worktree(&commit)?;
            let source_roots = crate::shell::sources::prepare_source_roots(
                self.context.sources,
                driver,
                spec,
                source_commit,
                None,
                project_dir,
                &self.directory.join(format!("key-sources-{name}")),
                Some((&worktree, &commit)),
            )
            .map_err(invalid)?;
            let now = self.base().clock.now();
            let deadline = resolution_deadline(&self.base().settings, now, self.lease_deadline.get());
            let tools = crate::shell::tools::DeadlineRunner {
                tools: self.context.tools,
                clock: self.base().clock,
                deadline,
            };
            let context = ResolutionContext {
                instances: self.context.instances,
                source_roots,
                environment: self.environment().clone(),
                project_dir: project_path(&worktree, project_dir),
                worktree,
                env: admitted_env(self.context.process_env, &unit.spec),
                deadline,
                now,
                tools: &tools,
                cache_dir: self.context.cache_dir(),
            };
            let inputs = driver.execution_key_inputs(&context, spec).map_err(|error| {
                // When the driver said what went wrong, its code replaces the generic one.
                error.finding(
                    &format!("unit {name}: cannot read its execution key inputs: "),
                    "check the unit's source files and tools, then run again",
                )
            })?;
            self.keys
                .borrow_mut()
                .insert(name.clone(), (spec.clone(), commit.clone(), inputs.clone()));
            inputs
        };
        // What the driver learned from its inputs joins the resolved spec
        // before the key is computed, so the stored document carries it.
        inputs.record_into(spec).map_err(|error| invalid(error.to_string()))?;
        let key = execution_key(&KeyMaterial {
            api_version: &unit.unit.api_version,
            kind: &unit.unit.kind,
            behavior_version: driver.behavior_version(),
            resolved_spec: spec,
            source_fields: &fields,
            inputs: &inputs,
        })
        .map_err(invalid)?;
        Ok(Keyed {
            key,
            fingerprint: inputs.fingerprint.as_deref().map(stored_fingerprint),
            commit,
            attestations: driver.attestations(spec),
        })
    }
}

/// The deadline of one resolution call: the resolution timeout from now,
/// but never past the held lease's deadline less its grace period, so no
/// fingerprint runs once another runner may break the lease.
fn resolution_deadline(settings: &super::Settings, now: Timestamp, lease: Option<Timestamp>) -> Timestamp {
    let own = settings.resolution_timeout.after(now);
    match lease {
        Some(lease) => own.min(lease::bound(settings, lease)),
        None => own,
    }
}

/// A resolved unit's key and what it was computed from.
struct Keyed {
    key: ExecutionKey,
    fingerprint: Option<String>,
    commit: CommitId,
    attestations: Vec<String>,
}

/// Whether the instance's template authorizes omission teardown without `--allow-teardown`.
fn instance_allows_teardown(rendered: &RenderedSource) -> bool {
    rendered
        .instance
        .as_ref()
        .is_some_and(|instance| instance.allow_teardown)
}

fn source_unavailable(message: &str) -> Finding {
    Finding::new(
        Code::SourceUnavailable,
        message,
        "check that the revision exists and the repository is reachable, then run again",
    )
}

/// The Environment spec the environment record keeps: S's effective spec,
/// with `source`, `state`, `protectedRefs`, `allowUnprotectedSource`, and
/// `admission` as the entry worktree declares them.
fn environment_spec(at_source: &Environment, entry: &Environment) -> Value {
    let mut spec = serde_json::to_value(&at_source.spec).unwrap_or_else(|_| Value::Object(Map::new()));
    let entry = serde_json::to_value(&entry.spec).unwrap_or_else(|_| Value::Object(Map::new()));
    if let Value::Object(spec) = &mut spec {
        for field in [
            "source",
            "state",
            "protectedRefs",
            "allowUnprotectedSource",
            "admission",
        ] {
            match entry.get(field) {
                Some(value) => {
                    spec.insert(field.to_owned(), value.clone());
                }
                None => {
                    spec.remove(field);
                }
            }
        }
    }
    spec
}

/// A unit's admitted variables: `PATH` and its declared `env.passthrough`,
/// from the process environment snapshot.
pub(crate) fn admitted_env(process_env: &BTreeMap<String, String>, spec: &Value) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if let Some(path) = process_env.get("PATH") {
        env.insert("PATH".to_owned(), path.clone());
    }
    let passthrough = spec
        .pointer("/env/passthrough")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    for name in passthrough {
        if let Some(value) = process_env.get(name) {
            env.insert(name.to_owned(), value.clone());
        }
    }
    env
}

/// Resolve explicit credentials for a driver call, never for fingerprinting.
/// A missing admitted variable fails before tools start; error messages name
/// keys only, never values or provider error payloads.
pub fn execution_environment(
    process_env: &BTreeMap<String, String>,
    provider: Option<&dyn nyl_core::orchestration::ports::SecretProvider>,
    spec: &Value,
) -> Result<BTreeMap<String, String>, String> {
    let mut env = admitted_env(process_env, spec);
    for name in spec
        .pointer("/env/passthrough")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !process_env.contains_key(name) {
            return Err(format!("credentials: admitted variable {name:?} is missing"));
        }
    }
    if let Some(secrets) = spec.pointer("/env/secrets").and_then(Value::as_object) {
        for (name, key) in secrets {
            let key = key
                .as_str()
                .ok_or_else(|| format!("credentials: invalid secret key for {name:?}"))?;
            let value = provider
                .and_then(|provider| provider.get(key).ok())
                .ok_or_else(|| format!("credentials: secret {key:?} for {name:?} is unavailable"))?;
            env.insert(
                name.clone(),
                match value {
                    Value::String(value) => value,
                    value => value.to_string(),
                },
            );
        }
    }
    Ok(env)
}

/// Resolve common and driver-declared credentials without interpreting private spec fields.
#[allow(clippy::type_complexity)] // Environment values and driver provider-key values have distinct consumers.
pub fn driver_credentials(
    process_env: &BTreeMap<String, String>,
    provider: Option<&dyn nyl_core::orchestration::ports::SecretProvider>,
    driver: &dyn Driver,
    spec: &Value,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>), String> {
    let mut env = driver.credential_environment(spec, process_env);
    env.extend(execution_environment(process_env, provider, spec)?);
    let mut secrets = BTreeMap::new();
    for key in driver.secret_refs(spec)? {
        if secrets.contains_key(&key) {
            continue;
        }
        let value = provider
            .and_then(|provider| provider.get(&key).ok())
            .and_then(|value| value.as_str().map(str::to_owned))
            .ok_or_else(|| format!("credentials: driver secret {key:?} is unavailable or not a string"))?;
        secrets.insert(key, value);
    }
    Ok((env, secrets))
}

#[allow(clippy::type_complexity)] // Keep common environment and driver credentials distinct.
pub(crate) fn execution_credentials(
    context: &RunContext<'_>,
    driver: &dyn Driver,
    spec: &Value,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>), String> {
    driver_credentials(context.process_env, context.secrets, driver, spec)
}

/// The directory of `nyl.toml` inside a worktree, from its worktree-rooted form.
pub(crate) fn project_path(worktree: &Path, project_dir: &str) -> PathBuf {
    let relative = project_dir.trim_matches('/');
    if relative.is_empty() {
        worktree.to_path_buf()
    } else {
        worktree.join(relative)
    }
}

/// The longest timeout of `units`, which a phase running them needs.
pub(crate) fn longest_timeout<'u>(drivers: &DriverSet, units: impl Iterator<Item = &'u DesiredUnit>) -> Duration {
    units.map(|unit| unit_timeout(drivers, unit)).max().unwrap_or_default()
}

/// A unit's `timeout`, else its kind's default from the contract's Defaults.
pub fn unit_timeout(drivers: &DriverSet, unit: &DesiredUnit) -> Duration {
    let spec = unit.resolved_spec.as_ref().unwrap_or(&unit.spec);
    if let Some(timeout) = spec
        .get("timeout")
        .and_then(|value| serde_json::from_value::<Duration>(value.clone()).ok())
    {
        return timeout;
    }
    drivers
        .get(&unit.unit.api_version, &unit.unit.kind)
        .map_or_else(|| Duration::from_mins(30), Driver::default_timeout)
}

/// The declared outputs of a unit's spec.
fn declared_outputs(spec: &Value) -> BTreeMap<String, OutputDeclaration> {
    spec.get("outputs")
        .and_then(|outputs| serde_json::from_value(outputs.clone()).ok())
        .unwrap_or_default()
}

/// The coded warnings the unit's driver reported with its current receipt:
/// what its last execution found, which stays until it executes again.
fn receipt_warnings(observed: Option<&ObservedUnit>) -> Vec<Finding> {
    observed
        .and_then(|observed| observed.receipt.as_ref())
        .map(|receipt| receipt.warnings.clone())
        .unwrap_or_default()
}

/// A unit's stored blocked reasons in the report's form, and the warnings
/// of those that wait for attestations or observed values.
fn blocked_report(environment: &EnvironmentName, unit: &DesiredUnit) -> (Vec<BlockedBy>, Vec<Finding>) {
    let Readiness::Blocked { reasons } = &unit.readiness else {
        return (Vec::new(), Vec::new());
    };
    (
        reasons.iter().map(crate::rules::unit_state::blocked_by).collect(),
        crate::rules::evidence::warnings(&unit.unit.name, environment.as_str(), reasons)
            .into_iter()
            .chain(crate::rules::observed_values::warnings(
                &unit.unit.name,
                environment.as_str(),
                reasons,
            ))
            .chain(crate::rules::unit_state::promotion_warnings(&unit.unit.name, reasons))
            .collect(),
    )
}

/// The failure or uncertainty message of the unit's current incarnation.
fn condition_message(unit: &DesiredUnit, observed: Option<&ObservedUnit>) -> Option<String> {
    let condition = same_incarnation(unit, observed)?.condition.as_ref()?;
    Some(condition.message().to_owned())
}

/// The warning listing the units that leave the ownership set.
fn leaving_warning(environment: &EnvironmentName, leaving: &[crate::run_report::LeavingUnit]) -> Finding {
    Finding::new(
        Code::PlanUnitsLeaving,
        format!(
            "{} unit(s) leave the ownership set of {environment}: {}",
            leaving.len(),
            leaving
                .iter()
                .map(|unit| format!("{} ({})", unit.unit, unit.reason))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        "restore the units in source or in the unitSelector's labels if they should stay; pass --fail-on-leaving to plan to make removals fail a pipeline",
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn test_timeout_uses_the_registered_driver_and_explicit_override() {
        let mut drivers = DriverSet::new();
        drivers.register(std::sync::Arc::new(crate::rules::fixtures::TestDriver {
            kind: "OtherUnit",
        }));
        let mut unit = crate::rules::fixtures::desired("service", "OtherUnit", json!({}), "key");
        assert_eq!(unit_timeout(&drivers, &unit), Duration::from_mins(17));
        unit.resolved_spec = Some(json!({"timeout":"9s"}));
        assert_eq!(unit_timeout(&drivers, &unit), Duration::from_secs(9));
    }

    #[test]
    fn test_driver_credentials_admit_only_declared_inputs_and_hide_provider_errors() {
        struct Provider;
        impl nyl_core::orchestration::ports::SecretProvider for Provider {
            fn get(&self, key: &str) -> Result<Value, String> {
                if key == "token" {
                    Ok(json!("secret-value"))
                } else {
                    Err("private provider payload".to_owned())
                }
            }
        }
        let driver = crate::rules::fixtures::TestDriver { kind: "OpaqueUnit" };
        let process = BTreeMap::from([
            ("EXPLICIT".to_owned(), "location".to_owned()),
            ("UNDECLARED".to_owned(), "hidden".to_owned()),
        ]);
        let spec = json!({"secretRefs":["token"],"credentialVariable":"EXPLICIT"});
        let (env, secrets) = driver_credentials(&process, Some(&Provider), &driver, &spec).unwrap();
        assert_eq!(env, BTreeMap::from([("EXPLICIT".to_owned(), "location".to_owned())]));
        assert_eq!(
            secrets,
            BTreeMap::from([("token".to_owned(), "secret-value".to_owned())])
        );
        let mut explicit = spec.clone();
        explicit["env"] = json!({"secrets":{"EXPLICIT":"token"}});
        let (env, _) = driver_credentials(&process, Some(&Provider), &driver, &explicit).unwrap();
        assert_eq!(env["EXPLICIT"], "secret-value");
        let error =
            driver_credentials(&process, Some(&Provider), &driver, &json!({"secretRefs":["missing"]})).unwrap_err();
        assert_eq!(
            error,
            "credentials: driver secret \"missing\" is unavailable or not a string"
        );
    }

    fn environment(spec: &Value) -> Environment {
        serde_json::from_value(json!({
            "apiVersion": "gitops.nyl/v1",
            "kind": "Environment",
            "metadata": {"name": "dev"},
            "spec": spec
        }))
        .unwrap()
    }

    /// Catches the environment record keeping S's own source or protection
    /// fields, which the entry worktree decides, or dropping S's values.
    #[test]
    fn test_environment_spec_takes_source_and_protection_from_the_entry() {
        let at_source = environment(&json!({
            "values": {"replicas": 2},
            "protectedRefs": ["release"],
            "allowUnprotectedSource": true
        }));
        let entry = environment(&json!({"values": {"replicas": 1}, "protectedRefs": ["main"]}));
        let spec = environment_spec(&at_source, &entry);
        assert_eq!(spec["values"]["replicas"], 2);
        assert_eq!(spec["protectedRefs"], json!(["main"]));
        assert!(spec.get("allowUnprotectedSource").is_none());
    }

    /// Catches a driver receiving process variables the unit never declared.
    #[test]
    fn test_admitted_env_holds_path_and_declared_passthrough_only() {
        let process = BTreeMap::from([
            ("PATH".to_owned(), "/bin".to_owned()),
            ("TOKEN".to_owned(), "secret".to_owned()),
            ("REGION".to_owned(), "eu".to_owned()),
        ]);
        let env = admitted_env(&process, &json!({"env": {"passthrough": ["REGION", "MISSING"]}}));
        assert_eq!(
            env,
            BTreeMap::from([
                ("PATH".to_owned(), "/bin".to_owned()),
                ("REGION".to_owned(), "eu".to_owned()),
            ])
        );
    }

    /// Catches a fingerprint running past the held lease, when another
    /// runner may already have broken it.
    #[test]
    fn test_resolution_deadline_stays_within_the_lease() {
        let settings = crate::shell::Settings::default();
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-24T10:00:00Z")
            .unwrap()
            .to_utc();
        assert_eq!(
            resolution_deadline(&settings, now, None),
            now + chrono::Duration::minutes(30)
        );
        let lease = now + chrono::Duration::minutes(15);
        assert_eq!(
            resolution_deadline(&settings, now, Some(lease)),
            now + chrono::Duration::minutes(5)
        );
        let long = now + chrono::Duration::minutes(120);
        assert_eq!(
            resolution_deadline(&settings, now, Some(long)),
            now + chrono::Duration::minutes(30)
        );
    }

    #[test]
    fn test_project_path_maps_worktree_rooted_directories() {
        assert_eq!(project_path(Path::new("/w"), "/"), PathBuf::from("/w"));
        assert_eq!(project_path(Path::new("/w"), "/nyl"), PathBuf::from("/w/nyl"));
    }
}
