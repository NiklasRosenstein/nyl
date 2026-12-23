//! `nyl recover` and `nyl detect-drift` in-process, in the scenario test world
//! with the walkthroughs' shared project: Git state in `project.git`, the
//! fake kinds standing in for the OpenTofu, image, and publication units,
//! and a fault injector to crash a run where a test needs a dead run.

use crate::scenario;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use nyl_cli::orchestration::run::{CommandOutcome, Wiring};
use nyl_core::orchestration::codes::Code;
use nyl_core::orchestration::driver::{
    Capabilities, DriftDetection, Driver, DriverOperation, DriverResult, ExecStatus, ExecutionContext, Inspection,
    KeyInputs, LocalPathField, Outcome, OwnershipScope, PlanReport, RecoveryPolicies, ResolutionContext, Supported,
};
use nyl_core::orchestration::ids::{EnvironmentName, RunId};
use nyl_core::orchestration::ports::{Checkpoint, Clock as _, Transition, TransitionChanges};
use nyl_core::orchestration::state::{
    ArtifactDocument, Condition, DesiredUnit, FailureCategory, Lease, LeaseKind, ObservedUnit, Operation, Receipt, Run,
    RunKind, StateV1,
};
use nyl_core::orchestration::time::{Duration, Timestamp};
use nyl_orchestration::fault::{FaultAction, FaultInjector, FaultPoint, NoFaults};
use nyl_orchestration::run_report::EnvironmentRunReport;
use nyl_orchestration::shell::check;
use nyl_orchestration::shell::run::Cancellation;
use nyl_orchestration::shell::Settings;
use nyl_orchestration::testing::FakeClock;
use nyl_units::fake::{FakeImage, FakeInfra, FakePublication, Scripted};
use nyl_units::process::ProcessRunner;
use scenario::runner::{invoke_in, FaultSlot, AUTHOR};
use scenario::shell::{self, dev, shared_project, unit};
use scenario::world::{git, git_output, lease};
use serde_json::Value;

const OBSERVED: &str = "refs/heads/nyl/dev/observed";
const DESIRED: &str = "refs/heads/nyl/dev/desired";

/// One test world: the shared project, a Git state store to stage state
/// with, a clock tests advance, and the fake kinds.
struct Harness {
    shell: shell::Harness,
}

impl std::ops::Deref for Harness {
    type Target = shell::Harness;

    fn deref(&self) -> &shell::Harness {
        &self.shell
    }
}

impl std::ops::DerefMut for Harness {
    fn deref_mut(&mut self) -> &mut shell::Harness {
        &mut self.shell
    }
}

impl Harness {
    fn new() -> Self {
        Self {
            shell: shell::Harness::new(&shared_project(), true),
        }
    }

    /// `nyl <args>` in-process in a fresh clone of `main`, with `faults`.
    fn invoke_with(&self, args: &[&str], faults: &dyn FaultInjector) -> CommandOutcome {
        self.invoke_in(args, "", faults)
    }

    /// `nyl <args>` in-process in `directory` of a fresh clone of `main`.
    fn invoke_in(&self, args: &[&str], directory: &str, faults: &dyn FaultInjector) -> CommandOutcome {
        let tools = ProcessRunner::new();
        let wiring = Wiring {
            clock: self.clock.clone(),
            ids: &self.ids,
            drivers: &self.drivers,
            tools: &tools,
            faults,
            runner: "test-runner".to_owned(),
            author: Some(AUTHOR.parse().unwrap()),
            process_env: self.process_env.clone(),
            cancellation: Cancellation::default(),
            prompt: None,
            progress: None,
        };
        let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        invoke_in(&self.world, &wiring, &args, "main", directory).unwrap()
    }

    fn invoke(&self, args: &[&str]) -> CommandOutcome {
        self.invoke_with(args, &NoFaults)
    }

    fn init(&self) {
        let outcome = self.invoke(&["state", "init", "-e", "dev"]);
        assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
    }

    fn reconcile(&self, args: &[&str]) -> CommandOutcome {
        let mut argv = vec!["reconcile", "-e", "dev", "-o", "json"];
        argv.extend_from_slice(args);
        self.invoke(&argv)
    }

    fn tip(&self, reference: &str) -> String {
        git_output(&self.world.bare(), &["rev-parse", reference])
    }

    fn message(&self, reference: &str) -> String {
        git_output(&self.world.bare(), &["log", "-1", "--format=%B", reference])
    }

    /// The coordination refs of `dev` beneath `kind`, such as `runs`.
    fn coordination_refs(&self, kind: &str) -> String {
        git_output(
            &self.world.bare(),
            &["for-each-ref", "--format=%(refname)", &format!("refs/nyl/dev/{kind}/")],
        )
    }

    fn show(&self, reference: &str, path: &str) -> String {
        git_output(&self.world.bare(), &["show", &format!("{reference}:{path}")])
    }
}

fn unit_field<'a>(report: &'a Value, name: &str, field: &str) -> &'a Value {
    &report["environments"][0]["units"][name][field]
}

/// `recover --retry` clears a non-retryable failure in one observed commit
/// that records who asked and why, never executes, and the next reconcile
/// executes the unit and its dependent.
#[test]
fn test_recover_retry_writes_one_observed_commit_and_the_next_reconcile_executes_the_unit() {
    let harness = Harness::new();
    harness.init();
    harness.script.push(
        unit("web-image"),
        DriverOperation::Reconcile,
        &Scripted::Failed {
            category: FailureCategory::ToolError,
            retryable: false,
        },
        1,
    );
    let failed = harness.reconcile(&[]);
    assert_eq!(failed.exit, 3, "{}", failed.stderr);
    let desired = harness.tip(DESIRED);
    let observed = harness.tip(OBSERVED);

    let outcome = harness.invoke(&[
        "recover",
        "-e",
        "dev",
        "--unit",
        "web-image",
        "--retry",
        "--reason",
        "the registry rejected nothing",
        "-o",
        "json",
    ]);
    assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
    assert_eq!(outcome.report["outcome"], "done");
    assert_eq!(outcome.report["details"]["condition"]["state"], "failed");
    assert_eq!(harness.tip(DESIRED), desired, "recover writes only observed state");
    assert_eq!(
        git_output(
            &harness.world.bare(),
            &["rev-list", "--count", &format!("{observed}..{OBSERVED}")]
        ),
        "1"
    );
    let message = harness.message(OBSERVED);
    for expected in [
        "nyl: recover dev (web-image: retry)",
        "web-image: {\"action\":\"retry\"}",
        "recovered: [web-image]",
        "Nyl-Operation: recover",
        &format!("Nyl-Requested-By: {AUTHOR}"),
        "Nyl-Reason: the registry rejected nothing",
    ] {
        assert!(message.contains(expected), "{expected:?} missing in\n{message}");
    }
    assert!(harness.coordination_refs("").is_empty(), "the lease is released");

    let again = harness.invoke(&["recover", "-e", "dev", "--unit", "web-image", "--retry", "-o", "json"]);
    assert_eq!(again.exit, 1);
    assert_eq!(again.report["errors"][0]["code"], "NYL-RECOVER-NOTHING");

    let next = harness.reconcile(&[]);
    assert_eq!(next.exit, 0, "{}", next.stderr);
    assert_eq!(unit_field(&next.report, "web-image", "result"), "executed");
    assert_eq!(unit_field(&next.report, "kubernetes", "result"), "executed");
}

/// `recover` takes the lease like every state-writing operation: while a
/// run holds it, recover exits 2 and writes nothing.
#[test]
fn test_recover_exits_2_while_another_run_holds_the_lease() {
    let harness = Harness::new();
    harness.init();
    let killed = harness.invoke_with(
        &["reconcile", "-e", "dev"],
        &FaultSlot::kill_once(FaultPoint::BeforePush, None),
    );
    assert_ne!(killed.exit, 0);
    let observed = harness.tip(OBSERVED);
    let outcome = harness.invoke(&["recover", "-e", "dev", "--unit", "network", "--retry", "-o", "json"]);
    assert_eq!(outcome.exit, 2, "{}", outcome.stderr);
    assert_eq!(outcome.report["errors"][0]["code"], "NYL-LEASE-HELD");
    assert_eq!(harness.tip(OBSERVED), observed);
}

/// A refused reconcile or detect-drift reports no run: none exists until the
/// lease is held, so neither the table nor the JSON names a run ID, and
/// the table shows the refusal instead of an empty unit list.
#[test]
fn test_a_refused_run_reports_no_run_and_no_empty_unit_list() {
    let harness = Harness::new();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);
    let now = harness.clock.now();
    let lease = Lease {
        api_version: StateV1,
        kind: LeaseKind,
        run: RunId::new("00000000-0000-7000-9000-0000000000fe").unwrap(),
        runner: "https://ci.example.com/runs/7".to_owned(),
        operation: Operation::Reconcile,
        units: Vec::new(),
        deadline: Duration::from_mins(30).after(now),
        taken_at: now,
        broken: None,
    };
    harness
        .store
        .take_lease(&harness.location, &dev(), &lease, None)
        .unwrap();
    for command in ["reconcile", "detect-drift"] {
        let json = harness.invoke(&[command, "-e", "dev", "-o", "json"]);
        assert_eq!(json.exit, 2, "{}", json.stderr);
        let environment = &json.report["environments"][0];
        assert_eq!(environment["errors"][0]["code"], "NYL-LEASE-HELD");
        assert!(
            environment.get("run").is_none_or(serde_json::Value::is_null),
            "{environment}"
        );

        let table = harness.invoke(&[command, "-e", "dev"]);
        assert_eq!(table.exit, 2, "{}", table.stderr);
        assert!(!table.stdout.contains("run: "), "{}", table.stdout);
        assert!(!table.stdout.contains("no units"), "{}", table.stdout);
    }
}

/// A dead run that crashed after an effect, before its checkpoint.
fn crash_after_effect(harness: &Harness) {
    harness.init();
    harness.script.push(
        unit("web-image"),
        DriverOperation::Reconcile,
        &Scripted::Failed {
            category: FailureCategory::ToolError,
            retryable: false,
        },
        1,
    );
    assert_eq!(harness.reconcile(&["--unit", "web-image"]).exit, 3);
    let killed = harness.invoke_with(
        &["reconcile", "-e", "dev", "--unit", "network"],
        &FaultSlot::kill_once(FaultPoint::AfterEffect, Some("network")),
    );
    assert_ne!(killed.exit, 0);
    assert!(
        !harness.coordination_refs("runs").is_empty(),
        "the dead run keeps its run ref"
    );
    // The dead run's lease and run deadline pass.
    harness.clock.advance(Duration::from_mins(180));
}

/// `recover` never consumes a dead run's ref: it is the only record of the
/// unit the run was executing when it died, which the next reconcile's
/// takeover marks uncertain. Recovering an unrelated unit keeps it.
#[test]
fn test_recover_keeps_the_run_ref_of_a_dead_run() {
    let harness = Harness::new();
    crash_after_effect(&harness);
    let runs = harness.coordination_refs("runs");
    let outcome = harness.invoke(&["recover", "-e", "dev", "--unit", "web-image", "--retry"]);
    assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
    assert_eq!(harness.coordination_refs("runs"), runs);
}

/// After `recover` on an unrelated unit, the next reconcile still takes
/// over the dead run: it consumes its run ref and recovers the unit that
/// run was executing instead of treating it as never started.
#[test]
fn test_reconcile_after_recover_takes_over_the_dead_run() {
    let harness = Harness::new();
    crash_after_effect(&harness);
    let outcome = harness.invoke(&["recover", "-e", "dev", "--unit", "web-image", "--retry"]);
    assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
    let next = harness.reconcile(&["--unit", "network"]);
    let result = unit_field(&next.report, "network", "result");
    assert!(
        result == "recovered" || result == "uncertain",
        "{result}: {}",
        next.stdout
    );
    assert!(harness.coordination_refs("runs").is_empty());
}

/// `--accept` adopts the receipt a late runner checkpointed for an
/// uncertain unit, shows the checkpoint as acceptable evidence first, and
/// deletes the evidence ref once no uncertain unit needs it.
#[test]
fn test_accept_adopts_a_late_checkpoint_and_deletes_its_evidence_ref() {
    let harness = Harness::new();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);

    // Stage what a takeover leaves: network uncertain, and the late run's
    // checkpoint of it on an evidence ref.
    let (store, location) = (harness.store.as_ref(), harness.location.clone());
    let snapshot = store.snapshot(&location).unwrap();
    let network = unit("network");
    let late = RunId::new("00000000-0000-7000-9000-0000000000ff").unwrap();
    let now = harness.clock.now();
    let lease = Lease {
        api_version: StateV1,
        kind: LeaseKind,
        run: RunId::new("00000000-0000-7000-9000-0000000000fe").unwrap(),
        runner: "staging".to_owned(),
        operation: Operation::Reconcile,
        units: Vec::new(),
        deadline: Duration::from_mins(30).after(now),
        taken_at: now,
        broken: None,
    };
    let version = store.take_lease(&location, &dev(), &lease, None).unwrap();
    let current = snapshot.observed[&network].clone();
    let uncertain = ObservedUnit {
        condition: Some(Condition::Uncertain {
            since: now,
            run: late.clone(),
            reason: "run lost its lease".to_owned(),
        }),
        ..current.clone()
    };
    let committed = store
        .commit(
            &location,
            &dev(),
            &snapshot.tips,
            &Transition {
                message: "nyl: reconcile dev (1 uncertain)\n\nNyl-Operation: reconcile\n".to_owned(),
                changes: TransitionChanges {
                    observed: BTreeMap::from([(network.clone(), Some(uncertain))]),
                    ..TransitionChanges::default()
                },
            },
            &version,
        )
        .unwrap();
    let mut late_receipt = current.receipt.clone().unwrap();
    late_receipt.run = late.clone();
    late_receipt.finished_at = now;
    let record = Run {
        api_version: StateV1,
        kind: RunKind,
        run: late.clone(),
        runner: "late-runner".to_owned(),
        operation: Operation::Reconcile,
        source_commit: None,
        read_desired: None,
        read_observed: None,
        deadline: now,
        units: Vec::new(),
        finished: true,
    };
    let checkpoint = Checkpoint::new(
        snapshot.desired[&network].clone(),
        ObservedUnit {
            receipt: Some(late_receipt),
            condition: None,
            ..current.clone()
        },
        BTreeMap::new(),
    );
    store.write_run(&location, &dev(), &record, Some(&checkpoint)).unwrap();
    store.retire_run(&location, &dev(), &late, None).unwrap();
    store
        .release_lease(&location, &dev(), &committed.lease_version)
        .unwrap();
    assert!(!harness.coordination_refs("evidence").is_empty());

    let unknown = harness.invoke(&[
        "recover", "-e", "dev", "--unit", "network", "--accept", "nope", "--reason", "r", "-o", "json",
    ]);
    assert_eq!(unknown.exit, 1);
    assert_eq!(unknown.report["errors"][0]["code"], "NYL-RECOVER-CHECKPOINT-MISSING");

    let outcome = harness.invoke(&[
        "recover",
        "-e",
        "dev",
        "--unit",
        "network",
        "--accept",
        late.as_str(),
        "--reason",
        "the runner finished after losing its lease",
        "-o",
        "json",
    ]);
    assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
    let evidence = &outcome.report["details"]["evidence"][0];
    assert_eq!(evidence["run"], late.as_str());
    assert_eq!(
        (evidence["result"].as_str(), evidence["acceptable"].as_bool()),
        (Some("receipt"), Some(true))
    );
    let observed = harness.show(OBSERVED, "observed/units/network.yaml");
    assert!(
        observed.contains(late.as_str()) && !observed.contains("uncertain"),
        "{observed}"
    );
    // The accepted receipt carries the desired document it was produced
    // for, which a later hold reverts to (Q16).
    let accepted: ObservedUnit = serde_saphyr::from_str(&observed).unwrap();
    assert_eq!(accepted.desired.as_deref(), Some(&snapshot.desired[&network]));
    assert!(harness
        .message(OBSERVED)
        .contains(&format!("\"action\":\"accept\",\"run\":\"{late}\"")));
    assert!(
        harness.coordination_refs("evidence").is_empty(),
        "the evidence ref is deleted"
    );
}

/// `detect-drift` records a drift record per checked unit in one observed
/// commit and releases the lease; units without a current receipt are
/// reported (exit 2). An unchanged second detect-drift writes nothing, a detect-drift
/// after every unit has a receipt exits 0, and a change outside Nyl is
/// recorded as drift (exit 3).
#[test]
fn test_detect_drift_records_once_and_reports_drift() {
    let harness = Harness::new();
    harness.init();
    harness.script.push(
        unit("web-image"),
        DriverOperation::Reconcile,
        &Scripted::Failed {
            category: FailureCategory::ToolError,
            retryable: true,
        },
        1,
    );
    assert_eq!(harness.reconcile(&[]).exit, 3);
    let reconciled = harness.tip(OBSERVED);

    let partial = harness.invoke(&["detect-drift", "-e", "dev", "-o", "json"]);
    assert_eq!(partial.exit, 2, "{}", partial.stderr);
    assert_eq!(unit_field(&partial.report, "network", "check"), "clean");
    assert_eq!(unit_field(&partial.report, "web-image", "check"), "no-receipt");
    assert_eq!(unit_field(&partial.report, "kubernetes", "check"), "no-receipt");
    assert!(partial.stderr.contains("NYL-DRIFT-NO-RECEIPT"), "{}", partial.stderr);
    let checked = harness.tip(OBSERVED);
    assert_eq!(
        git_output(
            &harness.world.bare(),
            &["rev-list", "--count", &format!("{reconciled}..{OBSERVED}")]
        ),
        "1"
    );
    let message = harness.message(OBSERVED);
    assert!(
        message.starts_with("nyl: detect-drift dev (2 clean, 2 no-receipt)"),
        "{message}"
    );
    assert!(message.contains("Nyl-Operation: detect-drift"), "{message}");
    assert!(!message.contains("Nyl-Requested-By"), "{message}");
    let drift = harness.show(OBSERVED, "observed/units/network/drift.yaml");
    assert!(
        drift.contains("kind: DriftRecord") && drift.contains("drift: clean"),
        "{drift}"
    );
    assert!(harness.coordination_refs("").is_empty(), "the lease is released");

    harness.clock.advance(Duration::from_mins(60));
    let again = harness.invoke(&["detect-drift", "-e", "dev"]);
    assert_eq!(again.exit, 2, "{}", again.stderr);
    assert_eq!(
        harness.tip(OBSERVED),
        checked,
        "an unchanged detect-drift writes nothing"
    );

    assert_eq!(harness.reconcile(&[]).exit, 0);
    let clean = harness.invoke(&["detect-drift", "-e", "dev", "-o", "json"]);
    assert_eq!(clean.exit, 0, "{}", clean.stderr);
    for name in ["network", "database", "web-image", "kubernetes"] {
        assert_eq!(unit_field(&clean.report, name, "check"), "clean", "{name}");
    }

    // Someone changes the network's state outside Nyl.
    let backend = harness.world.scenario_tmp().join("tofu/dev-network.tfstate");
    std::fs::write(&backend, r#"{"inputs": {"cidr": "10.1.0.0/16"}, "outputs": {}}"#).unwrap();
    let drifted = harness.invoke(&["detect-drift", "-e", "dev", "--unit", "network", "-o", "json"]);
    assert_eq!(drifted.exit, 3, "{}", drifted.stderr);
    assert_eq!(unit_field(&drifted.report, "network", "check"), "drifted");
    assert_eq!(drifted.report["environments"][0]["units"].as_object().unwrap().len(), 1);
    assert!(drifted.stderr.contains("NYL-DRIFT-DETECTED"), "{}", drifted.stderr);
    assert!(harness
        .show(OBSERVED, "observed/units/network/drift.yaml")
        .contains("drift: drifted"));
}

/// Catches a check dropping what a driver said went wrong: a coded driver
/// error of `detect-drift` keeps the driver's code, detail, and fix in its
/// finding, as in a run, instead of becoming `NYL-DRIVER-ERROR` with the
/// code in its message.
#[test]
fn test_a_coded_driver_error_of_detect_drift_keeps_its_code_and_fix() {
    let harness = Harness::new();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);
    harness.script.push(
        unit("network"),
        DriverOperation::DetectDrift,
        &Scripted::CodedError {
            code: Code::UnitAccessUndeclared,
            detail: "endpoint-missing".to_owned(),
            fix: "declare the endpoint".to_owned(),
        },
        1,
    );
    let checked = harness.invoke(&["detect-drift", "-e", "dev", "--unit", "network", "-o", "json"]);
    assert_eq!(checked.exit, 1, "{}", checked.stderr);
    let errors = checked.report["environments"][0]["errors"].as_array().expect("errors");
    let [finding] = errors.as_slice() else {
        panic!("one finding in {errors:?}");
    };
    assert_eq!(finding["code"], "NYL-UNIT-ACCESS-UNDECLARED", "{finding}");
    assert_eq!(finding["detail"], "endpoint-missing", "{finding}");
    assert_eq!(finding["fix"], "declare the endpoint", "{finding}");
    assert_eq!(
        finding["message"], "unit network: scripted coded detect-drift error",
        "{finding}"
    );
}

/// What one `detect-drift` call of a [`Recording`] driver saw.
#[derive(Debug, Clone)]
struct Seen {
    unit: String,
    now: Timestamp,
    deadline: Timestamp,
    project_dir: PathBuf,
    /// Whether `project_dir` held a `nyl.toml` during the call.
    project_found: bool,
    /// The lease's deadline in the state repository during the call.
    lease_deadline: Option<Timestamp>,
}

/// What every wrapped fake shares: the clock it advances during `detect-drift`,
/// how far per unit, and what each call saw.
struct Recorder {
    clock: Arc<FakeClock>,
    bare: PathBuf,
    advance: Mutex<BTreeMap<String, Duration>>,
    seen: Mutex<Vec<Seen>>,
    /// Cancelled by the first `detect-drift` call, as a signal during it would.
    cancel: Mutex<Option<Cancellation>>,
    exec_failure: Mutex<Option<bool>>,
    /// The artifact names each `teardown` call was given, by unit.
    teardown_artifacts: Mutex<Vec<(String, Vec<String>)>>,
}

/// A fake kind that records what its `detect-drift` calls see and lets time pass
/// during them, delegating everything to the fake it wraps.
struct Recording {
    inner: Arc<dyn Driver>,
    recorder: Arc<Recorder>,
}

impl Driver for Recording {
    fn api_version(&self) -> &'static str {
        self.inner.api_version()
    }
    fn kind(&self) -> &'static str {
        self.inner.kind()
    }
    fn behavior_version(&self) -> u32 {
        self.inner.behavior_version()
    }
    fn capabilities(&self, spec: &Value) -> Capabilities {
        let mut capabilities = self.inner.capabilities(spec);
        capabilities.exec = Some(nyl_core::orchestration::driver::ExecTerminal::NonInteractive);
        capabilities
    }
    fn recovery(&self, spec: &Value) -> RecoveryPolicies {
        self.inner.recovery(spec)
    }
    fn spec_schema(&self) -> schemars::Schema {
        self.inner.spec_schema()
    }
    fn validate_spec(&self, spec: &Value) -> Result<(), String> {
        self.inner.validate_spec(spec)
    }
    fn attestations(&self, spec: &Value) -> Vec<String> {
        self.inner.attestations(spec)
    }
    fn ownership_scopes(&self, environment: &EnvironmentName, spec: &Value) -> Vec<OwnershipScope> {
        self.inner.ownership_scopes(environment, spec)
    }
    fn source_fields(&self, spec: &Value) -> Vec<String> {
        self.inner.source_fields(spec)
    }
    fn local_path_fields(&self, spec: &Value) -> Vec<LocalPathField> {
        self.inner.local_path_fields(spec)
    }
    fn execution_key_inputs(&self, ctx: &ResolutionContext<'_>, spec: &Value) -> DriverResult<KeyInputs> {
        self.inner.execution_key_inputs(ctx, spec)
    }
    fn plan(&self, ctx: &ExecutionContext<'_>, unit: &DesiredUnit) -> DriverResult<Supported<PlanReport>> {
        self.inner.plan(ctx, unit)
    }
    fn reconcile(&self, ctx: &ExecutionContext<'_>, unit: &DesiredUnit) -> DriverResult<Supported<Outcome>> {
        self.inner.reconcile(ctx, unit)
    }
    fn detect_drift(
        &self,
        ctx: &ExecutionContext<'_>,
        unit: &DesiredUnit,
        receipt: &Receipt,
    ) -> DriverResult<Supported<DriftDetection>> {
        let name = unit.unit.name.to_string();
        self.recorder.seen.lock().unwrap().push(Seen {
            unit: name.clone(),
            now: ctx.now,
            deadline: ctx.deadline,
            project_dir: ctx.project_dir.clone(),
            project_found: ctx.project_dir.join("nyl.toml").is_file(),
            lease_deadline: lease(&self.recorder.bare).map(|lease| lease.deadline),
        });
        let advance = self.recorder.advance.lock().unwrap().get(&name).copied();
        if let Some(advance) = advance {
            self.recorder.clock.advance(advance);
        }
        if let Some(cancellation) = self.recorder.cancel.lock().unwrap().as_ref() {
            cancellation.cancel(nyl_orchestration::shell::run::SIGTERM);
        }
        self.inner.detect_drift(ctx, unit, receipt)
    }
    fn inspect(&self, ctx: &ExecutionContext<'_>, unit: &DesiredUnit) -> DriverResult<Supported<Inspection>> {
        self.inner.inspect(ctx, unit)
    }
    fn teardown(&self, ctx: &ExecutionContext<'_>, unit: &DesiredUnit) -> DriverResult<Supported<Outcome>> {
        self.recorder
            .teardown_artifacts
            .lock()
            .unwrap()
            .push((unit.unit.name.to_string(), ctx.artifacts.keys().cloned().collect()));
        self.inner.teardown(ctx, unit)
    }
    fn build(
        &self,
        ctx: &ExecutionContext<'_>,
        unit: &DesiredUnit,
        options: &[OsString],
    ) -> DriverResult<Supported<Vec<ArtifactDocument>>> {
        self.inner.build(ctx, unit, options)
    }
    fn exec(
        &self,
        ctx: &ExecutionContext<'_>,
        unit: &DesiredUnit,
        args: &[OsString],
    ) -> DriverResult<Supported<ExecStatus>> {
        let _ = (ctx, unit, args);
        match *self.recorder.exec_failure.lock().unwrap() {
            Some(true) => Err(nyl_core::orchestration::driver::DriverError::after_effects("started")),
            Some(false) => Err(nyl_core::orchestration::driver::DriverError::before_effects(
                "not started",
            )),
            None => Ok(Supported::Supported(ExecStatus::Exited { code: 0 })),
        }
    }
}

impl Harness {
    /// A harness whose fake kinds record their `detect-drift` calls.
    fn recording() -> (Self, Arc<Recorder>) {
        let mut harness = Self::new();
        let recorder = Arc::new(Recorder {
            clock: harness.clock.clone(),
            bare: harness.world.bare(),
            advance: Mutex::new(BTreeMap::new()),
            seen: Mutex::new(Vec::new()),
            cancel: Mutex::new(None),
            exec_failure: Mutex::new(None),
            teardown_artifacts: Mutex::new(Vec::new()),
        });
        let fakes: [(&str, Arc<dyn Driver>); 3] = [
            ("OpenTofu", Arc::new(FakeInfra::new(harness.script.clone()))),
            ("OciImage", Arc::new(FakeImage::new(harness.script.clone()))),
            (
                "KubernetesPublication",
                Arc::new(FakePublication::new(
                    harness.script.clone(),
                    nyl_cli::resource_catalogue(),
                )),
            ),
        ];
        for (kind, inner) in fakes {
            let recording = Arc::new(Recording {
                inner,
                recorder: recorder.clone(),
            });
            harness
                .drivers
                .register_as(nyl_core::constants::API_VERSION_UNITS, kind, recording);
        }
        (harness, recorder)
    }

    /// `detect-drift` through the shell's API on a fresh clone of `main`, with a
    /// concurrency limit the command line does not offer.
    fn detect_drift_with_concurrency(&self, concurrency: usize) -> EnvironmentRunReport {
        self.detect_drift_cancelled_by(concurrency, Cancellation::default())
    }

    /// [`Self::detect_drift_with_concurrency`] with `cancellation`.
    fn detect_drift_cancelled_by(&self, concurrency: usize, cancellation: Cancellation) -> EnvironmentRunReport {
        let mut job = self.job(&[], cancellation);
        job.request.concurrency = concurrency;
        self.run_with(&job, check::detect_drift).environments.remove(0)
    }
}

/// With more units than the concurrency limit, detect-drift's lease covers every
/// unit's deadline: a runner may take over an expired lease, so a unit
/// still checking past it would end the whole detect-drift with a lost lease.
#[test]
fn test_detect_drift_lease_covers_every_unit_deadline_across_batches() {
    let (harness, recorder) = Harness::recording();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);
    // Each detect-drift takes 9 minutes, less than the shortest unit timeout
    // (10m) but enough that later batches end past a lease sized once.
    for name in ["network", "database", "web-image", "kubernetes"] {
        recorder
            .advance
            .lock()
            .unwrap()
            .insert(name.to_owned(), Duration::from_mins(9));
    }

    let report = harness.detect_drift_with_concurrency(1);
    assert_eq!(report.exit.code(), 0, "{report:#?}");
    let seen = recorder.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 4, "{seen:#?}");
    let grace = Settings::default().lease_grace;
    for call in &seen {
        let lease = call.lease_deadline.expect("detect-drift holds the lease");
        assert!(
            grace.after(call.deadline) <= lease,
            "{}: unit deadline {} plus grace passes the lease deadline {lease}",
            call.unit,
            call.deadline
        );
    }
    // The last unit starts 27 minutes in and keeps its whole timeout.
    let web = seen.iter().find(|call| call.unit == "web-image").unwrap();
    assert_eq!(web.deadline, Duration::from_mins(60).after(web.now));
    assert!(harness.coordination_refs("").is_empty(), "the lease is released");
}

/// A detect-drift cancelled during a batch ("Runs and leases" item 7) starts no
/// further batch, writes no observed commit, releases the lease, and exits
/// 4 with `NYL-RUN-CANCELLED`, instead of checking every unit after the
/// signal while CI waits to kill the job.
#[test]
fn test_cancelled_detect_drift_starts_no_batch_and_records_nothing() {
    let (harness, recorder) = Harness::recording();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);
    let observed = harness.tip(OBSERVED);
    let cancellation = Cancellation::new();
    *recorder.cancel.lock().unwrap() = Some(cancellation.clone());

    let report = harness.detect_drift_cancelled_by(1, cancellation);
    assert_eq!(report.exit.code(), 4, "{report:#?}");
    let codes: Vec<Code> = report.errors.iter().map(|finding| finding.code).collect();
    assert_eq!(codes, [Code::RunCancelled], "{report:#?}");
    assert_eq!(recorder.seen.lock().unwrap().len(), 1, "one batch ran");
    assert_eq!(
        harness.tip(OBSERVED),
        observed,
        "a cancelled detect-drift records nothing"
    );
    assert!(harness.coordination_refs("").is_empty(), "the lease is released");
}

/// A detect-drift that passes its unit's timeout is a failed `timeout`, exit 1,
/// not evidence of the unit's state: nothing is recorded for the unit.
#[test]
fn test_detect_drift_past_its_timeout_fails_and_records_nothing() {
    let (harness, recorder) = Harness::recording();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);
    let observed = harness.tip(OBSERVED);
    recorder
        .advance
        .lock()
        .unwrap()
        .insert("network".to_owned(), Duration::from_mins(61));

    let outcome = harness.invoke(&["detect-drift", "-e", "dev", "--unit", "network", "-o", "json"]);
    assert_eq!(outcome.exit, 1, "{}", outcome.stderr);
    let error = &outcome.report["environments"][0]["errors"][0];
    assert_eq!(error["code"], "NYL-DRIVER-ERROR", "{}", outcome.stdout);
    assert!(error["message"].as_str().unwrap().contains("timeout"), "{error}");
    assert_eq!(
        harness.tip(OBSERVED),
        observed,
        "a timed-out detect-drift records nothing"
    );
}

/// A driver checks a unit in the project directory reconcile gave it for the
/// unit's commit, found through `[project] previous_paths` after the
/// project moved, not the entry checkout's directory applied to an older
/// commit where it does not exist.
#[test]
fn test_detect_drift_locates_a_moved_project_at_the_units_commit() {
    let (harness, recorder) = Harness::recording();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);

    let clone = harness.world.fresh_clone("main");
    git(&clone, &["mv", "nyl", "deploy"]);
    std::fs::write(
        clone.join("deploy/nyl.toml"),
        "[project]\nprevious_paths = [\"/nyl\"]\n",
    )
    .unwrap();
    git(&clone, &["add", "-A"]);
    git(&clone, &["commit", "--quiet", "-m", "Move the project to deploy/"]);
    git(&clone, &["push", "--quiet", "origin", "HEAD:refs/heads/main"]);

    let outcome = harness.invoke_in(&["detect-drift", "-e", "dev", "-o", "json"], "deploy", &NoFaults);
    assert_eq!(outcome.exit, 0, "{}\n{}", outcome.stdout, outcome.stderr);
    let seen = recorder.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 4, "{seen:#?}");
    for call in &seen {
        assert!(
            call.project_dir.ends_with("nyl") && call.project_found,
            "{}: {}",
            call.unit,
            call.project_dir.display()
        );
    }
}

// ---------------------------------------------------------------------------
// Importing a broken run ("Recovery", "Importing a broken run"; "Runs and
// leases" items 1 and 8)

impl Harness {
    /// Write `changes` as one transition under a lease of its own, as a run
    /// would, with `message` (trailers included).
    fn stage(&self, changes: TransitionChanges, message: &str) {
        let (store, location) = (self.store.as_ref(), &self.location);
        let now = self.clock.now();
        let holder = Lease {
            api_version: StateV1,
            kind: LeaseKind,
            run: RunId::new("00000000-0000-7000-9000-0000000000fe").unwrap(),
            runner: "staging".to_owned(),
            operation: Operation::Reconcile,
            units: Vec::new(),
            deadline: Duration::from_mins(30).after(now),
            taken_at: now,
            broken: None,
        };
        let version = store.take_lease(location, &dev(), &holder, None).unwrap();
        let tips = store.snapshot(location).unwrap().tips;
        let committed = store
            .commit(
                location,
                &dev(),
                &tips,
                &Transition {
                    message: message.to_owned(),
                    changes,
                },
                &version,
            )
            .unwrap();
        store.release_lease(location, &dev(), &committed.lease_version).unwrap();
    }

    /// Take the lease for a holder that then dies without a run ref, and
    /// break it with `nyl lease break`.
    fn break_dead_holder(&self, operation: Operation) {
        let now = self.clock.now();
        let holder = Lease {
            api_version: StateV1,
            kind: LeaseKind,
            run: RunId::new("00000000-0000-7000-9000-0000000000fd").unwrap(),
            runner: "lost runner".to_owned(),
            operation,
            units: Vec::new(),
            deadline: Duration::from_mins(60).after(now),
            taken_at: now,
            broken: None,
        };
        self.store.take_lease(&self.location, &dev(), &holder, None).unwrap();
        self.break_lease();
    }

    fn break_lease(&self) {
        let broken = self.invoke(&["lease", "break", "-e", "dev", "--reason", "runner lost"]);
        assert_eq!(broken.exit, 0, "{}", broken.stderr);
    }

    /// The first run dies after `database`'s effect, before its checkpoint,
    /// with network and web-image checkpointed (the walkthrough "Effects
    /// without a receipt"), and its lease is broken. Returns the dead run and
    /// the uid it created for `database`.
    fn break_after_database(&self) -> (RunId, nyl_core::orchestration::ids::Uid) {
        self.init();
        let killed = self.invoke_with(
            &["reconcile", "-e", "dev"],
            &FaultSlot::kill_once(FaultPoint::AfterEffect, Some("database")),
        );
        assert_ne!(killed.exit, 0);
        let coordination = self.coordination();
        let [dead] = coordination.runs.as_slice() else {
            panic!("the dead run keeps its run ref: {coordination:#?}");
        };
        let database = dead
            .created
            .iter()
            .find(|created| created.unit.name == unit("database"))
            .and_then(|created| created.unit.uid.clone())
            .expect("the dead run recorded database's uid before starting it");
        let run = dead.run.run.clone();
        self.break_lease();
        (run, database)
    }
}

fn names(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// `nyl recover -e dev` after a break and a crash after an effect imports
/// without executing (Q45): it adopts the uid the dead run created, turns
/// matching checkpoints into imported receipts, marks the unit without a
/// checkpoint uncertain, records the break once with the requester and
/// reason, consumes the run ref, writes no run ref of its own, and exits 0
/// although a unit is left uncertain (Q43).
#[test]
fn test_recover_imports_a_broken_run_without_executing() {
    let harness = Harness::new();
    let (dead, database_uid) = harness.break_after_database();

    let outcome = harness.invoke(&["recover", "-e", "dev", "--reason", "runner gone", "-o", "json"]);
    assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
    let details = &outcome.report["details"];
    assert_eq!(outcome.report["outcome"], "done");
    assert_eq!(names(&details["imported"]), ["network", "web-image"], "{details}");
    assert_eq!(names(&details["recovered"]), ["database"], "{details}");
    assert_eq!(details["leaseBroken"]["reason"], "runner lost");

    let snapshot = harness.snapshot();
    assert_eq!(snapshot.desired[&unit("database")].unit.uid, Some(database_uid));
    let database = &snapshot.observed[&unit("database")];
    assert!(
        matches!(&database.condition, Some(Condition::Uncertain { run, .. }) if *run == dead),
        "{database:#?}"
    );
    assert!(database.receipt.is_none(), "nothing executed");
    assert!(
        !snapshot.observed.contains_key(&unit("kubernetes")),
        "kubernetes never ran"
    );
    let message = harness.message(OBSERVED);
    for expected in [
        "nyl: recover dev",
        "\nimported: [network, web-image]",
        "\nrecovered: [database]",
        // The units block reports the condition the import gave it.
        "  database: {\"reason\":",
        "\"result\":\"uncertain\"}",
        "\nleaseBroken: {",
        "runner lost",
        "Nyl-Operation: recover",
        &format!("Nyl-Requested-By: {AUTHOR}"),
        "Nyl-Reason: runner gone",
    ] {
        assert!(message.contains(expected), "{expected:?} missing in\n{message}");
    }
    assert_eq!(message.matches("leaseBroken").count(), 1, "{message}");
    assert!(
        harness.coordination_refs("").is_empty(),
        "every coordination ref is gone"
    );

    // The next reconcile runs database again under its recovery policy.
    let next = harness.reconcile(&[]);
    assert_eq!(next.exit, 0, "{}", next.stderr);
}

/// Q44: the recover commit's headline gives the import's counts, then the
/// unit action.
#[test]
fn test_recover_import_headline_counts_then_the_unit_action() {
    let harness = Harness::new();
    harness.break_after_database();
    let outcome = harness.invoke(&["recover", "-e", "dev", "--unit", "database", "--retry"]);
    assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
    let message = harness.message(OBSERVED);
    assert!(
        message.starts_with("nyl: recover dev (2 imported, 1 recovered; database: retry)"),
        "{message}"
    );
}

/// A recover that dies before its commit lands leaves the broken run's refs
/// for the next import, and never had a run ref of its own (Q45).
#[test]
fn test_a_recover_crashing_mid_import_leaves_the_broken_runs_refs() {
    let harness = Harness::new();
    let (dead, _) = harness.break_after_database();
    let observed = harness.tip(OBSERVED);
    let killed = harness.invoke_with(
        &["recover", "-e", "dev"],
        &FaultSlot::kill_once(FaultPoint::BeforePush, None),
    );
    assert_ne!(killed.exit, 0, "{}", killed.stdout);
    assert_eq!(harness.tip(OBSERVED), observed, "nothing was committed");
    assert_eq!(
        harness.coordination_refs("runs"),
        format!("refs/nyl/dev/runs/{dead}"),
        "only the broken run's ref"
    );
}

/// `recover -e dev --unit database --retry` imports and decides the unit in
/// one commit per ref: the import's uncertain condition is cleared there.
#[test]
fn test_recover_import_with_a_unit_action_writes_one_commit() {
    let harness = Harness::new();
    harness.break_after_database();
    let observed = harness.tip(OBSERVED);
    let outcome = harness.invoke(&[
        "recover", "-e", "dev", "--unit", "database", "--retry", "--reason", "checked", "-o", "json",
    ]);
    assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
    assert_eq!(outcome.report["details"]["database"]["action"], "retry");
    assert_eq!(
        git_output(
            &harness.world.bare(),
            &["rev-list", "--count", &format!("{observed}..{OBSERVED}")]
        ),
        "1"
    );
    let message = harness.message(OBSERVED);
    assert!(
        message.contains("database: {\"action\":\"retry\"}") && message.contains("\nleaseBroken: {"),
        "{message}"
    );
    let database = &harness.snapshot().observed[&unit("database")];
    assert_eq!(database.condition, None, "{database:#?}");
    assert!(harness.coordination_refs("").is_empty());
}

/// Q40: a broken `state init` leaves no `state.yaml`, so nothing can be
/// imported and every other command refuses the broken lease; `recover -e
/// dev` takes it over and releases it, after which `state init` proceeds.
/// With `--unit` it refuses, as for any missing state.
#[test]
fn test_recover_clears_the_break_of_a_broken_state_init() {
    let harness = Harness::new();
    harness.break_dead_holder(Operation::StateInit);
    let refused = harness.invoke(&["state", "init", "-e", "dev", "-o", "json"]);
    assert_eq!(refused.exit, 2, "{}", refused.stderr);
    assert_eq!(refused.report["errors"][0]["code"], "NYL-LEASE-BROKEN");

    let unit_action = harness.invoke(&["recover", "-e", "dev", "--unit", "network", "--retry", "-o", "json"]);
    assert_eq!(unit_action.exit, 1, "{}", unit_action.stderr);
    assert_eq!(unit_action.report["errors"][0]["code"], "NYL-STATE-MISSING");

    let outcome = harness.invoke(&["recover", "-e", "dev", "-o", "json"]);
    assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
    assert_eq!(outcome.report["outcome"], "done");
    assert_eq!(outcome.report["warnings"][0]["code"], "NYL-STATE-MISSING");
    assert!(harness.coordination_refs("").is_empty(), "the lease is released");
    harness.init();
}

/// Q40: on state that moved away, `recover -e dev` records the break with
/// an unchanged commit at the old location and releases the lease.
#[test]
fn test_recover_clears_the_break_on_moved_state() {
    let harness = Harness::new();
    harness.init();
    let mut record = harness.snapshot().record.unwrap();
    let mut to = harness.location.clone();
    "nyl/next/desired".clone_into(&mut to.desired_ref);
    record
        .events
        .push(nyl_core::orchestration::state::StateEvent::StateMoved {
            at: harness.clock.now(),
            by: "alice".to_owned(),
            reason: None,
            from: Box::new(harness.location.clone()),
            to: Box::new(to),
        });
    harness.stage(
        TransitionChanges {
            record: Some(record),
            ..TransitionChanges::default()
        },
        "nyl: state-move dev\n\nunits: {}\n\nNyl-Operation: state-move\nNyl-Environment: dev\n",
    );
    harness.break_dead_holder(Operation::StateMove);

    let outcome = harness.invoke(&["recover", "-e", "dev", "-o", "json"]);
    assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
    assert_eq!(outcome.report["warnings"][0]["code"], "NYL-STATE-MOVED");
    let message = harness.message(OBSERVED);
    assert!(
        message.starts_with("nyl: recover dev") && message.contains("\nleaseBroken: {"),
        "{message}"
    );
    assert!(harness.coordination_refs("").is_empty(), "the lease is released");
}

/// A broken lease on state that `nyl state delete` removed: `recover -e
/// dev` records the break and releases the lease, so `state init --fresh`,
/// which refuses a broken lease, can start the environment over.
#[test]
fn test_recover_clears_the_break_on_deleted_state() {
    let harness = Harness::new();
    harness.init();
    let mut record = harness.snapshot().record.unwrap();
    record
        .events
        .push(nyl_core::orchestration::state::StateEvent::StateDeleted {
            at: harness.clock.now(),
            by: "alice".to_owned(),
            reason: None,
        });
    harness.stage(
        TransitionChanges {
            record: Some(record),
            ..TransitionChanges::default()
        },
        "nyl: state-delete dev\n\nunits: {}\n\nNyl-Operation: state-delete\nNyl-Environment: dev\n",
    );
    harness.break_dead_holder(Operation::StateDelete);
    let refused = harness.invoke(&["state", "init", "-e", "dev", "--fresh", "-o", "json"]);
    assert_eq!(refused.exit, 2, "{}", refused.stderr);
    assert_eq!(refused.report["errors"][0]["code"], "NYL-LEASE-BROKEN");

    let outcome = harness.invoke(&["recover", "-e", "dev", "-o", "json"]);
    assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
    assert_eq!(outcome.report["warnings"][0]["code"], "NYL-STATE-DELETED");
    assert!(harness.message(OBSERVED).contains("\nleaseBroken: {"));
    assert!(harness.coordination_refs("").is_empty(), "the lease is released");
    let fresh = harness.invoke(&["state", "init", "-e", "dev", "--fresh"]);
    assert_eq!(fresh.exit, 0, "{}", fresh.stderr);
}

/// Q56: a recover import records the units as they are: a unit that left
/// the ownership set stays active until the next reconcile decides it.
#[test]
fn test_a_recover_import_writes_no_lifecycle_changes() {
    let harness = Harness::new();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);
    harness.world.commit_files(
        "main",
        "Change the web page",
        &[("services/web/index.html", "<h1>Changed</h1>\n")],
    );
    let killed = harness.invoke_with(
        &["reconcile", "-e", "dev"],
        &FaultSlot::kill_once(FaultPoint::AfterEffect, Some("web-image")),
    );
    assert_ne!(killed.exit, 0);
    harness.break_lease();
    // kubernetes leaves the ownership set.
    let units = std::fs::read_to_string(shared_project().join("nyl/units.yaml"))
        .unwrap()
        // A Windows checkout has CRLF line endings; the edits below match LF.
        .replace("\r\n", "\n");
    let leaving = units.replace(
        "name: kubernetes\n  labels: {dev: 'true'}",
        "name: kubernetes\n  labels: {dev: 'false'}",
    );
    assert_ne!(leaving, units);
    harness
        .world
        .commit_files("main", "Drop kubernetes from dev", &[("nyl/units.yaml", &leaving)]);
    let before = harness.snapshot().desired[&unit("kubernetes")].clone();

    let outcome = harness.invoke(&["recover", "-e", "dev", "-o", "json"]);
    assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
    assert_eq!(names(&outcome.report["details"]["recovered"]), ["web-image"]);
    assert_eq!(harness.snapshot().desired[&unit("kubernetes")], before);
}

/// Without a broken lease, `recover -e dev` without `--unit` has nothing to
/// do: `NYL-RECOVER-NOTHING`, exit 1.
#[test]
fn test_recover_without_a_break_or_a_unit_refuses() {
    let harness = Harness::new();
    harness.init();
    let outcome = harness.invoke(&["recover", "-e", "dev", "-o", "json"]);
    assert_eq!(outcome.exit, 1, "{}", outcome.stderr);
    assert_eq!(outcome.report["errors"][0]["code"], "NYL-RECOVER-NOTHING");
    assert!(harness.coordination_refs("").is_empty());
}

/// Runs `nyl recover -e dev` the first time an operation waits for the lease.
struct RecoverWhileWaiting<'h> {
    harness: &'h Harness,
    recovered: Mutex<Option<CommandOutcome>>,
}

impl FaultInjector for RecoverWhileWaiting<'_> {
    fn at(&self, point: FaultPoint, _unit: Option<&nyl_core::orchestration::ids::UnitName>) -> FaultAction {
        if point == FaultPoint::WaitingLease {
            let mut recovered = self.recovered.lock().unwrap();
            if recovered.is_none() {
                *recovered = Some(self.harness.invoke(&["recover", "-e", "dev"]));
            }
        }
        FaultAction::Continue
    }
}

/// `detect-drift` never imports, so a broken lease refuses it (exit 2,
/// `NYL-LEASE-BROKEN`, naming `nyl recover -e dev`); with `--wait-lease` it
/// waits like for a held lease and proceeds once a recover imported the run.
#[test]
fn test_detect_drift_refuses_a_broken_lease_and_waits_for_its_import() {
    let harness = Harness::new();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);
    harness.break_dead_holder(Operation::Reconcile);
    let observed = harness.tip(OBSERVED);

    let refused = harness.invoke(&["detect-drift", "-e", "dev", "-o", "json"]);
    assert_eq!(refused.exit, 2, "{}", refused.stderr);
    assert_eq!(
        refused.report["environments"][0]["errors"][0]["code"],
        "NYL-LEASE-BROKEN"
    );
    assert!(refused.stderr.contains("nyl recover -e dev"), "{}", refused.stderr);
    assert_eq!(harness.tip(OBSERVED), observed);

    let injector = RecoverWhileWaiting {
        harness: &harness,
        recovered: Mutex::new(None),
    };
    let waited = harness.invoke_with(
        &["detect-drift", "-e", "dev", "--wait-lease", "10m", "-o", "json"],
        &injector,
    );
    let recovered = injector.recovered.lock().unwrap().take().expect("detect-drift waited");
    assert_eq!(recovered.exit, 0, "{}", recovered.stderr);
    assert_eq!(waited.exit, 0, "{}", waited.stderr);
    assert!(harness.coordination_refs("").is_empty());
}

/// "Holds on uncertain units" (Q21): `--retry` on a held uncertain unit
/// clears only its condition and the unit stays held; `--accept` on a held
/// unit is refused, naming `nyl resume` first.
#[test]
fn test_recover_on_a_held_uncertain_unit() {
    let harness = Harness::new();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);
    let snapshot = harness.snapshot();
    let network = unit("network");
    let mut held = snapshot.desired[&network].clone();
    held.lifecycle = nyl_core::orchestration::state::Lifecycle::Held {
        hold: serde_json::from_value(serde_json::json!({"since": harness.clock.now(), "by": "alice"})).unwrap(),
        deletion: None,
    };
    let uncertain = ObservedUnit {
        condition: Some(Condition::Uncertain {
            since: harness.clock.now(),
            run: RunId::new("00000000-0000-7000-9000-0000000000fb").unwrap(),
            reason: "run lost its lease".to_owned(),
        }),
        ..snapshot.observed[&network].clone()
    };
    let stage = || {
        harness.stage(
            TransitionChanges {
                desired: BTreeMap::from([(network.clone(), Some(held.clone()))]),
                observed: BTreeMap::from([(network.clone(), Some(uncertain.clone()))]),
                ..TransitionChanges::default()
            },
            "nyl: hold dev\n\nunits: {}\n\nNyl-Operation: hold\nNyl-Environment: dev\n",
        );
    };
    stage();

    let retried = harness.invoke(&[
        "recover", "-e", "dev", "--unit", "network", "--retry", "--reason", "checked",
    ]);
    assert_eq!(retried.exit, 0, "{}", retried.stderr);
    let after = harness.snapshot();
    assert_eq!(after.observed[&network].condition, None);
    assert_eq!(after.observed[&network].receipt, uncertain.receipt);
    assert_eq!(after.desired[&network], held, "the unit stays held");

    stage();
    let accepted = harness.invoke(&[
        "recover",
        "-e",
        "dev",
        "--unit",
        "network",
        "--accept",
        "00000000-0000-7000-9000-0000000000fb",
        "--reason",
        "it finished",
        "-o",
        "json",
    ]);
    assert_eq!(accepted.exit, 1, "{}", accepted.stderr);
    assert_eq!(accepted.report["errors"][0]["code"], "NYL-RECOVER-KEY-MISMATCH");
    assert!(
        accepted.report["errors"][0]["fix"]
            .as_str()
            .unwrap()
            .contains("nyl resume -e dev --unit network"),
        "{}",
        accepted.stderr
    );
}

#[test]
fn test_reasoned_retry_is_generic_and_consumed_by_success() {
    use nyl_core::orchestration::state::RetryAcknowledgement;
    let harness = Harness::new();
    harness.init();
    let context = serde_json::json!({"version":1,"resource":"test-owned-context"});
    harness.script.push(
        unit("network"),
        DriverOperation::Reconcile,
        &Scripted::RetryRequired {
            context: context.clone(),
        },
        1,
    );
    let failed = harness.reconcile(&[]);
    assert_eq!(failed.exit, 3);
    assert_eq!(
        harness.snapshot().observed[&unit("network")].retry,
        Some(RetryAcknowledgement::Required {
            context: context.clone()
        })
    );
    let refused = harness.invoke(&["recover", "-e", "dev", "--unit", "network", "--retry"]);
    assert_eq!(refused.exit, 1, "{}", refused.stderr);
    assert!(refused.stderr.contains("NYL-RECOVER-REASON-REQUIRED"));
    let accepted = harness.invoke(&[
        "recover",
        "-e",
        "dev",
        "--unit",
        "network",
        "--retry",
        "--reason",
        "verified the resource",
    ]);
    assert_eq!(accepted.exit, 0, "{}", accepted.stderr);
    let snapshot = harness.snapshot();
    let Some(RetryAcknowledgement::Acknowledged {
        context: actual,
        request,
    }) = &snapshot.observed[&unit("network")].retry
    else {
        panic!("missing acknowledgement")
    };
    assert_eq!(actual, &context);
    assert_eq!(request.reason.as_deref(), Some("verified the resource"));
    assert_eq!(harness.reconcile(&[]).exit, 0);
    assert!(harness.snapshot().observed[&unit("network")].retry.is_none());
}

fn exec_repair(harness: &Harness) -> nyl_orchestration::report::StateOperationReport {
    let job = harness.job(&[], Cancellation::default());
    let base = harness.context();
    let tools = ProcessRunner::new();
    let context = nyl_orchestration::shell::run::RunContext {
        instances: &nyl_core::orchestration::instance::NO_INSTANCES,
        base: &base,
        sources: &job.sources,
        renderer: &job.renderer,
        drivers: &harness.drivers,
        tools: &tools,
        workspace: job.workspace.path(),
        process_env: &harness.process_env,
        secrets: None,
        commit_identity: Some(&harness.identity),
        progress: None,
        prompt: None,
        promotion_blocks: None,
    };
    let options = nyl_orchestration::shell::operator::ExecOptions {
        unit: unit("network"),
        arguments: vec!["inspect".into()],
        timeout: None,
        interactive: false,
        worktree: None,
    };
    nyl_orchestration::shell::operator::exec(&context, &job.request, &options)
}

#[test]
fn test_operator_fence_restores_prior_observation_only_before_effects() {
    let (harness, recorder) = Harness::recording();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);
    assert_eq!(harness.invoke(&["hold", "-e", "dev", "--unit", "network"]).exit, 0);
    assert_eq!(exec_repair(&harness).exit, 0);
    let prior = harness.show(OBSERVED, "observed/units/network.yaml");
    assert!(prior.contains("operatorModified"));
    *recorder.exec_failure.lock().unwrap() = Some(false);
    assert_eq!(exec_repair(&harness).exit, 125);
    assert_eq!(harness.show(OBSERVED, "observed/units/network.yaml"), prior);
    *recorder.exec_failure.lock().unwrap() = Some(true);
    assert_eq!(exec_repair(&harness).exit, 125);
    let after = harness.show(OBSERVED, "observed/units/network.yaml");
    assert!(after.contains("operatorModified"));
    assert_ne!(after, prior);
}

/// Catches a teardown that runs without the artifacts its unit recorded: the
/// driver of a unit that published something needs them to know what it
/// published before (a publication's last tree commit), and the engine hands
/// every driver the stored artifacts of the unit, whatever its kind.
#[test]
fn test_a_teardown_is_given_the_artifacts_the_unit_recorded() {
    let (harness, recorder) = Harness::recording();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);

    let torn = harness.invoke(&["teardown", "-e", "dev", "--unit", "kubernetes", "-o", "json"]);
    assert!(torn.exit <= 2, "{}", torn.stderr);

    let calls = recorder.teardown_artifacts.lock().unwrap().clone();
    let (_, artifacts) = calls
        .iter()
        .find(|(unit, _)| unit == "kubernetes")
        .unwrap_or_else(|| panic!("the unit was torn down: {calls:?}"));
    assert!(
        artifacts.iter().any(|name| name == "tree"),
        "the stored artifacts reach the driver: {artifacts:?}"
    );
}

/// The names of the files the observed ref holds beneath `observed/units`.
fn observed_files(harness: &Harness) -> Vec<String> {
    git_output(
        &harness.world.bare(),
        &["ls-tree", "-r", "--name-only", OBSERVED, "observed/units"],
    )
    .lines()
    .map(str::to_owned)
    .collect()
}

/// The engine refuses `reconcile --detect-drift` with an option that leaves
/// it nothing to check, for every caller (the command line refuses earlier,
/// before it creates an instance): before the run takes the lease, writes a
/// ref, or touches a unit. Catches the engine accepting the combination
/// when it is called without the command line's guard.
#[test]
fn test_the_engine_refuses_detect_drift_with_options_that_leave_nothing_to_check() {
    let harness = Harness::new();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);
    let observed = harness.tip(OBSERVED);
    for (leaving, reapply) in [(true, false), (false, true)] {
        let mut job = harness.job(&[], Cancellation::default());
        job.request.detect_drift = true;
        job.request.lifecycle.leaving = leaving;
        job.request.reapply = reapply;
        let report = harness.run(&job).environments.remove(0);
        let codes: Vec<Code> = report.errors.iter().map(|finding| finding.code).collect();
        assert_eq!(codes, [Code::DriftOptionInvalid], "{report:#?}");
        assert_eq!(report.exit.code(), 1, "{report:#?}");
        assert!(report.run.is_none(), "no run took a lease: {report:#?}");
        assert!(report.units.is_empty(), "{report:#?}");
    }
    assert_eq!(harness.tip(OBSERVED), observed);
    assert!(harness.coordination_refs("").is_empty());
}

/// A check inside a reconcile that passes its unit's timeout is a failed
/// `timeout` (`NYL-DRIVER-ERROR`, exit 1), as for `detect-drift`: the run
/// goes on, the unit is reconciled by its stored state (current), and nothing
/// is recorded for it. Catches a timed-out check recorded as evidence. The
/// run checks `network` alone, since the clock the fakes advance is shared and
/// would time out any unit checked after it.
#[test]
fn test_a_reconcile_drift_check_past_its_timeout_fails_and_records_nothing_for_the_unit() {
    let (harness, recorder) = Harness::recording();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);
    recorder
        .advance
        .lock()
        .unwrap()
        .insert("network".to_owned(), Duration::from_mins(61));

    let outcome = harness.reconcile(&["--detect-drift", "--unit", "network"]);
    assert_eq!(outcome.exit, 1, "{}", outcome.stderr);
    let errors = outcome.report["environments"][0]["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0]["code"], "NYL-DRIVER-ERROR", "{}", outcome.stdout);
    assert!(errors[0]["message"].as_str().unwrap().contains("timeout"), "{errors:?}");
    assert_eq!(unit_field(&outcome.report, "network", "result"), "current");
    assert_eq!(unit_field(&outcome.report, "network", "driftCheck")["check"], "unknown");
    let files = observed_files(&harness);
    assert!(
        !files.contains(&"observed/units/network/drift.yaml".to_owned()),
        "{files:?}"
    );
}

/// A check that fails keeps the unit's stored `drifted` record in the state
/// but not in this run's selection: the unit is not repaired on evidence the
/// run could not renew, and the failure is reported once, as the error, not
/// again as an `unknown` warning. Catches a repair decided by a record the
/// run's own check failed to confirm.
#[test]
fn test_a_failed_drift_check_does_not_repair_on_the_stored_record() {
    let harness = Harness::new();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);
    let network = unit("network");
    harness
        .script
        .push(network.clone(), DriverOperation::DetectDrift, &Scripted::Drifted, 1);
    let detected = harness.invoke(&["detect-drift", "-e", "dev", "--unit", "network", "-o", "json"]);
    assert_eq!(detected.exit, 3, "{}", detected.stderr);
    let stored = harness.show(OBSERVED, "observed/units/network/drift.yaml");
    assert!(stored.contains("drift: drifted"), "{stored}");

    harness.script.push(
        network,
        DriverOperation::DetectDrift,
        &Scripted::Failed {
            category: FailureCategory::ToolError,
            retryable: true,
        },
        1,
    );
    let run = harness.reconcile(&["--detect-drift"]);
    assert_eq!(run.exit, 1, "{}", run.stderr);
    assert_eq!(
        run.report["environments"][0]["errors"][0]["code"], "NYL-DRIVER-ERROR",
        "{}",
        run.stdout
    );
    assert_eq!(unit_field(&run.report, "network", "result"), "current", "not repaired");
    assert_eq!(unit_field(&run.report, "network", "driftCheck")["check"], "unknown");
    assert!(
        !run.stderr.contains("NYL-DRIFT-UNKNOWN"),
        "the failure is reported once: {}",
        run.stderr
    );
    assert_eq!(harness.show(OBSERVED, "observed/units/network/drift.yaml"), stored);
}

/// A reconcile cancelled during its drift check starts no further batch,
/// writes no observed commit, releases the lease, and exits 4 with
/// `NYL-RUN-CANCELLED`, as between waves. Catches a run that goes on to
/// select and execute after the signal, or that leaves its lease behind.
#[test]
fn test_a_reconcile_cancelled_during_its_drift_check_records_nothing() {
    let (harness, recorder) = Harness::recording();
    harness.init();
    assert_eq!(harness.reconcile(&[]).exit, 0);
    let observed = harness.tip(OBSERVED);
    let cancellation = Cancellation::new();
    *recorder.cancel.lock().unwrap() = Some(cancellation.clone());

    let mut job = harness.job(&[], cancellation);
    job.request.detect_drift = true;
    job.request.concurrency = 1;
    let report = harness.run(&job).environments.remove(0);
    assert_eq!(report.exit.code(), 4, "{report:#?}");
    let codes: Vec<Code> = report.errors.iter().map(|finding| finding.code).collect();
    assert_eq!(codes, [Code::RunCancelled], "{report:#?}");
    assert_eq!(recorder.seen.lock().unwrap().len(), 1, "one batch ran");
    assert_eq!(harness.tip(OBSERVED), observed, "a cancelled run records nothing");
    assert!(harness.coordination_refs("").is_empty(), "the lease is released");
}

/// Catches a driver's generic code and `detail` going missing between the
/// driver and what an operator or script reads: the unit's report entry, the
/// finding, the condition state records, and the exit code. A failed outcome
/// and a driver error before any effect both carry them, and the driver's own
/// fix replaces the engine's generic advice.
#[test]
fn test_a_drivers_code_and_detail_reach_the_report_the_finding_and_state() {
    let harness = Harness::new();
    harness.init();
    harness.script.push(
        unit("web-image"),
        DriverOperation::Reconcile,
        &Scripted::CodedFailure {
            code: Code::UnitNativeStateMissing,
            detail: "backend-state-missing".to_owned(),
        },
        1,
    );
    let failed = harness.reconcile(&[]);
    assert_eq!(failed.exit, 3, "{}", failed.stderr);
    assert_eq!(
        unit_field(&failed.report, "web-image", "code"),
        "NYL-UNIT-NATIVE-STATE-MISSING"
    );
    assert_eq!(
        unit_field(&failed.report, "web-image", "detail"),
        "backend-state-missing"
    );
    let observed = harness.show(OBSERVED, "observed/units/web-image.yaml");
    assert!(
        observed.contains("NYL-UNIT-NATIVE-STATE-MISSING: scripted coded reconcile failure"),
        "the stored condition keeps the code in front of the message:\n{observed}"
    );

    let recovered = harness.invoke(&["recover", "-e", "dev", "--unit", "web-image", "--retry", "-o", "json"]);
    assert_eq!(recovered.exit, 0, "{}", recovered.stderr);
    harness.script.push(
        unit("web-image"),
        DriverOperation::Reconcile,
        &Scripted::CodedError {
            code: Code::UnitAccessUndeclared,
            detail: "endpoint-missing".to_owned(),
            fix: "declare the registry endpoint".to_owned(),
        },
        1,
    );
    let refused = harness.reconcile(&[]);
    // A driver error before any effect blocks the unit: an error, not a failed unit.
    assert_eq!(refused.exit, 1, "{}", refused.stderr);
    assert_eq!(
        unit_field(&refused.report, "web-image", "code"),
        "NYL-UNIT-ACCESS-UNDECLARED"
    );
    assert_eq!(unit_field(&refused.report, "web-image", "detail"), "endpoint-missing");
    let errors = refused.report["environments"][0]["errors"].as_array().expect("errors");
    let finding = errors
        .iter()
        .find(|error| error["code"] == "NYL-UNIT-ACCESS-UNDECLARED")
        .unwrap_or_else(|| panic!("no finding with the driver's code in {errors:?}"));
    assert_eq!(finding["detail"], "endpoint-missing", "{finding}");
    assert_eq!(finding["fix"], "declare the registry endpoint", "{finding}");
    assert_eq!(
        finding["message"], "unit web-image: scripted coded reconcile error",
        "{finding}"
    );
}
