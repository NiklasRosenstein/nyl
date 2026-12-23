//! `nyl state` and `nyl lease` through the binary, in the scenario test world
//! with the walkthroughs' shared project: state lives in `project.git`, as
//! its Environment's GitRepository names.

use crate::scenario;

use std::path::Path;
use std::sync::Arc;

use assert_cmd::Command;
use nyl_core::orchestration::ids::RunId;
use nyl_core::orchestration::ports::StateStore as _;
use nyl_core::orchestration::state::{Lease, LeaseKind, Operation, StateV1};
use nyl_orchestration::testing::FakeClock;
use predicates::prelude::*;
use scenario::runner::AUTHOR;
use scenario::shell;
use scenario::world::{git_output, World};

fn project() -> std::path::PathBuf {
    scenario::shell::shared_project()
}

/// `nyl <args>` in `checkout`, with a home that holds no Git configuration.
fn bare_nyl(checkout: &Path, home: &Path, args: &[&str]) -> Command {
    Command::from_std(scenario::nyl_binary(checkout, home, args))
}

/// `nyl <args> --author <AUTHOR>` in `checkout`.
fn nyl(checkout: &Path, args: &[&str]) -> Command {
    Command::from_std(scenario::nyl_as_author(checkout, args))
}

#[test]
fn test_source_repository_context_strips_credentials_and_falls_back_to_the_checkout() {
    let world = World::new(&project());
    let checkout = world.fresh_clone("main");
    git_output(
        &checkout,
        &[
            "remote",
            "set-url",
            "origin",
            "https://user:source-secret@example.com/source.git",
        ],
    );
    let session = nyl_cli::orchestration::session::Session::open(&checkout, "dev")
        .unwrap_or_else(|_| panic!("project should resolve"));
    assert_eq!(session.resolved.source_repository, "https://example.com/source.git");
    git_output(&checkout, &["remote", "remove", "origin"]);
    let session = nyl_cli::orchestration::session::Session::open(&checkout, "dev")
        .unwrap_or_else(|_| panic!("project should resolve"));
    assert_eq!(
        Path::new(&session.resolved.source_repository).canonicalize().unwrap(),
        checkout.canonicalize().unwrap()
    );
}

#[test]
fn test_state_init_writes_state_once_to_the_configured_repository() {
    let world = World::new(&project());
    let checkout = world.fresh_clone("main");
    nyl(&checkout, &["state", "init", "-e", "dev"])
        .assert()
        .success()
        .stdout(predicate::str::contains("state-init dev: done"));
    let record = git_output(&world.bare(), &["show", "refs/heads/nyl/dev/desired:state.yaml"]);
    assert!(
        record.contains("kind: StateRecord") && record.contains("environment: dev"),
        "{record}"
    );
    assert!(git_output(&world.bare(), &["show", "refs/heads/nyl/dev/observed:state.yaml"]).contains("StateRecord"));
    let message = git_output(
        &world.bare(),
        &["log", "-1", "--format=%B", "refs/heads/nyl/dev/desired"],
    );
    assert!(message.contains("Nyl-Operation: state-init"), "{message}");
    // The commit is written by --author, as author and committer.
    let signature = git_output(
        &world.bare(),
        &[
            "log",
            "-1",
            "--format=%an <%ae>|%cn <%ce>",
            "refs/heads/nyl/dev/desired",
        ],
    );
    assert_eq!(signature, format!("{AUTHOR}|{AUTHOR}"));
    // The configured file repository holds state and coordination is released.
    assert!(git_output(&world.bare(), &["for-each-ref", "refs/nyl/"]).is_empty());

    // From another job, state that exists stays as it is.
    let again = world.fresh_clone("main");
    nyl(&again, &["state", "init", "-e", "dev", "-o", "json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"outcome\": \"unchanged\""));
}

/// Initialization provisions local backing storage before taking its lease.
/// Contract: design/orchestration-core.md#initialization-and-moves.
#[test]
fn test_state_init_creates_a_missing_local_repository_and_is_idempotent() {
    let world = World::new(&project());
    let checkout = world.fresh_clone("main");
    let state_path = world.scenario_tmp().join("local state").join("state.git");
    let url = reqwest::Url::from_file_path(&state_path).unwrap().to_string();
    std::fs::write(
        checkout.join("nyl/local.yaml"),
        format!(
            "apiVersion: gitops.nyl/v1\nkind: Environment\nmetadata: {{name: local}}\nspec:\n  state:\n    repository:\n      repoURL: {url}\n"
        ),
    )
    .unwrap();

    // Other state operations must not provision a missing repository.
    nyl(&checkout, &["state", "forget", "-e", "local", "--unit", "network"])
        .assert()
        .code(1);
    assert!(!state_path.exists());

    nyl(&checkout, &["state", "init", "-e", "local"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "location: {url} (nyl/local/desired and nyl/local/observed, coordination refs/nyl/)"
        )));
    assert!(git2::Repository::open(&state_path).unwrap().is_bare());
    for side in ["desired", "observed"] {
        assert!(git_output(
            &state_path,
            &["show", &format!("refs/heads/nyl/local/{side}:state.yaml")]
        )
        .contains("environment: local"));
    }
    let before = git_output(&state_path, &["for-each-ref", "refs/heads/nyl/"]);
    nyl(&checkout, &["state", "init", "-e", "local", "-o", "json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"outcome\": \"unchanged\""))
        .stdout(predicate::str::contains(format!("\"location\": \"{url} (")));
    assert_eq!(git_output(&state_path, &["for-each-ref", "refs/heads/nyl/"]), before);
    assert!(git_output(&world.bare(), &["for-each-ref", "refs/heads/nyl/"]).is_empty());
}

/// State commits need an identity: `--author`, else the clone's Git
/// configuration. Without either, a writing command refuses with a code
/// whose fix names both, instead of committing as an invented identity.
#[test]
fn test_state_commands_take_their_identity_from_author_or_git_config() {
    let world = World::new(&project());
    let checkout = world.fresh_clone("main");
    let home = world.scenario_tmp().join("empty-home");
    std::fs::create_dir_all(&home).unwrap();
    bare_nyl(&checkout, &home, &["state", "init", "-e", "dev"])
        .assert()
        .code(1)
        .stderr(
            predicate::str::contains("NYL-COMMIT-IDENTITY-MISSING")
                .and(predicate::str::contains("--author"))
                .and(predicate::str::contains("user.name")),
        );
    assert!(git_output(&world.bare(), &["for-each-ref", "refs/heads/nyl/"]).is_empty());

    git_output(&checkout, &["config", "user.name", "Clone User"]);
    git_output(&checkout, &["config", "user.email", "clone@example.invalid"]);
    bare_nyl(&checkout, &home, &["state", "init", "-e", "dev"])
        .assert()
        .success();
    let signature = git_output(
        &world.bare(),
        &["log", "-1", "--format=%an <%ae>", "refs/heads/nyl/dev/desired"],
    );
    assert_eq!(signature, "Clone User <clone@example.invalid>");
}

#[test]
fn test_state_commands_refuse_with_stable_codes_and_exit_categories() {
    let world = World::new(&project());
    let checkout = world.fresh_clone("main");
    // No state yet: exit 1, naming state init.
    nyl(&checkout, &["state", "forget", "-e", "dev", "--unit", "database"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("NYL-STATE-MISSING").and(predicate::str::contains("nyl state init -e dev")));
    nyl(&checkout, &["state", "init", "-e", "prod"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("NYL-ENVIRONMENT-UNKNOWN"));

    nyl(&checkout, &["state", "init", "-e", "dev"]).assert().success();
    // A --from name no GitRepository declares fails instead of passing as a URL.
    nyl(&checkout, &["state", "move", "-e", "dev", "--from", "statee"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("GitRepository \"statee\" was not found"));
    nyl(&checkout, &["state", "forget", "-e", "dev", "--unit", "database"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("NYL-UNIT-UNKNOWN"));

    // A lease another runner holds makes every state command wait: exit 2.
    let lease = Lease {
        api_version: StateV1,
        kind: LeaseKind,
        run: RunId::new("0192f0c4-8d0a-7c3e-9a51-3c1f0e7d2b90").unwrap(),
        runner: "https://ci.example.com/runs/1".to_owned(),
        operation: Operation::Reconcile,
        units: Vec::new(),
        deadline: "2999-01-01T00:00:00Z".parse().unwrap(),
        taken_at: shell::start(),
        broken: None,
    };
    let clock = Arc::new(FakeClock::new(shell::start()));
    shell::git_store(&world.fresh_clone("main"), &clock)
        .take_lease(&shell::location(&world), &shell::dev(), &lease, None)
        .unwrap();
    nyl(&checkout, &["state", "init", "-e", "dev", "--fresh"])
        .assert()
        .code(2)
        .stderr(
            predicate::str::contains("NYL-LEASE-HELD").and(predicate::str::contains("https://ci.example.com/runs/1")),
        );
}

/// "Runs and leases" items 1 and 8: a broken lease refuses every state
/// command (exit 2, naming `nyl recover -e dev`) until an import records
/// the break; `nyl recover -e dev` is that import. The fake kinds stand in
/// for the shared project's units, which the import resolves.
#[cfg(feature = "test-kinds")]
#[test]
fn test_a_broken_lease_refuses_state_commands_until_recover_imports_it() {
    let world = World::new(&project());
    let checkout = world.fresh_clone("main");
    nyl(&checkout, &["state", "init", "-e", "dev"]).assert().success();
    let lease = Lease {
        api_version: StateV1,
        kind: LeaseKind,
        run: RunId::new("0192f0c4-8d0a-7c3e-9a51-3c1f0e7d2b90").unwrap(),
        runner: "https://ci.example.com/runs/1".to_owned(),
        operation: Operation::StateInit,
        units: Vec::new(),
        deadline: "2999-01-01T00:00:00Z".parse().unwrap(),
        taken_at: shell::start(),
        broken: None,
    };
    let clock = Arc::new(FakeClock::new(shell::start()));
    shell::git_store(&world.fresh_clone("main"), &clock)
        .take_lease(&shell::location(&world), &shell::dev(), &lease, None)
        .unwrap();
    nyl(&checkout, &["lease", "break", "-e", "dev", "--reason", "runner lost"])
        .assert()
        .success()
        .stdout(predicate::str::contains("lease-break dev: done"));
    nyl(&checkout, &["state", "init", "-e", "dev", "--fresh"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("NYL-LEASE-BROKEN").and(predicate::str::contains("nyl recover -e dev")));
    // The broken holder left no run ref: recover imports nothing and
    // records the break once, in its transition commit.
    nyl(&checkout, &["recover", "-e", "dev", "--reason", "runner gone"])
        .assert()
        .success()
        .stdout(predicate::str::contains("recover dev: done"));
    let message = ["desired", "observed"]
        .iter()
        .map(|side| {
            git_output(
                &world.bare(),
                &["log", "-1", "--format=%B", &format!("refs/heads/nyl/dev/{side}")],
            )
        })
        .find(|message| message.starts_with("nyl: recover dev"))
        .expect("recover wrote a transition commit");
    assert!(
        message.starts_with("nyl: recover dev")
            && message.contains("leaseBroken:")
            && message.contains("runner lost")
            && message.contains("Nyl-Reason: runner gone"),
        "{message}"
    );
    assert!(git_output(&world.bare(), &["for-each-ref", "refs/nyl/"]).is_empty());
    nyl(&checkout, &["state", "init", "-e", "dev", "--fresh"])
        .assert()
        .success();
}

#[test]
fn test_validate_rejects_state_refs_git_cannot_hold_together() {
    let world = World::new(&project());
    let checkout = world.fresh_clone("main");
    // A shared branch nyl/dev would be the directory of dev's nyl/dev/desired.
    std::fs::write(
        checkout.join("nyl/previews.yaml"),
        "apiVersion: gitops.nyl/v1\nkind: Environment\nmetadata:\n  name: previews\nspec:\n  unitSelector:\n    matchLabels:\n      preview: 'true'\n  state:\n    repositoryRef:\n      name: platform\n    desiredRef: nyl/dev\n    observedRef: nyl/dev\n    path: previews\n",
    )
    .unwrap();
    bare_nyl(&checkout, &world.scenario_tmp(), &["validate"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("NYL-STATE-REF-CONFLICT").and(predicate::str::contains("refs/heads/nyl/dev")));
}

/// Commands run in-process over the production wiring: the wiring's author
/// writes the commit, and the outcome carries the typed report and exit
/// instead of printing and exiting. Refusals and the other in-process
/// commands are covered through the binary and by the tier-1 scenarios.
#[test]
fn test_state_commands_run_in_process_with_the_wiring_author() {
    use clap::Parser as _;
    use nyl_cli::cli::Cli;
    use nyl_cli::orchestration::run::{ProcessWiring, Wiring};

    let world = World::new(&project());
    let checkout = world.fresh_clone("main");
    let owned = ProcessWiring::new();
    let mut wiring = Wiring::from_process(&owned).unwrap();
    wiring.author = Some(AUTHOR.parse().unwrap());
    let path = checkout.to_str().unwrap();

    let cli = Cli::try_parse_from(["nyl", "state", "init", "-e", "dev", "-o", "json", path]).unwrap();
    let outcome = cli.execute_in_process(&wiring).unwrap();
    assert_eq!(outcome.exit, 0, "{}", outcome.stderr);
    assert_eq!(outcome.report["outcome"], "done");
    let signature = git_output(
        &world.bare(),
        &["log", "-1", "--format=%an <%ae>", "refs/heads/nyl/dev/desired"],
    );
    assert_eq!(signature, AUTHOR);
}

/// Only writing commands need a commit identity: reconcile refuses without
/// one before writing anything, while plan and status read state with none.
/// The fake kinds stand in for the shared project's OpenTofu and image units.
#[cfg(feature = "test-kinds")]
#[test]
fn test_reconcile_needs_an_identity_and_plan_and_status_do_not() {
    let world = World::new(&project());
    let checkout = world.fresh_clone("main");
    nyl(&checkout, &["state", "init", "-e", "dev"]).assert().success();
    let tips = || git_output(&world.bare(), &["for-each-ref", "refs/heads/nyl/"]);
    let before = tips();
    let home = world.scenario_tmp().join("empty-home");
    std::fs::create_dir_all(&home).unwrap();

    bare_nyl(&checkout, &home, &["reconcile", "-e", "dev"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("NYL-COMMIT-IDENTITY-MISSING").and(predicate::str::contains("--author")));
    assert_eq!(tips(), before, "reconcile without an identity wrote state");
    assert!(git_output(&world.bare(), &["for-each-ref", "refs/nyl/"]).is_empty());

    // The plan is incomplete (exit 2): database and kubernetes wait for receipts.
    bare_nyl(&checkout, &home, &["plan", "-e", "dev"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("NYL-COMMIT-IDENTITY-MISSING").not());
    bare_nyl(&checkout, &home, &["status", "-e", "dev"])
        .assert()
        .stderr(predicate::str::contains("NYL-COMMIT-IDENTITY-MISSING").not())
        .code(predicate::ne(1));
    assert_eq!(tips(), before, "plan or status wrote state");
}

#[cfg(feature = "test-kinds")]
fn replace_state_repository(text: &str, repository: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let state = "  state:\n    repositoryRef: {name: platform}";
    assert!(
        text.contains(state),
        "the project declares the expected state repository"
    );
    text.replace(state, &format!("  state:\n    repository: {{repoURL: '{repository}'}}"))
}

#[cfg(feature = "test-kinds")]
#[test]
fn test_state_fixture_replaces_repository_in_crlf_checkout() {
    let text = "spec:\r\n  state:\r\n    repositoryRef: {name: platform}\r\n";
    assert_eq!(
        replace_state_repository(text, "file:///state.git"),
        "spec:\n  state:\n    repository: {repoURL: 'file:///state.git'}\n"
    );
}

#[cfg(feature = "test-kinds")]
fn project_with_state(world: &World, repository: &str) -> std::path::PathBuf {
    let checkout = world.fresh_clone("main");
    let path = checkout.join("nyl/platform.yaml");
    let text = replace_state_repository(&std::fs::read_to_string(path).unwrap(), repository);
    world.commit_files("main", "Configure state repository", &[("nyl/platform.yaml", &text)]);
    world.fresh_clone("main")
}

#[cfg(feature = "test-kinds")]
#[test]
fn test_absolute_path_state_uses_configured_repository() {
    let world = World::new(&project());
    let state_path = world.scenario_tmp().join("state.git");
    git2::Repository::init_bare(&state_path).unwrap();
    let checkout = project_with_state(&world, &state_path.to_string_lossy());

    let cache = world.scenario_tmp().join("cache");
    nyl(&checkout, &["state", "init", "-e", "dev"])
        .env("NYL_CACHE_DIR", &cache)
        .assert()
        .success();
    bare_nyl(
        &checkout,
        &checkout.with_extension("home"),
        &["status", "-e", "dev", "--local"],
    )
    .env("NYL_CACHE_DIR", &cache)
    .assert()
    .success();
    assert!(git_output(&state_path, &["show", "refs/heads/nyl/dev/desired:state.yaml"]).contains("StateRecord"));
    assert!(
        !cache.join("state").exists(),
        "local state uses its own object database"
    );
}

#[cfg(feature = "test-kinds")]
#[test]
fn test_foreign_file_state_uses_configured_repository_without_touching_source_refs() {
    let world = World::new(&project());
    let state_path = world.scenario_tmp().join("state.git");
    git2::Repository::init_bare(&state_path).unwrap();
    let state_url = reqwest::Url::from_file_path(&state_path).unwrap().to_string();
    let checkout = project_with_state(&world, &state_url);
    let head = git_output(&checkout, &["rev-parse", "HEAD"]);
    git_output(&checkout, &["update-ref", "refs/heads/nyl/dev/desired", &head]);
    nyl(&checkout, &["state", "init", "-e", "dev"])
        .assert()
        .success()
        .stdout(predicate::str::contains(&state_url));
    assert!(git_output(&state_path, &["show", "refs/heads/nyl/dev/desired:state.yaml"]).contains("StateRecord"));
    nyl(&checkout, &["reconcile", "-e", "dev", "--local"])
        .assert()
        .success();
    bare_nyl(
        &checkout,
        &checkout.with_extension("home"),
        &["status", "-e", "dev", "--local"],
    )
    .assert()
    .success()
    .stdout(predicate::str::contains(&state_url));
    assert_eq!(
        git_output(&checkout, &["rev-parse", "refs/heads/nyl/dev/desired"]),
        head
    );
}

#[cfg(feature = "test-kinds")]
#[test]
fn test_cached_remote_state_offline_and_guarded_reset() {
    let world = World::new(&project());
    let state_path = world.scenario_tmp().join("remote-state.git");
    git2::Repository::init_bare(&state_path).unwrap();
    let state_url = "https://state.invalid/state.git";
    let checkout = project_with_state(&world, state_url);
    let config = world.scenario_tmp().join("gitconfig");
    let local_url = reqwest::Url::from_file_path(&state_path).unwrap().to_string();
    std::fs::write(&config, format!("[url \"{local_url}\"]\n    insteadOf = {state_url}\n")).unwrap();
    let cache = world.scenario_tmp().join("cache");
    let command = |args: &[&str]| {
        let home = checkout.with_extension("home");
        std::fs::create_dir_all(&home).unwrap();
        let mut command = bare_nyl(&checkout, &home, args);
        if args.first() != Some(&"status") {
            command.args(["--author", AUTHOR]);
        }
        command.env("GIT_CONFIG_GLOBAL", &config).env("NYL_CACHE_DIR", &cache);
        command
    };
    command(&["status", "-e", "dev", "--local"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("run an online state command first"));
    command(&["state", "init", "-e", "dev"]).assert().success();
    let remote_before = git_output(&state_path, &["rev-parse", "refs/heads/nyl/dev/desired"]);
    let offline_remote = world.scenario_tmp().join("offline-state.git");
    std::fs::rename(&state_path, &offline_remote).unwrap();
    std::fs::write(checkout.join("nyl/units.yaml"), "apiVersion: units.gitops.nyl/v1\nkind: Command\nmetadata: {name: local-check, labels: {dev: 'true'}}\nspec: {command: [sh, -c, 'true'], idempotent: true}\n").unwrap();
    command(&["reconcile", "-e", "dev", "--local", "--worktree"])
        .assert()
        .success();
    command(&["status", "-e", "dev", "--local"]).assert().success();
    assert_eq!(
        git_output(&offline_remote, &["rev-parse", "refs/heads/nyl/dev/desired"]),
        remote_before
    );
    std::fs::rename(&offline_remote, &state_path).unwrap();
    command(&["status", "-e", "dev"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unpublished"));
    let cache_repo = std::fs::read_dir(cache.join("state"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let local_tip = git_output(&cache_repo, &["rev-parse", "refs/heads/nyl/dev/desired"]);
    let pending = "refs/nyl/dev/runs/0192f0c4-8d0a-7c3e-9a51-3c1f0e7d2b91";
    git_output(&cache_repo, &["update-ref", pending, &local_tip]);
    command(&["state", "reset", "-e", "dev", "--local", "--discard-all"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("recover it with --local"));
    assert_eq!(git_output(&cache_repo, &["rev-parse", pending]), local_tip);
    git_output(&cache_repo, &["update-ref", "-d", pending]);
    command(&["state", "reset", "-e", "dev", "--local", "--discard-all"])
        .assert()
        .success();
    command(&["status", "-e", "dev"]).assert().success();
}
