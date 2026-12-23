//! Shared conformance suite run against every built-in unit driver.
//!
//! Protects the generic driver contract in
//! [implementation-architecture.md](../../../../design/implementation-architecture.md)
//! and [orchestration-core.md](../../../../design/orchestration-core.md#drivers):
//! - Registration metadata and JSON Schema validity
//! - Spec validation (accepts valid specs, rejects malformed / unknown fields)
//! - `Supported::Unsupported` discipline for unadvertised capabilities
//! - Attestation subset invariant (`running_attestations ⊆ attestations`)
//! - Credential environment isolation (no ambient or undeclared variable leakage)
//! - Deterministic `ownership_scopes` and `execution_key_inputs`

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nyl_core::constants::API_VERSION_UNITS;
use nyl_core::orchestration::driver::{
    DriverOperation, ExecutionContext, ResolutionContext, Supported, UnknownIncarnations,
};
use nyl_core::orchestration::ids::{CommitId, EnvironmentName, ExecutionKey, RunId, Uid, UnitAddress, UnitName};
use nyl_core::orchestration::instance::NO_INSTANCES;
use nyl_core::orchestration::ports::FrozenClock;
use nyl_core::orchestration::state::{
    DesiredUnit, DesiredUnitKind, Lifecycle, Readiness, Receipt, StateV1, UnitIdentity,
};
use nyl_core::orchestration::time::Timestamp;
use nyl_units::process::ProcessRunner;
use nyl_units::registry;
use serde_json::{json, Value};
use tempfile::TempDir;

struct DriverCase {
    kind: &'static str,
    minimal_spec: Value,
    /// Whether `execution_key_inputs` can be called offline against a bare
    /// worktree containing only `nyl.toml` and fixture directories.
    can_resolve_offline: bool,
}

fn builtin_cases() -> Vec<DriverCase> {
    vec![
        DriverCase {
            kind: "Command",
            minimal_spec: json!({
                "command": ["true"]
            }),
            can_resolve_offline: true,
        },
        DriverCase {
            kind: "OciImage",
            minimal_spec: json!({
                "context": { "path": "app" },
                "repository": "registry.example.com/team/app"
            }),
            can_resolve_offline: true,
        },
        DriverCase {
            kind: "Terraform",
            minimal_spec: json!({
                "source": { "path": "infra" }
            }),
            can_resolve_offline: true,
        },
        DriverCase {
            kind: "OpenTofu",
            minimal_spec: json!({
                "source": { "path": "infra" }
            }),
            can_resolve_offline: true,
        },
        DriverCase {
            kind: "KubernetesPublication",
            minimal_spec: json!({
                "target": "dev"
            }),
            // Resolving a KubernetesPublication compiles a full DeploymentTarget
            // and is covered by `kubernetes_publication_test`.
            can_resolve_offline: false,
        },
    ]
}

fn fixed_now() -> Timestamp {
    "2026-01-01T00:00:00Z".parse().unwrap()
}

fn sample_desired(kind: &str, spec: Value) -> DesiredUnit {
    DesiredUnit {
        api_version: StateV1,
        kind: DesiredUnitKind,
        unit: UnitIdentity {
            environment: EnvironmentName::new("dev").unwrap(),
            name: UnitName::new("conformance").unwrap(),
            uid: Some(Uid::new("00000000-0000-7000-8000-000000000001").unwrap()),
            api_version: API_VERSION_UNITS.to_owned(),
            kind: kind.to_owned(),
        },
        lifecycle: Lifecycle::Active,
        source_commit: Some(CommitId::new("a".repeat(40)).unwrap()),
        source_revision: Some(CommitId::new("a".repeat(40)).unwrap()),
        spec: spec.clone(),
        resolved_spec: Some(spec),
        provenance: BTreeMap::new(),
        execution_key: Some(ExecutionKey::from_digest_of(b"conformance")),
        fingerprint: None,
        attestations: Vec::new(),
        readiness: Readiness::Ready,
    }
}

fn sample_receipt(unit: &DesiredUnit) -> Receipt {
    let now = fixed_now();
    Receipt {
        execution_key: unit.execution_key.clone().unwrap(),
        behavior_version: 1,
        run: RunId::new("00000000-0000-7000-8000-000000000002").unwrap(),
        read_desired: None,
        started_at: now,
        finished_at: now,
        versions: BTreeMap::new(),
        approval: None,
        provenance: BTreeMap::new(),
        outputs: json!({}),
        artifacts: Vec::new(),
        warnings: Vec::new(),
    }
}

struct FixtureWorktree {
    root: TempDir,
    clock: FrozenClock,
}

impl FixtureWorktree {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let wt = root.path().join("worktree");
        std::fs::create_dir_all(wt.join("app")).unwrap();
        std::fs::create_dir_all(wt.join("infra")).unwrap();
        std::fs::create_dir_all(root.path().join("temp")).unwrap();
        std::fs::create_dir_all(root.path().join("cache")).unwrap();
        std::fs::write(wt.join("nyl.toml"), "").unwrap();
        std::fs::write(wt.join("app/Dockerfile"), "FROM scratch\n").unwrap();
        std::fs::write(wt.join("infra/main.tf"), "# empty\n").unwrap();
        Self {
            root,
            clock: FrozenClock(fixed_now()),
        }
    }

    fn worktree(&self) -> PathBuf {
        self.root.path().join("worktree")
    }

    fn execution_context<'a>(&'a self, tools: &'a ProcessRunner) -> ExecutionContext<'a> {
        let now = fixed_now();
        ExecutionContext {
            instances: &NO_INSTANCES,
            clock: &self.clock,
            source_roots: BTreeMap::new(),
            secrets: BTreeMap::new(),
            artifacts: BTreeMap::new(),
            interactive: false,
            unit: "dev/conformance".parse::<UnitAddress>().unwrap(),
            operation: DriverOperation::Reconcile,
            worktree: self.worktree(),
            project_dir: self.worktree(),
            temp_dir: self.root.path().join("temp"),
            env: BTreeMap::new(),
            approved_digest: None,
            deadline: now + chrono::Duration::seconds(30),
            now,
            observed: None,
            tools,
            commit_identity: None,
            cache_dir: self.root.path().join("cache"),
            teardown_wait: None,
            incarnations: &UnknownIncarnations,
            dirty_source: false,
        }
    }

    fn resolution_context<'a>(&self, tools: &'a ProcessRunner) -> ResolutionContext<'a> {
        let now = fixed_now();
        ResolutionContext {
            instances: &NO_INSTANCES,
            source_roots: BTreeMap::new(),
            environment: EnvironmentName::new("dev").unwrap(),
            worktree: self.worktree(),
            project_dir: self.worktree(),
            env: BTreeMap::new(),
            deadline: now + chrono::Duration::seconds(30),
            now,
            tools,
            cache_dir: self.root.path().join("cache"),
        }
    }
}

fn builtin_drivers() -> nyl_core::orchestration::driver::DriverSet {
    let mut descriptors = nyl_render::resources::catalog::resource_catalogue();
    descriptors.extend_from_slice(nyl_units::catalog::RESOURCES);
    let catalogue = nyl_render::config::ResourceCatalogue(descriptors);
    registry::builtin(catalogue)
}

#[test]
fn test_conformance_covers_every_builtin_driver() {
    let drivers = builtin_drivers();
    let cases = builtin_cases();

    // Every case must be registered as a built-in driver.
    for case in &cases {
        let driver = drivers
            .get(API_VERSION_UNITS, case.kind)
            .unwrap_or_else(|| panic!("expected built-in driver for kind {}", case.kind));
        assert_eq!(driver.api_version(), API_VERSION_UNITS);
        assert_eq!(driver.kind(), case.kind);
        assert!(
            driver.behavior_version() >= 1,
            "{} behavior_version must be >= 1",
            case.kind
        );
        assert!(
            driver.default_timeout().as_secs() > 0,
            "{} default_timeout must be positive",
            case.kind
        );
    }

    // Every built-in unit descriptor in `nyl_units::catalog::RESOURCES` must have a conformance case.
    let covered: BTreeSet<&str> = cases.iter().map(|c| c.kind).collect();
    for descriptor in nyl_units::catalog::RESOURCES {
        assert!(
            covered.contains(descriptor.name),
            "built-in kind {} is missing from driver_conformance_test::builtin_cases()",
            descriptor.name
        );
    }
}

#[test]
fn test_conformance_schema_and_spec_validation() {
    let drivers = builtin_drivers();

    for case in builtin_cases() {
        let driver = drivers.get(API_VERSION_UNITS, case.kind).unwrap();

        // spec_schema() must serialize cleanly to a JSON object.
        let schema_json = serde_json::to_value(driver.spec_schema())
            .unwrap_or_else(|e| panic!("{} spec_schema failed to serialize: {e}", case.kind));
        assert!(
            schema_json.is_object(),
            "{} spec_schema must serialize to a JSON object",
            case.kind
        );

        // Minimal valid spec must pass validate_spec().
        driver
            .validate_spec(&case.minimal_spec)
            .unwrap_or_else(|e| panic!("{} rejected its minimal valid spec: {e}", case.kind));

        // Non-object specs must fail validate_spec().
        for invalid in [json!(null), json!("string"), json!(42), json!([])] {
            let err = driver
                .validate_spec(&invalid)
                .expect_err(&format!("{} accepted non-object spec {invalid}", case.kind));
            assert!(!err.is_empty(), "{} returned empty error for {invalid}", case.kind);
        }

        // Unknown fields must be rejected.
        let mut with_unknown = case.minimal_spec.clone();
        with_unknown
            .as_object_mut()
            .unwrap()
            .insert("unknownConformanceField".to_owned(), json!(true));
        let err = driver
            .validate_spec(&with_unknown)
            .expect_err(&format!("{} accepted unknown field", case.kind));
        assert!(!err.is_empty(), "{} returned empty error for unknown field", case.kind);
    }
}

#[test]
fn test_conformance_unadvertised_capabilities_return_unsupported() {
    let drivers = builtin_drivers();
    let fixture = FixtureWorktree::new();
    let tools = ProcessRunner::new();
    let ctx = fixture.execution_context(&tools);

    for case in builtin_cases() {
        let driver = drivers.get(API_VERSION_UNITS, case.kind).unwrap();
        let caps = driver.capabilities(&case.minimal_spec);
        let unit = sample_desired(case.kind, case.minimal_spec.clone());
        let receipt = sample_receipt(&unit);

        if !caps.plan {
            assert!(
                matches!(driver.plan(&ctx, &unit), Ok(Supported::Unsupported)),
                "{} does not advertise plan but did not return Supported::Unsupported",
                case.kind
            );
        }
        if !caps.detect_drift {
            assert!(
                matches!(driver.detect_drift(&ctx, &unit, &receipt), Ok(Supported::Unsupported)),
                "{} does not advertise detect_drift but did not return Supported::Unsupported",
                case.kind
            );
        }
        if !caps.attest {
            assert!(
                matches!(driver.attest(&ctx, &unit, &receipt), Ok(Supported::Unsupported)),
                "{} does not advertise attest but did not return Supported::Unsupported",
                case.kind
            );
        }
        if !caps.observed_values {
            assert!(
                matches!(driver.observe(&ctx, &unit, &receipt), Ok(Supported::Unsupported)),
                "{} does not advertise observed_values but did not return Supported::Unsupported",
                case.kind
            );
        }
        if !caps.inspect {
            assert!(
                matches!(driver.inspect(&ctx, &unit), Ok(Supported::Unsupported)),
                "{} does not advertise inspect but did not return Supported::Unsupported",
                case.kind
            );
        }
        if !caps.teardown {
            assert!(
                matches!(driver.teardown(&ctx, &unit), Ok(Supported::Unsupported)),
                "{} does not advertise teardown but did not return Supported::Unsupported",
                case.kind
            );
        }
        if !caps.build {
            assert!(
                matches!(driver.build(&ctx, &unit, &[]), Ok(Supported::Unsupported)),
                "{} does not advertise build but did not return Supported::Unsupported",
                case.kind
            );
        }
        if caps.exec.is_none() {
            assert!(
                matches!(driver.exec(&ctx, &unit, &[]), Ok(Supported::Unsupported)),
                "{} does not advertise exec but did not return Supported::Unsupported",
                case.kind
            );
        }
    }
}

#[test]
fn test_conformance_attestations_credentials_and_determinism() {
    let drivers = builtin_drivers();
    let fixture = FixtureWorktree::new();
    let tools = ProcessRunner::new();
    let res_ctx = fixture.resolution_context(&tools);
    let env_name = EnvironmentName::new("dev").unwrap();

    for case in builtin_cases() {
        let driver = drivers.get(API_VERSION_UNITS, case.kind).unwrap();

        // running_attestations must be a subset of attestations.
        let all_attestations: BTreeSet<String> = driver.attestations(&case.minimal_spec).into_iter().collect();
        for running in driver.running_attestations(&case.minimal_spec) {
            assert!(
                all_attestations.contains(&running),
                "{} running_attestation {running:?} is not in attestations()",
                case.kind
            );
        }

        // secret_refs must succeed and credential_environment must never leak undeclared or ambient env vars.
        let refs = driver
            .secret_refs(&case.minimal_spec)
            .unwrap_or_else(|e| panic!("{} secret_refs failed on minimal spec: {e}", case.kind));
        assert!(
            refs.is_empty(),
            "{} minimal spec should not require secrets, got {refs:?}",
            case.kind
        );

        let empty_env = driver.credential_environment(&case.minimal_spec, &BTreeMap::new());
        assert!(
            empty_env.is_empty(),
            "{} leaked ambient environment when process_env was empty: {empty_env:?}",
            case.kind
        );

        let unrelated = BTreeMap::from([("NYL_CONFORMANCE_UNRELATED_SECRET".to_owned(), "do-not-leak".to_owned())]);
        let admitted = driver.credential_environment(&case.minimal_spec, &unrelated);
        assert!(
            !admitted.contains_key("NYL_CONFORMANCE_UNRELATED_SECRET"),
            "{} leaked undeclared env var into credential_environment",
            case.kind
        );

        // ownership_scopes must be deterministic.
        let scopes_a = driver.ownership_scopes(&env_name, &case.minimal_spec);
        let scopes_b = driver.ownership_scopes(&env_name, &case.minimal_spec);
        assert_eq!(
            scopes_a, scopes_b,
            "{} ownership_scopes is non-deterministic",
            case.kind
        );

        // execution_key_inputs must be deterministic for offline-resolvable specs.
        if case.can_resolve_offline {
            let key_a = driver
                .execution_key_inputs(&res_ctx, &case.minimal_spec)
                .unwrap_or_else(|e| panic!("{} execution_key_inputs (1) failed: {e}", case.kind));
            let key_b = driver
                .execution_key_inputs(&res_ctx, &case.minimal_spec)
                .unwrap_or_else(|e| panic!("{} execution_key_inputs (2) failed: {e}", case.kind));
            assert_eq!(key_a, key_b, "{} execution_key_inputs is non-deterministic", case.kind);
        }
    }
}
