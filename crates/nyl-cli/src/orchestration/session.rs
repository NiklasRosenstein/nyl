//! What `plan`, `reconcile`, and `status` share: locating the project and
//! its environment, building the shell's request and context, and rendering
//! the one typed [`RunReport`] as a table or JSON with its exit category.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use nyl_core::orchestration::blocked::ProducerRef;
use nyl_core::orchestration::codes::{Code, Finding};
use nyl_core::orchestration::ids::{CommitId, EnvironmentName, UnitName};
use nyl_core::orchestration::ports::{CommitIdentity, StateStore};
use nyl_core::orchestration::state::StateLocation;
use nyl_core::orchestration::time::Duration;
use nyl_core::resources::environment::{effective_environment, Environment};
use nyl_orchestration::run_report::{
    EnvironmentRunReport, InstanceAction, InstanceReport, LeavingConsequence, LeavingUnit, ReportKind, RunReport,
    UnitReport,
};
use nyl_orchestration::shell::run::{RunContext, RunRequest};
use nyl_orchestration::shell::{Context, Settings};
use nyl_state::git::{CommitAuthor, GitStateStore};
use nyl_state::source::GitSourceResolver;

use crate::cli::commands::reconcile::RunOutput;
use crate::cli::presentation::{result_style, styled, Style};
use crate::cli::table::{render as render_table, Cell};
use crate::orchestration::project::{
    declared, instance_location, list_instances, open_store, requested_by as requested_by_default, resolve_environment,
    resolve_environment_with, InstanceRequest, ResolvedEnvironment,
};
use crate::orchestration::run::{CommandOutcome, Wiring};
use nyl_render::gitops::discover_gitops_inventory;
use nyl_render::gitops::units::UnitSourceRenderer;
use nyl_render::gitops::GitOpsInventory;
use nyl_render::NylError;

/// Why a command stopped before the shell produced a report.
pub enum Stop {
    /// A coded finding, reported in the command's typed report (exit 1, or
    /// the finding's own category).
    Finding(Finding),
    /// Anything else, such as a project that cannot be discovered.
    Error(NylError),
}

impl From<Finding> for Stop {
    fn from(finding: Finding) -> Self {
        Self::Finding(finding)
    }
}

impl From<NylError> for Stop {
    fn from(error: NylError) -> Self {
        Self::Error(error)
    }
}

/// The project and the environment a command works on.
pub struct Session {
    /// The project, with the instance this session works on as a known instance.
    pub inventory: GitOpsInventory,
    pub resolved: ResolvedEnvironment,
    /// Whether the command was entered from the instance's own source: it
    /// named `--template`, so the entry checkout is the instance's source.
    entered: bool,
    /// `--local`: no network access, so no keep refs are fetched or moved and no
    /// recorded commit is fetched from the origin.
    offline: bool,
    /// Where every known instance keeps its state, the session's own included.
    instance_locations: BTreeMap<EnvironmentName, StateLocation>,
    /// Instances whose location cannot be computed, and templates whose
    /// instances could not be listed: checks across environments refuse.
    instance_errors: BTreeMap<EnvironmentName, Finding>,
}

impl Session {
    /// Discover the project at `path` and resolve `environment` in it.
    pub fn open(path: &Path, environment: &str) -> Result<Self, Stop> {
        Self::open_with(path, environment, &InstanceRequest::default())
    }

    /// [`Self::open`] for a command with `--local`: instances are found without network access.
    pub fn open_offline(path: &Path, environment: &str, offline: bool) -> Result<Self, Stop> {
        Self::open_with(
            path,
            environment,
            &InstanceRequest {
                offline,
                ..InstanceRequest::default()
            },
        )
    }

    /// [`Self::open`] for a command that may create or update an instance
    /// (`--template`, `--param`), or reads state offline.
    pub fn open_with(path: &Path, environment: &str, request: &InstanceRequest) -> Result<Self, Stop> {
        let inventory = discover_gitops_inventory(path, None, crate::resource_catalogue())?;
        let mut resolved = resolve_environment_with(&inventory, environment, request)?;
        // Every environment-wide function sees every instance like a declared
        // environment: the ones state lists, and this one with the parameters
        // this command resolved for it.
        let listing = list_instances(&inventory, request.offline);
        resolved.warnings.extend(listing.warnings);
        let mut instance_errors = BTreeMap::new();
        for template in &listing.unavailable {
            // A synthetic name stands for instances nobody could list.
            if let Ok(name) = EnvironmentName::new(format!("{template}-instances")) {
                let finding = match listing.invalid.get(template) {
                    // The location cannot be resolved: the declaration is what to fix.
                    Some(cause) => Finding::new(
                        Code::StateUnavailable,
                        format!(
                            "the instances of EnvironmentTemplate {template} cannot be listed, so their state is unknown: {}",
                            cause.message
                        ),
                        cause.fix.clone(),
                    ),
                    None => Finding::new(
                        Code::StateUnavailable,
                        format!("the instances of EnvironmentTemplate {template} could not be listed, so their state is unknown"),
                        "check access to the template's state repository, or run without network access with --local",
                    ),
                };
                instance_errors.insert(name, finding);
            }
        }
        let mut instance_locations = BTreeMap::new();
        for gone in &listing.deleted {
            if let Ok(location) = instance_location(&inventory, &gone.name, &gone.descriptor.template) {
                instance_locations.insert(gone.name.clone(), location);
            }
        }
        let mut instances = BTreeMap::new();
        for instance in listing.instances {
            match instance_location(&inventory, &instance.name, &instance.descriptor.template) {
                Ok(location) => {
                    instance_locations.insert(instance.name.clone(), location);
                }
                Err(finding) => {
                    instance_errors.insert(instance.name.clone(), finding);
                }
            }
            // An instance whose template no longer renders for its parameters
            // is reported, and left out of checks across environments, so one
            // stale preview never stops the other environments' runs.
            let rendered = nyl_render::gitops::instances::find_template(&inventory, &instance.descriptor.template)
                .map_or(Ok(()), |template| {
                    nyl_render::gitops::instances::instantiate(template, &instance.name, &instance.descriptor.params)
                        .map(|_| ())
                });
            match rendered {
                Ok(()) => {
                    instances.insert(instance.name, instance.descriptor);
                }
                Err(finding) => resolved.warnings.push(finding),
            }
        }
        if let Some(instance) = &resolved.instance {
            instances.insert(resolved.name.clone(), instance.descriptor());
            instance_locations.insert(resolved.name.clone(), resolved.location.clone());
        }
        let inventory = inventory.with_instances(instances);
        Ok(Self {
            inventory,
            resolved,
            entered: request.template.is_some(),
            offline: request.offline,
            instance_locations,
            instance_errors,
        })
    }

    /// Whether the command was entered from the instance's own checkout.
    pub fn entered(&self) -> bool {
        self.entered
    }

    /// The instance's recorded source commit, which a run not entered from
    /// the instance's own source renders at.
    pub fn recorded_source(&self) -> Option<CommitId> {
        if self.entered {
            return None;
        }
        self.resolved.instance.as_ref()?.record.as_ref()?.source_commit.clone()
    }

    /// The Environment as the entry worktree declares it, with its group's
    /// defaults applied.
    pub fn entry(&self) -> Result<Environment, Finding> {
        let (_, groups) = declared(&self.inventory);
        effective_environment(&self.resolved.environment, &groups)
    }

    /// The commit the clone's `HEAD` names: S when the Environment names no
    /// source.
    pub fn entry_commit(&self) -> Result<CommitId, Finding> {
        let unavailable = |message: String| {
            Finding::new(
                Code::SourceUnavailable,
                message,
                "run Nyl in a clone of the project's repository with a checked-out commit",
            )
        };
        let repository = git2::Repository::open(&self.resolved.git_dir)
            .map_err(|error| unavailable(format!("cannot open the project's clone: {}", error.message())))?;
        let commit = repository
            .head()
            .and_then(|head| head.peel_to_commit())
            .map_err(|error| unavailable(format!("the clone has no HEAD commit: {}", error.message())))?;
        CommitId::new(commit.id().to_string()).map_err(|error| unavailable(error.to_string()))
    }

    /// The worktree-rooted directory of `nyl.toml`, such as `/nyl`, or `/`
    /// at the worktree root.
    pub fn entry_project_dir(&self) -> String {
        project_dir(&self.inventory)
    }

    /// `[project] previous_paths` of the entry `nyl.toml`.
    pub fn previous_paths(&self) -> Vec<String> {
        self.inventory.project_config.config.project.previous_paths.clone()
    }

    /// The state store, writing with `author` or read-only without one.
    pub fn store(&self, author: Option<CommitAuthor>) -> Result<GitStateStore, NylError> {
        open_store(&self.inventory, &self.resolved, author)
    }

    /// Open the state store without contacting remote repositories.
    pub fn offline_store(&self, author: Option<CommitAuthor>) -> Result<GitStateStore, NylError> {
        crate::orchestration::project::open_store_mode(&self.inventory, &self.resolved, author, true)
    }

    /// Sources in the clone, through the project's Git credentials.
    pub fn sources(&self) -> Result<GitSourceResolver, NylError> {
        let auth = crate::cli::git_auth::project_git_auth(&self.inventory.project_config.config)?;
        let state = self.store(None)?;
        let mut sources = GitSourceResolver::new(&self.resolved.git_dir, auth)
            .with_snapshot_repository(state.repository_path(&self.resolved.location))
            .with_worktree_cache(nyl_render::git::CacheLayout::for_project(&self.inventory.project_root).root());
        // A recorded commit the clone lacks is fetched first through the instance's keep ref,
        // then by its id from the clone's origin.
        if !self.offline {
            sources = sources.with_origin_fetch();
        }
        if let Some(prefix) = self.keep_prefix() {
            sources = sources.with_kept_source(prefix);
        }
        if let Some(reference) = self.source_ref() {
            sources = sources.with_source_ref(reference);
        }
        Ok(sources)
    }

    /// The prefix of the keep refs the instance this session works on
    /// recorded, read from its `keepId`: `None` for a declared environment, an
    /// instance that kept nothing, and a run without network access. Contract:
    /// [Instances](../../../../design/orchestration-core.md#instances), `keepSource`.
    pub fn keep_prefix(&self) -> Option<String> {
        let id = self.resolved.instance.as_ref()?.record.as_ref()?.keep_id.as_ref()?;
        (!self.offline).then(|| nyl_orchestration::rules::keep::keep_prefix(id))
    }

    /// The `--source-ref` hint of the instance this session works on, as data
    /// from the command line or the instance's record: the ref to fetch by name
    /// from `origin` when the host will not serve the recorded commit by its
    /// id. `None` for a declared environment, an instance that recorded none,
    /// and a run without network access. Contract:
    /// [Instances](../../../../design/orchestration-core.md#instances).
    pub fn source_ref(&self) -> Option<String> {
        let instance = self.resolved.instance.as_ref()?;
        (!self.offline)
            .then(|| {
                instance
                    .source_ref
                    .clone()
                    .or_else(|| instance.record.as_ref()?.source_ref.clone())
            })
            .flatten()
    }

    /// Whether a write of the instance's record keeps its source commit: the
    /// template says `keepSource` and the run has network access.
    pub fn keeps_source(&self) -> bool {
        !self.offline
            && self
                .resolved
                .instance
                .as_ref()
                .is_some_and(|instance| instance.terms.keep_source)
    }

    /// Wire explicit working-file capture through the shared source shell.
    pub fn snapshot_worktree(
        &self,
        wiring: &Wiring<'_>,
        author: Option<&str>,
        local: bool,
    ) -> Result<nyl_core::orchestration::ports::WorktreeSnapshot, Stop> {
        let identity = wiring.commit_identity(&self.resolved.git_dir, author)?;
        let store = if local {
            self.offline_store(None)?
        } else {
            self.store(None)?
        };
        let sources = self.sources()?;
        nyl_orchestration::shell::sources::snapshot_worktree(
            &store,
            &sources,
            &self.resolved.location,
            &self.entry_commit()?,
            &identity,
            wiring.clock.as_ref(),
            wiring.progress,
        )
        .map_err(|error| {
            Finding::new(
                Code::SourceUnavailable,
                error,
                "check state access and worktree paths; symlink targets must stay inside the repository",
            )
            .into()
        })
    }

    /// The verifier of `record: source` blocks whose Environment sets
    /// `promotion.verify`, in the entry clone.
    pub fn block_verifier(&self) -> crate::orchestration::record_source::GitBlockVerifier<'_> {
        crate::orchestration::record_source::GitBlockVerifier {
            inventory: &self.inventory,
            git_dir: self.resolved.git_dir.clone(),
        }
    }

    /// The renderer of the environment's units at a source commit.
    pub fn renderer(&self) -> UnitSourceRenderer {
        UnitSourceRenderer::new(self.entry_project_dir(), crate::resource_catalogue())
            .with_previous_paths(self.previous_paths())
            .with_instances(self.inventory.instances.clone())
    }

    /// The shell context of one command, working through `store`: the
    /// environment's configured state store.
    pub fn context<'a>(
        &self,
        store: &'a dyn StateStore,
        wiring: &'a Wiring<'_>,
        requested_by: Option<String>,
    ) -> Context<'a> {
        Context {
            store,
            clock: wiring.clock.as_ref(),
            ids: wiring.ids,
            faults: wiring.faults,
            runner: wiring.runner.clone(),
            requested_by: requested_by.unwrap_or_else(|| requested_by_default(&self.resolved.git_dir, &wiring.runner)),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            settings: Settings::default(),
        }
    }

    /// Run `operation` of the run shell through `store` as `identity`
    /// (`None` for a command that writes nothing), in a fresh workspace,
    /// with the warnings of resolving the environment added to its report.
    pub fn run(
        &self,
        wiring: &Wiring<'_>,
        store: &dyn StateStore,
        identity: Option<&CommitIdentity>,
        request: &RunRequest,
        operation: fn(&RunContext<'_>, &RunRequest) -> RunReport,
    ) -> Result<RunReport, Stop> {
        let mut report = self.run_with(wiring, store, identity, request, operation)?;
        self.annotate_report(&mut report, wiring.clock.now());
        Ok(report)
    }

    /// [`Self::run`] for an operation on the run path whose report is not a
    /// [`RunReport`], such as `recover_environment` and `state_delete`
    /// (a `StateOperationReport`): the same sources, renderer, drivers,
    /// workspace, prompt, and observer, without the environment's warnings.
    pub fn run_with<T>(
        &self,
        wiring: &Wiring<'_>,
        store: &dyn StateStore,
        identity: Option<&CommitIdentity>,
        request: &RunRequest,
        operation: impl FnOnce(&RunContext<'_>, &RunRequest) -> T,
    ) -> Result<T, Stop> {
        let sources = self.sources()?;
        let renderer = self.renderer();
        let workspace = tempfile::TempDir::new().map_err(NylError::from)?;
        let base = self.context(store, wiring, identity.map(ToString::to_string));
        let secrets = crate::orchestration::secrets::ProjectSecrets::new(&self.inventory.project_root);
        let blocks = self.block_verifier();
        let context = RunContext {
            instances: &self.inventory.instances,
            base: &base,
            sources: &sources,
            renderer: &renderer,
            drivers: wiring.drivers,
            tools: wiring.tools,
            workspace: workspace.path(),
            process_env: &wiring.process_env,
            secrets: Some(&secrets),
            commit_identity: identity,
            progress: wiring.progress,
            prompt: wiring.prompt,
            promotion_blocks: Some(&blocks),
        };
        Ok(operation(&context, request))
    }

    /// The instance's lifecycle as its record says at `now`, for a report.
    pub fn instance_report(&self, now: nyl_core::orchestration::time::Timestamp) -> Option<InstanceReport> {
        let instance = self.resolved.instance.as_ref()?;
        let expires_at = instance.record.as_ref().and_then(|record| record.expires_at);
        Some(InstanceReport {
            template: instance.template.clone(),
            expires_at,
            expired: nyl_orchestration::rules::expiry::expired(expires_at, instance.terms.ttl, now),
            action: None,
        })
    }

    /// Add source repository context, environment-resolution warnings, and
    /// an instance's lifecycle to the report; an expired instance warns that
    /// its next reconcile removes it.
    pub fn annotate_report(&self, report: &mut RunReport, now: nyl_core::orchestration::time::Timestamp) {
        for environment in &mut report.environments {
            if environment.instance.is_none() {
                environment.instance = self.instance_report(now);
            }
            if let Some(instance) = environment.instance.as_ref().filter(|instance| instance.expired) {
                if instance.action.is_none() && report.kind != ReportKind::ReconcileReport {
                    environment.warnings.push(Finding::new(
                        Code::InstanceExpired,
                        format!(
                            "{} expired at {}; the next reconcile removes it",
                            environment.name,
                            instance.expires_at.map_or_else(String::new, |at| at.to_rfc3339())
                        ),
                        format!(
                            "keep it with `nyl reconcile -e {} --renew`, or remove it now with `nyl state delete -e {0} --teardown`",
                            environment.name
                        ),
                    ));
                }
            }
            if environment.source_commit.is_some() {
                environment.source_repository = Some(self.resolved.source_repository.clone());
            }
            let mut warnings = self.resolved.warnings.clone();
            warnings.append(&mut environment.warnings);
            environment.warnings = warnings;
        }
    }

    /// Where every environment of the project keeps its state: the declared
    /// ones and the instances, which are consumers only and listed apart,
    /// and the environments whose location could not be resolved, with why.
    pub fn environment_locations(
        &self,
    ) -> (
        BTreeMap<EnvironmentName, StateLocation>,
        BTreeSet<EnvironmentName>,
        BTreeMap<EnvironmentName, Finding>,
    ) {
        let mut environments = BTreeMap::new();
        let mut environment_errors = BTreeMap::new();
        for environment in declared(&self.inventory).0 {
            match resolve_environment(&self.inventory, &environment.metadata.name) {
                Ok(resolved) => {
                    environments.insert(resolved.name, resolved.location);
                }
                Err(finding) => {
                    if let Ok(name) = environment.name() {
                        environment_errors.insert(name, finding);
                    }
                }
            }
        }
        // Instances are environments too: their stored claims fence resources
        // by owner, protect producers they read, and are checked by `exec`.
        // They are consumers only, never a producer another unit reads.
        let mut instances = BTreeSet::new();
        for (name, location) in &self.instance_locations {
            if !environments.contains_key(name) && !environment_errors.contains_key(name) {
                instances.insert(name.clone());
            }
            environments.entry(name.clone()).or_insert_with(|| location.clone());
        }
        environment_errors.extend(self.instance_errors.clone());
        (environments, instances, environment_errors)
    }

    /// The other environments, for commands that read what consumers resolved from them.
    pub fn peers(&self) -> nyl_orchestration::shell::peers::Peers {
        let (locations, _, errors) = self.environment_locations();
        nyl_orchestration::shell::peers::Peers { locations, errors }
    }

    /// Refuse to plan or reconcile while a PromotionPath that touches this
    /// environment, or a promotion binding or source of its own, is invalid:
    /// the one check `nyl plan` and `nyl reconcile` share, so neither accepts
    /// what the other refuses. Teardown and the state commands do not call it:
    /// they must work on an environment whose declaration is broken.
    ///
    /// Contract: [PromotionPath](../../../../design/promotion.md#promotionpath).
    /// The finding returned is the first; its message counts the others, and
    /// `nyl validate` lists them all. Without one, the warnings: the values
    /// promoted into this environment that the supersede check cannot check
    /// (`NYL-PROMOTE-UNCHECKED`), which `nyl plan` lists, and the checks that
    /// could not be made, in any environment: coverage whose unit's
    /// deployments could not be listed (`NYL-PROMOTE-COVERAGE-UNCHECKED`) and
    /// bindings whose declared types could not be read
    /// (`NYL-PROMOTE-VALUE-TYPE-UNCHECKED`; with `--local` remote sources are
    /// read from the caches only), which every caller reports
    /// ([`unchecked_warnings`]).
    pub fn check_promotion_paths(&self, wiring: &Wiring<'_>) -> Result<Vec<Finding>, Finding> {
        let (findings, warnings) = super::promotion::findings_for(
            &self.inventory,
            &self.resolved.name,
            wiring.drivers,
            &self.renderer(),
            self.offline,
        )
        .unwrap_or_default();
        let Some(first) = findings.first() else {
            return Ok(warnings);
        };
        let mut finding = first.clone();
        if findings.len() > 1 {
            finding.message = format!(
                "{} (and {} more finding(s); `nyl validate` lists them all)",
                finding.message,
                findings.len() - 1
            );
        }
        Err(finding)
    }

    /// The request of one `plan` or `reconcile`.
    pub fn request(&self, options: &RunOptions<'_>) -> Result<RunRequest, Finding> {
        let units = if options.units.is_empty() {
            None
        } else {
            Some(unit_names("--unit", options.units)?)
        };
        let (environments, instances, environment_errors) = self.environment_locations();
        Ok(RunRequest {
            planned: BTreeMap::new(),
            approvals: nyl_orchestration::rules::approval::Approvals::default(),
            environments,
            instances,
            environment_errors,
            unavailable: BTreeSet::new(),
            environment: self.resolved.name.clone(),
            entry: self.entry()?,
            location: self.resolved.location.clone(),
            entry_commit: self.recorded_source().map_or_else(|| self.entry_commit(), Ok)?,
            source_recorded: self.recorded_source().is_some(),
            entry_project_dir: self.entry_project_dir(),
            units,
            concurrency: options.concurrency.max(1),
            source_override: options.source.map(str::to_owned),
            worktree_source: None,
            wait: options.wait,
            local: options.local.clone(),
            cancellation: options.cancellation.clone(),
            mode: options.mode.clone(),
            lifecycle: options.lifecycle,
            reapply: options.reapply,
            detect_drift: options.detect_drift,
            fail_fast: options.fail_fast,
            reason: options.reason.map(str::to_owned),
            keep_prefix: self.keep_prefix(),
            promotion_paths: super::promotion::declared_paths(&self.inventory),
        })
    }
}

/// The warnings of [`Session::check_promotion_paths`] that every command
/// reports, not only `nyl plan`: the checks that could not be made, such as
/// coverage whose deployments could not be listed
/// (`NYL-PROMOTE-COVERAGE-UNCHECKED`) and bindings whose declared types could
/// not be read (`NYL-PROMOTE-VALUE-TYPE-UNCHECKED`).
pub fn unchecked_warnings(warnings: &[Finding]) -> Vec<Finding> {
    warnings
        .iter()
        .filter(|finding| nyl_orchestration::rules::promotion_paths::is_unchecked(finding.code))
        .cloned()
        .collect()
}

/// Unit names as an option names them; `flag` names the option in the finding.
pub fn unit_names(flag: &str, units: &[String]) -> Result<BTreeSet<UnitName>, Finding> {
    units
        .iter()
        .map(|unit| {
            UnitName::new(unit).map_err(|error| {
                Finding::new(
                    Code::UnitUnknown,
                    format!("{flag} {unit:?} is not a unit name: {error}"),
                    "name units as `nyl get units -e <env>` lists them",
                )
            })
        })
        .collect()
}

/// The worktree-rooted directory of the inventory's `nyl.toml`, such as
/// `/nyl`, or `/` at the worktree root.
pub fn project_dir(inventory: &GitOpsInventory) -> String {
    let root = inventory
        .project_root
        .canonicalize()
        .unwrap_or_else(|_| inventory.project_root.clone());
    let relative = root
        .strip_prefix(&inventory.worktree_root)
        .map(|relative| {
            relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default();
    format!("/{relative}")
}

/// The options of a `plan`, `reconcile`, `detect-drift`, or `attest` request.
pub struct RunOptions<'a> {
    pub units: &'a [String],
    pub concurrency: usize,
    pub source: Option<&'a str>,
    pub wait: Option<Duration>,
    /// `--local`, `--local-lease`, and `--approve` of `reconcile`; `None` elsewhere.
    pub local: Option<nyl_orchestration::shell::local::LocalRun>,
    /// The wiring's cancellation for `reconcile`, `detect-drift`, and `attest`; never set for `plan`.
    pub cancellation: nyl_orchestration::shell::run::Cancellation,
    /// The operation on the run path: reconcile, a recover import, or a teardown.
    pub mode: nyl_orchestration::shell::run::RunMode,
    /// `--allow-teardown`, `--allow-dependents`, `--allow-incomplete`,
    /// `--leaving`, `--confirm-removed`, and `--hold`.
    pub lifecycle: nyl_orchestration::shell::run::LifecycleOptions,
    /// `reconcile --reapply` (with `--unit`).
    pub reapply: bool,
    /// `reconcile --detect-drift`.
    pub detect_drift: bool,
    /// `--fail-fast` of `reconcile` and `teardown`.
    pub fail_fast: bool,
    /// `--reason` of an operator action.
    pub reason: Option<&'a str>,
}

/// `environment` as a name for a report of a command that stopped before
/// resolving it: a name the project cannot hold is reported under a
/// placeholder, and the finding names the given one.
pub fn placeholder_environment(environment: &str) -> EnvironmentName {
    EnvironmentName::new(environment)
        .or_else(|_| EnvironmentName::new("unknown"))
        .expect("a valid placeholder name")
}

/// The pretty-printed JSON a command prints for `--output json`.
pub fn pretty_json(value: &serde_json::Value) -> String {
    format!("{}\n", serde_json::to_string_pretty(value).expect("JSON prints"))
}

/// A report of `kind` for `environment` that holds only `finding`, for a
/// command that stopped before the shell ran.
fn finding_report(kind: ReportKind, environment: &str, finding: Finding) -> RunReport {
    let mut report = RunReport::new(kind);
    let mut environment = EnvironmentRunReport::new(placeholder_environment(environment));
    environment.errors.push(finding);
    environment.finish(kind);
    report.environments.push(environment);
    report
}

/// Render `report` in `output` as the command's outcome. `exit` is the
/// category the command exits with, which is the report's own unless a
/// command option, such as `plan --fail-on-leaving`, raises it.
pub fn outcome(report: &RunReport, output: RunOutput, exit: u8) -> CommandOutcome {
    let json = serde_json::to_value(report).expect("reports serialize");
    let stdout = match output {
        RunOutput::Json => pretty_json(&json),
        RunOutput::Table => table(report),
    };
    let stderr = diagnostics(report);
    CommandOutcome {
        exit,
        report: json,
        stdout,
        stderr,
    }
}

/// The outcome of a command that stopped: a finding in a typed report, or
/// an error.
pub fn stopped(kind: ReportKind, environment: &str, output: RunOutput, stop: Stop) -> CommandOutcome {
    match stop {
        Stop::Finding(finding) => {
            let report = finding_report(kind, environment, finding);
            let exit = report.exit().code();
            outcome(&report, output, exit)
        }
        Stop::Error(error) => CommandOutcome::error(error),
    }
}

/// The groups of the leaving section, one line per consequence as the
/// contract's Planning section shows them: each unit with its reason, and a
/// deselected unit with the selector labels it no longer matches.
fn leaving_section(leaving: &[LeavingUnit]) -> String {
    let headings = LeavingConsequence::ALL.map(|consequence| format!("{}:", consequence.heading()));
    let width = headings.iter().map(String::len).max().unwrap_or(0);
    let mut text = String::new();
    for (consequence, heading) in LeavingConsequence::ALL.into_iter().zip(&headings) {
        let units = leaving
            .iter()
            .filter(|unit| unit.consequence == consequence)
            .map(|unit| {
                let mut detail = unit.reason.clone();
                if !unit.labels.is_empty() {
                    let labels = unit
                        .labels
                        .iter()
                        .map(|(key, value)| format!("{key}={value}"))
                        .collect::<Vec<_>>()
                        .join(",");
                    detail = format!("{detail}, no longer matches {labels}");
                }
                format!("{} ({detail})", unit.unit)
            })
            .collect::<Vec<_>>();
        let units = if units.is_empty() {
            "(none)".to_owned()
        } else {
            units.join(", ")
        };
        let _ = writeln!(text, "  {heading:<width$} {units}");
    }
    text
}

/// The table form of a report: the leaving section first, then one row per unit.
fn table(report: &RunReport) -> String {
    let mut text = String::new();
    for environment in &report.environments {
        if !environment.leaving.is_empty() {
            let _ = writeln!(
                text,
                "Units leaving the ownership set of {} ({}):",
                environment.name,
                environment.leaving.len()
            );
            text.push_str(&leaving_section(&environment.leaving));
            text.push('\n');
        }
        let rows = environment
            .ordered_units()
            .map(|(name, unit)| unit_row(report.kind, name, unit))
            .collect::<Vec<_>>();
        let headers: &[&str] = match report.kind {
            ReportKind::PlanReport => &["UNIT", "KIND", "STATE", "RECEIPT", "CHANGES", "DETAIL"],
            ReportKind::ReconcileReport | ReportKind::TeardownReport => &["UNIT", "KIND", "RESULT", "DETAIL"],
            ReportKind::StatusReport => &["UNIT", "KIND", "STATE", "RECEIPT", "LAST RUN", "DETAIL"],
            ReportKind::DetectDriftReport => &["UNIT", "KIND", "DRIFT", "DETAIL"],
            ReportKind::AttestReport => &["UNIT", "KIND", "ATTESTATIONS", "DETAIL"],
            ReportKind::ObserveReport => &["UNIT", "KIND", "OBSERVATIONS", "DETAIL"],
        };
        if rows.is_empty() {
            // A refused operation reaches no units; its error says why.
            if environment.errors.is_empty() {
                let _ = writeln!(text, "{}: no units", environment.name);
            }
        } else {
            let _ = writeln!(text, "{}", render_table(headers, &rows));
        }
        if environment.run.is_some() || environment.source_commit.is_some() || !environment.commits.is_empty() {
            text.push('\n');
        }
        if let Some(run) = &environment.run {
            let _ = writeln!(
                text,
                "  {}      {}",
                styled("run:", Style::Dim),
                styled(run.as_ref(), Style::Dim)
            );
        }
        if let Some(repository) = &environment.state_repository {
            let _ = writeln!(text, "{} {repository}", styled("state repository:", Style::Dim));
        }
        if let Some(path) = &environment.state_local_path {
            let _ = writeln!(text, "{} {path}", styled("state local path:", Style::Dim));
        }
        if let Some(source) = &environment.source_commit {
            let _ = writeln!(
                text,
                "  {}   {}",
                styled("source:", Style::Dim),
                styled(source.as_ref(), Style::Dim)
            );
            if let Some(repository) = &environment.source_repository {
                let _ = writeln!(text, "            {repository}");
            }
        }
        if let Some(promotion) = &environment.promotion {
            let _ = writeln!(
                text,
                "  {} {}",
                styled("promoted:", Style::Dim),
                promotion_line(promotion)
            );
        }
        for (side, commit) in &environment.commits {
            let _ = writeln!(
                text,
                "  {}{} {}",
                styled(&format!("{side}:"), Style::Dim),
                " ".repeat(9usize.saturating_sub(side.to_string().len() + 1)),
                styled(commit.as_ref(), Style::Dim)
            );
        }
        if let Some(instance) = &environment.instance {
            let _ = writeln!(
                text,
                "  {} {}",
                styled("instance:", Style::Dim),
                instance_line(instance)
            );
        }
    }
    text
}

/// The promotion line of `status`: the path and sequence the environment
/// runs, the source state it came from, and a newer record waiting for a run.
fn promotion_line(promotion: &nyl_orchestration::run_report::PromotionLineage) -> String {
    let mut line = format!("{} #{}", promotion.path, promotion.sequence);
    if let Some(nyl_core::orchestration::promotion::PromotionFrom::Environment(from)) = &promotion.from {
        let _ = write!(
            line,
            " from {} run {} (desired {})",
            from.environment, from.run, from.desired_commit
        );
    }
    if let Some(pending) = promotion.pending_sequence {
        let _ = write!(line, "; #{pending} waits for the next reconcile");
    }
    line
}

/// The instance line of the table form: its template, expiry, and what the command did about it.
fn instance_line(instance: &InstanceReport) -> String {
    let mut line = format!("template {}", instance.template);
    match instance.expires_at {
        Some(at) if instance.expired => {
            let _ = write!(line, ", expired at {}", at.to_rfc3339());
        }
        Some(at) => {
            let _ = write!(line, ", expires at {}", at.to_rfc3339());
        }
        None => line.push_str(", never expires"),
    }
    if let Some(action) = instance.action {
        let text = match action {
            InstanceAction::Extended => "expiry extended",
            InstanceAction::Removed => "removed",
            InstanceAction::RemovalPending => "removal waits for --allow-teardown",
            InstanceAction::RemovalIncomplete => "removal incomplete",
            InstanceAction::Busy => "busy: another run holds its lease",
        };
        let _ = write!(line, "; {text}");
    }
    line
}

/// A table cell for a value that serializes as a string, such as a receipt
/// state; `-` when there is none.
pub fn cell_label(value: Option<impl serde::Serialize>) -> String {
    value
        .and_then(|value| serde_json::to_value(value).ok())
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "-".to_owned())
}

/// The state or result cell of a unit: its name, with the condition of a
/// held or deleting unit next to it, such as `held (uncertain)`.
pub fn state_cell(unit: &UnitReport) -> String {
    let outcome = unit.outcome_name().unwrap_or("-");
    let mut details = Vec::new();
    if outcome == "held" && unit.no_instance {
        details.push("no instance".to_owned());
    }
    if let Some(condition) = unit.condition {
        details.push(cell_label(Some(condition)));
    }
    // `attest` shows each attestation's result next to `attested`.
    for (name, result) in unit.check.iter().flat_map(|check| &check.attestations) {
        let result = match result {
            nyl_core::orchestration::state::AttestationResult::Pass => "pass",
            nyl_core::orchestration::state::AttestationResult::Fail => "fail",
        };
        details.push(format!("{name}: {result}"));
    }
    // `observe` shows each observation's value next to `observed`.
    for (name, status) in unit.check.iter().flat_map(|check| &check.observations) {
        details.push(match status {
            nyl_orchestration::run_report::ObservationStatus::Value { value } => format!("{name}: {value}"),
            nyl_orchestration::run_report::ObservationStatus::Pending { .. } => format!("{name}: pending"),
            nyl_orchestration::run_report::ObservationStatus::Failed { .. } => format!("{name}: failed"),
        });
    }
    if details.is_empty() {
        outcome.to_owned()
    } else {
        format!("{outcome} ({})", details.join(", "))
    }
}

/// A state cell styled according to the report's typed outcome.
pub(crate) fn styled_state_cell(unit: &UnitReport) -> Cell {
    use nyl_orchestration::run_report::{CheckResult, UnitState};
    let style = match &unit.result {
        Some(result) => result_style(result),
        None => match unit.state {
            Some(UnitState::Failed) => Some(Style::Failure),
            Some(
                UnitState::Blocked
                | UnitState::AwaitingApproval
                | UnitState::Uncertain
                | UnitState::Held
                | UnitState::PendingTeardown
                | UnitState::Drifted,
            ) => Some(Style::Attention),
            _ => match unit.check.as_ref() {
                Some(check)
                    if check
                        .attestations
                        .values()
                        .any(|result| *result == nyl_core::orchestration::state::AttestationResult::Fail) =>
                {
                    Some(Style::Failure)
                }
                Some(check) => match check.result {
                    CheckResult::Drifted { .. }
                    | CheckResult::Unknown { .. }
                    | CheckResult::NoReceipt
                    | CheckResult::Unsupported => Some(Style::Attention),
                    CheckResult::Observed
                        if check.observations.values().any(|status| {
                            !matches!(status, nyl_orchestration::run_report::ObservationStatus::Value { .. })
                        }) =>
                    {
                        Some(Style::Attention)
                    }
                    CheckResult::Clean | CheckResult::Attested | CheckResult::Observed => None,
                },
                None => None,
            },
        },
    };
    let value = state_cell(unit);
    match style {
        Some(style) => Cell::styled(&value, styled(&value, style)),
        None => Cell::plain(value),
    }
}

/// The kind cell of a unit: `-` for a held marker, which names no kind.
pub fn kind_cell(unit: &UnitReport) -> String {
    if unit.kind.is_empty() {
        "-".to_owned()
    } else {
        unit.kind.clone()
    }
}

fn unit_row(kind: ReportKind, name: &UnitName, unit: &UnitReport) -> Vec<Cell> {
    let dash = || "-".to_owned();
    let outcome = state_cell(unit);
    let receipt = cell_label(unit.receipt);
    let detail = detail(unit);
    let cells = match kind {
        ReportKind::PlanReport => {
            let changes = cell_label(unit.changes);
            vec![name.to_string(), kind_cell(unit), outcome, receipt, changes, detail]
        }
        ReportKind::ReconcileReport
        | ReportKind::TeardownReport
        | ReportKind::DetectDriftReport
        | ReportKind::AttestReport
        | ReportKind::ObserveReport => {
            vec![name.to_string(), kind_cell(unit), outcome, detail]
        }
        ReportKind::StatusReport => {
            let last_run = unit.last_run.as_ref().map_or_else(dash, ToString::to_string);
            vec![name.to_string(), kind_cell(unit), outcome, receipt, last_run, detail]
        }
    };
    let mut cells: Vec<Cell> = cells.into_iter().map(Cell::plain).collect();
    cells[2] = styled_state_cell(unit);
    cells
}

/// The most useful single line about a unit: its plan error, blockers,
/// failure message, or driver summary, followed by a held unit's pending
/// changes (`pending changes from <commit>`) and the drift record.
pub fn detail(unit: &UnitReport) -> String {
    let leading = if let Some(error) = &unit.plan_error {
        Some(format!("plan failed: {error}"))
    } else if !unit.blocked_by.is_empty() {
        Some(
            unit.blocked_by
                .iter()
                .map(|blocked| {
                    let producer = blocked
                        .unit
                        .as_ref()
                        .map(|unit| ProducerRef::new(blocked.environment.clone(), unit.clone()));
                    match (producer, &blocked.attestation, &blocked.observation) {
                        (Some(producer), Some(attestation), _) => format!(
                            "{} waits for attestation {attestation} of {producer} ({})",
                            blocked.pointer, blocked.reason
                        ),
                        (Some(producer), None, Some(observation)) => format!(
                            "{} waits for observed value {observation} of {producer} ({})",
                            blocked.pointer, blocked.reason
                        ),
                        (Some(producer), None, None) => {
                            format!("{} waits for {producer} ({})", blocked.pointer, blocked.reason)
                        }
                        (None, _, _) => format!("{}: {}", blocked.pointer, blocked.reason),
                    }
                })
                .collect::<Vec<_>>()
                .join("; "),
        )
    } else if let Some(nyl_core::orchestration::progress::UnitResult::Blocked { reason }) = &unit.result {
        Some(reason.clone())
    } else {
        None
    };
    let mut parts: Vec<String> = leading.into_iter().collect();
    if let Some(reason) = unit.execution_reason {
        parts.push(format!("reason: {}", reason.description()));
    }
    if let Some(version) = &unit.receipt_nyl_version {
        parts.push(format!("receipt Nyl version: {version}"));
    }
    if let Some(pending) = &unit.pending {
        parts.push(format!("pending changes from {pending}"));
    }
    if let Some(text) = unit.message.as_ref().or(unit.summary.as_ref()) {
        parts.push(text.lines().next().unwrap_or_default().to_owned());
    }
    if let Some(drift) = &unit.drift {
        parts.push(format!("drift: {}", drift.result));
    }
    // What `reconcile --detect-drift` found, next to the unit's result.
    if let Some(check) = &unit.drift_check {
        parts.push(match check {
            nyl_orchestration::run_report::CheckResult::Drifted { summary } => {
                format!("drift check: drifted ({})", summary.lines().next().unwrap_or_default())
            }
            nyl_orchestration::run_report::CheckResult::Unknown { reason } => {
                format!("drift check: unknown ({})", reason.lines().next().unwrap_or_default())
            }
            other => format!("drift check: {}", other.name()),
        });
    }
    parts.join("; ")
}

/// A publication's teardown readiness: `ready`, or the unmet requirements.
pub fn readiness_cell(unit: &UnitReport) -> String {
    use nyl_orchestration::run_report::TeardownReadiness;
    match &unit.teardown_readiness {
        None => "-".to_owned(),
        Some(TeardownReadiness::Ready) => "ready".to_owned(),
        Some(TeardownReadiness::Incomplete { reasons, .. }) => format!("incomplete: {}", reasons.join("; ")),
    }
}

/// Warnings and errors of a report, as printed to stderr.
fn diagnostics(report: &RunReport) -> String {
    let mut text = String::new();
    for environment in &report.environments {
        for finding in &environment.warnings {
            write_finding(&mut text, "warning", None, finding);
        }
        for (name, unit) in &environment.units {
            for finding in &unit.warnings {
                write_finding(&mut text, "warning", Some(name), finding);
            }
        }
        for finding in &environment.errors {
            write_finding(&mut text, "error", None, finding);
        }
    }
    text
}

/// Append a finding as a readable block with its stable code.
pub fn write_finding(text: &mut String, level: &str, unit: Option<&UnitName>, finding: &Finding) {
    text.push('\n');
    let severity = match level {
        "warning" => styled(level, Style::Warning),
        "error" => styled(level, Style::Error),
        _ => level.to_owned(),
    };
    let headline = finding.presentation.title.as_deref().unwrap_or(&finding.message);
    let mut lines = headline.split('\n');
    let first = lines.next().unwrap_or_default();
    let unit = unit.map(|unit| format!(" ({unit})")).unwrap_or_default();
    let _ = writeln!(text, "{severity}  {}", styled(first, Style::Bold));
    for line in lines {
        let _ = writeln!(text, "  {line}");
    }
    text.push('\n');
    let fallback_detail = (finding.presentation.title.is_some()
        && finding.presentation.details.is_empty()
        && finding.presentation.actions.is_empty()
        && finding.message != headline)
        .then_some(("Details", finding.message.as_str()));
    let fallback_action = finding
        .presentation
        .actions
        .is_empty()
        .then_some(("Action", finding.fix.as_str()));
    let fields = finding
        .presentation
        .details
        .iter()
        .chain(&finding.presentation.actions)
        .map(|field| (field.label.as_str(), field.value.as_str()))
        .chain(fallback_detail)
        .chain(fallback_action)
        .collect::<Vec<_>>();
    let width = fields
        .iter()
        .map(|(label, _)| unicode_width::UnicodeWidthStr::width(*label))
        .max()
        .unwrap_or(0);
    for (label, value) in fields {
        write_field(text, label, value, width);
    }
    text.push('\n');
    let detail = finding
        .detail
        .as_deref()
        .map(|detail| format!(" ({detail})"))
        .unwrap_or_default();
    let _ = writeln!(
        text,
        "  {}",
        styled(&format!("{}{detail}{unit}", finding.code), Style::Dim)
    );
}

fn write_field(text: &mut String, label: &str, value: &str, width: usize) {
    let padding = width - unicode_width::UnicodeWidthStr::width(label);
    let mut lines = value.split('\n');
    let _ = writeln!(
        text,
        "  {}{}  {}",
        styled(label, Style::Dim),
        " ".repeat(padding),
        lines.next().unwrap_or_default()
    );
    for line in lines {
        let _ = writeln!(text, "  {}  {line}", " ".repeat(width));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyl_core::orchestration::progress::UnitResult;
    use nyl_orchestration::run_report::{ConditionState, UnitState};

    #[test]
    fn test_structured_finding_fields_align_and_multiline_fallback_is_preserved() {
        let finding = Finding::new(Code::DriverError, "legacy", "legacy fix")
            .with_title("Unit is held")
            .with_detail("Reason", "incident\nfollow up")
            .with_action("Action", "resume");
        let mut text = String::new();
        write_finding(&mut text, "warning", None, &finding);
        assert_eq!(text, "\nwarning  Unit is held\n\n  Reason  incident\n          follow up\n  Action  resume\n\n  NYL-DRIVER-ERROR\n");
        let finding = Finding::new(Code::DriverError, "first\nsecond", "repair\nretry");
        text.clear();
        write_finding(&mut text, "error", None, &finding);
        assert_eq!(
            text,
            "\nerror  first\n  second\n\n  Action  repair\n          retry\n\n  NYL-DRIVER-ERROR\n"
        );
    }

    #[test]
    fn test_optional_finding_fields_keep_actions_and_fallback_fix() {
        let mut text = String::new();
        let detail = Finding::new(Code::DriverError, "message", "repair")
            .with_title("Headline")
            .with_detail("Reason", "blocked");
        write_finding(&mut text, "error", None, &detail);
        assert_eq!(
            text,
            "\nerror  Headline\n\n  Reason  blocked\n  Action  repair\n\n  NYL-DRIVER-ERROR\n"
        );
        text.clear();
        let action = Finding::new(Code::DriverError, "message", "repair").with_action("Retry", "run again");
        write_finding(&mut text, "error", None, &action);
        assert_eq!(text, "\nerror  message\n\n  Retry  run again\n\n  NYL-DRIVER-ERROR\n");
    }

    /// Catches a driver's `detail` going missing from human output, where it is
    /// the only thing that tells cases under one generic code apart.
    #[test]
    fn test_a_finding_shows_its_detail_next_to_its_code() {
        let mut text = String::new();
        let finding = Finding::new(Code::TeardownRemnant, "the catalog remains", "let a parent own it")
            .with_slug("catalog-remains");
        write_finding(&mut text, "warning", Some(&UnitName::new("web").unwrap()), &finding);
        assert!(
            text.ends_with("\n  NYL-TEARDOWN-REMNANT (catalog-remains) (web)\n"),
            "{text}"
        );
    }

    #[test]
    fn test_held_without_instance_keeps_its_condition_visible() {
        let mut unit = UnitReport::new("Command");
        unit.state = Some(UnitState::Held);
        unit.no_instance = true;
        assert_eq!(state_cell(&unit), "held (no instance)");
        unit.condition = Some(ConditionState::Uncertain);
        assert_eq!(state_cell(&unit), "held (no instance, uncertain)");
        unit.no_instance = false;
        assert_eq!(state_cell(&unit), "held (uncertain)");
    }

    #[test]
    fn test_blocked_unit_shows_receipt_version() {
        let mut unit = UnitReport::new("Command");
        unit.result = Some(UnitResult::Blocked {
            reason: "waiting".to_owned(),
        });
        unit.receipt_nyl_version = Some("1.0".to_owned());
        assert_eq!(detail(&unit), "waiting; receipt Nyl version: 1.0");
    }

    /// Catches the table dropping what a consumer waits for when the
    /// producer lives in another environment: it names the attestation and
    /// the qualified producer, as the JSON does.
    #[test]
    fn test_blocked_detail_names_the_attestation_and_the_producer_across_environments() {
        let mut unit = UnitReport::new("Command");
        for (reason, environment) in [("attestation-pending", Some("infra")), ("attestation-failing", None)] {
            unit.blocked_by.push(nyl_orchestration::run_report::BlockedBy {
                pointer: "/dependsOn/0".to_owned(),
                environment: environment.map(|name| nyl_core::orchestration::ids::EnvironmentName::new(name).unwrap()),
                unit: Some(nyl_core::orchestration::ids::UnitName::new("network").unwrap()),
                reason: reason.to_owned(),
                attestation: Some("healthy".to_owned()),
                observation: None,
            });
        }
        assert_eq!(
            detail(&unit),
            "/dependsOn/0 waits for attestation healthy of infra/network (attestation-pending); \
             /dependsOn/0 waits for attestation healthy of network (attestation-failing)"
        );
    }

    /// Catches the table and the JSON telling different stories: both come
    /// from one report, and the exit is the one the command passes.
    #[test]
    fn test_outcome_renders_table_and_json_from_one_report() {
        let mut report = RunReport::new(ReportKind::ReconcileReport);
        let mut environment = EnvironmentRunReport::new(EnvironmentName::new("dev").unwrap());
        environment.source_commit = Some(CommitId::new("a".repeat(40)).unwrap());
        environment.warnings.push(Finding::new(
            Code::StateLocalDiverged,
            "state branches differ",
            "inspect --local",
        ));
        environment
            .warnings
            .push(Finding::new(Code::DriverError, "unit failed", "retry"));
        environment.units.insert(
            UnitName::new("web").unwrap(),
            UnitReport {
                result: Some(UnitResult::Blocked {
                    reason: "network has no current receipt".to_owned(),
                }),
                ..UnitReport::new("Command")
            },
        );
        environment.finish(ReportKind::ReconcileReport);
        report.environments.push(environment);
        let table = outcome(&report, RunOutput::Table, 2);
        assert_eq!(table.exit, 2);
        assert!(table.stdout.contains("\n\n  source:   "), "{}", table.stdout);
        assert_eq!(table.stderr, "\nwarning  state branches differ\n\n  Action  inspect --local\n\n  NYL-STATE-LOCAL-DIVERGED\n\nwarning  unit failed\n\n  Action  retry\n\n  NYL-DRIVER-ERROR\n");
        assert!(table.stdout.contains("web"), "{}", table.stdout);
        assert!(table.stdout.contains("blocked"), "{}", table.stdout);
        assert!(
            table.stdout.contains("network has no current receipt"),
            "{}",
            table.stdout
        );
        let json = outcome(&report, RunOutput::Json, 2);
        assert_eq!(json.report["environments"][0]["units"]["web"]["result"], "blocked");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json.stdout).unwrap(),
            json.report
        );
    }

    /// Catches the leaving section losing its consequence groups, or a
    /// deselected unit hiding the selector labels it no longer matches.
    #[test]
    fn test_leaving_section_groups_units_by_consequence() {
        let leaving = [
            LeavingUnit {
                unit: UnitName::new("network").unwrap(),
                kind: "OpenTofu".to_owned(),
                reason: "removed".to_owned(),
                consequence: LeavingConsequence::Teardown,
                labels: std::collections::BTreeMap::new(),
            },
            LeavingUnit {
                unit: UnitName::new("seed").unwrap(),
                kind: "Command".to_owned(),
                reason: "deselected".to_owned(),
                consequence: LeavingConsequence::Dropped,
                labels: std::collections::BTreeMap::from([("dve".to_owned(), "true".to_owned())]),
            },
        ];
        assert_eq!(
            leaving_section(&leaving),
            "  teardown, needs --allow-teardown:   network (removed)\n  \
             dropped from state, resources kept: seed (deselected, no longer matches dve=true)\n  \
             retained as tombstones:             (none)\n"
        );
    }

    /// Catches a finding before the shell ran losing its code or exit category.
    #[test]
    fn test_stopped_reports_the_finding_with_its_category() {
        let held = Finding::new(Code::LeaseHeld, "held by ci", "wait");
        let outcome = stopped(ReportKind::ReconcileReport, "dev", RunOutput::Json, Stop::Finding(held));
        assert_eq!(outcome.exit, 2);
        assert_eq!(outcome.report["environments"][0]["errors"][0]["code"], "NYL-LEASE-HELD");
        assert!(outcome.stderr.contains("NYL-LEASE-HELD"), "{}", outcome.stderr);
    }
}
