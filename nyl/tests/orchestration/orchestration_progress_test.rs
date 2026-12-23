//! Live events and summaries share the shell's normalized unit outcomes.
use crate::scenario;

use std::path::PathBuf;
use std::sync::Mutex;

use nyl_core::orchestration::progress::{ProgressObserver, UnitPhase, UnitProgress};
use nyl_core::orchestration::state::Operation;
use nyl_orchestration::run_report::EnvironmentRunReport;
use nyl_orchestration::shell::run::{self, Cancellation, RunContext, RunMode, TeardownTarget};
use nyl_units::process::ProcessRunner;
use scenario::shell::{command, project, Harness, ENVIRONMENT, NYL_TOML};

#[cfg(unix)]
#[test]
fn test_cli_unit_output_streams_or_logs_while_json_and_progress_stay_separate() {
    let unit = command(
        "logged",
        "printf from-tool; printf diagnostic >&2",
        "  idempotent: true\n",
    );
    let fixture = project(&[
        NYL_TOML,
        ("nyl/environment.yaml", ENVIRONMENT),
        ("nyl/unit.yaml", &unit),
    ]);
    let world = scenario::world::World::new(fixture.path());
    let checkout = world.fresh_clone("main");
    let logs = tempfile::TempDir::new().unwrap();
    let invoke = |args: &[&str]| {
        assert_cmd::Command::from_std(scenario::nyl_as_author(&checkout, args))
            .timeout(std::time::Duration::from_secs(60))
            .assert()
            .success()
            .get_output()
            .clone()
    };
    invoke(&["state", "init", "-e", "dev"]);
    for quiet in [false, true] {
        let mut args = vec![
            "reconcile",
            "-e",
            "dev",
            "-o",
            "json",
            "--unit",
            "logged",
            "--reapply",
            "--reason",
            "check output",
            "--unit-log-dir",
            logs.path().to_str().unwrap(),
        ];
        if quiet {
            args.push("--quiet-unit-output");
        }
        let output = invoke(&args);
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["environments"][0]["sourceRepository"], world.project_url());
        assert_eq!(report["environments"][0]["units"]["logged"]["result"], "executed");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("[dev/logged] starting Command"), "{stderr}");
        assert!(stderr.contains("[dev/logged] executed in"), "{stderr}");
        assert_eq!(stderr.contains("  [dev/logged] from-tool\n"), !quiet, "{stderr}");
    }
    let log = std::fs::read_to_string(logs.path().join("dev/logged.log")).unwrap();
    assert_eq!(log.matches("  [dev/logged] from-tool\n").count(), 2, "{log}");
    assert_eq!(log.matches("  [dev/logged] diagnostic\n").count(), 2, "{log}");
    let home = tempfile::TempDir::new().unwrap();
    let status = assert_cmd::Command::from_std(scenario::nyl_binary(
        &checkout,
        home.path(),
        &["status", "-e", "dev", "--color", "never"],
    ))
    .timeout(std::time::Duration::from_secs(60))
    .assert()
    .success()
    .get_output()
    .clone();
    let status = String::from_utf8(status.stdout).unwrap();
    assert!(
        status.contains(&format!("\n            {}\n", world.project_url())),
        "{status}"
    );
}

struct Events {
    events: Mutex<Vec<UnitProgress>>,
    fast_finished: PathBuf,
}

impl ProgressObserver for Events {
    fn observe(&self, event: &UnitProgress) {
        self.events.lock().unwrap().push(event.clone());
        if event.unit.unit.as_str() == "z-fast" && matches!(event.phase, UnitPhase::Finished { .. }) {
            // The slow command can finish only after the fast unit's end event.
            std::fs::write(&self.fast_finished, "finished").unwrap();
        }
    }
}

fn run(harness: &Harness, observer: &Events, mode: RunMode) -> EnvironmentRunReport {
    let mut job = harness.job(&[], Cancellation::default());
    job.request.mode = mode;
    let base = harness.context();
    let tools = ProcessRunner::new();
    let context = RunContext {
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
        progress: Some(observer),
        prompt: None,
        promotion_blocks: None,
    };
    run::reconcile(&context, &job.request).environments.remove(0)
}

#[test]
fn test_parallel_completion_keeps_dispatch_order_and_normalized_events() {
    let signal = tempfile::TempDir::new().unwrap();
    let events = Events {
        events: Mutex::new(Vec::new()),
        fast_finished: signal.path().join("fast-finished"),
    };
    // The bound only keeps a broken run from hanging (about five minutes):
    // the fast unit's end event comes after its state commit, which took
    // longer than ten seconds on loaded CI runners.
    let slow = command(
        "a-slow",
        &format!(
            "i=0; while [ ! -f \"{}\" ]; do i=$((i+1)); test \"$i\" -lt 30000 || exit 1; sleep 0.01; done",
            events.fast_finished.display()
        ),
        "  idempotent: true\n  teardown: [sh, -c, 'true']\n",
    );
    let fast = command("z-fast", "true", "  idempotent: true\n  teardown: [sh, -c, 'true']\n");
    let after = command(
        "b-after",
        "true",
        "  idempotent: true\n  dependsOn: [a-slow, z-fast]\n  teardown: [sh, -c, 'true']\n",
    );
    let project = project(&[
        NYL_TOML,
        ("nyl/environment.yaml", ENVIRONMENT),
        ("nyl/slow.yaml", &slow),
        ("nyl/fast.yaml", &fast),
        ("nyl/after.yaml", &after),
    ]);
    let harness = Harness::new(project.path(), false);
    harness.init();
    let report = run(&harness, &events, RunMode::Reconcile);
    assert_eq!(report.exit.code(), 0, "{report:#?}");
    let expected = ["a-slow", "z-fast", "b-after"];
    assert_eq!(
        report.unit_order.iter().map(|name| name.as_str()).collect::<Vec<_>>(),
        expected
    );
    let recorded = events.events.lock().unwrap().clone();
    let ends = recorded
        .iter()
        .filter(|event| matches!(event.phase, UnitPhase::Finished { .. }))
        .collect::<Vec<_>>();
    assert_eq!(
        ends.iter().map(|event| event.unit.unit.as_str()).collect::<Vec<_>>(),
        ["z-fast", "a-slow", "b-after"]
    );
    for event in ends {
        let UnitPhase::Finished {
            started,
            at,
            result,
            message,
        } = &event.phase
        else {
            unreachable!()
        };
        let entry = &report.units[&event.unit.unit];
        assert_eq!(Some(result), entry.result.as_ref());
        assert_eq!(message, &entry.message);
        assert!(at >= started);
    }
    events.events.lock().unwrap().clear();
    let current = run(&harness, &events, RunMode::Reconcile);
    assert_eq!(current.unit_order, report.unit_order);
    assert!(events.events.lock().unwrap().is_empty());
    let teardown = run(
        &harness,
        &events,
        RunMode::Teardown {
            target: TeardownTarget::All,
        },
    );
    assert_eq!(teardown.exit.code(), 0, "{teardown:#?}");
    assert_eq!(
        teardown.unit_order.iter().map(|name| name.as_str()).collect::<Vec<_>>(),
        ["b-after", "a-slow", "z-fast"]
    );
    assert!(events
        .events
        .lock()
        .unwrap()
        .iter()
        .all(|event| event.operation == Operation::Teardown));
}

#[test]
fn test_cli_color_policy_and_structured_diagnostic() {
    let unit = command("web", "true", "  idempotent: true\n");
    let fixture = project(&[
        NYL_TOML,
        ("nyl/environment.yaml", ENVIRONMENT),
        ("nyl/unit.yaml", &unit),
    ]);
    let world = scenario::world::World::new(fixture.path());
    let checkout = world.fresh_clone("main");
    let home = tempfile::TempDir::new().unwrap();
    let run = |args: &[&str]| {
        let command = if args[0] == "state" {
            scenario::nyl_as_author(&checkout, args)
        } else {
            scenario::nyl_binary(&checkout, home.path(), args)
        };
        assert_cmd::Command::from_std(command)
            .timeout(std::time::Duration::from_secs(60))
            .assert()
            .get_output()
            .clone()
    };
    assert!(run(&["state", "init", "-e", "dev"]).status.success());
    let plain = run(&["get", "units", "--color", "never"]);
    let colored = run(&["get", "units", "--color", "always"]);
    assert_eq!(
        plain.status.code(),
        colored.status.code(),
        "{}",
        String::from_utf8_lossy(&plain.stderr)
    );
    assert!(!plain.stdout.is_empty(), "{}", String::from_utf8_lossy(&plain.stderr));
    let plain = String::from_utf8(plain.stdout).unwrap();
    let colored = String::from_utf8(colored.stdout).unwrap();
    assert!(colored.contains("\x1b[1mNAME\x1b[0m"), "{colored:?}");
    assert_eq!(
        colored
            .replace("\x1b[1m", "")
            .replace("\x1b[2m", "")
            .replace("\x1b[0m", ""),
        plain
    );
    assert!(run(&["state", "delete", "-e", "dev", "--reason", "decommission"])
        .status
        .success());
    let plain = run(&["status", "-e", "dev", "--color", "never"]);
    let colored = run(&["status", "-e", "dev", "--color", "always", "-o", "json"]);
    let automatic = run(&["status", "-e", "dev", "--color", "auto", "-o", "json"]);
    let _: serde_json::Value = serde_json::from_slice(&colored.stdout).unwrap();
    let plain = String::from_utf8(plain.stderr).unwrap();
    let colored = String::from_utf8(colored.stderr).unwrap();
    let automatic = String::from_utf8(automatic.stderr).unwrap();
    assert_eq!(automatic, plain);
    assert!(colored.contains("\x1b[1;31merror\x1b[0m"), "{colored:?}");
    assert!(
        plain.contains("Start over") && plain.contains("Decommission") && plain.contains("NYL-STATE-DELETED"),
        "{plain}"
    );
}
