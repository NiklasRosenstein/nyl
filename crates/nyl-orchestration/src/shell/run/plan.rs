//! Read-only orchestration planning (`nyl plan`) over an environment snapshot.

use super::{
    adopt_tombstones, blocked_report, condition_message, drift, execution_credentials, hold_pending,
    instance_allows_teardown, kind_change_warning, leaving_warning, project_path, receipt_state, receipt_warnings,
    same_incarnation, select, selection_view, store_error, teardown, unit_state, unit_timeout, BTreeMap, BTreeSet,
    BlockedBy, Candidates, Code, CommitId, DesiredUnit, DriverOperation, EnvironmentRunReport, EnvironmentSnapshot,
    Evidence, ExecutionContext, Finding, Lifecycle, LifecycleOutcome, ObservedUnit, Readiness, RunMode, Session,
    Skipped, Supported, TeardownOptions, TeardownTarget, UnitAddress, UnitName, UnitReport, UnitState,
};

// ---------------------------------------------------------------------------
// plan

#[allow(clippy::too_many_lines)] // The plan's steps in order: snapshot, resolve, units, held units, the leaving section.
pub(super) fn plan_into(session: &Session<'_, '_>, report: &mut EnvironmentRunReport) {
    let context = session.context;
    let request = session.request;
    let environment = session.environment();
    let snapshot = match context.base.store.snapshot(&request.location) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            report.errors.push(store_error(environment, &error));
            return;
        }
    };
    match super::super::local::check_record(
        context.base.store,
        snapshot.record.as_ref(),
        environment,
        &request.location,
    ) {
        Ok(()) => {}
        // A plan of an environment without state shows what its first run does.
        Err(finding) if finding.code == Code::StateMissing => report.warnings.push(finding),
        Err(finding) => {
            report.errors.push(finding);
            return;
        }
    }
    if let RunMode::Teardown { target } = &request.mode {
        plan_teardown(session, report, &snapshot, target);
        return;
    }
    let prepared = match session.prepare(&snapshot) {
        Ok(prepared) => prepared,
        Err(findings) => {
            report.errors.extend(findings);
            return;
        }
    };
    report.order_units(prepared.order.iter().cloned());
    report.source_commit = Some(prepared.source_commit.clone());
    report.leaving.clone_from(&prepared.desired.leaving);
    if !report.leaving.is_empty() {
        report.warnings.push(leaving_warning(environment, &report.leaving));
    }
    let produced = BTreeSet::new();
    let held_view: BTreeMap<UnitName, DesiredUnit> = prepared
        .desired
        .held
        .iter()
        .map(|(name, held)| (name.clone(), held.stored.clone()))
        .collect();
    // Returning tombstones whose key is unchanged are current at once.
    let mut observed = snapshot.observed.clone();
    let mut adoptions = BTreeSet::new();
    let resolved = loop {
        let resolved = session.resolve(
            &prepared,
            &Evidence {
                observed: &observed,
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
        if !adopt_tombstones(&prepared, &resolved, &mut adoptions, &mut observed) {
            break resolved;
        }
    };
    report.errors.extend(resolved.errors.values().flatten().cloned());
    report.warnings.extend(crate::rules::teardown::readiness_warnings(
        context.drivers,
        resolved.units.values(),
    ));
    let attempted = BTreeSet::new();
    let selectable = selection_view(&resolved, &held_view);
    let candidates = Candidates {
        desired: &selectable,
        observed: &observed,
        drivers: context.drivers,
        named: None,
        attempted: &attempted,
        local: request.local.as_ref().map(|local| &local.approve),
        approvals: None,
        drift: &snapshot.drift,
        drift_repair: drift::drift_repair(&prepared.rendered.environment),
        // `nyl plan` has no `--reapply`.
        reapply: &BTreeSet::new(),
    };
    let (ready, skipped) = select(&candidates);
    // `drifted` is a unit state in plans too: the drifted units selection
    // would repair, and those that await an approval or a forced run.
    let drifted: BTreeSet<UnitName> = drift::repairs(&candidates, &ready)
        .into_iter()
        .filter(|(_, repair)| *repair == drift::Repair::Drift)
        .map(|(name, _)| name)
        .chain(
            skipped
                .iter()
                .filter(|(_, skip)| matches!(skip, Skipped::Drifted | Skipped::RepairApproval))
                .map(|(name, _)| name.clone()),
        )
        .collect();
    let ready: BTreeSet<UnitName> = ready.into_iter().collect();
    for (name, unit) in &resolved.units {
        let current = observed.get(name);
        let mut entry = UnitReport::new(unit.unit.kind.clone());
        entry.receipt = Some(receipt_state(Some(unit), current));
        entry.last_run = current.and_then(ObservedUnit::last_run).cloned();
        entry.message = condition_message(unit, current);
        (entry.blocked_by, entry.warnings) = blocked_report(environment, unit);
        // What the driver warned about when it executed, until it executes again.
        entry.warnings.extend(receipt_warnings(current));
        entry.state = Some(if skipped.get(name) == Some(&Skipped::ManualApproval) {
            UnitState::AwaitingApproval
        } else if drifted.contains(name) {
            UnitState::Drifted
        } else if ready.contains(name) {
            UnitState::Ready
        } else if matches!(unit.readiness, Readiness::Blocked { .. }) || unit.execution_key.is_none() {
            UnitState::Blocked
        } else {
            unit_state(unit, same_incarnation(unit, current), false)
        });
        if request.units.as_ref().is_some_and(|named| !named.contains(name)) {
            if entry.changes_evidence() {
                report.unreported_changes.insert(name.clone());
            }
            continue;
        }
        if ready.contains(name) || entry.state == Some(UnitState::AwaitingApproval) {
            if let Some(commit) = resolved.commits.get(name) {
                plan_unit(
                    session,
                    &prepared.rendered.project_dir,
                    unit,
                    commit,
                    current,
                    &mut entry,
                );
            }
        }
        report.units.insert(name.clone(), entry);
    }
    for (name, held) in &prepared.desired.held {
        if request.units.as_ref().is_some_and(|named| !named.contains(name)) {
            continue;
        }
        let pending = hold_pending(held, &prepared.source_commit, resolved.shadow.get(name));
        let mut stored = held.stored.clone();
        if let Lifecycle::Held { hold, .. } = &mut stored.lifecycle {
            hold.pending = pending;
        }
        let mut entry = teardown::held_report(environment, name, &stored, false);
        entry.result = None;
        entry.state = Some(UnitState::Held);
        report.units.insert(name.clone(), entry);
    }

    // The leaving section: what a reconcile with the same flags would do to
    // the units leaving the ownership set and the deleting ones.
    if request.units.is_some() {
        return;
    }
    let mut life = teardown::Life::new(&snapshot.desired);
    let mut artifacts = snapshot.artifacts.clone();
    for (name, write) in &prepared.desired.lifecycle {
        match (&write.desired, prepared.desired.units.contains_key(name)) {
            (Some(desired), true) if !prepared.desired.fenced.contains(name) => {
                life.desired.insert(name.clone(), desired.clone());
            }
            _ => life.apply(name, write.clone(), &mut observed, &mut artifacts),
        }
        if write.outcome == LifecycleOutcome::KindChange {
            let warning = kind_change_warning(
                environment,
                name,
                &snapshot.desired[name],
                &prepared.desired.units[name],
            );
            report.warnings.push(warning);
        }
    }
    for name in &prepared.desired.fenced {
        if matches!(
            snapshot.desired.get(name).map(|stored| &stored.lifecycle),
            Some(Lifecycle::Retained { .. })
        ) {
            life.releases.insert(name.clone());
        }
    }
    let options = TeardownOptions {
        approvals: Some(&request.approvals),
        allow_teardown: request.lifecycle.allow_teardown || instance_allows_teardown(&prepared.rendered),
        allow_dependents: request.lifecycle.allow_dependents,
        allow_incomplete: request.lifecycle.allow_incomplete,
        named: None,
        explicit: false,
    };
    plan_leaving(
        session,
        report,
        &prepared.rendered.project_dir,
        &mut life,
        &observed,
        options,
        None,
    );
}

/// `nyl plan --teardown`: what `nyl teardown` would remove, from the
/// stored documents only.
fn plan_teardown(
    session: &Session<'_, '_>,
    report: &mut EnvironmentRunReport,
    snapshot: &EnvironmentSnapshot,
    target: &TeardownTarget,
) {
    let context = session.context;
    let request = session.request;
    let source = match &request.source_override {
        Some(revision) => match session.resolve_revision(revision) {
            Ok(commit) => Some(commit),
            Err(finding) => {
                report.errors.push(finding);
                return;
            }
        },
        None => None,
    };
    let ownership: BTreeSet<UnitName> = snapshot
        .environment
        .as_ref()
        .map(|record| record.ownership.keys().cloned().collect())
        .unwrap_or_default();
    let mut life = teardown::Life::new(&snapshot.desired);
    life.carry_decommission_holds(&ownership);
    let mut observed = snapshot.observed.clone();
    let mut artifacts = snapshot.artifacts.clone();
    let now = context.base.clock.now();
    if let Err(findings) = teardown::mark_teardowns(
        context,
        request,
        &mut life,
        target,
        &ownership,
        now,
        &mut observed,
        &mut artifacts,
    ) {
        report.errors.extend(findings);
        return;
    }
    let named = match target {
        TeardownTarget::Units(names) => Some(names.clone()),
        TeardownTarget::All => None,
    };
    let options = TeardownOptions {
        approvals: Some(&request.approvals),
        allow_teardown: true,
        allow_dependents: request.lifecycle.allow_dependents,
        allow_incomplete: request.lifecycle.allow_incomplete,
        named: named.as_ref(),
        explicit: true,
    };
    for (name, mut entry) in std::mem::take(&mut life.results) {
        entry.state = Some(UnitState::Held);
        entry.result = None;
        report.units.insert(name, entry);
    }
    plan_leaving(
        session,
        report,
        &request.entry_project_dir,
        &mut life,
        &observed,
        options,
        source.as_ref(),
    );
}

/// Report what the leaving waves would do: destroy plans of the teardowns
/// that would start, the retentions and releases, and why the others wait.
#[allow(clippy::too_many_lines)] // Readiness, the plan, then one entry per ready, pending, and retained unit.
fn plan_leaving(
    session: &Session<'_, '_>,
    report: &mut EnvironmentRunReport,
    project_dir: &str,
    life: &mut teardown::Life,
    observed: &BTreeMap<UnitName, ObservedUnit>,
    options: TeardownOptions<'_>,
    source: Option<&CommitId>,
) {
    let context = session.context;
    let environment = session.environment();
    let mut readiness = BTreeMap::new();
    let mut readiness_state = BTreeMap::new();
    for (name, unit) in &life.desired {
        let teardown_unit = matches!(&unit.lifecycle, Lifecycle::Deleting { deletion }
            if deletion.intent == nyl_core::orchestration::state::DeletionIntent::Teardown);
        if !teardown_unit {
            continue;
        }
        if let Some(preflight) = teardown::readiness(context.drivers, unit) {
            let blocking = &preflight.blocking;
            readiness_state.insert(
                name.clone(),
                if blocking.is_empty() {
                    crate::run_report::TeardownReadiness::Ready
                } else {
                    crate::run_report::TeardownReadiness::Incomplete {
                        reasons: blocking
                            .iter()
                            .map(|finding| format!("{}: {}", finding.code, finding.message))
                            .collect(),
                        blocking: blocking.clone(),
                    }
                },
            );
            if !blocking.is_empty() {
                readiness.insert(name.clone(), preflight);
            }
        }
    }
    let attempted = BTreeSet::new();
    let waiting = BTreeSet::new();
    let leaves = crate::rules::teardown::leaves(&life.desired, &life.releases, options);
    let external = session.external_dependents(&life.desired, leaves);
    let mut plan = crate::rules::teardown::plan(&crate::rules::teardown::TeardownInputs {
        external_dependents: external.as_ref().unwrap_or(&BTreeMap::new()),
        environment,
        desired: &life.desired,
        observed,
        drivers: context.drivers,
        options,
        attempted: &attempted,
        waiting: &waiting,
        readiness: &readiness,
        drops: &life.releases,
    });
    if let Err(finding) = external {
        report.errors.push(finding);
        plan.ready.clear();
        plan.wave.clear();
    }
    for name in &plan.ready {
        let unit = &life.desired[name];
        let mut entry = UnitReport::new(unit.unit.kind.clone());
        entry.state = Some(unit_state(unit, same_incarnation(unit, observed.get(name)), false));
        entry.teardown_readiness = readiness_state.get(name).cloned();
        let retains = life.releases.contains(name)
            || matches!(&unit.lifecycle, Lifecycle::Deleting { deletion }
                if deletion.intent == nyl_core::orchestration::state::DeletionIntent::Retain);
        if retains {
            let retained = !life.releases.contains(name)
                && crate::rules::desired::declares_retain(unit)
                && !matches!(&unit.lifecycle, Lifecycle::Deleting { deletion }
                    if deletion.reason == nyl_core::orchestration::state::DeletionReason::KindChange);
            entry.summary = Some(if retained {
                "would be retained: its resources stay, and its state becomes a tombstone".to_owned()
            } else {
                "would be released: its resources stay in place, and its state is removed".to_owned()
            });
        } else if let Some(commit) = source.or(unit.source_revision.as_ref()) {
            plan_unit(
                session,
                project_dir,
                unit,
                commit,
                same_incarnation(unit, observed.get(name)),
                &mut entry,
            );
        }
        if let Some(tombstones) = plan.overrides.get(name) {
            entry.warnings.push(Finding::new(
                Code::TeardownHasDependents,
                format!(
                    "unit {name} is cited by the retained tombstones {}; --allow-dependents tears it down anyway",
                    tombstones.iter().map(UnitName::as_str).collect::<Vec<_>>().join(", ")
                ),
                "check that the tombstones' resources no longer need it",
            ));
        }
        if let Some(units) = plan.external_overrides.get(name) {
            entry.warnings.push(Finding::new(
                Code::TeardownHasDependents,
                format!(
                    "unit {name} is referenced by {}; --allow-dependents tears it down anyway",
                    units.join(", ")
                ),
                "check that those consumers no longer need it",
            ));
        }
        report.units.insert(name.clone(), entry);
    }
    for (name, pending) in &plan.pending {
        if matches!(
            pending,
            crate::rules::teardown::Pending::NotNamed | crate::rules::teardown::Pending::Held
        ) || report
            .units
            .get(name)
            .is_some_and(|entry| entry.state == Some(UnitState::Held))
        {
            continue;
        }
        let unit = &life.desired[name];
        let mut entry = UnitReport::new(unit.unit.kind.clone());
        entry.state = Some(unit_state(unit, same_incarnation(unit, observed.get(name)), false));
        entry.teardown_readiness = readiness_state.get(name).cloned();
        // What `--allow-teardown` would destroy.
        if matches!(
            pending,
            crate::rules::teardown::Pending::NeedsAllowTeardown | crate::rules::teardown::Pending::AwaitingApproval
        ) {
            if let Some(commit) = source.or(unit.source_revision.as_ref()) {
                plan_unit(
                    session,
                    project_dir,
                    unit,
                    commit,
                    same_incarnation(unit, observed.get(name)),
                    &mut entry,
                );
            }
        }
        entry
            .warnings
            .extend(crate::rules::teardown::finding(environment, name, pending));
        if let crate::rules::teardown::Pending::Readiness { findings } = pending {
            entry.warnings.extend(findings.iter().cloned());
        }
        report.units.insert(name.clone(), entry);
    }
    // Retained tombstones that stay.
    for (name, unit) in &life.desired {
        if matches!(unit.lifecycle, Lifecycle::Retained { .. }) && !report.units.contains_key(name) {
            let mut entry = UnitReport::new(unit.unit.kind.clone());
            entry.state = Some(UnitState::Retained);
            report.units.insert(name.clone(), entry);
        }
    }
}

/// Ask a unit's driver for its plan, in a worktree of its own: a ready
/// unit's changes, or a deleting unit's destroy plan.
fn plan_unit(
    session: &Session<'_, '_>,
    project_dir: &str,
    unit: &DesiredUnit,
    commit: &CommitId,
    observed: Option<&ObservedUnit>,
    entry: &mut UnitReport,
) {
    let context = session.context;
    let name = &unit.unit.name;
    let Some(driver) = context.drivers.get(&unit.unit.api_version, &unit.unit.kind) else {
        return;
    };
    let directory = session.execution_directory(name);
    let temp_dir = directory.join("tmp");
    // Planning is sequential, so it always uses the first slot.
    let spec = unit.resolved_spec.as_ref().unwrap_or(&unit.spec);
    let (worktree, source_roots) = match session.slots.checkout_unit(
        context.sources,
        0,
        commit,
        unit.source_revision.as_ref(),
        driver,
        spec,
        project_dir,
    ) {
        Ok(roots) => roots,
        Err(message) => {
            entry.plan_error = Some(message);
            return;
        }
    };
    if let Err(error) = std::fs::create_dir_all(&temp_dir) {
        entry.plan_error = Some(format!("cannot create {}: {error}", temp_dir.display()));
        return;
    }
    let (env, secrets) = match execution_credentials(context, driver, &unit.spec) {
        Ok(env) => env,
        Err(message) => {
            entry.plan_error = Some(message);
            let _ = std::fs::remove_dir_all(&directory);
            return;
        }
    };
    let now = context.base.clock.now();
    let budget = crate::shell::tools::DeadlineRunner {
        tools: context.tools,
        clock: context.base.clock,
        deadline: unit_timeout(context.drivers, unit).after(now),
    };
    let execution = ExecutionContext {
        instances: context.instances,
        clock: context.base.clock,
        secrets,
        interactive: false,
        artifacts: BTreeMap::new(),
        source_roots,
        unit: UnitAddress::new(session.environment().clone(), name.clone()),
        operation: DriverOperation::Plan,
        project_dir: project_path(&worktree, project_dir),
        worktree,
        temp_dir,
        env,
        approved_digest: None,
        deadline: unit_timeout(context.drivers, unit).after(now),
        now,
        observed,
        tools: &budget,
        commit_identity: context.commit_identity,
        cache_dir: session.context.cache_dir(),
        teardown_wait: None,
        incarnations: &session.incarnations,
        dirty_source: false,
    };
    match driver.plan(&execution, unit) {
        Ok(Supported::Supported(plan)) => {
            entry.changes = Some(plan.changes);
            entry.summary = Some(plan.summary);
            entry.change_digest = plan.change_digest;
            entry
                .blocked_by
                .extend(plan.blocked_by.into_iter().map(|pointer| BlockedBy {
                    pointer,
                    environment: None,
                    unit: None,
                    reason: "needed-to-plan".to_owned(),
                    attestation: None,
                    observation: None,
                }));
        }
        Ok(Supported::Unsupported) => {
            entry.summary = Some(format!("kind {} cannot plan; reconcile executes it", unit.unit.kind));
        }
        Err(error) => entry.plan_error = Some(error.to_string()),
    }
    let _ = std::fs::remove_dir_all(&directory);
}
