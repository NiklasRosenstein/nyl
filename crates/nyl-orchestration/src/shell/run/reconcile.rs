//! Environment reconciliation loop, lease-fenced wave execution, and takeover.

use super::{
    adopt_tombstone, batches, blocked_report, condition_message, detect, drift, execute_batch, extract, hold_pending,
    instance_allows_teardown, json, lease, leaving_warning, local_approve, longest_timeout, observe, observed_values,
    receipt_is_current, receipt_state, same_incarnation, same_pending, select, store_error, takeover, teardown,
    unit_timeout, ApprovalRecord, ArtifactDocument, Attestation, BTreeMap, BTreeSet, BlockedReason, Candidates,
    Checkpoint, Code, CommitId, Condition, DesiredUnit, Duration, EnvironmentName, EnvironmentRunReport,
    EnvironmentSnapshot, Evidence, Execution, FaultAction, FaultPoint, Finding, HeldLease, ImportInputs, Leftovers,
    Lifecycle, LifecycleOutcome, LifecycleWrite, ObservationRecord, ObservedUnit, Prepared, Readiness, Resolved, Run,
    RunContext, RunId, RunKind, RunMode, Session, Skipped, StateError, StateLocation, StateV1, TeardownOptions,
    TeardownTarget, Timestamp, Trailers, TransitionChanges, UnitName, UnitReport, UnitResult, UnitState, Value,
};

// ---------------------------------------------------------------------------
// reconcile

/// How a run that held the lease ended.
pub(super) enum Ending {
    /// Release the lease and delete the run ref.
    Release,
    /// Keep the run ref, marked finished, for the next run to import;
    /// release the lease when it is still this run's. `unrecorded` names
    /// the units that ran but whose checkpoint did not reach the run ref:
    /// the record keeps them as started, so the run taking over gives them
    /// an `uncertain` condition instead of losing their effects.
    KeepRun { release: bool, unrecorded: Vec<UnitName> },
    /// A fault killed the run: write nothing more.
    Killed,
    /// SIGINT or SIGTERM: keep the run ref, marked finished, once a
    /// checkpoint is on it (else delete it), and release the lease.
    Cancelled,
}

/// The mutable state of one reconcile holding the lease.
pub(super) struct Reconcile<'s, 'r, 'a> {
    pub(super) session: &'s Session<'r, 'a>,
    pub(super) run: RunId,
    pub(super) held: HeldLease,
    pub(super) record: Run,
    pub(super) report: EnvironmentRunReport,
    /// Whether a unit's checkpoint is on the run ref: from then on the run
    /// ref is kept whenever the run cannot finish, so executed units'
    /// results are not lost.
    pub(super) checkpointed: bool,
    /// Whether the run's transition commit landed, or it ended without
    /// changes after its import: a run that took a broken lease over and
    /// ends otherwise restores the break when it releases.
    pub(super) landed: bool,
    /// Units of the ownership set fenced by a deleting incarnation of their name.
    pub(super) fenced: BTreeSet<UnitName>,
    /// Whether the run read signals sent to it: its signal ref goes when it ends.
    pub(super) signalled: bool,
    /// The hold signals the run read, by unit and time.
    pub(super) seen_signals: BTreeSet<(UnitName, Timestamp)>,
    /// `teardown --confirm-removed`: the waits recorded in state before
    /// this run that the operator confirmed, by unit. A wait this run's own
    /// phase 1 starts is never confirmed by it.
    pub(super) confirmable: BTreeMap<UnitName, nyl_core::orchestration::state::TeardownWaiting>,
}

/// What a run read before it renders: the snapshot, the runs before it,
/// and the desired documents of units they created.
pub(super) struct Begun {
    snapshot: EnvironmentSnapshot,
    coordination: nyl_core::orchestration::ports::Coordination,
    replaced: Option<nyl_core::orchestration::state::Lease>,
    adopted: BTreeMap<UnitName, DesiredUnit>,
    overlay: EnvironmentSnapshot,
}

/// The hold signals a run acted on.
#[derive(Debug, Default)]
pub(crate) struct Signals {
    /// Units a signal held during the run.
    pub(super) held: BTreeSet<UnitName>,
    /// The documents, as this run resolved them, of the units it executed
    /// or created: a hold of such a unit decides from the incarnation that
    /// ran (its uid, and the document its new receipt was produced for),
    /// not from the document stored before the run.
    pub(super) ran: BTreeMap<UnitName, DesiredUnit>,
}

/// Restore the receipts of returning tombstones whose execution key is
/// unchanged ([`adopt_tombstone`]); whether any receipt was restored.
pub(super) fn adopt_tombstones(
    prepared: &Prepared,
    resolved: &Resolved,
    decided: &mut BTreeSet<UnitName>,
    observed: &mut BTreeMap<UnitName, ObservedUnit>,
) -> bool {
    let mut restored = false;
    for (name, tombstone) in &prepared.desired.tombstones {
        let Some(unit) = resolved.units.get(name) else {
            continue;
        };
        if decided.contains(name) || unit.execution_key.is_none() {
            continue;
        }
        decided.insert(name.clone());
        if let Some(receipt) = adopt_tombstone(unit, tombstone) {
            observed.insert(
                name.clone(),
                ObservedUnit {
                    api_version: nyl_core::orchestration::state::StateV1,
                    operator_modified: None,
                    retry: None,
                    kind: nyl_core::orchestration::state::ObservedUnitKind,
                    unit: unit.unit.clone(),
                    receipt: Some(receipt),
                    condition: None,
                    desired: Some(Box::new(unit.clone())),
                    waiting: None,
                },
            );
            restored = true;
        }
    }
    restored
}

/// What selection reads: the resolved units, and held units as stored,
/// whose receipts their consumers' citations name. A held unit is never
/// selected: its lifecycle is not active.
pub(super) fn selection_view(
    resolved: &Resolved,
    held: &BTreeMap<UnitName, DesiredUnit>,
) -> BTreeMap<UnitName, DesiredUnit> {
    let mut view = resolved.units.clone();
    view.extend(held.iter().map(|(name, unit)| (name.clone(), unit.clone())));
    view
}

/// The documents a takeover imports checkpoints against: the resolved
/// units, and held units as stored (Q28); fenced names import against
/// their stored, deleting incarnation instead, which [`Takeover::new`]
/// lists among the unresolved documents.
fn import_targets(
    resolved: &Resolved,
    held: &BTreeMap<UnitName, DesiredUnit>,
    fenced: &BTreeSet<UnitName>,
) -> BTreeMap<UnitName, DesiredUnit> {
    resolved
        .units
        .iter()
        .chain(held.iter().filter(|(_, unit)| unit.unit.uid.is_some()))
        .filter(|(name, _)| !fenced.contains(*name))
        .map(|(name, unit)| (name.clone(), unit.clone()))
        .collect()
}

/// `NYL-UNIT-KIND-CHANGE`: the old incarnation is deleting, the new kind waits.
pub(super) fn kind_change_warning(
    environment: &EnvironmentName,
    name: &UnitName,
    stored: &DesiredUnit,
    new: &DesiredUnit,
) -> Finding {
    Finding::new(
        Code::UnitKindChange,
        format!(
            "unit {name} of {environment} changed its kind from {} to {}: its old incarnation is deleting, and the new \
             kind starts once it is removed",
            stored.unit.kind, new.unit.kind
        ),
        format!(
            "pass --allow-teardown to nyl reconcile to tear the old incarnation down, restore the old kind in source, \
             or drop the old incarnation without a teardown with `nyl state forget -e {environment} --unit {name}`"
        ),
    )
}

/// `NYL-RUN-STOPPED`: `--fail-fast` started no unit after `unit`.
fn stopped_warning(environment: &EnvironmentName, unit: &UnitName) -> Finding {
    Finding::new(
        Code::RunStopped,
        format!("--fail-fast stopped the run of {environment} after unit {unit}: it started no further unit"),
        format!("fix {unit}, then run again; without --fail-fast a run continues with every unit that does not depend on it"),
    )
}

/// A `--local` run never imports remote run refs: it refuses while the
/// remote holds leftovers a remote run must take over first.
fn check_local_leftovers(session: &Session<'_, '_>, run: &RunId) -> Result<(), Finding> {
    let base = session.base();
    let environment = session.environment();
    let coordination = base
        .store
        .coordination(&session.request.location, environment)
        .map_err(|error| store_error(environment, &error))?;
    crate::rules::local::check_leftovers(environment, run, &coordination, base.clock.now())
}

pub(super) fn reconcile_environment(session: &Session<'_, '_>) -> EnvironmentRunReport {
    let context = session.context;
    let request = session.request;
    let base = context.base;
    let environment = session.environment();
    let mut report = EnvironmentRunReport::new(environment.clone());
    // Options that leave `--detect-drift` nothing to check are refused
    // before the run takes the lease.
    if request.detect_drift {
        if let Some(finding) = crate::rules::checks::detect_drift_conflict(request.lifecycle.leaving, request.reapply) {
            report.errors.push(finding);
            report.finish(request.mode.report_kind());
            return report;
        }
    }
    let run = base.ids.run_id();
    // A `--local` run checks for remote run refs it would have to take over
    // before it takes the lease, so a refusal leaves the remote lease (and
    // the break it may record) as it was; it checks again once it holds it.
    let checked = if request.local.is_some() {
        check_local_leftovers(session, &run)
    } else {
        Ok(())
    };
    let held = checked.and_then(|()| {
        lease::acquire(
            base,
            &request.location,
            environment,
            &run,
            request.mode.operation(),
            lease::run_takeover(request.local.as_ref()),
            base.settings.resolution_timeout,
            request.wait,
            &request.cancellation,
        )
    });
    let held = match held {
        Ok(held) => held,
        Err(finding) => {
            report.errors.push(finding);
            report.finish(request.mode.report_kind());
            return report;
        }
    };
    // A run exists only once it holds the lease: a refused one reports none.
    report.run = Some(run.clone());
    let record = Run {
        api_version: StateV1,
        kind: RunKind,
        run: run.clone(),
        runner: base.runner.clone(),
        operation: request.mode.operation(),
        source_commit: None,
        read_desired: None,
        read_observed: None,
        deadline: held.lease.deadline,
        units: Vec::new(),
        finished: false,
    };
    let mut state = Reconcile {
        session,
        run,
        held,
        record,
        report,
        checkpointed: false,
        landed: false,
        fenced: BTreeSet::new(),
        signalled: false,
        seen_signals: BTreeSet::new(),
        confirmable: BTreeMap::new(),
    };
    session.lease_deadline.set(Some(state.held.lease.deadline));
    let ending = state.holding();
    state.end(&ending);
    let mut report = state.report;
    report.finish(request.mode.report_kind());
    report
}

impl<'r, 'a> Reconcile<'_, 'r, 'a> {
    pub(super) fn context(&self) -> &'r RunContext<'a> {
        self.session.context
    }

    pub(super) fn environment(&self) -> &'r EnvironmentName {
        &self.session.request.environment
    }

    pub(super) fn location(&self) -> &'r StateLocation {
        &self.session.request.location
    }

    pub(super) fn fault(&self, point: FaultPoint, unit: Option<&UnitName>) -> bool {
        self.context().base.faults.at(point, unit) == FaultAction::Kill
    }

    pub(super) fn killed(&mut self, point: FaultPoint) -> Ending {
        self.report.errors.push(Finding::new(
            Code::DriverError,
            format!("the run was stopped at fault point {point}"),
            "the next run takes over once the lease expires or is broken",
        ));
        Ending::Killed
    }

    /// Checkpoint again, with the observed values just read, each unit of
    /// `read` whose current receipt this run's latest checkpoint recorded
    /// ([`takeover::observation_checkpoint`] decides): a run that dies
    /// afterwards leaves the values on its run ref next to the receipt they
    /// were read for. The later checkpoint of a unit decides on import. A
    /// unit still inside its `observationWait` (`waiting`) is left for the
    /// read that settles it, so polling writes nothing. A store failure is a
    /// warning: the transition commit still records the values, and the next
    /// read tries again.
    pub(super) fn checkpoint_observations(
        &mut self,
        checkpointed: &mut BTreeMap<UnitName, Checkpoint>,
        read: &[UnitName],
        observations: &BTreeMap<UnitName, ObservationRecord>,
        waiting: impl Fn(&UnitName) -> bool,
    ) {
        for name in read {
            let Some(latest) = checkpointed.get(name) else {
                continue;
            };
            if waiting(name) {
                continue;
            }
            let Some(candidate) =
                takeover::observation_checkpoint(self.environment(), &self.run, latest, observations.get(name))
            else {
                continue;
            };
            match self.write_run(Some(&candidate)) {
                Ok(()) => {
                    checkpointed.insert(name.clone(), candidate);
                }
                Err(error) => {
                    let finding = store_error(self.environment(), &error);
                    self.report.warnings.push(finding);
                }
            }
        }
    }

    /// Write the run record; a store failure is reported and ends the run.
    pub(super) fn write_run(&mut self, checkpoint: Option<&Checkpoint>) -> Result<(), StateError> {
        if !self.session.request.mode.writes_run_record() {
            return Ok(());
        }
        self.context()
            .base
            .store
            .write_run(self.location(), self.environment(), &self.record, checkpoint)
    }

    /// Update the lease and the run record for a phase, recording on the
    /// run ref the units of `created` before they start, in one store
    /// write. The `before-lease-update` fault point is consulted without a
    /// unit, then with each unit the phase starts, so a fault can name the
    /// phase that starts a unit's batch.
    pub(super) fn phase(
        &mut self,
        units: Vec<UnitName>,
        deadline: Timestamp,
        created: &[DesiredUnit],
    ) -> Result<(), Ending> {
        if self.fault(FaultPoint::BeforeLeaseUpdate, None)
            || units
                .iter()
                .any(|unit| self.fault(FaultPoint::BeforeLeaseUpdate, Some(unit)))
        {
            return Err(self.killed(FaultPoint::BeforeLeaseUpdate));
        }
        let mut lease = self.held.lease.clone();
        lease.units.clone_from(&units);
        lease.deadline = deadline;
        let mut record = self.record.clone();
        record.units = units;
        record.deadline = deadline;
        let mut version = self.held.version.clone();
        let store = self.context().base.store;
        let written = if self.session.request.mode.writes_run_record() {
            store.update_lease_and_run(
                self.location(),
                self.environment(),
                &lease,
                &mut version,
                &record,
                created,
            )
        } else {
            // A recover import renews only its lease.
            store
                .update_lease(self.location(), self.environment(), &lease, &version)
                .map(|new| version = new)
        };
        if version != self.held.version {
            self.held.version = version;
            self.held.lease = lease;
            self.session.lease_deadline.set(Some(deadline));
            self.record = record;
        }
        match written {
            Ok(()) => Ok(()),
            Err(StateError::LeaseLost) => Err(self.lost()),
            Err(error) => {
                let finding = store_error(self.environment(), &error);
                self.report.errors.push(finding);
                Err(self.failed())
            }
        }
    }

    /// How a run ends that lost its lease: `NYL-LEASE-LOST`, and it keeps
    /// its run ref for the run holding the lease to import.
    pub(super) fn lost(&mut self) -> Ending {
        self.report.errors.push(lease::lost(self.environment()));
        Ending::KeepRun {
            release: false,
            unrecorded: Vec::new(),
        }
    }

    /// How a run that holds the lease ends on a store failure: it keeps its
    /// run ref once a checkpoint is on it, else it deletes it.
    pub(super) fn failed(&self) -> Ending {
        if self.checkpointed {
            Ending::KeepRun {
                release: true,
                unrecorded: Vec::new(),
            }
        } else {
            Ending::Release
        }
    }

    /// Everything a reconcile or teardown does while it holds the lease.
    #[allow(clippy::too_many_lines)] // The contract's steps in order: snapshot, resolve, waves, leaving waves, report, commit.
    pub(super) fn holding(&mut self) -> Ending {
        let session = self.session;
        let context = session.context;
        let request = session.request;
        let environment = session.environment().clone();
        let begun = match self.begin() {
            Ok(begun) => begun,
            Err(ending) => return ending,
        };
        if let RunMode::Teardown { target } = &request.mode {
            return self.teardown_holding(&begun, target);
        }
        let Begun {
            snapshot,
            coordination,
            replaced,
            adopted,
            overlay,
        } = &begun;
        let run = self.run.clone();
        let leftovers = takeover::leftovers(&run, replaced.as_ref(), coordination);
        let prepared = match session.prepare(overlay) {
            Ok(prepared) => prepared,
            Err(findings) => {
                self.report.errors.extend(findings);
                return Ending::Release;
            }
        };
        let source_commit = prepared.source_commit.clone();
        self.report.source_commit = Some(source_commit.clone());
        self.record.source_commit = Some(source_commit.clone());
        if let Some(snapshot) = &request.worktree_source {
            let storage = if request.local.is_some() {
                "this clone's local state history"
            } else {
                "the configured state repository"
            };
            self.report.warnings.push(
                Finding::new(
                    Code::SourceWorktree,
                    format!("running immutable worktree snapshot {} based on {}; Git-visible working files are retained in {storage}", snapshot.commit, snapshot.base),
                    "commit source changes and reconcile without --worktree for committed-source evidence",
                )
                .with_title("Running a worktree snapshot")
                .with_detail("Snapshot", snapshot.commit.to_string())
                .with_detail("Base", snapshot.base.to_string())
                .with_detail("Storage", storage)
                .with_action("Action", "Commit source changes and reconcile without --worktree for committed-source evidence."),
            );
        }
        self.report.leaving.clone_from(&prepared.desired.leaving);
        if !self.report.leaving.is_empty() {
            let warning = leaving_warning(&environment, &self.report.leaving);
            self.report.warnings.push(warning);
        }
        self.fenced.clone_from(&prepared.desired.fenced);
        // `--unit` does no lifecycle work (Q5), and a recover import writes
        // only what it imports (Q56).
        let lifecycle_work = request.mode.writes_lifecycle() && request.units.is_none();

        let mut observed = snapshot.observed.clone();
        let mut artifacts = snapshot.artifacts.clone();
        // The attestations of the receipts as this run changes them.
        let mut attestations = snapshot.attestations.clone();
        // The observed values of the receipts as this run reads them.
        let mut observations = snapshot.observations.clone();
        let mut observing = observe::Observing::default();
        let mut life = teardown::Life::new(&overlay.desired);
        if lifecycle_work {
            for (name, write) in &prepared.desired.lifecycle {
                match (&write.desired, prepared.desired.units.contains_key(name)) {
                    // A returning unit's document is the one resolution writes.
                    (Some(desired), true) if !prepared.desired.fenced.contains(name) => {
                        life.desired.insert(name.clone(), desired.clone());
                    }
                    _ => life.apply(name, write.clone(), &mut observed, &mut artifacts),
                }
                if write.outcome == LifecycleOutcome::KindChange {
                    let stored = &overlay.desired[name];
                    let new = &prepared.desired.units[name];
                    self.report
                        .warnings
                        .push(kind_change_warning(&environment, name, stored, new));
                }
            }
            // Tombstones of another kind are dropped once nothing deleting depends on them.
            for name in &prepared.desired.fenced {
                if matches!(
                    overlay.desired.get(name).map(|stored| &stored.lifecycle),
                    Some(Lifecycle::Retained { .. })
                ) {
                    life.releases.insert(name.clone());
                }
            }
            let ownership: BTreeSet<UnitName> = prepared
                .desired
                .units
                .keys()
                .chain(&prepared.desired.fenced)
                .cloned()
                .collect();
            life.carry_decommission_holds(&ownership);
        }
        let mut held_view: BTreeMap<UnitName, DesiredUnit> = prepared
            .desired
            .held
            .iter()
            .map(|(name, held)| (name.clone(), held.stored.clone()))
            .collect();
        let mut produced = BTreeSet::new();
        let mut attempted = BTreeSet::new();
        let mut executions: BTreeMap<UnitName, Execution> = BTreeMap::new();
        // The latest checkpoint this run wrote for each unit it executed, so
        // that what it reads of the unit's receipt afterwards is
        // checkpointed with it.
        let mut checkpointed: BTreeMap<UnitName, Checkpoint> = BTreeMap::new();
        let mut created: BTreeSet<UnitName> = BTreeSet::new();
        let mut taking = Takeover::new(&leftovers, overlay, &prepared.desired.units, &prepared.desired.fenced);
        let runs: Vec<_> = leftovers.runs.iter().map(|state| (*state).clone()).collect();
        let mut adoptions: BTreeSet<UnitName> = BTreeSet::new();
        let reapply = request.reapply_units();
        // `--detect-drift`: what the run's drift check found. The drift
        // records selection reads are the snapshot's with the fresh ones laid
        // over them.
        let mut detection = detect::Detection::default();
        let mut drift_records = snapshot.drift.clone();
        let mut drift_checked = false;
        let mut first = true;
        let (resolved, skipped) = loop {
            if request.cancellation.is_cancelled() {
                return self.cancelled();
            }
            // Resolution and its fingerprints run under a lease renewed for
            // the resolution timeout, never one sized for an earlier phase.
            let deadline = lease::deadline(
                context.base,
                context.base.clock.now(),
                context.base.settings.resolution_timeout,
            );
            if let Err(ending) = self.phase(Vec::new(), deadline, &[]) {
                return ending;
            }
            let resolved = session.resolve(
                &prepared,
                &Evidence {
                    observed: &observed,
                    artifacts: &artifacts,
                    attestations: &attestations,
                    observations: &observations,
                    observed_commit: snapshot.tips.observed.as_ref(),
                    run: Some(&self.run),
                    produced_in_run: &produced,
                    previous: &snapshot.desired,
                    promotions: &prepared.promotions,
                },
                &held_view,
            );
            if first && !resolved.errors.is_empty() {
                // Resolution errors before anything ran stop the run, as configuration errors do.
                self.report.errors.extend(resolved.errors.values().flatten().cloned());
                return Ending::Release;
            }
            if first {
                *session.approval_keys.borrow_mut() = Some(
                    resolved
                        .units
                        .iter()
                        .map(|(name, unit)| (name.clone(), unit.execution_key.clone()))
                        .collect(),
                );
            }
            first = false;
            // A returning tombstone adopts its receipt while its execution
            // key is unchanged (Q3); otherwise it runs as an ordinary change.
            if adopt_tombstones(&prepared, &resolved, &mut adoptions, &mut observed) {
                continue;
            }
            if taking.active {
                let import_targets = import_targets(&resolved, &held_view, &prepared.desired.fenced);
                let import = takeover::import(&ImportInputs {
                    leftovers: &leftovers,
                    environment: &environment,
                    now: context.base.clock.now(),
                    resolved: &import_targets,
                    adopted: &taking.unresolved,
                    snapshot: &snapshot.observed,
                    observed: &observed,
                    handled: &taking.handled,
                });
                if taking.apply(
                    import,
                    &mut observed,
                    &mut artifacts,
                    &mut attestations,
                    &mut observations,
                    &mut produced,
                    &mut self.report,
                ) {
                    // Imported receipts may change downstream keys: resolve again.
                    continue;
                }
            }
            if request.mode == RunMode::Reconcile && !request.lifecycle.leaving && life.stopped.is_none() {
                // The observed values of a replaced receipt go, and every
                // current unit that declares observations is read once per
                // receipt before its consumers resolve: a value that changed
                // by itself reaches them in this run.
                for stale in observed_values::changes(&observations, &observed).into_keys() {
                    observations.remove(&stale);
                }
                let now = context.base.clock.now();
                let due = observing.due(session, &resolved.units, &observed, now);
                if !due.is_empty() {
                    let longest = longest_timeout(context.drivers, due.iter().map(|unit| &resolved.units[unit]));
                    if let Err(ending) = self.phase(Vec::new(), lease::deadline(context.base, now, longest), &[]) {
                        return ending;
                    }
                    let changed = observing.read(
                        session,
                        &prepared,
                        &resolved,
                        &observed,
                        &artifacts,
                        &mut observations,
                        &due,
                    );
                    self.checkpoint_observations(&mut checkpointed, &due, &observations, |unit| {
                        observing.waiting(unit)
                    });
                    if changed {
                        // A recorded value changed: its consumers resolve again.
                        continue;
                    }
                }
            }
            if !request.mode.executes() || request.lifecycle.leaving || life.stopped.is_some() {
                // A recover import resolves and imports; `--leaving` acts
                // only on units outside the ownership set.
                break (resolved, BTreeMap::new());
            }
            // Holds sent to this run take effect before it starts a unit (Q28).
            if self.apply_hold_signals(&mut life, &runs, &mut observed, &mut artifacts, Some(&mut held_view)) {
                continue;
            }
            let selectable = selection_view(&resolved, &held_view);
            let approvals = session.approvals(&resolved.units);
            let local_approved = request
                .local
                .as_ref()
                .and_then(|local| local_approve(&local.approve, context.commit_identity));
            // `--detect-drift`: once, before the first selection, check the
            // current receipts selection leaves current, under this run's
            // lease. The records it finds join the ones selection reads.
            if request.detect_drift && !drift_checked {
                drift_checked = true;
                let targets = crate::rules::checks::reconcile_targets(&Candidates {
                    desired: &selectable,
                    observed: &observed,
                    drivers: context.drivers,
                    named: request.units.as_ref(),
                    attempted: &attempted,
                    local: local_approved,
                    approvals: request.approvals.identity.as_ref().map(|_| &approvals),
                    drift: &snapshot.drift,
                    drift_repair: drift::drift_repair(&prepared.rendered.environment),
                    reapply: &reapply,
                });
                match self.detect_drift(
                    &targets,
                    &selectable,
                    &observed,
                    &artifacts,
                    &snapshot.drift,
                    &prepared.rendered.project_dir,
                ) {
                    Ok(found) => {
                        drift_records = found.overlay(&snapshot.drift);
                        detection = found;
                    }
                    Err(ending) => return ending,
                }
            }
            let candidates = Candidates {
                desired: &selectable,
                observed: &observed,
                drivers: context.drivers,
                named: request.units.as_ref(),
                attempted: &attempted,
                local: local_approved,
                approvals: request.approvals.identity.as_ref().map(|_| &approvals),
                drift: &drift_records,
                drift_repair: drift::drift_repair(&prepared.rendered.environment),
                reapply: &reapply,
            };
            let (ready, skipped) = select(&candidates);
            // `--fail-fast` starts no unit after the first approval wait,
            // including one decided at selection.
            if request.fail_fast && life.stopped.is_none() {
                let approval = skipped.iter().find(|(_, why)| {
                    matches!(
                        why,
                        Skipped::RepairApproval | Skipped::LocalApproval | Skipped::ManualApproval
                    )
                });
                if let Some((name, _)) = approval {
                    life.stopped = Some(name.clone());
                    break (resolved, skipped);
                }
            }
            for (name, repair) in drift::repairs(&candidates, &ready) {
                let list = match repair {
                    drift::Repair::Drift => &mut self.report.drift_repaired,
                    drift::Repair::Reapply => &mut self.report.reapplied,
                };
                if !list.contains(&name) {
                    list.push(name);
                }
            }
            if ready.is_empty() {
                // Nothing else to run: wait for the observed values this run
                // owes a wait for (`observationWait`), then resolve again.
                if request.mode == RunMode::Reconcile && life.stopped.is_none() {
                    let now = context.base.clock.now();
                    if let Some(until) = observing.next_poll(now, context.base.settings.observation_poll) {
                        // Whole seconds, rounded up, so the clock is at or past
                        // the poll when the run wakes; at least one, so a poll
                        // that is due already does not spin.
                        let delta = until - now;
                        let seconds = delta.num_seconds() + i64::from(delta.subsec_nanos() > 0);
                        context
                            .base
                            .clock
                            .wait(Duration::from_secs(u64::try_from(seconds).unwrap_or(1).max(1)));
                        continue;
                    }
                }
                break (resolved, skipped);
            }
            for batch in batches(&ready, request.concurrency) {
                if request.cancellation.is_cancelled() {
                    return self.cancelled();
                }
                if life.stopped.is_some() {
                    break;
                }
                // A hold that arrived since the wave began keeps its unit from starting.
                if self.apply_hold_signals(&mut life, &runs, &mut observed, &mut artifacts, Some(&mut held_view)) {
                    break;
                }
                let now = context.base.clock.now();
                let longest = longest_timeout(context.drivers, batch.iter().map(|unit| &resolved.units[unit]));
                // Units whose uid this run generated go on the run ref before
                // they start, so a run taking over adopts them.
                let new: Vec<DesiredUnit> = batch
                    .iter()
                    .map(|name| &resolved.units[name])
                    .filter(|unit| {
                        !created.contains(&unit.unit.name)
                            && !adopted.contains_key(&unit.unit.name)
                            && snapshot.desired.get(&unit.unit.name).map(|stored| &stored.unit.uid)
                                != Some(&unit.unit.uid)
                    })
                    .cloned()
                    .collect();
                if let Err(ending) = self.phase(batch.clone(), lease::deadline(context.base, now, longest), &new) {
                    return ending;
                }
                created.extend(new.into_iter().map(|unit| unit.unit.name));
                let approvals = local_approvals(session, &resolved, &batch);
                self.report.order_units(batch.iter().cloned());
                let results = execute_batch(
                    session, &prepared, &resolved, &observed, &artifacts, &batch, &self.run, snapshot, &approvals,
                );
                let mut results = results.into_iter();
                while let Some(execution) = results.next() {
                    let name = execution.name.clone();
                    attempted.insert(name.clone());
                    if execution.killed {
                        return self.killed(FaultPoint::AfterEffect);
                    }
                    if let Some(checkpoint) = &execution.checkpoint {
                        if self.fault(FaultPoint::BeforeCheckpoint, Some(&name)) {
                            return self.killed(FaultPoint::BeforeCheckpoint);
                        }
                        if let Some(set) = &execution.artifacts {
                            if set.is_empty() {
                                artifacts.remove(&name);
                            } else {
                                artifacts.insert(name.clone(), set.clone());
                            }
                            produced.insert(name.clone());
                        }
                        observed.insert(name.clone(), checkpoint.observed.clone());
                        // A run that executed a unit owes its `observationWait`.
                        if let (UnitResult::Executed { .. } | UnitResult::Recovered { .. }, Some(receipt)) =
                            (&execution.result, checkpoint.observed.receipt.as_ref())
                        {
                            let unit = &resolved.units[&name];
                            observing.executed(
                                unit,
                                receipt,
                                unit_timeout(context.drivers, unit),
                                context.base.clock.now(),
                            );
                        }
                        // A new receipt starts with the attestations its own execution reported.
                        if let Some(set) = &execution.attestations {
                            if set.is_empty() {
                                attestations.remove(&name);
                            } else {
                                attestations.insert(name.clone(), set.clone());
                            }
                        }
                        self.checkpointed = true;
                        checkpointed.insert(name.clone(), checkpoint.clone());
                        if let Err(error) = self.write_run(Some(checkpoint)) {
                            let finding = store_error(&environment, &error);
                            self.report.errors.push(finding);
                            // This unit and the later ones of the batch ran,
                            // but no checkpoint of theirs is on the run ref.
                            let unrecorded = std::iter::once(name)
                                .chain(
                                    results
                                        .filter(|execution| execution.checkpoint.is_some())
                                        .map(|execution| execution.name),
                                )
                                .collect();
                            return Ending::KeepRun {
                                release: true,
                                unrecorded,
                            };
                        }
                    }
                    if matches!(execution.result, UnitResult::Recovered { .. }) {
                        taking.recovered.insert(name.clone());
                    }
                    if request.fail_fast
                        && life.stopped.is_none()
                        && matches!(
                            execution.result,
                            UnitResult::Failed { .. } | UnitResult::Uncertain { .. } | UnitResult::AwaitingApproval
                        )
                    {
                        life.stopped = Some(name.clone());
                    }
                    self.report.errors.extend(execution.errors.iter().cloned());
                    life.signals.ran.insert(name.clone(), resolved.units[&name].clone());
                    executions.insert(name, execution);
                }
                if request.cancellation.is_cancelled() {
                    // The units that finished are checkpointed; units still
                    // running at the signal are uncertain.
                    self.report_cancelled_units(&resolved.units, &executions);
                    return self.cancelled();
                }
            }
        };
        // What the run still holds of values it read while waiting for them
        // is checkpointed now, before the rest of the run.
        let read: Vec<UnitName> = checkpointed.keys().cloned().collect();
        self.checkpoint_observations(&mut checkpointed, &read, &observations, |_| false);
        self.report.errors.extend(resolved.errors.values().flatten().cloned());
        self.report.warnings.extend(crate::rules::teardown::readiness_warnings(
            context.drivers,
            resolved.units.values(),
        ));
        // Drift repairs and reapplies list only the units the run executed
        // again, with a new receipt replacing the drifted one.
        let executed = |name: &UnitName| {
            executions
                .get(name)
                .is_some_and(|execution| matches!(execution.result, UnitResult::Executed { .. }))
        };
        self.report.drift_repaired.retain(executed);
        self.report.reapplied.retain(executed);
        if taking.active {
            // Units that never got an execution key import their
            // checkpoints without a key comparison, so none stays behind.
            let mut keyed = import_targets(&resolved, &held_view, &prepared.desired.fenced);
            let mut unkeyed = taking.unresolved.clone();
            keyed.retain(|name, unit| {
                if unit.execution_key.is_some() {
                    return true;
                }
                unkeyed.insert(name.clone(), unit.clone());
                false
            });
            let import = takeover::import(&ImportInputs {
                leftovers: &leftovers,
                environment: &environment,
                now: context.base.clock.now(),
                resolved: &keyed,
                adopted: &unkeyed,
                snapshot: &snapshot.observed,
                observed: &observed,
                handled: &taking.handled,
            });
            taking.apply(
                import,
                &mut observed,
                &mut artifacts,
                &mut attestations,
                &mut observations,
                &mut produced,
                &mut self.report,
            );
        }
        self.report.imported = taking.imported.iter().cloned().collect();
        self.report.recovered = taking.recovered.iter().cloned().collect();
        // `nyl recover --unit` after importing a broken run: the action
        // applies to the imported state, in the same commit.
        let mut recover_entry = None;
        if let RunMode::Recover { unit: Some(recover) } = &request.mode {
            let runs: Vec<_> = leftovers
                .runs
                .iter()
                .chain(leftovers.evidence.iter())
                .map(|state| (*state).clone())
                .collect();
            let desired = resolved
                .units
                .get(&recover.unit)
                .or_else(|| taking.unresolved.get(&recover.unit));
            match super::super::recover::after_import(
                &environment,
                recover,
                desired,
                &mut observed,
                &mut artifacts,
                &mut attestations,
                &mut observations,
                &runs,
                &nyl_core::orchestration::state::Request {
                    by: context.base.requested_by.clone(),
                    at: context.base.clock.now(),
                    reason: request.reason.clone(),
                },
            ) {
                Ok(entry) => recover_entry = Some((recover.unit.clone(), entry)),
                Err(finding) => {
                    self.report.errors.push(finding);
                    return Ending::Release;
                }
            }
        }

        // The leaving waves: teardowns, retentions, releases, and drops,
        // after the units of the ownership set (Q5: not with `--unit`).
        if lifecycle_work && request.mode == RunMode::Reconcile && life.stopped.is_none() {
            let inputs = teardown::LeaveInputs {
                project_dir: &prepared.rendered.project_dir,
                source: None,
                runs: &runs,
                options: TeardownOptions {
                    approvals: Some(&request.approvals),
                    allow_teardown: request.lifecycle.allow_teardown || instance_allows_teardown(&prepared.rendered),
                    allow_dependents: request.lifecycle.allow_dependents,
                    allow_incomplete: request.lifecycle.allow_incomplete,
                    named: None,
                    explicit: false,
                },
            };
            if let Err(ending) = self.leave(&mut life, &inputs, &mut observed, &mut artifacts) {
                return ending;
            }
        }
        // A hold that arrived while the last units ran is still written by this run.
        if request.mode.executes() {
            self.apply_hold_signals(&mut life, &runs, &mut observed, &mut artifacts, None);
        }
        // Held units record what source would change, only when that changes.
        if lifecycle_work {
            for (name, held) in &prepared.desired.held {
                if life.signals.held.contains(name) {
                    continue;
                }
                let pending = hold_pending(held, &source_commit, resolved.shadow.get(name));
                let Lifecycle::Held { hold, deletion } = &held.stored.lifecycle else {
                    continue;
                };
                if same_pending(hold.pending.as_ref(), pending.as_ref()) {
                    continue;
                }
                let mut hold = hold.clone();
                hold.pending = pending;
                let document = DesiredUnit {
                    lifecycle: Lifecycle::Held {
                        hold,
                        deletion: deletion.clone(),
                    },
                    ..held.stored.clone()
                };
                life.apply(
                    name,
                    LifecycleWrite {
                        desired: Some(document),
                        remove_observed: false,
                        outcome: LifecycleOutcome::PendingTeardown,
                    },
                    &mut observed,
                    &mut artifacts,
                );
            }
        }

        // The report: one result per unit, only the named ones with --unit.
        let named = |name: &UnitName| request.units.as_ref().is_none_or(|named| named.contains(name));
        let not_started = if life.stopped.is_some() {
            let selectable = selection_view(&resolved, &held_view);
            let approvals = session.approvals(&resolved.units);
            let (ready, _) = select(&Candidates {
                desired: &selectable,
                observed: &observed,
                drivers: context.drivers,
                named: request.units.as_ref(),
                attempted: &attempted,
                local: request
                    .local
                    .as_ref()
                    .and_then(|local| local_approve(&local.approve, context.commit_identity)),
                drift: &drift_records,
                drift_repair: drift::drift_repair(&prepared.rendered.environment),
                reapply: &reapply,
                approvals: request.approvals.identity.as_ref().map(|_| &approvals),
            });
            ready.into_iter().collect()
        } else {
            BTreeSet::new()
        };
        for (name, unit) in &resolved.units {
            // `--leaving` reports only the units outside the ownership set.
            if !named(name) || request.lifecycle.leaving {
                continue;
            }
            let current = observed.get(name);
            let mut entry = UnitReport::new(unit.unit.kind.clone());
            entry.receipt = Some(receipt_state(Some(unit), current));
            entry.last_run = current.and_then(ObservedUnit::last_run).cloned();
            let (blocked, blocked_warnings) = blocked_report(&environment, unit);
            entry.blocked_by = blocked;
            entry.receipt_nyl_version =
                crate::rules::unit_state::receipt_nyl_version(unit, current, &context.base.version);
            if let Some(execution) = executions.get(name) {
                entry.result = Some(execution.result.clone());
                entry.execution_reason = Some(execution.reason);
                entry.change_digest.clone_from(&execution.change_digest);
                entry.approval.clone_from(&execution.approval);
                entry.message.clone_from(&execution.message);
                entry.code = execution.code;
                entry.detail.clone_from(&execution.detail);
                entry.warnings.clone_from(&execution.warnings);
            } else if let Some(result) = imported_result(&taking, unit, current) {
                entry.result = Some(result);
            } else if let (Some(stopped), true) = (&life.stopped, not_started.contains(name)) {
                entry.result = Some(UnitResult::Blocked {
                    reason: format!("--fail-fast stopped the run after {stopped}"),
                });
            } else {
                entry.result = Some(unexecuted_result(
                    unit,
                    same_incarnation(unit, current),
                    skipped.get(name),
                    resolved.errors.get(name),
                ));
                entry.message = condition_message(unit, current);
                if skipped.get(name) == Some(&Skipped::LocalApproval) {
                    entry.message = Some(format!(
                        "a --local run executes {name} only with --approve {name}: its recovery policy is not converge"
                    ));
                }
            }
            entry.warnings.extend(blocked_warnings);
            entry
                .warnings
                .extend(observing.warnings.get(name).cloned().unwrap_or_default());
            if let Some(check) = detection.checks.get(name) {
                // What `--detect-drift` found; drift this run repaired is
                // reported by `driftRepaired`, not as a warning, and a check
                // that failed is already reported as `NYL-DRIVER-ERROR`.
                entry.drift_check = Some(check.clone());
                if !detection.failed.contains(name) {
                    entry.warnings.extend(crate::rules::checks::reconcile_warnings(
                        &environment,
                        name,
                        check,
                        crate::rules::selection::execution_recovery(context.drivers, unit),
                        drift::drift_repair(&prepared.rendered.environment),
                        self.report.drift_repaired.contains(name),
                    ));
                }
            }
            self.report.units.insert(name.clone(), entry);
        }
        for (name, held) in &prepared.desired.held {
            if named(name)
                && !life.signals.held.contains(name)
                && (!request.lifecycle.leaving || held.rendered.is_none())
            {
                let document = life.desired.get(name).unwrap_or(&held.stored);
                let entry = teardown::held_report(&environment, name, document, false);
                self.report.units.insert(name.clone(), entry);
            }
        }
        if request.units.is_none() {
            // Retained tombstones stay retained, run after run.
            for (name, stored) in &life.desired {
                if matches!(stored.lifecycle, Lifecycle::Retained { .. })
                    && !self.report.units.contains_key(name)
                    && !life.results.contains_key(name)
                {
                    let mut entry = UnitReport::new(stored.unit.kind.clone());
                    entry.result = Some(UnitResult::Retained);
                    self.report.units.insert(name.clone(), entry);
                }
            }
        }
        for (name, entry) in std::mem::take(&mut life.results) {
            if named(&name) {
                self.report.units.insert(name, entry);
            }
        }
        for (name, entry) in &mut self.report.units {
            if matches!(entry.result, Some(UnitResult::Held { .. })) || entry.state == Some(UnitState::Held) {
                entry.receipt_nyl_version = life.desired.get(name).and_then(|unit| {
                    crate::rules::unit_state::receipt_nyl_version(unit, observed.get(name), &context.base.version)
                });
            }
        }
        if let Some(stopped) = &life.stopped {
            self.report.warnings.push(stopped_warning(&environment, stopped));
        }

        // The transition: only the documents that differ from the snapshot.
        let mut changes = TransitionChanges::default();
        if snapshot.environment.as_ref() != Some(&prepared.desired.environment) {
            changes.environment = Some(prepared.desired.environment.clone());
        }
        // Without lifecycle work, adopted units no longer selected keep the
        // desired document of the incarnation a dead run created, so its
        // resources have state; with it, they leave like any other unit.
        let unselected = adopted
            .iter()
            .filter(|(name, _)| !lifecycle_work && !resolved.units.contains_key(*name));
        for (name, unit) in resolved.units.iter().chain(unselected) {
            if prepared.desired.fenced.contains(name) || life.signals.held.contains(name) {
                continue;
            }
            if snapshot.desired.get(name) != Some(unit) {
                changes.desired.insert(name.clone(), Some(unit.clone()));
            }
        }
        for (name, write) in &life.writes {
            if snapshot.desired.get(name) == write.as_ref() {
                changes.desired.remove(name);
            } else {
                changes.desired.insert(name.clone(), write.clone());
            }
        }
        Self::observed_changes(
            snapshot,
            &observed,
            &artifacts,
            &attestations,
            &observations,
            &life,
            &mut changes,
        );
        // The drift records the run's check found, in the same commit as its
        // receipts: one for a unit whose receipt this run did not replace
        // (a repair makes a new receipt with the same execution key, and
        // the record is about the old one) and that differs from the stored.
        for (name, (record, receipt)) in &detection.records {
            let standing = observed.get(name).and_then(|observed| observed.receipt.as_ref());
            if standing == Some(receipt)
                && snapshot.drift.get(name) != Some(record)
                && !changes.drift.contains_key(name)
            {
                changes.drift.insert(name.clone(), Some(record.clone()));
            }
        }
        self.report.observations_changed = observing
            .changed
            .iter()
            .map(|(unit, names)| (unit.clone(), names.iter().cloned().collect()))
            .collect();
        if request.cancellation.is_cancelled() {
            return self.cancelled();
        }
        self.report.order_units(
            prepared
                .order
                .iter()
                .filter(|name| self.report.units.contains_key(*name))
                .cloned()
                .collect::<Vec<_>>(),
        );
        let mut summary = self.report.transition_summary(request.mode.operation());
        if let RunMode::Recover { .. } = &request.mode {
            // A recover executes nothing: its summary lists what it imported
            // and recovered, and its headline gives their counts, then the
            // `--unit` action (Q44).
            let listed: BTreeSet<UnitName> = summary.imported.iter().chain(&summary.recovered).cloned().collect();
            summary.units.retain(|name, _| listed.contains(name));
            super::super::recover::summarize(&mut summary, recover_entry);
        } else if let Some((unit, entry)) = recover_entry {
            summary.units.insert(unit, entry);
        }
        if !self.report.reapplied.is_empty() {
            summary.reapplied = Some(crate::transition::Reapplied {
                request: nyl_core::orchestration::state::Request {
                    by: context.base.requested_by.clone(),
                    at: self.held.lease.taken_at,
                    reason: request.reason.clone(),
                },
                units: self.report.reapplied.clone(),
            });
        }
        for (name, execution) in &executions {
            let approval = execution
                .checkpoint
                .as_ref()
                .and_then(|checkpoint| checkpoint.observed.receipt.as_ref())
                .filter(|receipt| receipt.run == self.run)
                .and_then(|receipt| receipt.approval.as_ref());
            if let (Some(approval), Some(Value::Object(entry))) = (approval, summary.units.get_mut(name)) {
                entry.insert("approval".to_owned(), json!(approval));
            }
        }
        life.details.insert_into(&mut summary.details);
        self.commit(snapshot, &leftovers, &observed, changes, summary, Some(source_commit))
    }

    /// A teardown run (`nyl teardown`): it acts on the stored desired
    /// documents and renders nothing (Q4).
    #[allow(clippy::too_many_lines)] // The steps in order: import, requests, leaving waves, report, commit.
    pub(super) fn teardown_holding(&mut self, begun: &Begun, target: &TeardownTarget) -> Ending {
        let session = self.session;
        let context = session.context;
        let request = session.request;
        let environment = session.environment().clone();
        let Begun {
            snapshot,
            coordination,
            replaced,
            adopted: _,
            overlay,
        } = begun;
        let run = self.run.clone();
        // The removal of an expired instance repeats its decision under the
        // lease: an instance renewed meanwhile is kept.
        if let Some(decided_on) = request.lifecycle.expired {
            if let Err(finding) =
                crate::rules::expiry::guard_removal(&environment, decided_on, snapshot.record.as_ref())
            {
                self.report.errors.push(finding);
                return Ending::Release;
            }
        }
        let leftovers = takeover::leftovers(&run, replaced.as_ref(), coordination);
        let mut observed = snapshot.observed.clone();
        let mut artifacts = snapshot.artifacts.clone();
        if request.lifecycle.confirm_removed {
            let named = |name: &UnitName| match target {
                TeardownTarget::Units(names) => names.contains(name),
                TeardownTarget::All => true,
            };
            self.confirmable = snapshot
                .observed
                .iter()
                .filter(|(name, _)| named(name))
                .filter_map(|(name, observed)| Some((name.clone(), observed.waiting.clone()?)))
                .collect();
        }
        // `--source`: every teardown runs with that revision's files.
        let source = match &request.source_override {
            Some(revision) => match session.resolve_revision(revision) {
                Ok(commit) => Some(commit),
                Err(finding) => {
                    self.report.errors.push(finding);
                    return Ending::Release;
                }
            },
            None => None,
        };
        // A run taking over imports against the stored documents.
        let stored: BTreeMap<UnitName, DesiredUnit> = overlay.desired.clone();
        let mut taking = Takeover::new(&leftovers, overlay, &BTreeMap::new(), &BTreeSet::new());
        let mut attestations = snapshot.attestations.clone();
        let mut observations = snapshot.observations.clone();
        if taking.active {
            let mut produced = BTreeSet::new();
            loop {
                let mut keyed = stored.clone();
                let mut unkeyed = BTreeMap::new();
                keyed.retain(|name, unit| {
                    if unit.execution_key.is_some() && unit.unit.uid.is_some() {
                        return true;
                    }
                    unkeyed.insert(name.clone(), unit.clone());
                    false
                });
                let import = takeover::import(&ImportInputs {
                    leftovers: &leftovers,
                    environment: &environment,
                    now: context.base.clock.now(),
                    resolved: &keyed,
                    adopted: &unkeyed,
                    snapshot: &snapshot.observed,
                    observed: &observed,
                    handled: &taking.handled,
                });
                if !taking.apply(
                    import,
                    &mut observed,
                    &mut artifacts,
                    &mut attestations,
                    &mut observations,
                    &mut produced,
                    &mut self.report,
                ) {
                    break;
                }
            }
        }
        self.report.imported = taking.imported.iter().cloned().collect();
        self.report.recovered = taking.recovered.iter().cloned().collect();

        let ownership: BTreeSet<UnitName> = snapshot
            .environment
            .as_ref()
            .map(|record| record.ownership.keys().cloned().collect())
            .unwrap_or_default();
        let mut life = teardown::Life::new(&stored);
        life.carry_decommission_holds(&ownership);
        if let Err(findings) = self.request_teardowns(&mut life, target, &ownership, &mut observed, &mut artifacts) {
            self.report.errors.extend(findings);
            return Ending::Release;
        }
        let named: Option<BTreeSet<UnitName>> = match target {
            TeardownTarget::Units(names) => Some(names.clone()),
            TeardownTarget::All => None,
        };
        let runs: Vec<_> = leftovers.runs.iter().map(|state| (*state).clone()).collect();
        let inputs = teardown::LeaveInputs {
            project_dir: &request.entry_project_dir,
            source: source.as_ref(),
            runs: &runs,
            options: TeardownOptions {
                approvals: Some(&request.approvals),
                // An explicit teardown needs no `--allow-teardown`; the removal
                // of an expired instance does, like any teardown nobody asked
                // for by name (`allowTeardown` of the template or the flag).
                allow_teardown: request.lifecycle.expired.is_none() || request.lifecycle.allow_teardown,
                allow_dependents: request.lifecycle.allow_dependents,
                allow_incomplete: request.lifecycle.allow_incomplete,
                named: named.as_ref(),
                explicit: true,
            },
        };
        if let Err(ending) = self.leave(&mut life, &inputs, &mut observed, &mut artifacts) {
            return ending;
        }
        // `--all` leaves an unfinished decommission deleting (its hold is
        // carried to the run that completes it); `--hold` holds it now.
        if !matches!(target, TeardownTarget::All) {
            self.hold_unfinished(&mut life, &mut observed, &mut artifacts);
        }
        let in_scope = |name: &UnitName| named.as_ref().is_none_or(|named| named.contains(name));
        for (name, entry) in std::mem::take(&mut life.results) {
            if in_scope(&name) {
                self.report.units.insert(name, entry);
            }
        }
        if let Some(stopped) = &life.stopped {
            self.report.warnings.push(stopped_warning(&environment, stopped));
        }

        let mut changes = TransitionChanges::default();
        for (name, write) in &life.writes {
            if snapshot.desired.get(name) != write.as_ref() {
                changes.desired.insert(name.clone(), write.clone());
            }
        }
        Self::observed_changes(
            snapshot,
            &observed,
            &artifacts,
            &attestations,
            &observations,
            &life,
            &mut changes,
        );
        if request.cancellation.is_cancelled() {
            return self.cancelled();
        }
        if let Ok(graph) = extract(&environment, &request.entry_commit, &stored) {
            self.report.order_units(
                crate::rules::graph::teardown_order(&graph)
                    .into_iter()
                    .filter(|name| self.report.units.contains_key(name))
                    .collect::<Vec<_>>(),
            );
        }
        let mut summary = self.report.transition_summary(request.mode.operation());
        life.details.insert_into(&mut summary.details);
        self.commit(snapshot, &leftovers, &observed, changes, summary, None)
    }

    /// Take the snapshot, check it, and read the runs before this one.
    pub(super) fn begin(&mut self) -> Result<Begun, Ending> {
        let session = self.session;
        let context = session.context;
        let request = session.request;
        let environment = session.environment().clone();
        let snapshot = match context.base.store.snapshot(&request.location) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.report.errors.push(store_error(&environment, &error));
                return Err(Ending::Release);
            }
        };
        if let Err(finding) = super::super::local::check_record(
            context.base.store,
            snapshot.record.as_ref(),
            &environment,
            &request.location,
        ) {
            self.report.errors.push(finding);
            return Err(Ending::Release);
        }
        if request.local.is_none() {
            if let Err(finding) =
                super::super::local::check_remote_tips(context.base.store, &request.location, &environment)
            {
                self.report.errors.push(finding);
                return Err(Ending::Release);
            }
        } else if let Err(finding) = check_local_leftovers(session, &self.run) {
            // A `--local` run never imports remote run refs, so it waits
            // until remote state took over dead ones.
            self.report.errors.push(finding);
            return Err(Ending::Release);
        }
        // The runs before this one, read after taking the lease. A
        // `--local` run under the remote lease never takes the remote
        // lease's units as its own leftovers (and vice versa).
        let coordination = match context.base.store.coordination(&request.location, &environment) {
            Ok(coordination) => coordination,
            Err(error) => {
                self.report.errors.push(store_error(&environment, &error));
                return Err(Ending::Release);
            }
        };
        let replaced = match &request.local {
            Some(local) if local.lease == super::super::local::LeaseScope::Remote => None,
            _ => self.held.replaced.clone(),
        };
        let mut adopted = {
            let leftovers = takeover::leftovers(&self.run, replaced.as_ref(), &coordination);
            takeover::adoptions(&leftovers)
        };
        adopted.retain(|name, desired| {
            snapshot.desired.get(name).map(|stored| &stored.unit.uid) != Some(&desired.unit.uid)
        });
        let mut overlay = snapshot.clone();
        overlay.desired.extend(adopted.clone());

        self.record.read_desired.clone_from(&snapshot.tips.desired);
        self.record.read_observed.clone_from(&snapshot.tips.observed);
        if let Err(error) = self.write_run(None) {
            self.report.errors.push(store_error(&environment, &error));
            return Err(Ending::Release);
        }
        Ok(Begun {
            snapshot,
            coordination,
            replaced,
            adopted,
            overlay,
        })
    }

    /// The observed side of the transition: changed and removed observed
    /// documents, artifact sets, and the drift records and attestations of
    /// units whose receipt was replaced or whose state was removed.
    pub(super) fn observed_changes(
        snapshot: &EnvironmentSnapshot,
        observed: &BTreeMap<UnitName, ObservedUnit>,
        artifacts: &BTreeMap<UnitName, BTreeMap<String, ArtifactDocument>>,
        attestations: &BTreeMap<UnitName, BTreeMap<String, Attestation>>,
        observations: &BTreeMap<UnitName, ObservationRecord>,
        life: &teardown::Life,
        changes: &mut TransitionChanges,
    ) {
        for (name, document) in observed {
            if snapshot.observed.get(name) != Some(document) {
                changes.observed.insert(name.clone(), Some(document.clone()));
            }
        }
        for name in snapshot.observed.keys().filter(|name| !observed.contains_key(*name)) {
            changes.observed.insert(name.clone(), None);
        }
        let names: BTreeSet<&UnitName> = artifacts.keys().chain(snapshot.artifacts.keys()).collect();
        for name in names {
            let after = artifacts.get(name);
            if snapshot.artifacts.get(name) != after {
                changes.artifacts.insert(name.clone(), after.cloned());
            }
        }
        // A new receipt replaces the one a drift record was about.
        changes.drift.extend(drift::drift_changes(snapshot, observed));
        // Attestations name the receipt they are for: a replaced receipt's go
        // in the same commit, and the new receipt's own are written with it.
        let mut standing = attestations.clone();
        for (name, kept) in crate::rules::evidence::attestation_changes(&standing, observed) {
            match kept {
                Some(kept) => standing.insert(name, kept),
                None => standing.remove(&name),
            };
        }
        let names: BTreeSet<&UnitName> = standing.keys().chain(snapshot.attestations.keys()).collect();
        for name in names {
            let after = standing.get(name);
            if snapshot.attestations.get(name) != after {
                changes.attestations.insert(name.clone(), after.cloned());
            }
        }
        // Observed values name the receipt they were read for: a replaced
        // receipt's go in the same commit, and the new receipt's own are
        // written with it.
        let mut standing = observations.clone();
        for stale in crate::rules::observed_values::changes(&standing, observed).into_keys() {
            standing.remove(&stale);
        }
        let names: BTreeSet<&UnitName> = standing.keys().chain(snapshot.observations.keys()).collect();
        for name in names {
            let after = standing.get(name);
            if snapshot.observations.get(name) != after {
                changes.observations.insert(name.clone(), after.cloned());
            }
        }
        for name in &life.cleared {
            if snapshot.observations.contains_key(name) {
                changes.observations.insert(name.clone(), None);
            }
            if snapshot.drift.contains_key(name) {
                changes.drift.insert(name.clone(), None);
            }
            if snapshot.attestations.contains_key(name) {
                changes.attestations.insert(name.clone(), None);
            }
        }
    }

    /// Write the transition commit, or release without one when nothing
    /// changed, then consume the leftover runs.
    pub(super) fn commit(
        &mut self,
        snapshot: &EnvironmentSnapshot,
        leftovers: &Leftovers<'_>,
        observed: &BTreeMap<UnitName, ObservedUnit>,
        mut changes: TransitionChanges,
        mut summary: crate::transition::TransitionSummary,
        source_commit: Option<CommitId>,
    ) -> Ending {
        let context = self.context();
        let request = self.session.request;
        let environment = self.environment().clone();
        if changes.is_empty() && lease::records_break(&self.held) {
            // The takeover of a broken lease is recorded once, even when
            // its import changed nothing ("Runs and leases" item 8).
            changes.commit_unchanged = true;
        }
        if changes.is_empty() {
            self.consume(leftovers, observed);
            self.landed = true;
            return Ending::Release;
        }
        if self.fault(FaultPoint::BeforePush, None) {
            return self.killed(FaultPoint::BeforePush);
        }
        if let Some(revision) = &request.source_override {
            summary.details.insert("sourceOverride".to_owned(), json!(revision));
        }
        if let Some(snapshot) = &request.worktree_source {
            summary.details.insert(
                "worktreeSource".to_owned(),
                json!({"base": snapshot.base, "commit": snapshot.commit, "revision": snapshot.revision}),
            );
        }
        let trailers = Trailers {
            source_commit,
            local: request.local.is_some(),
            requested_by: request.requested().then(|| context.base.requested_by.clone()),
            reason: request.requested().then(|| request.reason.clone()).flatten(),
            ..super::super::trailers(context.base, &self.held, &snapshot.tips)
        };
        let committed = super::super::commit_transition(
            context.base,
            &request.location,
            &mut self.held,
            &snapshot.tips,
            summary,
            changes,
            &trailers,
        );
        match committed {
            Ok(commits) => {
                self.report.commits.extend(commits);
                self.landed = true;
                self.consume(leftovers, observed);
                Ending::Release
            }
            Err(StateError::LeaseLost) => self.lost(),
            Err(error) => {
                self.report.errors.push(store_error(&environment, &error));
                self.failed()
            }
        }
    }

    /// Apply the holds sent to this run since it last looked (Q28): each
    /// held unit's document is decided by [`crate::rules::hold::hold`] and
    /// written in this run's transition commit; the run starts no held unit.
    /// Whether any hold was applied.
    pub(super) fn apply_hold_signals(
        &mut self,
        life: &mut teardown::Life,
        runs: &[nyl_core::orchestration::ports::RunState],
        observed: &mut BTreeMap<UnitName, ObservedUnit>,
        artifacts: &mut BTreeMap<UnitName, BTreeMap<String, ArtifactDocument>>,
        mut held_view: Option<&mut BTreeMap<UnitName, DesiredUnit>>,
    ) -> bool {
        let context = self.context();
        let environment = self.environment().clone();
        // Oldest first; a store failure reads as no signal.
        let received = crate::shell::signal::received(context.base, self.location(), &environment, &self.run);
        if !received.is_empty() {
            self.signalled = true;
        }
        let mut applied = false;
        for signal in received {
            if signal.action != nyl_core::orchestration::state::SignalAction::Hold
                || !self.seen_signals.insert((signal.unit.clone(), signal.at))
                || life.signals.held.contains(&signal.unit)
            {
                continue;
            }
            let name = signal.unit.clone();
            let hold = nyl_core::orchestration::state::Hold {
                since: signal.at,
                by: signal.by.clone(),
                reason: signal.reason.clone(),
                pending: None,
            };
            // A unit this run executed or created is held as the incarnation
            // that ran, which this run's own record lists.
            let ran = life.signals.ran.get(&name);
            let stored = ran.or_else(|| life.desired.get(&name));
            let mut listing = runs.to_vec();
            if ran.is_some() {
                listing.push(nyl_core::orchestration::ports::RunState {
                    run: Run {
                        units: vec![name.clone()],
                        ..self.record.clone()
                    },
                    checkpoints: Vec::new(),
                    created: Vec::new(),
                    version: String::new(),
                    foreign: false,
                });
            }
            match crate::rules::hold::hold(&environment, &name, stored, observed.get(&name), &listing, hold) {
                Ok(crate::rules::hold::HoldWrite::Unchanged) => {}
                Ok(crate::rules::hold::HoldWrite::Desired(document)) => {
                    let document = *document;
                    life.apply(
                        &name,
                        LifecycleWrite {
                            desired: Some(document.clone()),
                            remove_observed: false,
                            outcome: LifecycleOutcome::PendingTeardown,
                        },
                        observed,
                        artifacts,
                    );
                    let entry = teardown::held_report(&environment, &name, &document, false);
                    life.results.insert(name.clone(), entry);
                    life.details.held.push(name.clone());
                    if let Some(view) = held_view.as_deref_mut() {
                        view.insert(name.clone(), document);
                    }
                    life.signals.held.insert(name);
                    applied = true;
                }
                Err(finding) => self.report.warnings.push(finding),
            }
        }
        applied
    }

    /// End a cancelled run: `NYL-RUN-CANCELLED`, exit 4.
    pub(super) fn cancelled(&mut self) -> Ending {
        let signal = self
            .session
            .request
            .cancellation
            .signal()
            .map_or_else(String::new, |signal| format!(" by signal {signal}"));
        self.report.errors.push(Finding::new(
            Code::RunCancelled,
            format!(
                "the run was cancelled{signal}; it checkpointed the units that finished, left the units still running \
                 uncertain, and wrote no transition commit"
            ),
            "run nyl reconcile again: it imports this run's checkpoints, and units left uncertain run again when \
             their recovery policy converges; avoid cancelling runs that apply changes",
        ));
        Ending::Cancelled
    }

    /// The units a cancelled run executed, in the report.
    pub(super) fn report_cancelled_units(
        &mut self,
        units: &BTreeMap<UnitName, DesiredUnit>,
        executions: &BTreeMap<UnitName, Execution>,
    ) {
        for (name, execution) in executions {
            let kind = units.get(name).map(|unit| unit.unit.kind.clone()).unwrap_or_default();
            let mut entry = UnitReport::new(kind);
            entry.result = Some(execution.result.clone());
            entry.message.clone_from(&execution.message);
            entry.code = execution.code;
            entry.detail.clone_from(&execution.detail);
            entry.warnings.clone_from(&execution.warnings);
            self.report.units.insert(name.clone(), entry);
        }
    }

    /// Delete the leftover run refs this run consumed and retire those whose
    /// checkpoints are evidence for a unit still uncertain; failures are
    /// warnings, since a re-read leftover imports as a no-op.
    ///
    /// The coordination refs are read again first, and only refs unchanged
    /// since the takeover read them are consumed: a run whose lease was
    /// broken may still be alive and have checkpointed in the meantime.
    pub(super) fn consume(&mut self, leftovers: &Leftovers<'_>, observed: &BTreeMap<UnitName, ObservedUnit>) {
        let consumption = takeover::consumed(leftovers, observed);
        if consumption == takeover::Consumption::default() {
            return;
        }
        let store = self.context().base.store;
        let (location, environment) = (self.location(), self.environment());
        let consumption = match store.coordination(location, environment) {
            Ok(current) => takeover::unchanged(consumption, leftovers, &current),
            Err(error) => {
                let finding = store_error(environment, &error);
                self.report.warnings.push(finding);
                return;
            }
        };
        // Consume each run ref only at the version the takeover imported; a
        // ref that moved in between is left for the next run.
        let version = |run: &RunId| {
            leftovers
                .runs
                .iter()
                .find(|state| &state.run.run == run)
                .map(|state| state.version.as_str())
        };
        let mut failures = Vec::new();
        for run in &consumption.delete {
            failures.extend(store.delete_run(location, environment, run, version(run)).err());
        }
        for run in &consumption.retire {
            failures.extend(store.retire_run(location, environment, run, version(run)).err());
        }
        failures.retain(|error| !matches!(error, StateError::Conflict { .. }));
        for run in &consumption.delete_evidence {
            failures.extend(store.delete_evidence(location, environment, run).err());
        }
        for error in failures {
            let finding = store_error(environment, &error);
            self.report.warnings.push(finding);
        }
    }

    /// Release the lease and delete or keep the run ref, as `ending` says.
    pub(super) fn end(&mut self, ending: &Ending) {
        let base = self.context().base;
        let (release, delete) = match ending {
            Ending::Killed => return,
            Ending::Release => (true, true),
            Ending::Cancelled if !self.checkpointed => (true, true),
            Ending::Cancelled | Ending::KeepRun { .. } => {
                let (release, unrecorded) = match ending {
                    Ending::KeepRun { release, unrecorded } => (*release, unrecorded.as_slice()),
                    _ => (true, &[][..]),
                };
                self.record.finished = true;
                self.record.units = unrecorded.to_vec();
                if let Err(error) = self.write_run(None) {
                    let finding = store_error(self.environment(), &error);
                    self.report.warnings.push(finding);
                }
                (release, false)
            }
        };
        let records = self.session.request.mode.writes_run_record();
        // Holds sent after the run's last read are read once the run holds
        // nothing: its lease is released and its run ref finished (see
        // [`Self::late_holds`]), so the run ref goes only after that read.
        let mut late = release && self.reads_late_holds();
        if delete && records && late {
            self.record.finished = true;
            self.record.units = Vec::new();
            if let Err(error) = self.write_run(None) {
                let finding = store_error(self.environment(), &error);
                self.report.warnings.push(finding);
                late = false;
            }
        }
        if delete && records && !late {
            self.delete_run_ref();
        }
        if release {
            if let Err(error) = lease::release(base, &self.held, self.landed) {
                let finding = store_error(self.environment(), &error);
                self.report.warnings.push(finding);
            }
            if self.reads_late_holds() {
                self.late_holds();
            }
        }
        if delete && records && late {
            self.delete_run_ref();
        }
        if self.signalled && records {
            // The signals sent to this run are consumed with it.
            let _ = base
                .store
                .delete_signals(self.location(), self.environment(), &self.run);
        }
    }

    /// Delete this run's run ref (and its signal ref).
    pub(super) fn delete_run_ref(&mut self) {
        let base = self.context().base;
        if let Err(error) = base
            .store
            .delete_run(self.location(), self.environment(), &self.run, None)
        {
            let finding = store_error(self.environment(), &error);
            self.report.warnings.push(finding);
        }
    }

    /// Whether the run reads its signals again after it released its lease:
    /// a run that executes, other than a `--local` run, whose signals live
    /// with the remote lease, which a remote run or `nyl hold` acts on.
    pub(super) fn reads_late_holds(&self) -> bool {
        let request = self.session.request;
        request.mode.executes() && request.local.is_none()
    }

    /// Apply the holds sent to this run that it did not read before it
    /// released its lease (Q28).
    ///
    /// `nyl hold` reports a hold delivered only while the run still holds
    /// the environment after the signal is pushed. The run reads here once
    /// it holds nothing (its lease released and its run ref finished or
    /// kept as finished) and before its run ref and signal ref go, so every
    /// hold reported delivered is applied by the run during its work or
    /// read here; a later one finds the run gone and `nyl hold` applies it
    /// directly. Each goes through `nyl hold`'s own path, as requested by
    /// the signal's sender: it takes the lease (waiting up to the lease
    /// grace for a `nyl hold` applying the same hold directly), or delivers
    /// the hold to a run that took the lease since. A hold the unit already
    /// has writes nothing.
    pub(super) fn late_holds(&mut self) {
        let request = self.session.request;
        let base = self.context().base;
        let environment = self.environment().clone();
        let received = crate::shell::signal::received(base, self.location(), &environment, &self.run);
        if !received.is_empty() {
            self.signalled = true;
        }
        for signal in received {
            if signal.action != nyl_core::orchestration::state::SignalAction::Hold
                || !self.seen_signals.insert((signal.unit.clone(), signal.at))
            {
                continue;
            }
            let report = crate::shell::lifecycle::hold_signalled(
                base,
                &environment,
                self.location(),
                &signal,
                Some(base.settings.lease_grace),
                &request.cancellation,
            );
            // The hold's own commit is not this run's transition: the report
            // shows the unit held, and a refusal as a warning.
            if report.outcome == crate::report::Outcome::Refused {
                self.report.warnings.extend(report.errors.iter().cloned());
            } else if !report.commits.is_empty() {
                if let Some(document) = base
                    .store
                    .snapshot(self.location())
                    .ok()
                    .and_then(|snapshot| snapshot.desired.get(&signal.unit).cloned())
                {
                    let entry = teardown::held_report(&environment, &signal.unit, &document, false);
                    self.report.units.insert(signal.unit.clone(), entry);
                }
            }
            self.report.warnings.extend(report.warnings.iter().cloned());
        }
    }
}

/// The takeover state of one reconcile: what it imported, marked, and handled.
struct Takeover {
    /// Whether there is anything to take over.
    active: bool,
    /// Units with a desired document the run does not resolve (adopted
    /// units no longer selected, and leaving units), and fenced names with
    /// their stored, deleting incarnation: a leftover run's touches of them
    /// (an interrupted teardown) import against that incarnation.
    unresolved: BTreeMap<UnitName, DesiredUnit>,
    handled: BTreeSet<(RunId, UnitName)>,
    imported: BTreeSet<UnitName>,
    /// Units the takeover marked uncertain and units the run recovered.
    recovered: BTreeSet<UnitName>,
}

impl Takeover {
    fn new(
        leftovers: &Leftovers<'_>,
        overlay: &EnvironmentSnapshot,
        units: &BTreeMap<UnitName, DesiredUnit>,
        fenced: &BTreeSet<UnitName>,
    ) -> Self {
        Self {
            active: !leftovers.runs.is_empty() || leftovers.replaced.is_some(),
            unresolved: overlay
                .desired
                .iter()
                .filter(|(name, _)| !units.contains_key(*name) || fenced.contains(*name))
                .map(|(name, unit)| (name.clone(), unit.clone()))
                .collect(),
            handled: BTreeSet::new(),
            imported: BTreeSet::new(),
            recovered: BTreeSet::new(),
        }
    }

    /// Overlay an import on the run's evidence; whether it changed any
    /// observed document. An imported receipt brings the attestations and
    /// observed values its checkpoint carried, which replace those of the
    /// receipt it replaces, as a unit's own execution's do.
    #[allow(clippy::too_many_arguments)] // The import and every kind of evidence it overlays.
    fn apply(
        &mut self,
        import: takeover::Import,
        observed: &mut BTreeMap<UnitName, ObservedUnit>,
        artifacts: &mut BTreeMap<UnitName, BTreeMap<String, ArtifactDocument>>,
        attestations: &mut BTreeMap<UnitName, BTreeMap<String, Attestation>>,
        observations: &mut BTreeMap<UnitName, ObservationRecord>,
        produced: &mut BTreeSet<UnitName>,
        report: &mut EnvironmentRunReport,
    ) -> bool {
        let changed = !import.observed.is_empty();
        observed.extend(import.observed);
        for (name, set) in import.artifacts {
            if set.is_empty() {
                artifacts.remove(&name);
            } else {
                artifacts.insert(name.clone(), set);
            }
            // Its receipt reaches state with this run's commit.
            produced.insert(name);
        }
        for (name, set) in import.attestations {
            if set.is_empty() {
                attestations.remove(&name);
            } else {
                attestations.insert(name, set);
            }
        }
        observations.extend(import.observations);
        self.imported.extend(import.imported);
        self.recovered.extend(import.recovered);
        self.handled.extend(import.handled);
        report.warnings.extend(import.warnings);
        changed
    }
}

/// The result of a unit whose current receipt this run imported.
fn imported_result(taking: &Takeover, unit: &DesiredUnit, observed: Option<&ObservedUnit>) -> Option<UnitResult> {
    if !taking.imported.contains(&unit.unit.name) || !receipt_is_current(unit, observed) {
        return None;
    }
    let receipt = observed?.receipt.as_ref()?;
    Some(UnitResult::Imported {
        execution_key: receipt.execution_key.clone(),
        run: receipt.run.clone(),
    })
}

/// The approvals a `--local` run records for the units of `batch`
/// (`rules::selection::local_approvals`).
fn local_approvals(
    session: &Session<'_, '_>,
    resolved: &Resolved,
    batch: &[UnitName],
) -> BTreeMap<UnitName, ApprovalRecord> {
    let mut records = session
        .request
        .local
        .as_ref()
        .map(|local| {
            crate::rules::selection::local_approvals(
                &local.approve,
                session.context.commit_identity,
                session.context.drivers,
                batch.iter().map(|name| &resolved.units[name]),
            )
        })
        .unwrap_or_default();
    records.extend(
        session
            .approvals(&resolved.units)
            .into_iter()
            .filter(|(name, _)| batch.contains(name)),
    );
    records
}

/// The result of a unit this run did not execute.
fn unexecuted_result(
    unit: &DesiredUnit,
    observed: Option<&ObservedUnit>,
    skipped: Option<&Skipped>,
    errors: Option<&Vec<Finding>>,
) -> UnitResult {
    if let Some(error) = errors.and_then(|errors| errors.first()) {
        return UnitResult::Blocked {
            reason: error.message.clone(),
        };
    }
    // A current unit that drift repair or `--reapply` would re-run but
    // this run does not ("Drift").
    match skipped {
        Some(Skipped::Drifted) => return UnitResult::Drifted,
        Some(Skipped::RepairApproval | Skipped::ManualApproval) => return UnitResult::AwaitingApproval,
        _ => {}
    }
    if receipt_is_current(unit, observed) {
        return UnitResult::Current;
    }
    if let Readiness::Blocked { reasons } = &unit.readiness {
        return UnitResult::Blocked {
            reason: reasons
                .iter()
                .map(BlockedReason::message)
                .collect::<Vec<_>>()
                .join("; "),
        };
    }
    let condition = observed.and_then(|observed| observed.condition.as_ref());
    match (skipped, condition) {
        (Some(Skipped::Uncertain), Some(Condition::Uncertain { reason, .. })) => {
            UnitResult::Uncertain { reason: reason.clone() }
        }
        (Some(Skipped::FailedNonRetryable), Some(Condition::Failed { category, .. })) => UnitResult::Failed {
            category: *category,
            retryable: false,
        },
        (Some(Skipped::LocalApproval), _) => UnitResult::AwaitingApproval,
        // A run that selects nothing, such as a recover import, reports a
        // unit's condition as it is.
        (None, Some(Condition::Uncertain { reason, .. })) => UnitResult::Uncertain { reason: reason.clone() },
        (
            None,
            Some(Condition::Failed {
                category, retryable, ..
            }),
        ) => UnitResult::Failed {
            category: *category,
            retryable: *retryable,
        },
        _ if !matches!(unit.lifecycle, Lifecycle::Active) => UnitResult::Blocked {
            reason: "its lifecycle is not active".to_owned(),
        },
        _ => UnitResult::Blocked {
            reason: "it cites receipts that are no longer current".to_owned(),
        },
    }
}
