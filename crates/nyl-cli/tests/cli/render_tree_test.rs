use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use assert_cmd::Command;
use git2::Repository;
use predicates::prelude::*;
use tempfile::TempDir;

fn read_tree(root: &std::path::Path) -> BTreeMap<PathBuf, Vec<u8>> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| {
            let relative = entry.path().strip_prefix(root).unwrap();
            let path = relative.to_string_lossy().replace('\\', "/");
            (PathBuf::from(path), fs::read(entry.path()).unwrap())
        })
        .collect()
}

/// Concatenate every rendered manifest file beneath one release directory.
fn read_resources(directory: &std::path::Path) -> String {
    read_tree(directory)
        .into_values()
        .map(|bytes| String::from_utf8(bytes).unwrap())
        .collect::<Vec<_>>()
        .join("---\n")
}

fn fixture() -> TempDir {
    let temp = TempDir::new().unwrap();
    Repository::init(temp.path()).unwrap();
    fs::write(temp.path().join("nyl.toml"), "").unwrap();
    for directory in [
        "config/repositories",
        "config/clusters",
        "config/targets",
        "config/projects",
        "config/application-groups",
        "applications/workloads",
    ] {
        fs::create_dir_all(temp.path().join(directory)).unwrap();
    }
    fs::write(
        temp.path().join("config/repositories/deploy.yaml"),
        r#"apiVersion: gitops.nyl/v1
kind: GitRepository
metadata:
  name: deploy
spec:
  repoURL: https://example.invalid/deploy.git
  publishURL: ssh://git@example.invalid/deploy.git
"#,
    )
    .unwrap();
    fs::write(
        temp.path().join("config/clusters/prod-eu-1.yaml"),
        r#"apiVersion: k8s.nyl/v1
kind: Cluster
metadata:
  name: prod-eu-1
spec:
  destination:
    server: https://kubernetes.default.svc
  kubernetes:
    kubeVersion: 1.31.4
    apiVersions:
      - v1
      - apps/v1
      - v1/ConfigMap
      - v1/Namespace
      - v1/Service
      - apps/v1/Deployment
    clusterScopedKinds:
      - core/Namespace
"#,
    )
    .unwrap();
    fs::write(
        temp.path().join("config/targets/production.yaml"),
        r#"apiVersion: k8s.gitops.nyl/v1
kind: DeploymentTarget
metadata:
  name: production
  labels:
    environment: production
spec:
  reconciler: {argocd: {}}
  clusterRef:
    name: prod-eu-1
  applicationGroupSelector:
    matchLabels:
      environment: production
  values:
    environment: production
  publication:
    repositoryRef:
      name: deploy
    revision: deploy/production
    pathPrefix: production
"#,
    )
    .unwrap();
    fs::write(
        temp.path().join("config/projects/workloads.yaml"),
        r#"apiVersion: k8s.gitops.nyl/v1
kind: AppProjectDefinition
metadata:
  name: workloads
spec:
  management: Rendered
  sourceRepositoryRefs:
    - name: deploy
  manifest:
    apiVersion: argoproj.io/v1alpha1
    kind: AppProject
    metadata:
      name: workloads
      namespace: argocd
    spec:
      sourceRepos:
        - https://charts.example.invalid
      destinations:
        - server: https://kubernetes.default.svc
          namespace: '*'
"#,
    )
    .unwrap();
    fs::write(
        temp.path().join("config/application-groups/workloads.yaml"),
        r#"apiVersion: k8s.gitops.nyl/v1
kind: ApplicationGroup
metadata:
  name: workloads
  labels:
    environment: production
spec:
  projectRef: workloads
  applicationNamespace: 'argocd-{{ target.metadata.labels.environment }}'
{% if target.metadata.labels.environment == 'production' %}
  annotations:
    environment: production
{% endif %}
"#,
    )
    .unwrap();
    fs::write(
        temp.path().join("applications/workloads/api.yaml"),
        r#"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: api
  namespace: api
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: api
  namespace: api
data:
  environment: '{{ values.environment }}'
"#,
    )
    .unwrap();
    temp
}

fn colocate_gitops_resources(root: &std::path::Path) -> PathBuf {
    let resources = [
        "config/repositories/deploy.yaml",
        "config/clusters/prod-eu-1.yaml",
        "config/targets/production.yaml",
        "config/projects/workloads.yaml",
        "config/application-groups/workloads.yaml",
    ];
    let mut documents = Vec::new();
    for relative in resources {
        let path = root.join(relative);
        documents.push(fs::read_to_string(&path).unwrap());
        fs::remove_file(path).unwrap();
    }
    let path = root.join("gitops.yaml");
    fs::write(&path, documents.join("\n---\n")).unwrap();
    path
}

fn commit_all(repository: &Repository, message: &str) {
    let mut index = repository.index().unwrap();
    index.add_all(["*"], git2::IndexAddOption::DEFAULT, None).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repository.find_tree(tree_id).unwrap();
    let signature = git2::Signature::now("Test", "test@example.invalid").unwrap();
    let parents = repository
        .head()
        .ok()
        .and_then(|head| head.peel_to_commit().ok())
        .into_iter()
        .collect::<Vec<_>>();
    let parent_refs = parents.iter().collect::<Vec<_>>();
    repository
        .commit(Some("HEAD"), &signature, &signature, message, &tree, &parent_refs)
        .unwrap();
}

fn seeded_bare_repository() -> (TempDir, TempDir) {
    let bare_dir = TempDir::new().unwrap();
    Repository::init_bare(bare_dir.path()).unwrap();
    let seed_dir = TempDir::new().unwrap();
    let seed = Repository::init(seed_dir.path()).unwrap();
    fs::write(seed_dir.path().join("README.md"), "deployment repository\n").unwrap();
    commit_all(&seed, "Initial");
    let head = seed.head().unwrap().peel_to_commit().unwrap();
    seed.branch("main", &head, true).unwrap();
    seed.set_head("refs/heads/main").unwrap();
    seed.remote("origin", bare_dir.path().to_str().unwrap()).unwrap();
    seed.find_remote("origin")
        .unwrap()
        .push(&["refs/heads/main:refs/heads/main"], None)
        .unwrap();
    Repository::open_bare(bare_dir.path())
        .unwrap()
        .set_head("refs/heads/main")
        .unwrap();
    (bare_dir, seed_dir)
}

fn publication_fixture() -> (TempDir, TempDir, TempDir, git2::Oid) {
    let fixture = fixture();
    let (destination, seed) = seeded_bare_repository();
    fs::write(
        fixture.path().join("config/repositories/deploy.yaml"),
        format!(
            "apiVersion: gitops.nyl/v1\nkind: GitRepository\nmetadata:\n  name: deploy\nspec:\n  repoURL: {}\n  publishURL: {}\n",
            destination.path().display(),
            destination.path().display()
        ),
    )
    .unwrap();
    let source = Repository::open(fixture.path()).unwrap();
    let mut source_config = source.config().unwrap();
    source_config.set_str("user.name", "Nyl Tests").unwrap();
    source_config
        .set_str("user.email", "nyl-tests@example.invalid")
        .unwrap();
    source.remote("origin", "https://example.invalid/source.git").unwrap();
    commit_all(&source, "Source");
    let source_commit = source.head().unwrap().peel_to_commit().unwrap().id();
    (fixture, destination, seed, source_commit)
}

fn configure_validation(root: &std::path::Path, data_type: &str) {
    fs::write(root.join("nyl.toml"),
        "[validation]\nenabled=true\n[validation.kubeconform]\nbuiltin_schemas=\"vendor-used\"\nschema_locations=['schemas/{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json']\n").unwrap();
    for (group, kind, version) in [
        ("v1", "configmap", "v1"),
        ("v1", "namespace", "v1"),
        ("argoproj.io", "application", "v1alpha1"),
        ("argoproj.io", "appproject", "v1alpha1"),
    ] {
        let directory = root.join("schemas").join(group);
        fs::create_dir_all(&directory).unwrap();
        let schema = if kind == "configmap" {
            serde_json::json!({"type":"object","properties":{"data":{"type":"object","additionalProperties":{"type":data_type}}}})
        } else {
            serde_json::json!({"type":"object"})
        };
        fs::write(
            directory.join(format!("{kind}_{version}.json")),
            serde_json::to_vec(&schema).unwrap(),
        )
        .unwrap();
    }
}

#[test]
fn vendor_commands_resolve_relative_project_and_vendor_paths() {
    let fixture = fixture();
    for vendor_path in ["vendor", "third-party"] {
        let vendor_config = format!("[vendor]\nmode='required'\npath='{vendor_path}'\n");
        fs::write(fixture.path().join("nyl.toml"), &vendor_config).unwrap();
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(30))
            .arg("vendor")
            .assert()
            .success();
        assert!(fixture.path().join(vendor_path).join("lock.yaml").is_file());
        configure_validation(fixture.path(), "string");
        let config = fs::read_to_string(fixture.path().join("nyl.toml")).unwrap();
        fs::write(fixture.path().join("nyl.toml"), format!("{config}\n{vendor_config}")).unwrap();
        for args in [["vendor", "."], ["vendor", "--check"]] {
            Command::cargo_bin("nyl")
                .unwrap()
                .current_dir(fixture.path())
                .timeout(std::time::Duration::from_secs(30))
                .args(args)
                .assert()
                .success();
        }
        let output = TempDir::new().unwrap();
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(["render-tree", "--output-dir"])
            .arg(output.path())
            .assert()
            .success()
            .stderr(predicate::str::contains("0 invalid, 0 errors"));
        assert!(fixture.path().join(vendor_path).join("schemas/builtins.json").is_file());
    }
}

#[test]
fn vendor_check_reports_prunable_files_without_modifying_snapshot() {
    use sha2::{Digest, Sha256};

    let fixture = fixture();
    fs::write(fixture.path().join("nyl.toml"), "[vendor]\nmode='required'\n").unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .arg("vendor")
        .assert()
        .success();

    let vendor = fixture.path().join("vendor");
    fs::write(vendor.join("artifacts/unused.yaml"), "unused artifact").unwrap();
    let schemas = vendor.join("schemas/blobs");
    fs::create_dir_all(&schemas).unwrap();
    let digest = hex::encode(Sha256::digest(b"{}"));
    fs::write(schemas.join(format!("{digest}.json")), b"{}").unwrap();
    let before = read_tree(&vendor);
    for selection in [vec![], vec!["--target", "production"]] {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(["vendor", "--check"])
            .args(selection)
            .assert()
            .success()
            .stdout(predicate::str::contains("Vendor snapshot is complete and valid"))
            .stdout(predicate::str::contains(
                "Hint: 2 unreferenced vendor artifact(s) can be pruned; run 'nyl vendor --prune'",
            ));
        assert_eq!(read_tree(&vendor), before);
    }

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .args(["vendor", "--prune"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Pruned 2 unreferenced vendor artifact(s)"));
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .args(["vendor", "--check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Hint:").not());
}

#[test]
fn validation_failure_writes_inspectable_tree_and_rechecks_cached_artifacts() {
    let fixture = fixture();
    let output = TempDir::new().unwrap();
    configure_validation(fixture.path(), "string");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .args(["render-tree", "--target", "production", "--output-dir"])
        .arg(output.path())
        .assert()
        .success()
        .stderr(predicate::str::contains("0 invalid, 0 errors"));
    let before = read_tree(output.path());
    fs::write(
        fixture.path().join("schemas/v1/configmap_v1.json"),
        r#"{"type":"object","properties":{"data":{"type":"object","additionalProperties":{"type":"integer"}}}}"#,
    )
    .unwrap();
    let manifest = fixture.path().join("applications/workloads/api.yaml");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest)
            .unwrap()
            .replace("\ndata:\n", "\ndata:\n  inspection: available\n"),
    )
    .unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .args(["render-tree", "--check", "--output-dir"])
        .arg(output.path())
        .assert()
        .failure();
    assert_eq!(read_tree(output.path()), before);

    let fresh_output = TempDir::new().unwrap();
    for destination in [output.path(), fresh_output.path(), fresh_output.path()] {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(["render-tree", "--target", "production", "--output-dir"])
            .arg(destination)
            .assert()
            .failure()
            .stderr(predicate::str::contains("1 invalid"));
        let resources = read_resources(&destination.join("production/workloads/api"));
        assert!(resources.contains("inspection: available"));
        assert!(destination.join("production/_nyl/index.json").is_file());
    }
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .args(["diff-tree", "--target", "production", "--catalog"])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("1 invalid"));
}

#[test]
fn validation_prevents_invalid_publication_even_when_output_is_already_published() {
    let (fixture, destination, _seed, _) = publication_fixture();
    configure_validation(fixture.path(), "string");
    let source = Repository::open(fixture.path()).unwrap();
    commit_all(&source, "Configure validation");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .args(["publish-tree", "--target", "production"])
        .assert()
        .success();
    let remote = Repository::open_bare(destination.path()).unwrap();
    let before = remote
        .find_reference("refs/heads/deploy/production")
        .unwrap()
        .target()
        .unwrap();
    configure_validation(fixture.path(), "integer");
    commit_all(&source, "Require integer ConfigMap values in fixture");
    for dry_run in [false, true] {
        let mut command = Command::cargo_bin("nyl").unwrap();
        command
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(["publish-tree", "--target", "production"]);
        if dry_run {
            command.arg("--dry-run");
        }
        command.assert().failure().stderr(predicate::str::contains("1 invalid"));
    }
    assert_eq!(
        remote
            .find_reference("refs/heads/deploy/production")
            .unwrap()
            .target()
            .unwrap(),
        before
    );
}

#[test]
fn validation_render_overrides_and_complete_scope_are_explicit() {
    let fixture = fixture();
    configure_validation(fixture.path(), "integer");
    let arguments = [
        "render",
        "applications/workloads/api.yaml",
        "--offline",
        "--target",
        "production",
    ];
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .args(arguments)
        .assert()
        .failure()
        .stdout(predicate::str::contains("kind: ConfigMap"))
        .stderr(predicate::str::contains("1 invalid"));
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .args(arguments)
        .arg("--no-validate")
        .assert()
        .success()
        .stdout(predicate::str::contains("kind: ConfigMap"));
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(arguments)
        .args(["--use-desired-crds", "--only-kind", "ConfigMap"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with resource filters"));
    fs::write(fixture.path().join("nyl.toml"), "").unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(arguments)
        .arg("--validate")
        .assert()
        .failure()
        .stderr(predicate::str::contains("no validators configured"));
}

#[test]
fn inherited_cluster_capabilities_render_without_production_access() {
    let fixture = fixture();
    fs::write(fixture.path().join("config/clusters/production.yaml"),
        "apiVersion: k8s.nyl/v1\nkind: Cluster\nmetadata:\n  name: production\nspec:\n  destination:\n    server: https://production.invalid\n  apiContractFrom:\n    clusterRef:\n      name: prod-eu-1\n    mode: all\n").unwrap();
    let target_path = fixture.path().join("config/targets/production.yaml");
    let target = fs::read_to_string(&target_path)
        .unwrap()
        .replace("name: prod-eu-1", "name: production");
    fs::write(target_path, target).unwrap();
    let manifest_path = fixture.path().join("applications/workloads/api.yaml");
    fs::write(&manifest_path,
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: capabilities\ndata:\n  version: '{{ cluster.spec.kubernetes.kubeVersion }}'\n  server: '{{ cluster.spec.destination.server }}'\n").unwrap();
    let mut command = Command::cargo_bin("nyl").unwrap();
    command
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .args(["render", "--offline", "--target", "production"])
        .arg(&manifest_path);
    command
        .assert()
        .success()
        .stdout(predicate::str::contains("1.31.4"))
        .stdout(predicate::str::contains("https://production.invalid"));
    let cluster_path = fixture.path().join("config/clusters/prod-eu-1.yaml");
    fs::write(
        &cluster_path,
        fs::read_to_string(&cluster_path).unwrap().replace("1.31.4", "1.32.0"),
    )
    .unwrap();
    command.assert().success().stdout(predicate::str::contains("1.32.0"));
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["capture", "cluster", "production"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("capture source Cluster prod-eu-1"));
}

fn published_commit<'repo>(repository: &'repo Repository, branch: &str) -> git2::Commit<'repo> {
    repository
        .find_reference(&format!("refs/heads/{branch}"))
        .unwrap()
        .peel_to_commit()
        .unwrap()
}

fn published_file(repository: &Repository, commit: &git2::Commit<'_>, path: &str) -> Vec<u8> {
    let entry = commit.tree().unwrap().get_path(std::path::Path::new(path)).unwrap();
    repository.find_blob(entry.id()).unwrap().content().to_vec()
}

#[test]
fn renders_plain_directory_applications_and_owned_layout() {
    let fixture = fixture();
    let output = fixture.path().join("deploy-worktree");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            ".",
            "--output-dir",
            "deploy-worktree",
            "--color",
            "never",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "deployment target production ready at deploy-worktree/production",
        ))
        .stderr(predicate::str::contains(
            "[1/1] Release workloads/api (applications/workloads/api.yaml)",
        ));

    let root = output.join("production");
    let resources = read_resources(&root.join("workloads/api"));
    assert!(resources.contains("kind: ConfigMap"));
    assert!(resources.contains("kind: Namespace"));
    assert!(resources.contains(
        "# Nyl-Provenance: Source: applications/workloads/api.yaml (document 2)\n# Nyl-Provenance: Resource: v1 ConfigMap api/api"
    ));
    assert!(resources.contains(
        "# Nyl-Provenance: Source: applications/workloads/api.yaml (document 1)\n# Nyl-Provenance: Resource: k8s.nyl/v1 Release api/api\n# Nyl-Provenance: Generated: Namespace \"api\" for Release \"api\""
    ));
    assert!(resources.contains("Delete=confirm,Prune=confirm"));
    assert!(!root.join("_nyl/namespaces").exists());

    let project = fs::read_to_string(root.join("_nyl/catalog/appproject.argoproj.io/argocd/workloads.yaml")).unwrap();
    assert!(project.contains("https://charts.example.invalid"));
    assert!(project.contains("https://example.invalid/deploy.git"));
    assert!(!project.contains("ssh://git@example.invalid/deploy.git"));

    let application =
        fs::read_to_string(root.join("_nyl/catalog/application.argoproj.io/argocd-production/api.yaml")).unwrap();
    assert!(application.contains("targetRevision: deploy/production"));
    assert!(application.contains("path: production/workloads/api"));
    assert!(application.contains("recurse: true"));
    assert!(!application.contains("plugin:"));
    assert!(application.contains("resources-finalizer.argocd.argoproj.io"));
    assert!(application.contains("environment: production"));
    assert!(application.contains("server: https://kubernetes.default.svc"));
    assert_eq!(application.matches("- ApplyOutOfSyncOnly=true").count(), 1);
    assert_eq!(application.matches("- ServerSideApply=true").count(), 1);
    assert!(
        !fs::read_dir(root.join("_nyl/catalog/application.argoproj.io/argocd-production"))
            .unwrap()
            .filter_map(std::result::Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().starts_with("nyl-namespace-"))
    );

    assert!(root
        .join("_nyl/catalog/appproject.argoproj.io/argocd/workloads.yaml")
        .is_file());
    let catalog =
        fs::read_to_string(root.join("_nyl/catalog/application.argoproj.io/argocd/production-catalog.yaml")).unwrap();
    assert!(catalog.contains("project: default"));
    assert!(catalog.contains("path: production/_nyl/catalog"));
    assert!(catalog.contains("targetRevision: deploy/production"));
    assert!(catalog.contains("Prune=confirm"));
    assert!(!catalog.contains("automated:"));
    assert_eq!(catalog.matches("- ApplyOutOfSyncOnly=true").count(), 1);
    assert_eq!(catalog.matches("- ServerSideApply=true").count(), 1);
    let index: serde_json::Value = serde_json::from_slice(&fs::read(root.join("_nyl/index.json")).unwrap()).unwrap();
    assert_eq!(index["version"], 2);
    assert_eq!(index["target"], "production");
    assert_eq!(index["cluster"], "prod-eu-1");
    assert_eq!(index["publication"]["repository"], "deploy");
    assert!(index.get("profile").is_none());
    assert!(index.get("destination").is_none());
    for input in [
        "config/targets/production.yaml",
        "config/clusters/prod-eu-1.yaml",
        "config/repositories/deploy.yaml",
    ] {
        assert!(index["inputs"].get(input).is_some(), "missing provenance input {input}");
    }

    // Renderer implementation files beneath an application source are not
    // semantic inputs unless the ApplicationGroup include patterns select them.
    let nested_cache = fixture.path().join("applications/workloads/.nyl/cache");
    fs::create_dir_all(&nested_cache).unwrap();
    fs::write(nested_cache.join("noise.yaml"), "cache implementation detail\n").unwrap();

    // A byte-identical second render is accepted and keeps ownership stable.
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .env("RUST_LOG", "nyl_render::gitops::tree=debug")
        .args([
            "render-tree",
            ".",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains("Reusing cached deployment target tree"))
        .stderr(predicate::str::contains("[1/1] Release").not());

    let cached_tree = read_tree(&root);
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            ".",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
            "--refresh",
        ])
        .assert()
        .success();
    assert_eq!(read_tree(&root), cached_tree);

    let index_before_live_context = fs::read(root.join("_nyl/index.json")).unwrap();
    let cluster_path = fixture.path().join("config/clusters/prod-eu-1.yaml");
    let cluster = fs::read_to_string(&cluster_path).unwrap();
    fs::write(
        &cluster_path,
        format!("{cluster}  live:\n    context: kind-prod-eu-1\n"),
    )
    .unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            ".",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(root.join("_nyl/index.json")).unwrap(),
        index_before_live_context
    );
}

#[test]
fn requires_target_selection_when_multiple_targets_are_configured() {
    let fixture = fixture();
    let production = fs::read_to_string(fixture.path().join("config/targets/production.yaml")).unwrap();
    fs::write(
        fixture.path().join("config/targets/staging.yaml"),
        production.replacen("name: production", "name: staging", 1),
    )
    .unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["render-tree", ".", "--output-dir", "deploy-worktree"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--target is required because multiple DeploymentTargets are configured: production, staging",
        ));
}

#[test]
fn rejects_foreign_ownership_index_before_rendering_releases() {
    let fixture = fixture();
    let output = fixture.path().join("deploy-worktree");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["render-tree", ".", "--output-dir", "deploy-worktree"])
        .assert()
        .success();

    let index_path = output.join("production/_nyl/index.json");
    let mut index: serde_json::Value = serde_json::from_slice(&fs::read(&index_path).unwrap()).unwrap();
    index["target"] = serde_json::Value::String("another-target".to_owned());
    fs::write(&index_path, serde_json::to_vec_pretty(&index).unwrap()).unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["render-tree", ".", "--output-dir", "deploy-worktree", "--refresh"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("belongs to target \"another-target\""))
        .stderr(predicate::str::contains("expected target \"production\""))
        .stderr(predicate::str::contains("Release workloads/api").not());
}

#[test]
fn reports_missing_project_source_repository() {
    let fixture = fixture();
    let project_path = fixture.path().join("config/projects/workloads.yaml");
    let project = fs::read_to_string(&project_path)
        .unwrap()
        .replace("name: deploy", "name: missing");
    fs::write(project_path, project).unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            ".",
            "--target",
            "production",
            "--output-dir",
            "deploy-worktree",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "AppProjectDefinition references GitRepository \"missing\", but it was not found",
        ));
}

#[test]
fn no_cache_render_leaves_no_persistent_cache() {
    let fixture = fixture();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
            "--no-cache",
            "--progress",
            "off",
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains("[1/1] Release").not());

    assert!(!fixture.path().join(".nyl/cache/gitops").exists());
}

#[test]
fn warm_target_cache_reports_the_rendering_work_it_avoids() {
    let fixture = fixture();
    let chart = fixture.path().join("components/Test");
    fs::create_dir_all(chart.join("templates")).unwrap();
    fs::write(chart.join("Chart.yaml"), "apiVersion: v2\nname: test\nversion: 1.0.0\n").unwrap();
    fs::write(
        chart.join("templates/configmap.yaml"),
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: from-helm\n",
    )
    .unwrap();
    fs::write(
        fixture.path().join("applications/workloads/helm.yaml"),
        r#"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: helm
  namespace: helm
---
apiVersion: components.k8s.nyl/v1
kind: Test
metadata:
  name: helm
  namespace: helm
"#,
    )
    .unwrap();
    let output = fixture.path().join("deploy");
    let args = [
        "render-tree",
        "--target",
        "production",
        "--output-dir",
        output.to_str().unwrap(),
        "--check",
        "--color",
        "never",
    ];

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(args)
        .assert()
        .success();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(args)
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Render statistics\n  Cache\n    Target tree         reused\n    Release renders     2 avoided\n    Helm renders        1 avoided",
        ));

    let api = fixture.path().join("applications/workloads/api.yaml");
    let contents = fs::read_to_string(&api).unwrap();
    fs::write(
        &api,
        contents.replace("  environment:", "  changed: yes\n  environment:"),
    )
    .unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(args)
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Render statistics\n  Cache\n    Target tree         rebuilt\n    Release renders     1 reused · 1 rendered\n    Helm renders        1 avoided",
        ));
}

#[test]
fn colocated_gitops_resources_use_semantic_target_cache_dependencies() {
    let fixture = fixture();
    let mut gitops = colocate_gitops_resources(fixture.path());
    let output = fixture.path().join("deploy");
    let args = [
        "render-tree",
        "--target",
        "production",
        "--output-dir",
        output.to_str().unwrap(),
        "--color",
        "never",
    ];

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(args)
        .assert()
        .success();
    let initial_index: serde_json::Value =
        serde_json::from_slice(&fs::read(output.join("production/_nyl/index.json")).unwrap()).unwrap();

    let contents = fs::read_to_string(&gitops).unwrap();
    fs::write(&gitops, format!("# Repository-local GitOps resources\n{contents}")).unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(args)
        .assert()
        .success()
        .stderr(predicate::str::contains("Target tree         reused"));
    let comment_index: serde_json::Value =
        serde_json::from_slice(&fs::read(output.join("production/_nyl/index.json")).unwrap()).unwrap();
    assert_ne!(
        initial_index["inputs"]["gitops.yaml"],
        comment_index["inputs"]["gitops.yaml"]
    );
    assert_eq!(initial_index["files"], comment_index["files"]);

    let contents = fs::read_to_string(&gitops).unwrap();
    fs::write(
        &gitops,
        format!(
            "{contents}\n---\napiVersion: gitops.nyl/v1\nkind: GitRepository\nmetadata:\n  name: unused\nspec:\n  repoURL: https://example.invalid/unused.git\n"
        ),
    )
    .unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(args)
        .assert()
        .success()
        .stderr(predicate::str::contains("Target tree         reused"));

    let moved = fixture.path().join("repository-gitops.yaml");
    fs::rename(&gitops, &moved).unwrap();
    gitops = moved;
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(args)
        .assert()
        .success()
        .stderr(predicate::str::contains("Target tree         rebuilt"))
        .stderr(predicate::str::contains("Release renders     1 reused"));
    let moved_index: serde_json::Value =
        serde_json::from_slice(&fs::read(output.join("production/_nyl/index.json")).unwrap()).unwrap();
    assert!(moved_index["inputs"].get("repository-gitops.yaml").is_some());
    assert!(moved_index["inputs"].get("gitops.yaml").is_none());

    let contents = fs::read_to_string(&gitops).unwrap();
    fs::write(
        &gitops,
        contents.replace(
            "  annotations:\n    environment: production\n{% endif %}",
            "  annotations:\n    environment: changed\n{% endif %}",
        ),
    )
    .unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(args)
        .assert()
        .success()
        .stderr(predicate::str::contains("Target tree         rebuilt"))
        .stderr(predicate::str::contains("Release renders     1 reused"));
}

#[test]
fn completion_can_colour_the_target_and_relative_output_path() {
    let fixture = fixture();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            "deploy",
            "--color",
            "always",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\u{1b}[1;36mproduction\u{1b}[0m"))
        .stdout(predicate::str::contains("\u{1b}[32mdeploy/production\u{1b}[0m"));
}

#[test]
fn test_automatic_colour_is_retained_in_ci_and_respects_no_color() {
    let fixture = fixture();
    let args = [
        "render-tree",
        "--target",
        "production",
        "--output-dir",
        "deploy",
        "--check",
        "--progress",
        "off",
    ];

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .env("CI", "true")
        .env("TERM", "xterm-256color")
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR")
        .args(args)
        .assert()
        .success()
        .stdout(predicate::str::contains("\u{1b}[1;36mproduction\u{1b}[0m"))
        .stderr(predicate::str::contains("\u{1b}[1mRender statistics\u{1b}[0m"));

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .env("CI", "true")
        .env("TERM", "xterm-256color")
        .env("NO_COLOR", "1")
        .args(args)
        .assert()
        .success()
        .stdout(predicate::str::contains("\u{1b}[").not())
        .stderr(predicate::str::contains("\u{1b}[").not());
}

#[test]
fn changing_one_release_reuses_unchanged_release_artifacts() {
    let fixture = fixture();
    let worker = fixture.path().join("applications/workloads/worker.yaml");
    fs::write(
        &worker,
        r#"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: worker
  namespace: worker
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: worker
  namespace: worker
"#,
    )
    .unwrap();
    let output = fixture.path().join("deploy");
    let args = [
        "render-tree",
        "--target",
        "production",
        "--output-dir",
        output.to_str().unwrap(),
        "--check",
    ];
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(args)
        .assert()
        .success();

    let api = fixture.path().join("applications/workloads/api.yaml");
    let contents = fs::read_to_string(&api).unwrap();
    fs::write(
        &api,
        contents.replace("  environment:", "  changed: yes\n  environment:"),
    )
    .unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .env("RUST_LOG", "nyl_render::render::session=debug")
        .args(args)
        .assert()
        .success()
        .stderr(
            predicate::str::contains("Reusing cached rendered Release").and(predicate::str::contains("worker.yaml")),
        );
}

#[test]
fn rerendered_release_reuses_unchanged_helm_output() {
    let fixture = fixture();
    let chart = fixture.path().join("components/Test");
    fs::create_dir_all(chart.join("templates")).unwrap();
    fs::write(chart.join("Chart.yaml"), "apiVersion: v2\nname: test\nversion: 1.0.0\n").unwrap();
    fs::write(
        chart.join("templates/configmap.yaml"),
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: from-helm\n",
    )
    .unwrap();
    let release = fixture.path().join("applications/workloads/helm.yaml");
    fs::write(
        &release,
        r#"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: helm
  namespace: helm
---
apiVersion: components.k8s.nyl/v1
kind: Test
metadata:
  name: helm
  namespace: helm
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: alongside
  namespace: helm
data:
  revision: first
"#,
    )
    .unwrap();
    let output = fixture.path().join("deploy");
    let args = [
        "render-tree",
        "--target",
        "production",
        "--output-dir",
        output.to_str().unwrap(),
        "--check",
    ];
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(args)
        .assert()
        .success();

    let contents = fs::read_to_string(&release).unwrap();
    fs::write(&release, contents.replace("revision: first", "revision: second")).unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .env("RUST_LOG", "nyl_render::helm::template=debug")
        .args(args)
        .assert()
        .success()
        .stderr(predicate::str::contains("Reusing cached Helm output"));
}

#[test]
fn explicit_argocd_instances_are_strict_and_drive_the_catalog() {
    let fixture = fixture();
    fs::create_dir_all(fixture.path().join("config/argocd-instances")).unwrap();
    fs::write(
        fixture.path().join("config/argocd-instances/central.yaml"),
        r#"apiVersion: k8s.gitops.nyl/v1
kind: ArgoCDInstance
metadata:
  name: central
spec:
  clusterRef:
    name: prod-eu-1
  namespace: gitops-system
"#,
    )
    .unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["validate"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("NYL-TARGET-ARGOCD-INSTANCE-REF-REQUIRED"))
        .stderr(predicate::str::contains("reconciler: {argocd: {instanceRef:"));

    let target_path = fixture.path().join("config/targets/production.yaml");
    let target = fs::read_to_string(&target_path).unwrap().replace(
        "  reconciler: {argocd: {}}\n",
        "  reconciler: {argocd: {instanceRef: {name: central}}}\n",
    );
    fs::write(target_path, target).unwrap();
    let output = fixture.path().join("deploy");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();
    let catalog = fs::read_to_string(
        output.join("production/_nyl/catalog/application.argoproj.io/gitops-system/production-catalog.yaml"),
    )
    .unwrap();
    assert!(catalog.contains("namespace: gitops-system"));
    let project =
        fs::read_to_string(output.join("production/_nyl/catalog/appproject.argoproj.io/gitops-system/workloads.yaml"))
            .unwrap();
    assert!(project.contains("namespace: gitops-system"));
}

#[test]
fn project_templates_generate_constrained_projects() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "  projectRef: workloads\n",
        "  projectTemplate:
    labels:
      team: platform
    finalizers:
      - resources-finalizer.argocd.argoproj.io
    description: Workload project
    sourceRepos:
      - https://example.invalid/deploy.git
    destinations:
      - server: https://kubernetes.default.svc
        namespace: api
      - server: https://kubernetes.default.svc
        namespace: shared-*
      - name: elsewhere
        namespace: other
    clusterResourceWhitelist: []
    syncWindows:
      - kind: deny
        schedule: '0 22 * * *'
        duration: 1h
",
    );
    fs::write(group_path, group).unwrap();
    let output = fixture.path().join("deploy");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();
    let project = nyl_render::yaml::parse_yaml_value_k8s_compatible(
        &fs::read_to_string(output.join("production/_nyl/catalog/appproject.argoproj.io/argocd/workloads.yaml"))
            .unwrap(),
    )
    .unwrap();
    for (key, expected) in serde_json::json!({
        "name": "workloads", "namespace": "argocd", "labels": {"team": "platform"},
        "finalizers": ["resources-finalizer.argocd.argoproj.io"],
    })
    .as_object()
    .unwrap()
    {
        assert_eq!(&project["metadata"][key], expected);
    }
    // Declared AppProject fields pass through; Nyl adds the Application
    // namespace and Namespace permissions for the target Cluster's namespaces.
    assert_eq!(
        project["spec"],
        serde_json::json!({
            "description": "Workload project",
            "sourceRepos": ["https://example.invalid/deploy.git"],
            "sourceNamespaces": ["argocd-production"],
            "destinations": [
                {"server": "https://kubernetes.default.svc", "namespace": "api"},
                {"server": "https://kubernetes.default.svc", "namespace": "shared-*"},
                {"name": "elsewhere", "namespace": "other"},
            ],
            "clusterResourceWhitelist": [
                {"group": "", "kind": "Namespace", "name": "api"},
                {"group": "", "kind": "Namespace", "name": "shared-*"},
            ],
            // The omitted namespaced whitelist admits the kinds the group renders.
            "namespaceResourceWhitelist": [{"group": "", "kind": "ConfigMap"}],
            "syncWindows": [{"kind": "deny", "schedule": "0 22 * * *", "duration": "1h"}],
        })
    );
}

#[test]
fn templated_project_template_name_keeps_the_group_rendered() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    // The target selects the group by its labels, which the typed parse of a
    // templated `projectTemplate.name` cannot supply before rendering.
    let group = fs::read_to_string(&group_path)
        .unwrap()
        .replace(
            "  projectRef: workloads\n",
            "  projectTemplate:\n    name: '{{ target.metadata.name }}-web'\n",
        )
        .replace(
            "  labels:\n    environment: production\n",
            "  labels: {environment: production}\n",
        );
    fs::write(group_path, group).unwrap();
    let output = fixture.path().join("deploy");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();
    let tree = output.join("production");
    let project =
        fs::read_to_string(tree.join("_nyl/catalog/appproject.argoproj.io/argocd/production-web.yaml")).unwrap();
    assert!(project.contains("name: production-web"), "{project}");
    let application =
        fs::read_to_string(tree.join("_nyl/catalog/application.argoproj.io/argocd-production/api.yaml")).unwrap();
    assert!(application.contains("project: production-web"), "{application}");
    let release = fs::read_to_string(tree.join("workloads/api/configmap/api/api.yaml")).unwrap();
    assert!(release.contains("environment: production"), "{release}");
}

#[test]
fn bare_project_template_derives_least_privilege_defaults() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "  projectRef: workloads\n",
        "  projectTemplate:\n    name: workloads-production\n",
    );
    fs::write(group_path, group).unwrap();
    let output = fixture.path().join("deploy");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();
    let project = nyl_render::yaml::parse_yaml_value_k8s_compatible(
        &fs::read_to_string(
            output.join("production/_nyl/catalog/appproject.argoproj.io/argocd/workloads-production.yaml"),
        )
        .unwrap(),
    )
    .unwrap();
    // Omitted fields admit only what the group's Applications deploy: the
    // publication repository, the target Cluster's Release namespaces, and the
    // rendered kinds by scope.
    assert_eq!(project["metadata"]["name"], "workloads-production");
    assert_eq!(
        project["spec"],
        serde_json::json!({
            "sourceRepos": ["https://example.invalid/deploy.git"],
            "sourceNamespaces": ["argocd-production"],
            "destinations": [{"server": "https://kubernetes.default.svc", "namespace": "api"}],
            "clusterResourceWhitelist": [{"group": "", "kind": "Namespace"}],
            "namespaceResourceWhitelist": [{"group": "", "kind": "ConfigMap"}],
        })
    );
}

#[test]
fn project_templates_reject_release_namespace_expansion() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "  projectRef: workloads\n",
        "  projectTemplate:\n    destinations:\n      - server: '*'\n        namespace: platform\n",
    );
    fs::write(group_path, group).unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "outside ApplicationGroup.spec.projectTemplate",
        ));
}

#[test]
fn shared_argocd_instances_require_explicit_cross_target_names() {
    let fixture = fixture();
    fs::create_dir_all(fixture.path().join("config/argocd-instances")).unwrap();
    fs::write(
        fixture.path().join("config/argocd-instances/central.yaml"),
        r#"apiVersion: k8s.gitops.nyl/v1
kind: ArgoCDInstance
metadata:
  name: central
spec:
  clusterRef:
    name: prod-eu-1
"#,
    )
    .unwrap();
    let production_path = fixture.path().join("config/targets/production.yaml");
    let production = fs::read_to_string(&production_path).unwrap().replace(
        "  reconciler: {argocd: {}}\n",
        "  reconciler: {argocd: {instanceRef: {name: central}}}\n",
    );
    fs::write(production_path, production).unwrap();
    fs::write(
        fixture.path().join("config/targets/staging.yaml"),
        r#"apiVersion: k8s.gitops.nyl/v1
kind: DeploymentTarget
metadata:
  name: staging
  labels:
    environment: production
spec:
  reconciler: {argocd: {instanceRef: {name: central}}}
  clusterRef:
    name: prod-eu-1
  publication:
    repositoryRef:
      name: deploy
    revision: deploy/staging
    pathPrefix: staging
"#,
    )
    .unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["validate"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("applicationNameTemplate"));
}

const STAGING_TARGET_ON_KASOKU: &str = r#"apiVersion: k8s.gitops.nyl/v1
kind: DeploymentTarget
metadata:
  name: staging
  labels:
    environment: production
spec:
  reconciler: {argocd: {}}
  clusterRef:
    name: prod-eu-1
  publication:
    repositoryRef:
      name: deploy
    revision: deploy/staging
    pathPrefix: staging
"#;

#[test]
fn test_validate_implicit_argocd_instances_on_one_cluster_require_cross_target_names() {
    let fixture = fixture();
    fs::write(
        fixture.path().join("config/targets/staging.yaml"),
        STAGING_TARGET_ON_KASOKU,
    )
    .unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["validate"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("on Cluster \"prod-eu-1\""))
        .stderr(predicate::str::contains(
            "'${ target.metadata.name }-${ release.metadata.name }'",
        ));
}

#[test]
fn test_validate_names_the_template_fix_for_implied_app_project_collisions() {
    let fixture = fixture();
    fs::write(
        fixture.path().join("config/targets/staging.yaml"),
        STAGING_TARGET_ON_KASOKU,
    )
    .unwrap();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "  projectRef: workloads\n",
        "  applicationNameTemplate: '${ target.metadata.name }-${ release.metadata.name }'\n",
    );
    fs::write(group_path, group).unwrap();
    validate(&fixture)
        .failure()
        .stderr(predicate::str::contains(
            "generate the same AppProject argocd/workloads",
        ))
        .stderr(predicate::str::contains(
            "declaring ApplicationGroup.spec.projectTemplate with a target-qualified name",
        ));
}

/// A second group with a Release `api`, selected by production next to
/// `workloads`, so both default Application names are `api`.
fn second_group_with_the_same_release_name(fixture: &TempDir) {
    let root = fixture.path();
    fs::write(
        root.join("config/application-groups/extras.yaml"),
        "apiVersion: k8s.gitops.nyl/v1\nkind: ApplicationGroup\nmetadata:\n  name: extras\n  labels:\n    environment: production\nspec:\n  projectRef: workloads\n  applicationNamespace: argocd-production\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("applications/extras")).unwrap();
    fs::write(
        root.join("applications/extras/api.yaml"),
        "apiVersion: k8s.nyl/v1\nkind: Release\nmetadata:\n  name: api\n  namespace: extras\n",
    )
    .unwrap();
}

#[test]
fn test_render_tree_rejects_duplicate_application_names_within_one_target() {
    let fixture = fixture();
    second_group_with_the_same_release_name(&fixture);
    let output = fixture.path().join("deploy");
    for check in [true, false] {
        let mut command = Command::cargo_bin("nyl").unwrap();
        command.current_dir(fixture.path()).args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ]);
        if check {
            command.arg("--check");
        }
        command
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "Release extras/api and Release workloads/api of DeploymentTarget \"production\" generate the same Argo CD Application argocd-production/api",
            ))
            .stderr(predicate::str::contains(
                "'${ target.metadata.name }-workloads-${ release.metadata.name }'",
            ));
    }
    assert!(!output.join("production/_nyl/index.json").exists());
}

#[test]
fn test_render_tree_names_a_release_application_that_takes_the_catalog_name() {
    let fixture = fixture();
    let root = fixture.path();
    fs::write(
        root.join("config/application-groups/extras.yaml"),
        "apiVersion: k8s.gitops.nyl/v1\nkind: ApplicationGroup\nmetadata:\n  name: extras\n  labels:\n    environment: production\nspec:\n  projectRef: workloads\n  applicationNamespace: argocd\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("applications/extras")).unwrap();
    fs::write(
        root.join("applications/extras/catalog.yaml"),
        "apiVersion: k8s.nyl/v1\nkind: Release\nmetadata:\n  name: production-catalog\n  namespace: extras\n",
    )
    .unwrap();
    let output = root.join("deploy");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(root)
        .args(["render-tree", "--target", "production", "--check", "--output-dir", output.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Release extras/production-catalog and the catalog Application of DeploymentTarget \"production\" generate the same Argo CD Application argocd/production-catalog",
        ))
        .stderr(predicate::str::contains("ApplicationGroup \"extras\" applicationNameTemplate"));
}

#[test]
fn test_render_tree_expands_application_name_template_values_per_release() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "  projectRef: workloads\n",
        "  projectRef: workloads\n  applicationNameTemplate: '${ target.metadata.name }-${ release.metadata.name }'\n",
    );
    fs::write(group_path, group).unwrap();
    let output = fixture.path().join("deploy");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();
    let application: serde_json::Value = serde_saphyr::from_str(
        &fs::read_to_string(
            output.join("production/_nyl/catalog/application.argoproj.io/argocd-production/production-api.yaml"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(application["metadata"]["name"], "production-api");
    assert_eq!(application["metadata"]["namespace"], "argocd-production");
}

/// Replace the fixture's group with `frontend` and `backend`, each holding a
/// Release `api`, and add a staging target on Cluster `cluster`; production
/// selects `frontend` and staging selects `backend`.
fn two_groups_with_one_release_name(fixture: &TempDir, cluster: &str, application_name_template: Option<&str>) {
    let root = fixture.path();
    fs::remove_file(root.join("config/application-groups/workloads.yaml")).unwrap();
    for group in ["frontend", "backend"] {
        let template = application_name_template
            .map(|template| format!("  applicationNameTemplate: '{template}'\n"))
            .unwrap_or_default();
        fs::write(
            root.join(format!("config/application-groups/{group}.yaml")),
            format!(
                "apiVersion: k8s.gitops.nyl/v1\nkind: ApplicationGroup\nmetadata:\n  name: {group}\n  labels:\n    tier: {group}\nspec:\n  applicationNamespace: argocd\n{template}"
            ),
        )
        .unwrap();
        fs::create_dir_all(root.join(format!("applications/{group}"))).unwrap();
        fs::write(
            root.join(format!("applications/{group}/api.yaml")),
            "apiVersion: k8s.nyl/v1\nkind: Release\nmetadata:\n  name: api\n  namespace: api\n",
        )
        .unwrap();
    }
    let production_path = root.join("config/targets/production.yaml");
    let production = fs::read_to_string(&production_path).unwrap().replace(
        "      environment: production\n  values:",
        "      tier: frontend\n  values:",
    );
    fs::write(production_path, production).unwrap();
    fs::write(
        root.join("config/targets/staging.yaml"),
        STAGING_TARGET_ON_KASOKU
            .replace("    name: prod-eu-1\n", &format!("    name: {cluster}\n"))
            .replace(
                "  publication:\n",
                "  applicationGroupSelector:\n    matchLabels:\n      tier: backend\n  publication:\n",
            ),
    )
    .unwrap();
}

fn validate(fixture: &TempDir) -> assert_cmd::assert::Assert {
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["validate"])
        .assert()
}

#[test]
fn test_validate_rejects_default_application_names_of_different_groups_on_one_cluster() {
    let fixture = fixture();
    two_groups_with_one_release_name(&fixture, "prod-eu-1", None);
    validate(&fixture).failure().stderr(predicate::str::contains(
        "generate the same Argo CD Application argocd/api on Cluster \"prod-eu-1\"",
    ));
}

#[test]
fn test_validate_rejects_application_name_templates_without_the_target() {
    let fixture = fixture();
    two_groups_with_one_release_name(&fixture, "prod-eu-1", Some("${ release.metadata.name }-app"));
    validate(&fixture)
        .failure()
        .stderr(predicate::str::contains("Application argocd/api-app"));
}

#[test]
fn test_validate_accepts_target_qualified_application_name_templates() {
    let fixture = fixture();
    two_groups_with_one_release_name(
        &fixture,
        "prod-eu-1",
        Some("${ target.metadata.name }-${ release.metadata.name }"),
    );
    validate(&fixture).success();
}

#[test]
fn test_validate_compares_clusters_by_argocd_destination() {
    let fixture = fixture();
    let cluster = fs::read_to_string(fixture.path().join("config/clusters/prod-eu-1.yaml")).unwrap();
    fs::write(
        fixture.path().join("config/clusters/prod-eu-1-admin.yaml"),
        cluster.replace("name: prod-eu-1\n", "name: prod-eu-1-admin\n"),
    )
    .unwrap();
    two_groups_with_one_release_name(&fixture, "prod-eu-1-admin", None);
    validate(&fixture)
        .failure()
        .stderr(predicate::str::contains("Application argocd/api"));
}

#[test]
fn test_validate_rejects_distinct_argocd_instances_sharing_a_namespace() {
    let fixture = fixture();
    fs::create_dir_all(fixture.path().join("config/argocd-instances")).unwrap();
    for instance in ["argocd-a", "argocd-b"] {
        fs::write(
            fixture.path().join(format!("config/argocd-instances/{instance}.yaml")),
            format!(
                "apiVersion: k8s.gitops.nyl/v1\nkind: ArgoCDInstance\nmetadata:\n  name: {instance}\nspec:\n  clusterRef:\n    name: prod-eu-1\n"
            ),
        )
        .unwrap();
    }
    let production_path = fixture.path().join("config/targets/production.yaml");
    let production = fs::read_to_string(&production_path).unwrap().replace(
        "  reconciler: {argocd: {}}\n",
        "  reconciler: {argocd: {instanceRef: {name: argocd-a}}}\n",
    );
    fs::write(production_path, production).unwrap();
    fs::write(
        fixture.path().join("config/targets/staging.yaml"),
        STAGING_TARGET_ON_KASOKU.replace(
            "  reconciler: {argocd: {}}\n",
            "  reconciler: {argocd: {instanceRef: {name: argocd-b}}}\n",
        ),
    )
    .unwrap();
    validate(&fixture)
        .failure()
        .stderr(predicate::str::contains("on Cluster \"prod-eu-1\""))
        .stderr(predicate::str::contains("applicationNameTemplate"));
}

#[test]
fn force_repairs_missing_and_modified_owned_files() {
    let fixture = fixture();
    let output = fixture.path().join("deploy-worktree");
    let args = [
        "render-tree",
        ".",
        "--target",
        "production",
        "--output-dir",
        output.to_str().unwrap(),
    ];
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(args)
        .assert()
        .success();

    let resources = output.join("production/workloads/api/configmap/api/api.yaml");
    fs::remove_file(&resources).unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(args)
        .assert()
        .failure()
        .stderr(predicate::str::contains("is missing or unreadable"));
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(args)
        .arg("--force")
        .assert()
        .success()
        .stderr(predicate::str::contains("Recreating missing owned rendered file"));
    assert!(resources.is_file());

    fs::write(&resources, "manual edit\n").unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(args)
        .arg("--force")
        .assert()
        .success()
        .stderr(predicate::str::contains("Replacing modified owned rendered file"));
    assert!(!fs::read_to_string(resources).unwrap().contains("manual edit"));
}

#[test]
fn lists_and_validates_targets() {
    let fixture = fixture();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["get", "targets"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "production  prod-eu-1  deploy@deploy/production  production",
        ));

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["validate"])
        .assert()
        .success()
        .stdout(predicate::str::contains("GitOps configuration is valid"));
}

#[test]
fn target_rendering_requires_complete_cluster_capabilities() {
    let fixture = fixture();
    let cluster_path = fixture.path().join("config/clusters/prod-eu-1.yaml");
    let cluster = fs::read_to_string(&cluster_path)
        .unwrap()
        .replace("    kubeVersion: 1.31.4\n", "")
        .replace(
            "    apiVersions:\n      - v1\n      - apps/v1\n      - v1/ConfigMap\n      - v1/Namespace\n      - v1/Service\n      - apps/v1/Deployment\n",
            "    apiVersions: []\n",
        );
    fs::write(&cluster_path, cluster).unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("requires spec.kubernetes.kubeVersion"));

    let cluster = fs::read_to_string(&cluster_path)
        .unwrap()
        .replace("  kubernetes:\n", "  kubernetes:\n    kubeVersion: 1.31.4\n");
    fs::write(cluster_path, cluster).unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "requires non-empty spec.kubernetes.apiVersions",
        ));
}

#[test]
fn validation_rejects_overlapping_target_prefixes_on_one_revision() {
    let fixture = fixture();
    fs::write(
        fixture.path().join("config/targets/overlap.yaml"),
        r"apiVersion: k8s.gitops.nyl/v1
kind: DeploymentTarget
metadata:
  name: overlap
spec:
  reconciler: {argocd: {}}
  clusterRef:
    name: prod-eu-1
  publication:
    repositoryRef:
      name: deploy
    revision: deploy/production
    pathPrefix: production/nested
",
    )
    .unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["validate"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("overlapping publication path prefixes"));
}

#[test]
fn operational_commands_reject_overlaps_through_repository_aliases() {
    let fixture = fixture();
    fs::write(
        fixture.path().join("config/repositories/deploy-alias.yaml"),
        r"apiVersion: gitops.nyl/v1
kind: GitRepository
metadata:
  name: deploy-alias
spec:
  repoURL: https://example.invalid/deploy.git
",
    )
    .unwrap();
    fs::write(
        fixture.path().join("config/targets/overlap.yaml"),
        r"apiVersion: k8s.gitops.nyl/v1
kind: DeploymentTarget
metadata:
  name: overlap
spec:
  reconciler: {argocd: {}}
  clusterRef:
    name: prod-eu-1
  publication:
    repositoryRef:
      name: deploy-alias
    revision: deploy/production
    pathPrefix: production/nested
",
    )
    .unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("overlapping publication path prefixes"));
}

#[test]
fn validation_rejects_overlaps_through_publish_urls_and_branch_ref_aliases() {
    let fixture = fixture();
    fs::write(
        fixture.path().join("config/repositories/deploy-publisher.yaml"),
        r"apiVersion: gitops.nyl/v1
kind: GitRepository
metadata:
  name: deploy-publisher
spec:
  repoURL: https://example.invalid/another-read-repository.git
  publishURL: ssh://git@example.invalid/deploy.git
",
    )
    .unwrap();
    fs::write(
        fixture.path().join("config/targets/overlap.yaml"),
        r"apiVersion: k8s.gitops.nyl/v1
kind: DeploymentTarget
metadata:
  name: overlap
spec:
  reconciler: {argocd: {}}
  clusterRef:
    name: prod-eu-1
  publication:
    repositoryRef:
      name: deploy-publisher
    revision: refs/heads/deploy/production
    pathPrefix: production/nested
",
    )
    .unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["validate"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("overlapping publication path prefixes"));
}

#[test]
fn application_groups_cannot_override_the_target_cluster_destination() {
    let fixture = fixture();
    fs::write(
        fixture.path().join("config/application-groups/named-cluster.yaml"),
        r"apiVersion: k8s.gitops.nyl/v1
kind: ApplicationGroup
metadata:
  name: named-cluster
spec:
  projectRef: workloads
  applicationNamespace: argocd
  destination:
    name: in-cluster
",
    )
    .unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown field `destination`"));
}

#[test]
fn applications_inherit_a_named_cluster_destination() {
    let fixture = fixture();
    let cluster_path = fixture.path().join("config/clusters/prod-eu-1.yaml");
    let cluster = fs::read_to_string(&cluster_path)
        .unwrap()
        .replace("    server: https://kubernetes.default.svc", "    name: in-cluster");
    fs::write(cluster_path, cluster).unwrap();
    let output = fixture.path().join("deploy");

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();

    let application =
        fs::read_to_string(output.join("production/_nyl/catalog/application.argoproj.io/argocd-production/api.yaml"))
            .unwrap();
    assert!(application.contains("name: in-cluster"));
    assert!(!application.contains("server: https://kubernetes.default.svc"));
}

#[test]
fn one_dedicated_application_owns_a_shared_namespace() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "  applicationNamespace:",
        "  destinationNamespace: shared\n  sharedNamespaces:\n    shared:\n      owner:\n        kind: Dedicated\n        applicationGroup: workloads\n  applicationNamespace:",
    );
    fs::write(group_path, group).unwrap();
    let api_path = fixture.path().join("applications/workloads/api.yaml");
    let api = fs::read_to_string(&api_path)
        .unwrap()
        .replace("  namespace: api\ndata:", "  namespace: shared\ndata:");
    fs::write(api_path, api).unwrap();
    fs::write(
        fixture.path().join("applications/workloads/worker.yaml"),
        r"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: worker
  namespace: worker
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: worker
  namespace: shared
",
    )
    .unwrap();
    let output = fixture.path().join("deploy");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();

    let root = output.join("production");
    assert_eq!(fs::read_dir(root.join("_nyl/namespaces")).unwrap().count(), 1);
    for release in ["api", "worker"] {
        let resources = read_resources(&root.join(format!("workloads/{release}")));
        assert!(!resources.contains("kind: Namespace"));
    }
}

#[test]
fn one_release_can_own_a_shared_namespace() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "  applicationNamespace:",
        "  destinationNamespace: shared\n  sharedNamespaces:\n    shared:\n      owner:\n        kind: Release\n        applicationGroup: workloads\n        release: api\n  applicationNamespace:",
    );
    fs::write(group_path, group).unwrap();
    let api_path = fixture.path().join("applications/workloads/api.yaml");
    let api = fs::read_to_string(&api_path)
        .unwrap()
        .replace("  namespace: api\ndata:", "  namespace: shared\ndata:");
    fs::write(api_path, api).unwrap();
    fs::write(
        fixture.path().join("applications/workloads/worker.yaml"),
        r"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: worker
  namespace: worker
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: worker
  namespace: shared
",
    )
    .unwrap();
    let output = fixture.path().join("deploy");

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();

    let root = output.join("production");
    let api = read_resources(&root.join("workloads/api"));
    let worker = read_resources(&root.join("workloads/worker"));
    assert!(api.contains("kind: Namespace"));
    assert!(!worker.contains("kind: Namespace"));
    assert!(!root.join("_nyl/namespaces").exists());
}

#[test]
fn external_shared_namespace_is_not_managed() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "  applicationNamespace:",
        "  destinationNamespace: kube-system\n  sharedNamespaces:\n    kube-system:\n      owner:\n        kind: External\n  applicationNamespace:",
    );
    fs::write(group_path, group).unwrap();
    let api_path = fixture.path().join("applications/workloads/api.yaml");
    let api = fs::read_to_string(&api_path)
        .unwrap()
        .replace("  namespace: api\ndata:", "  namespace: kube-system\ndata:");
    fs::write(api_path, api).unwrap();
    fs::write(
        fixture.path().join("applications/workloads/worker.yaml"),
        r"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: worker
  namespace: worker
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: worker
  namespace: kube-system
",
    )
    .unwrap();
    let output = fixture.path().join("deploy");

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();

    let root = output.join("production");
    for release in ["api", "worker"] {
        let resources = read_resources(&root.join(format!("workloads/{release}")));
        assert!(!resources.contains("kind: Namespace"));
    }
    assert!(!root.join("_nyl/namespaces").exists());
}

#[test]
fn kubernetes_bootstrap_namespaces_are_external_by_default() {
    let fixture = fixture();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap().replace(
        "  namespace: api\n---",
        "  namespace: api\nspec:\n  additionalNamespaces: [default]\n---",
    ) + r"---
apiVersion: v1
kind: ConfigMap
metadata:
  name: uses-default
  namespace: default
";
    fs::write(release_path, release).unwrap();
    let output = fixture.path().join("deploy");

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();

    let workload = read_resources(&output.join("production/workloads/api"));
    assert!(workload.contains("namespace: default"));
    assert!(!workload.contains("kind: Namespace\nmetadata:\n  name: default"));
}

#[test]
fn implicit_external_bootstrap_namespace_rejects_authored_namespace() {
    let fixture = fixture();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap().replace(
        "  namespace: api\n---",
        "  namespace: api\nspec:\n  additionalNamespaces: [default]\n---",
    ) + r"---
apiVersion: v1
kind: Namespace
metadata:
  name: default
";
    fs::write(release_path, release).unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "renders Namespace \"default\", but its configured owner kind is External",
        ));
}

#[test]
fn explicit_owner_can_manage_a_bootstrap_namespace() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "  applicationNamespace:",
        "  sharedNamespaces:\n    default:\n      owner:\n        kind: Release\n        applicationGroup: workloads\n        release: api\n  applicationNamespace:",
    );
    fs::write(group_path, group).unwrap();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap().replace(
        "  namespace: api\n---",
        "  namespace: api\nspec:\n  additionalNamespaces: [default]\n---",
    );
    fs::write(release_path, release).unwrap();
    let output = fixture.path().join("deploy");

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();

    let workload = read_resources(&output.join("production/workloads/api"));
    assert!(workload.contains("name: default"));
    assert_eq!(workload.matches("kind: Namespace").count(), 2);
}

#[test]
fn shared_namespace_requires_explicit_policy() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "  applicationNamespace:",
        "  destinationNamespace: shared\n  applicationNamespace:",
    );
    fs::write(group_path, group).unwrap();
    let api_path = fixture.path().join("applications/workloads/api.yaml");
    let api = fs::read_to_string(&api_path)
        .unwrap()
        .replace("  namespace: api\ndata:", "  namespace: shared\ndata:");
    fs::write(api_path, api).unwrap();
    fs::write(
        fixture.path().join("applications/workloads/worker.yaml"),
        r"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: worker
  namespace: worker
",
    )
    .unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("consumed by multiple workload Applications"));
}

#[test]
fn non_owner_release_cannot_render_a_shared_namespace() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "  applicationNamespace:",
        "  destinationNamespace: shared\n  sharedNamespaces:\n    shared:\n      owner:\n        kind: Release\n        applicationGroup: workloads\n        release: api\n  applicationNamespace:",
    );
    fs::write(group_path, group).unwrap();
    let api_path = fixture.path().join("applications/workloads/api.yaml");
    let api = fs::read_to_string(&api_path)
        .unwrap()
        .replace("  namespace: api\ndata:", "  namespace: shared\ndata:");
    fs::write(api_path, api).unwrap();
    fs::write(
        fixture.path().join("applications/workloads/worker.yaml"),
        r"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: worker
  namespace: worker
---
apiVersion: v1
kind: Namespace
metadata:
  name: shared
",
    )
    .unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "renders shared Namespace \"shared\", but ownership is delegated to another Release",
        ));
}

#[test]
fn external_namespace_cannot_be_rendered_by_a_release() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "  applicationNamespace:",
        "  destinationNamespace: kube-system\n  sharedNamespaces:\n    kube-system:\n      owner:\n        kind: External\n  applicationNamespace:",
    );
    fs::write(group_path, group).unwrap();
    fs::write(
        fixture.path().join("applications/workloads/api.yaml"),
        r"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: api
  namespace: api
---
apiVersion: v1
kind: Namespace
metadata:
  name: kube-system
",
    )
    .unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "renders Namespace \"kube-system\", but its configured owner kind is External",
        ));
}

#[test]
fn broad_release_policy_cannot_override_platform_owned_application_fields() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "{% if target.metadata.labels.environment == 'production' %}",
        "  releaseCustomization:\n    allowedPaths: ['spec.**']\n{% if target.metadata.labels.environment == 'production' %}",
    );
    fs::write(group_path, group).unwrap();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap().replace(
        "metadata:\n  name: api\n  namespace: api\n",
        "metadata:\n  name: api\n  namespace: api\nspec:\n  argocd:\n    applicationOverride:\n      spec:\n        destination:\n          server: https://attacker.invalid\n",
    );
    fs::write(release_path, release).unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("platform-owned"));
}

#[test]
fn broad_release_policy_cannot_add_argocd_multi_sources() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "{% if target.metadata.labels.environment == 'production' %}",
        "  releaseCustomization:\n    allowedPaths: ['spec.**']\n{% if target.metadata.labels.environment == 'production' %}",
    );
    fs::write(group_path, group).unwrap();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap().replace(
        "metadata:\n  name: api\n  namespace: api\n",
        "metadata:\n  name: api\n  namespace: api\nspec:\n  argocd:\n    applicationOverride:\n      spec:\n        sources:\n          - repoURL: https://attacker.invalid/repository.git\n            path: manifests\n",
    );
    fs::write(release_path, release).unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("platform-owned"));
}

#[test]
fn release_can_append_explicitly_allowed_sync_options() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "{% if target.metadata.labels.environment == 'production' %}",
        "  syncPolicy:\n    syncOptions: [ApplyOutOfSyncOnly=true]\n  releaseCustomization:\n    allowedSyncOptions: [ApplyOutOfSyncOnly=true, RespectIgnoreDifferences=false]\n{% if target.metadata.labels.environment == 'production' %}",
    );
    fs::write(group_path, group).unwrap();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap().replace(
        "metadata:\n  name: api\n  namespace: api\n",
        "metadata:\n  name: api\n  namespace: api\nspec:\n  argocd:\n    applicationOverride:\n      spec:\n        syncPolicy:\n          +syncOptions:\n            - ApplyOutOfSyncOnly=true\n            - RespectIgnoreDifferences=false\n",
    );
    fs::write(release_path, release).unwrap();
    let output = fixture.path().join("deploy");

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();

    let application =
        fs::read_to_string(output.join("production/_nyl/catalog/application.argoproj.io/argocd-production/api.yaml"))
            .unwrap();
    assert_eq!(application.matches("- ApplyOutOfSyncOnly=true").count(), 1);
    assert!(application.contains("- RespectIgnoreDifferences=false"));
    assert!(!application.contains("+syncOptions"));
}

#[test]
fn release_can_replace_the_default_sync_option_with_an_allowed_value() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "{% if target.metadata.labels.environment == 'production' %}",
        "  releaseCustomization:\n    allowedSyncOptions: [ApplyOutOfSyncOnly=false]\n{% if target.metadata.labels.environment == 'production' %}",
    );
    fs::write(group_path, group).unwrap();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap().replace(
        "metadata:\n  name: api\n  namespace: api\n",
        "metadata:\n  name: api\n  namespace: api\nspec:\n  argocd:\n    applicationOverride:\n      spec:\n        syncPolicy:\n          +syncOptions:\n            - ApplyOutOfSyncOnly=false\n",
    );
    fs::write(release_path, release).unwrap();
    let output = fixture.path().join("deploy");

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();

    let application =
        fs::read_to_string(output.join("production/_nyl/catalog/application.argoproj.io/argocd-production/api.yaml"))
            .unwrap();
    assert_eq!(application.matches("- ApplyOutOfSyncOnly=false").count(), 1);
    assert!(!application.contains("ApplyOutOfSyncOnly=true"));
}

#[test]
fn release_cannot_append_an_unapproved_sync_option() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "{% if target.metadata.labels.environment == 'production' %}",
        "  releaseCustomization:\n    allowedSyncOptions: [RespectIgnoreDifferences=true]\n{% if target.metadata.labels.environment == 'production' %}",
    );
    fs::write(group_path, group).unwrap();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap().replace(
        "metadata:\n  name: api\n  namespace: api\n",
        "metadata:\n  name: api\n  namespace: api\nspec:\n  argocd:\n    applicationOverride:\n      spec:\n        syncPolicy:\n          +syncOptions:\n            - RespectIgnoreDifferences=false\n",
    );
    fs::write(release_path, release).unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "is not allowed to add Argo CD sync option \"RespectIgnoreDifferences=false\"",
        ));
}

#[test]
fn allowed_sync_options_do_not_allow_replacing_group_sync_options() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "{% if target.metadata.labels.environment == 'production' %}",
        "  releaseCustomization:\n    allowedSyncOptions: [RespectIgnoreDifferences=false]\n{% if target.metadata.labels.environment == 'production' %}",
    );
    fs::write(group_path, group).unwrap();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap().replace(
        "metadata:\n  name: api\n  namespace: api\n",
        "metadata:\n  name: api\n  namespace: api\nspec:\n  argocd:\n    applicationOverride:\n      spec:\n        syncPolicy:\n          syncOptions:\n            - RespectIgnoreDifferences=false\n",
    );
    fs::write(release_path, release).unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("platform-owned"));
}

#[test]
fn workload_cannot_own_a_namespace_other_than_its_destination() {
    let fixture = fixture();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap()
        + r"---
apiVersion: v1
kind: Namespace
metadata:
  name: another-namespace
";
    fs::write(release_path, release).unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Unexpected namespace \"another-namespace\""));
}

#[test]
fn namespace_scope_validation_collects_issues_across_releases() {
    let fixture = fixture();
    let api_path = fixture.path().join("applications/workloads/api.yaml");
    let api = fs::read_to_string(&api_path).unwrap()
        + r"---
apiVersion: v1
kind: ConfigMap
metadata:
  name: misplaced-api-config
  namespace: monitoring
---
apiVersion: monitoring.coreos.com/v1
kind: ServiceMonitor
metadata:
  name: misplaced-api-monitor
  namespace: monitoring
";
    fs::write(api_path, api).unwrap();
    fs::write(
        fixture.path().join("applications/workloads/coredns.yaml"),
        r#"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: coredns
  namespace: argocd
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: coredns
  namespace: kube-system
"#,
    )
    .unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
            "--check",
        ])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains(
                "Rendered namespace scope validation found 3 issues across 2 releases",
            )
                .and(predicate::str::contains(
                    "Release \"api\" (2 issues)\n  Allowed namespaces: \"api\"\n  Unexpected namespace \"monitoring\" (2 resources):\n    - ConfigMap \"misplaced-api-config\"\n    - ServiceMonitor \"misplaced-api-monitor\"",
                ))
                .and(predicate::str::contains(
                    "Release \"coredns\" (1 issue)\n  Allowed namespaces: \"argocd\"\n  Unexpected namespace \"kube-system\" (1 resource):\n    - Deployment \"coredns\"",
                )),
        );
}

#[test]
fn additional_namespace_stays_with_its_workload_when_rendered() {
    let fixture = fixture();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap().replace(
        "  namespace: api\n---",
        "  namespace: api\nspec:\n  additionalNamespaces: [monitoring]\n---",
    ) + r"---
apiVersion: v1
kind: Namespace
metadata:
  name: monitoring
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: metrics
  namespace: monitoring
";
    fs::write(release_path, release).unwrap();
    let output = fixture.path().join("deploy");

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();

    let root = output.join("production");
    let workload = read_resources(&root.join("workloads/api"));
    assert!(workload.contains("namespace: monitoring"));
    assert_eq!(workload.matches("kind: Namespace").count(), 2);
    assert!(workload.contains("Prune=confirm"));
    assert!(workload.contains("Delete=confirm"));
    assert!(!root.join("_nyl/namespaces").exists());
}

#[test]
fn additional_namespace_is_synthesized_when_missing() {
    let fixture = fixture();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap().replace(
        "  namespace: api\n---",
        "  namespace: api\nspec:\n  additionalNamespaces: [monitoring]\n---",
    );
    fs::write(release_path, release).unwrap();
    let output = fixture.path().join("deploy");

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();

    let workload = read_resources(&output.join("production/workloads/api"));
    assert!(workload.contains("name: api"));
    assert!(workload.contains("name: monitoring"));
    assert_eq!(workload.matches("kind: Namespace").count(), 2);
    assert_eq!(workload.matches("Prune=confirm").count(), 2);
    assert_eq!(workload.matches("Delete=confirm").count(), 2);
    assert!(!output.join("production/_nyl/namespaces").exists());
}

#[test]
fn release_include_preserves_explicit_secret_manifest() {
    let fixture = fixture();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap().replace(
        "  namespace: api\n---",
        "  namespace: api\nspec:\n  include: [fragments/*.yaml]\n---",
    );
    fs::write(&release_path, release).unwrap();
    fs::create_dir(fixture.path().join("applications/workloads/fragments")).unwrap();
    fs::write(
        fixture.path().join("applications/workloads/fragments/secret.yaml"),
        "apiVersion: v1\nkind: Secret\nmetadata:\n  name: included\n  namespace: api\n",
    )
    .unwrap();
    let output = fixture.path().join("deploy");

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();

    let resources = read_resources(&output.join("production/workloads/api"));
    assert!(resources.contains("kind: Secret"));
    assert!(resources.contains("name: included"));
}

#[test]
fn publishes_a_new_publication_branch_with_cas_workflow() {
    let (fixture, destination, _seed, source_commit) = publication_fixture();
    let source_commit_string = source_commit.to_string();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["publish-tree", "--target", "production"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Published deployment target production"))
        .stdout(predicate::str::contains("  Repository: "))
        .stdout(predicate::str::contains("  Branch: deploy/production"))
        .stdout(predicate::str::contains("  Commit: "));

    let destination_repository = Repository::open_bare(destination.path()).unwrap();
    let commit = published_commit(&destination_repository, "deploy/production");
    let message = commit.message().unwrap();
    assert!(message.starts_with("Render deployment target production\n\n"));
    assert!(message.contains("Nyl-Source-Repository: https://example.invalid/source.git"));
    assert!(message.contains(&format!("Nyl-Source-Commit: {source_commit}")));
    assert!(message.contains("Nyl-Deployment-Target: production"));
    assert!(message.contains("Nyl-Cluster: prod-eu-1"));
    let tree = commit.tree().unwrap();
    assert!(tree
        .get_path(std::path::Path::new("production/workloads/api/configmap/api/api.yaml"))
        .is_ok());
    assert!(tree
        .get_path(std::path::Path::new(
            "production/_nyl/catalog/application.argoproj.io/argocd-production/api.yaml"
        ))
        .is_ok());
    assert!(tree
        .get_path(std::path::Path::new("production/_nyl/index.json"))
        .is_ok());

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["publish-tree", "--target", "production"])
        .assert()
        .success()
        .stdout(predicate::str::contains("is already published"))
        .stdout(predicate::str::contains("  Branch: deploy/production"))
        .stdout(predicate::str::contains(format!("  Commit: {}", commit.id())));

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "diff-tree",
            "--target",
            "production",
            "--against",
            "published",
            "--color",
            "never",
        ])
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("Deployment target   production"))
        .stderr(predicate::str::contains(
            "Repository        https://example.invalid/source.git",
        ))
        .stderr(predicate::str::contains(format!("Commit            {source_commit}")))
        .stderr(predicate::str::contains("Working tree      clean"))
        .stderr(predicate::str::contains("Published baseline"))
        .stderr(predicate::str::contains("Revision          deploy/production"))
        .stderr(predicate::str::contains(format!("Commit            {}", commit.id())))
        .stderr(predicate::str::contains("Path              production"))
        .stderr(predicate::str::contains("has no rendered differences"));

    let empty_diff = fixture.path().join("artifacts/no-differences.diff");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "diff-tree",
            "--target",
            "production",
            "--output",
            empty_diff.to_str().unwrap(),
            "--color",
            "never",
        ])
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(format!(
            "Diff output         {}",
            empty_diff.display()
        )))
        .stderr(predicate::str::contains("has no rendered differences"));
    assert_eq!(fs::metadata(&empty_diff).unwrap().len(), 0);

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "diff-tree",
            "--target",
            "production",
            "--against",
            "source",
            "--source-ref",
            &source_commit_string,
            "--source-repository",
            fixture.path().to_str().unwrap(),
            "--color",
            "never",
        ])
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("Source baseline"))
        .stderr(predicate::str::contains(format!("Revision          {source_commit}")))
        .stderr(predicate::str::contains(format!("Commit            {source_commit}")))
        .stderr(predicate::str::contains("  Desired publication\n    Cluster"))
        .stderr(predicate::str::contains("  Baseline publication\n    Cluster"));

    let application_source = fixture.path().join("applications/workloads/api.yaml");
    let changed = fs::read_to_string(&application_source)
        .unwrap()
        .replace("environment: '{{ values.environment }}'", "environment: changed");
    fs::write(application_source, changed).unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "diff-tree",
            "--target",
            "production",
            "--against",
            "published",
            "--color",
            "never",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("+  environment: changed"))
        .stderr(predicate::str::contains("Working tree      dirty"))
        .stderr(predicate::str::contains("1 changed · 0 added · 1 modified · 0 deleted"));

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["diff-tree", "--target", "production", "--catalog"])
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("View                Argo CD catalog"))
        .stderr(predicate::str::contains("has no rendered differences"));

    let application_diff = fixture.path().join("artifacts/api.diff");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "diff-tree",
            "--target",
            "production",
            "--application",
            "argocd-production/api",
            "--output",
            application_diff.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "View                Applications argocd-production/api",
        ))
        .stderr(predicate::str::contains("1 changed · 0 added · 1 modified · 0 deleted"));
    let application_diff_contents = fs::read_to_string(&application_diff).unwrap();
    assert!(application_diff_contents.contains("workloads/api/configmap/api/api.yaml"));
    assert!(application_diff_contents.contains("+  environment: changed"));
    assert!(!application_diff_contents.contains("_nyl/catalog/appproject.argoproj.io"));

    let failing_diff = fixture.path().join("artifacts/failing.diff");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "diff-tree",
            "--target",
            "production",
            "--application",
            "argocd-production/api",
            "--output",
            failing_diff.to_str().unwrap(),
            "--fail-on-diff",
        ])
        .assert()
        .failure();
    assert!(fs::read_to_string(&failing_diff)
        .unwrap()
        .contains("+  environment: changed"));

    let preserved_diff = fixture.path().join("artifacts/preserved.diff");
    fs::write(&preserved_diff, "preserve me\n").unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "diff-tree",
            "--target",
            "production",
            "--application",
            "missing/application",
            "--output",
            preserved_diff.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("exists on neither side of the comparison"));
    assert_eq!(fs::read_to_string(preserved_diff).unwrap(), "preserve me\n");

    let project_source = fixture.path().join("config/projects/workloads.yaml");
    let changed_project = fs::read_to_string(&project_source)
        .unwrap()
        .replace("namespace: '*'", "namespace: api");
    fs::write(project_source, changed_project).unwrap();
    let catalog_diff = fixture.path().join("artifacts/catalog.diff");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "diff-tree",
            "--target",
            "production",
            "--catalog",
            "--output",
            catalog_diff.to_str().unwrap(),
        ])
        .assert()
        .success();
    let catalog_diff_contents = fs::read_to_string(catalog_diff).unwrap();
    assert!(catalog_diff_contents.contains("_nyl/catalog/appproject.argoproj.io/argocd/workloads.yaml"));
    assert!(!catalog_diff_contents.contains("workloads/api/configmap/api/api.yaml"));
}

#[test]
fn publish_tree_default_accepts_irrelevant_worktree_changes() {
    let (fixture, destination, _seed, source_commit) = publication_fixture();
    fs::write(fixture.path().join("untracked-publication-note.txt"), "local note\n").unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["publish-tree", "--target", "production"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Published deployment target production"));

    let destination = Repository::open_bare(destination.path()).unwrap();
    let commit = published_commit(&destination, "deploy/production");
    let index: serde_json::Value =
        serde_json::from_slice(&published_file(&destination, &commit, "production/_nyl/index.json")).unwrap();
    assert_eq!(index["sourceCommit"], source_commit.to_string());
    assert_eq!(index["dirty"], false);
}

#[test]
fn publish_tree_default_rejects_changes_that_affect_the_rendered_target() {
    let (fixture, destination, _seed, _source_commit) = publication_fixture();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap().replace(
        "environment: '{{ values.environment }}'",
        "environment: locally-modified",
    );
    fs::write(release_path, release).unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["publish-tree", "--target", "production"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "Local changes affect deployment target \"production\"",
        ))
        .stderr(predicate::str::contains(
            "modified workloads/api/configmap/api/api.yaml",
        ))
        .stderr(predicate::str::contains("--allow-dirty"));

    let destination = Repository::open_bare(destination.path()).unwrap();
    assert!(destination.find_reference("refs/heads/deploy/production").is_err());
}

#[test]
fn publish_tree_allow_dirty_records_nonreproducible_provenance() {
    let (fixture, destination, _seed, source_commit) = publication_fixture();
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path).unwrap().replace(
        "environment: '{{ values.environment }}'",
        "environment: locally-modified",
    );
    fs::write(release_path, release).unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["publish-tree", "--target", "production", "--allow-dirty"])
        .assert()
        .success();

    let destination = Repository::open_bare(destination.path()).unwrap();
    let commit = published_commit(&destination, "deploy/production");
    assert!(commit.message().unwrap().contains("Nyl-Source-Dirty: true"));
    let index: serde_json::Value =
        serde_json::from_slice(&published_file(&destination, &commit, "production/_nyl/index.json")).unwrap();
    assert_eq!(index["sourceCommit"], source_commit.to_string());
    assert_eq!(index["dirty"], true);
    let resources = String::from_utf8(published_file(
        &destination,
        &commit,
        "production/workloads/api/configmap/api/api.yaml",
    ))
    .unwrap();
    assert!(resources.contains("environment: locally-modified"));
}

#[test]
fn publish_tree_require_clean_rejects_irrelevant_worktree_changes() {
    let (fixture, _destination, _seed, _source_commit) = publication_fixture();
    fs::write(fixture.path().join("untracked-publication-note.txt"), "local note\n").unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["publish-tree", "--target", "production", "--require-clean"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "publish-tree --require-clean requires a clean source worktree",
        ))
        .stderr(predicate::str::contains("?? \"untracked-publication-note.txt\""))
        .stderr(predicate::str::contains("git status --short --untracked-files=all"));
}

#[test]
fn publish_tree_cleanliness_overrides_are_mutually_exclusive() {
    Command::cargo_bin("nyl")
        .unwrap()
        .args(["publish-tree", "--allow-dirty", "--require-clean"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "the argument '--allow-dirty' cannot be used with '--require-clean'",
        ));
}

#[test]
fn diff_tree_normalization_controls_patch_reports_and_exit_status() {
    let (fixture, destination, _seed, _) = publication_fixture();
    let source_path = fixture.path().join("applications/workloads/api.yaml");
    let source = fs::read_to_string(&source_path).unwrap();
    fs::write(&source_path, format!("{source}  config: |\n    first\n    second\n")).unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Multiline configuration");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(60))
        .args(["publish-tree", "--target", "production"])
        .assert()
        .success();

    let checkout = TempDir::new().unwrap();
    let repository = git2::build::RepoBuilder::new()
        .branch("deploy/production")
        .remote_create(|repository, name, url| {
            // Published file hashes and raw diffs require the committed bytes on every platform.
            repository.config()?.set_bool("core.autocrlf", false)?;
            repository.remote(name, url)
        })
        .clone(destination.path().to_str().unwrap(), checkout.path())
        .unwrap();
    let root = checkout.path().join("production");
    let path = root.join("workloads/api/configmap/api/api.yaml");
    let rendered = fs::read_to_string(&path).unwrap();
    assert!(rendered.contains("config: |\n    first\n    second\n"), "{rendered}");
    let documents = nyl_render::yaml::parse_yaml_documents_k8s_compatible(&rendered).unwrap();
    let quoted = documents
        .iter()
        .map(|document| nyl_render::yaml::serialize_yaml_document(document).unwrap())
        .collect::<Vec<_>>()
        .join("---\n");
    fs::write(path, &quoted).unwrap();
    let index_path = root.join("_nyl/index.json");
    let mut index: serde_json::Value = serde_json::from_slice(&fs::read(&index_path).unwrap()).unwrap();
    index["files"]["workloads/api/configmap/api/api.yaml"] = nyl_core::digest::sha256_hex(quoted.as_bytes()).into();
    fs::write(index_path, serde_json::to_vec_pretty(&index).unwrap()).unwrap();
    commit_all(&repository, "Quoted publication configuration");
    repository
        .find_remote("origin")
        .unwrap()
        .push(&["refs/heads/deploy/production:refs/heads/deploy/production"], None)
        .unwrap();

    for raw in [false, true] {
        let mut command = Command::cargo_bin("nyl").unwrap();
        command
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(60))
            .args([
                "diff-tree",
                "--target",
                "production",
                "--fail-on-diff",
                "--progress",
                "off",
                "--output",
                "comparison.diff",
                "--stats-output",
                "json:comparison.json",
            ]);
        if raw {
            command.arg("--raw");
            command.assert().failure();
        } else {
            command.assert().success();
        }
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(fixture.path().join("comparison.json")).unwrap()).unwrap();
        assert_eq!(report["comparison"]["mode"], if raw { "raw" } else { "normalized" });
        assert_eq!(report["diff"]["has_changes"], raw);
        assert_eq!(report["diff"]["files_changed"], usize::from(raw));
        assert_eq!(
            !fs::read(fixture.path().join("comparison.diff")).unwrap().is_empty(),
            raw
        );
    }
}

#[test]
fn diff_tree_exports_complete_reports_and_controls_stderr_independently() {
    let (fixture, _destination, _seed, source_commit) = publication_fixture();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(60))
        .args(["publish-tree", "--target", "production"])
        .assert()
        .success();
    let application = fixture.path().join("applications/workloads/api.yaml");
    let changed = fs::read_to_string(&application)
        .unwrap()
        .replace("environment: '{{ values.environment }}'", "environment: changed");
    fs::write(application, changed).unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(60))
        .env("CI", "true")
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR")
        .env_remove("CLICOLOR_FORCE")
        .env("TERM", "xterm")
        .args([
            "diff-tree",
            "--target",
            "production",
            "--progress",
            "off",
            "--stats-files",
            "--output",
            "artifacts/rendered.diff",
            "--stats-output",
            "text:artifacts/report.txt",
            "--stats-output",
            "markdown:artifacts/comment.md",
            "--stats-output",
            "json:artifacts/report.json",
        ])
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("\x1b[32m+1\x1b[0m"))
        .stderr(predicate::str::contains("Render statistics"));
    let json: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.path().join("artifacts/report.json")).unwrap()).unwrap();
    assert_eq!(json["schema_version"], 2);
    assert_eq!(json["comparison"]["target"], "production");
    assert_eq!(
        json["comparison"]["desired_source"]["commit"],
        source_commit.to_string()
    );
    assert_eq!(json["comparison"]["desired_source"]["dirty"], true);
    assert_eq!(json["comparison"]["baseline"]["mode"], "published");
    assert_eq!(json["diff"]["files_changed"], 1);
    assert_eq!(json["diff"]["lines_added"], 1);
    assert_eq!(json["diff"]["lines_removed"], 1);
    assert_eq!(json["diff"]["files"][0]["path"], "workloads/api/configmap/api/api.yaml");
    assert_eq!(json["render"]["sources"]["git_ref_refresh"], 1);
    for path in ["artifacts/report.txt", "artifacts/comment.md", "artifacts/report.json"] {
        let contents = fs::read_to_string(fixture.path().join(path)).unwrap();
        assert!(!contents.contains('\x1b'), "{path} must be ANSI-free in auto mode");
    }
    let markdown = fs::read_to_string(fixture.path().join("artifacts/comment.md")).unwrap();
    assert!(markdown.contains("| workloads/api/configmap/api/api\\.yaml | modified | +1 | −1 |"));
    assert!(markdown.contains("<summary>Render statistics</summary>\n\n```text\n"));
    #[cfg(unix)]
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(60))
        .args([
            "diff-tree",
            "--stats-output",
            "markdown:-",
            "--output",
            "/dev/null",
            "--progress",
            "off",
            "--color",
            "never",
        ])
        .assert()
        .success()
        .stdout(predicate::str::starts_with(
            "## Nyl deployment check · production — 1 file changed\n",
        ))
        .stdout(predicate::str::contains("**1 file changed · +1 −1 lines**"))
        .stderr(predicate::str::contains("Rendered tree comparison").not());
    assert!(fs::read_to_string(fixture.path().join("artifacts/rendered.diff"))
        .unwrap()
        .contains("+  environment: changed"));

    let result = Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(60))
        .args([
            "diff-tree",
            "--target",
            "production",
            "--progress",
            "off",
            "--no-stats-stderr",
            "--output",
            "artifacts/rendered.diff",
            "--stats-output",
            "json:-",
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains("Rendered tree comparison").not())
        .stderr(predicate::str::contains("Render statistics").not())
        .get_output()
        .stdout
        .clone();
    let copied: serde_json::Value = serde_json::from_slice(&result).unwrap();
    assert_eq!(copied["diff"], json["diff"]);

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(60))
        .args([
            "diff-tree",
            "--target",
            "production",
            "--progress",
            "off",
            "--no-stats-stderr",
            "--color",
            "always",
            "--output",
            "artifacts/failure.diff",
            "--fail-on-diff",
            "--stats-output",
            "text:artifacts/colored.txt",
            "--stats-output",
            "json:artifacts/failure.json",
            "--stats-output",
            "markdown:artifacts/failure.md",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("has rendered differences"));
    assert!(fs::read_to_string(fixture.path().join("artifacts/colored.txt"))
        .unwrap()
        .contains("\x1b[32m+1\x1b[0m"));
    let failed: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.path().join("artifacts/failure.json")).unwrap()).unwrap();
    assert_eq!(failed["diff"], json["diff"]);
    assert!(!fs::read_to_string(fixture.path().join("artifacts/failure.md"))
        .unwrap()
        .contains('\x1b'));
    assert!(fs::read_to_string(fixture.path().join("artifacts/failure.diff"))
        .unwrap()
        .contains("+  environment: changed"));

    for selection in [&["--catalog"][..], &["--application", "argocd-production/api"][..]] {
        let output = Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(60))
            .args([
                "diff-tree",
                "--progress",
                "off",
                "--no-stats-stderr",
                "--output",
                "artifacts/selected.diff",
                "--stats-output",
                "json:-",
            ])
            .args(selection)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let selected: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(selected["diff"]["has_changes"], selection[0] == "--application");
        if selection[0] == "--catalog" {
            assert_eq!(selected["diff"]["files"], serde_json::json!([]));
            assert_eq!(selected["diff"]["lines_added"], 0);
            assert!(fs::read(fixture.path().join("artifacts/selected.diff"))
                .unwrap()
                .is_empty());
        } else {
            assert_eq!(selected["diff"], json["diff"]);
        }
    }

    let source_output = Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(60))
        .args([
            "diff-tree",
            "--against",
            "source",
            "--source-ref",
            &source_commit.to_string(),
            "--source-repository",
            fixture.path().to_str().unwrap(),
            "--progress",
            "off",
            "--no-stats-stderr",
            "--output",
            "artifacts/source.diff",
            "--stats-output",
            "json:-",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let source: serde_json::Value = serde_json::from_slice(&source_output).unwrap();
    assert_eq!(source["comparison"]["baseline"]["mode"], "source");
    assert_eq!(source["comparison"]["baseline"]["commit"], source_commit.to_string());
    assert_eq!(source["diff"], json["diff"]);
}

#[test]
fn diff_tree_rejects_output_conflicts_before_rendering() {
    let temp = TempDir::new().unwrap();
    for args in [
        vec!["--stats-output", "json:-"],
        vec!["--output", "report", "--stats-output", "text:./report"],
        vec!["--stats-output", "json:report", "--stats-output", "markdown:./report"],
        vec!["--stats-output", "yaml:report"],
    ] {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(temp.path())
            .timeout(std::time::Duration::from_secs(10))
            .arg("diff-tree")
            .args(args)
            .assert()
            .failure()
            .stdout(predicate::str::is_empty());
    }
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
}

#[test]
fn diff_tree_failed_comparisons_export_current_failure_and_protect_output_aliases() {
    let (fixture, _destination, _seed, source_commit) = publication_fixture();
    fs::write(fixture.path().join("report.json"), "preserve me").unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(60))
        .args([
            "diff-tree",
            "--against",
            "source",
            "--source-ref",
            &source_commit.to_string(),
            "--source-repository",
            fixture.path().to_str().unwrap(),
            "--application",
            "missing/app",
            "--stats-output",
            "json:report.json",
        ])
        .assert()
        .failure();
    let contents = fs::read_to_string(fixture.path().join("report.json")).unwrap();
    let report: serde_json::Value = serde_json::from_str(&contents).unwrap();
    assert_eq!(report["stages"]["comparison"], "failed");
    assert_eq!(report["diff"], serde_json::Value::Null);

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(60))
        .args([
            "diff-tree",
            "--against",
            "source",
            "--source-ref",
            &source_commit.to_string(),
            "--source-repository",
            fixture.path().to_str().unwrap(),
            "--no-stats-stderr",
            "--progress",
            "off",
            "--output",
            "artifacts/rendered.diff",
            "--stats-output",
            "json:report.json/impossible",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::is_empty());
    assert_eq!(
        fs::read_to_string(fixture.path().join("report.json")).unwrap(),
        contents
    );
}

#[test]
fn validation_json_stdout_is_complete_and_preserves_cached_provenance() {
    let fixture = fixture();
    configure_validation(fixture.path(), "string");
    let output = TempDir::new().unwrap();
    let mut previous = None;
    for check in [false, true] {
        let mut command = Command::cargo_bin("nyl").unwrap();
        command
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(["render-tree", "--output-dir"])
            .arg(output.path())
            .args(["--validation-output", "json:-", "--no-validation-stderr"]);
        if check {
            command.arg("--check");
        }
        let result = command.assert().success();
        let report: serde_json::Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        assert_eq!(report["version"], 1);
        assert_eq!(report["complete"], true);
        assert_eq!(report["status"], "valid");
        let resources = report["resources"].as_array().unwrap();
        assert_eq!(report["summary"]["valid"].as_u64().unwrap() as usize, resources.len());
        let configmap = resources.iter().find(|r| r["resource"]["kind"] == "ConfigMap").unwrap();
        assert_eq!(configmap["provenance"][0]["type"], "source");
        assert_eq!(configmap["provenance"][0]["path"], "applications/workloads/api.yaml");
        assert_eq!(configmap["provenance"][0]["document"], 2);
        assert!(resources.iter().any(|r| r["provenance"][0]["type"] == "generated"));
        if let Some(previous) = previous {
            assert_eq!(report, previous);
        }
        previous = Some(report);
    }
}

#[test]
fn validation_remote_provenance_survives_artifact_and_tree_cache_hits() {
    let fixture = fixture();
    configure_validation(fixture.path(), "string");
    let remote = TempDir::new().unwrap();
    let repository = Repository::init(remote.path()).unwrap();
    fs::create_dir(remote.path().join("releases")).unwrap();
    fs::copy(
        fixture.path().join("applications/workloads/api.yaml"),
        remote.path().join("releases/api.yaml"),
    )
    .unwrap();
    commit_all(&repository, "Remote release");
    let commit = repository.head().unwrap().target().unwrap().to_string();
    let url = reqwest::Url::from_directory_path(remote.path()).unwrap().to_string();
    let group = fixture.path().join("config/application-groups/workloads.yaml");
    fs::write(
        &group,
        format!(
            "{}\n  source:\n    repository: {{repoURL: '{url}'}}\n    revision: HEAD\n    commit: '{commit}'\n    path: releases\n",
            fs::read_to_string(&group).unwrap()
        ),
    )
    .unwrap();
    let output = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let mut previous = None;
    for _ in 0..2 {
        let result = Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .env("NYL_CACHE_DIR", cache.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(["render-tree", "--output-dir"])
            .arg(output.path())
            .args(["--validation-output", "json:-", "--no-validation-stderr"])
            .assert()
            .success();
        let report: serde_json::Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        let resources = report["resources"].as_array().unwrap();
        for kind in ["ConfigMap", "Namespace"] {
            let resource = resources.iter().find(|r| r["resource"]["kind"] == kind).unwrap();
            let frames = resource["provenance"].as_array().unwrap();
            assert_eq!(frames[0]["repository"], url);
            assert_eq!(frames[0]["revision"], commit);
            assert_eq!(frames[1]["path"], "releases/api.yaml");
            if kind == "Namespace" {
                assert!(frames.iter().any(|frame| frame["type"] == "generated"));
            }
        }
        if let Some(previous) = previous {
            assert_eq!(report, previous);
        }
        previous = Some(report);
    }
}

#[test]
fn validation_reports_export_findings_and_skipped_resources_without_losing_render_output() {
    let fixture = fixture();
    configure_validation(fixture.path(), "integer");
    let config = fixture.path().join("nyl.toml");
    fs::write(
        &config,
        format!("{}\nskip=['v1/Namespace']\n", fs::read_to_string(&config).unwrap()),
    )
    .unwrap();
    let output = TempDir::new().unwrap();
    let reports = TempDir::new().unwrap();
    let json = reports.path().join("validation.json");
    let text = reports.path().join("validation.txt");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .env("CI", "true")
        .env("TERM", "xterm-256color")
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR")
        .timeout(std::time::Duration::from_secs(30))
        .args(["render-tree", "--output-dir"])
        .arg(output.path())
        .arg("--validation-output")
        .arg(format!("json:{}", json.display()))
        .arg("--validation-output")
        .arg(format!("text:{}", text.display()))
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "\x1b[1;36mkubeconform · prod-eu-1 · Kubernetes 1.31.4\x1b[0m",
        ))
        .stderr(predicate::str::contains("\x1b[1;31mFAIL\x1b[0m"))
        .stderr(predicate::str::contains(
            "\x1b[1m/data/environment\x1b[0m: got string, want integer",
        ));
    let report: serde_json::Value = serde_json::from_slice(&fs::read(&json).unwrap()).unwrap();
    assert_eq!(report["status"], "invalid");
    assert_eq!(report["complete"], true);
    assert_eq!(report["summary"]["invalid"], 1);
    assert!(report["summary"]["skipped"].as_u64().unwrap() > 0);
    let resources = report["resources"].as_array().unwrap();
    let invalid = resources.iter().find(|r| r["status"] == "invalid").unwrap();
    assert_eq!(invalid["findings"][0]["path"], "/data/environment");
    assert_eq!(invalid["schemaOrigin"]["type"], "local");
    assert_eq!(
        invalid["renderedLocation"]["path"],
        "workloads/api/configmap/api/api.yaml"
    );
    assert!(output
        .path()
        .join("production/workloads/api/configmap/api/api.yaml")
        .is_file());
    let exported = fs::read_to_string(text).unwrap();
    assert!(exported.contains("Source:        applications/workloads/api.yaml"));
    assert!(!exported.contains('\x1b'));
    assert!(!report.to_string().contains("\\u001b"));
}

#[test]
fn validation_exports_reject_source_output_and_stdout_collisions() {
    let fixture = fixture();
    configure_validation(fixture.path(), "string");
    let output = TempDir::new().unwrap();
    let source = fixture.path().join("applications/workloads/api.yaml");
    let original = fs::read(&source).unwrap();
    let schema = fixture.path().join("schemas/v1/configmap_v1.json");
    let original_schema = fs::read(&schema).unwrap();
    for destination in [source.clone(), schema.clone(), output.path().join("validation.json")] {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(["render-tree", "--output-dir"])
            .arg(output.path())
            .arg("--validation-output")
            .arg(format!("json:{}", destination.display()))
            .assert()
            .failure()
            .stderr(predicate::str::contains("overwrite source or managed output"));
    }
    assert_eq!(fs::read(source).unwrap(), original);
    assert_eq!(fs::read(schema).unwrap(), original_schema);
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .args([
            "render",
            "applications/workloads/api.yaml",
            "--offline",
            "--target",
            "production",
            "--validation-output",
            "json:-",
        ])
        .assert()
        .failure()
        .stdout("");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .args(["render-tree", "--output-dir"])
        .arg(output.path())
        .args(["--validation-output", "json:-", "--validation-output", "text:-"])
        .assert()
        .failure()
        .stdout("");
}

#[test]
fn diff_tree_exports_validation_failures_and_independent_comparison_results() {
    let (fixture, _destination, _seed, _) = publication_fixture();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .args(["publish-tree"])
        .assert()
        .success();
    configure_validation(fixture.path(), "string");
    let schemas = fixture.path().join("schemas/postgresql.cnpg.io");
    fs::create_dir_all(&schemas).unwrap();
    fs::write(
        schemas.join("cluster_v1.json"),
        r#"{"type":"object","properties":{"spec":{"type":"object","properties":{"affinity":{"type":"object"}}}}}"#,
    )
    .unwrap();
    for (namespace, name) in [("rise", "rise-db"), ("rise-dash", "dash-db")] {
        fs::write(fixture.path().join(format!("applications/workloads/{namespace}.yaml")), format!(
            "apiVersion: k8s.nyl/v1\nkind: Release\nmetadata: {{name: {namespace}, namespace: {namespace}}}\n---\napiVersion: postgresql.cnpg.io/v1\nkind: Cluster\nmetadata: {{name: {name}, namespace: {namespace}}}\nspec:\n  affinity: null\n"
        )).unwrap();
    }
    let source = Repository::open(fixture.path()).unwrap();
    commit_all(&source, "Resources requiring affinity objects");
    let artifacts = TempDir::new().unwrap();
    for (case, extra) in [
        ("published", Vec::<&str>::new()),
        (
            "unchanged",
            vec![
                "--against",
                "source",
                "--source-ref",
                "HEAD",
                "--source-repository",
                fixture.path().to_str().unwrap(),
            ],
        ),
        ("catalog", vec!["--catalog"]),
        (
            "missing-baseline",
            vec![
                "--against",
                "source",
                "--source-ref",
                "missing-ref",
                "--source-repository",
                fixture.path().to_str().unwrap(),
            ],
        ),
    ] {
        let patch = artifacts.path().join(format!("{case}.diff"));
        let json = artifacts.path().join(format!("{case}.json"));
        let markdown = artifacts.path().join(format!("{case}.md"));
        let separate = artifacts.path().join(format!("{case}-validation.json"));
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(60))
            .args([
                "diff-tree",
                "--progress",
                "off",
                "--stats-files",
                "--stats-patch",
                "--no-validation-stderr",
                "--no-stats-stderr",
            ])
            .args(extra)
            .arg("--output")
            .arg(&patch)
            .args(["--stats-output", &format!("markdown:{}", markdown.display())])
            .args(["--stats-output", &format!("json:{}", json.display())])
            .args(["--validation-output", &format!("json:{}", separate.display())])
            .assert()
            .failure();
        let report: serde_json::Value = serde_json::from_slice(&fs::read(json).unwrap()).unwrap();
        let validation: serde_json::Value = serde_json::from_slice(&fs::read(separate).unwrap()).unwrap();
        assert_eq!(report["validation"]["report"], validation);
        assert_eq!(report["validation"]["status"], "invalid", "{report}");
        assert_eq!(validation["complete"], true);
        assert_eq!(validation["summary"]["invalid"], 2);
        let body = fs::read_to_string(markdown).unwrap();
        for resource in [
            "Cluster <code>rise/rise-db</code>",
            "Cluster <code>rise-dash/dash-db</code>",
            "/spec/affinity",
            "got null, want object",
            "Source: <code>applications/workloads/",
            "Rendered    workloads/",
        ] {
            assert!(body.contains(resource), "{case}: missing {resource}\n{body}");
        }
        if case == "missing-baseline" {
            assert_eq!(report["stages"]["comparison"], "failed");
            assert_eq!(report["diff"], serde_json::Value::Null);
            assert!(!patch.exists());
            assert!(body.contains("Diff unavailable"));
        } else {
            assert_eq!(report["stages"]["comparison"], "completed");
            assert_eq!(report["diff"]["has_changes"], case != "unchanged");
            assert_eq!(fs::read(patch).unwrap().is_empty(), case == "unchanged");
        }
        if case == "catalog" {
            assert!(body.contains("Diff scope: Argo CD catalog"));
            assert!(body.contains("Validation scope: complete desired target"));
        }
    }

    for (format, suppress_stderr) in [
        (None, false),
        (None, true),
        (Some("text"), false),
        (Some("markdown"), false),
        (Some("json"), false),
    ] {
        let mut command = Command::cargo_bin("nyl").unwrap();
        command
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(60))
            .args(["diff-tree", "--color", "never", "--progress", "off", "--output"])
            .arg(artifacts.path().join("terminal.diff"));
        if let Some(format) = format {
            command.args(["--stats-output", &format!("{format}:-")]);
        }
        if suppress_stderr {
            command.arg("--no-stats-stderr");
        }
        let result = command.assert().failure();
        let stderr = String::from_utf8_lossy(&result.get_output().stderr);
        let terminal_reports = usize::from(format.is_none() && !suppress_stderr);
        assert_eq!(stderr.matches("Rendered tree comparison").count(), terminal_reports);
        for identity in ["Cluster rise/rise-db", "Cluster rise-dash/dash-db"] {
            assert_eq!(
                stderr.matches(&format!("FAIL  {identity}")).count(),
                terminal_reports,
                "{stderr}"
            );
        }
        assert!(stderr.contains("kubeconform validating"), "{stderr}");
        assert!(stderr.contains("Validation failed"), "{stderr}");
        let stdout = String::from_utf8_lossy(&result.get_output().stdout);
        match format {
            Some("json") => {
                let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
                assert_eq!(report["validation"]["report"]["summary"]["invalid"], 2);
            }
            Some("markdown") => {
                assert!(stdout.starts_with("## Nyl deployment check"));
                assert!(stdout.contains("Cluster <code>rise/rise-db</code>"));
            }
            Some("text") => {
                assert!(stdout.starts_with("Rendered tree comparison"));
                assert_eq!(stdout.matches("FAIL  Cluster rise/rise-db").count(), 1);
            }
            None => assert!(stdout.is_empty()),
            _ => unreachable!(),
        }
    }
}

#[test]
fn diff_tree_reports_discovery_render_and_validation_operation_failures() {
    for stage in ["discovery", "render", "validation"] {
        let (fixture, _destination, _seed, _) = publication_fixture();
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(["publish-tree"])
            .assert()
            .success();
        match stage {
            "discovery" => fs::write(fixture.path().join("nyl.toml"), "invalid = [").unwrap(),
            "render" => {
                let path = fixture.path().join("applications/workloads/api.yaml");
                let template = fs::read_to_string(&path)
                    .unwrap()
                    .replace("{{ values.environment }}", "{{ values.environment | missing_filter }}");
                fs::write(path, template).unwrap();
            }
            "validation" => {
                configure_validation(fixture.path(), "string");
                fs::remove_file(fixture.path().join("schemas/v1/configmap_v1.json")).unwrap();
            }
            _ => unreachable!(),
        }
        let artifacts = TempDir::new().unwrap();
        let patch = artifacts.path().join("rendered.diff");
        let json = artifacts.path().join("report.json");
        let markdown = artifacts.path().join("comment.md");
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(60))
            .args(["diff-tree", "--progress", "off", "--output"])
            .arg(&patch)
            .args(["--stats-output", &format!("json:{}", json.display())])
            .args(["--stats-output", &format!("markdown:{}", markdown.display())])
            .assert()
            .failure();
        let report: serde_json::Value = serde_json::from_slice(&fs::read(json).unwrap()).unwrap();
        let body = fs::read_to_string(markdown).unwrap();
        if stage == "validation" {
            assert_eq!(report["validation"]["status"], "error");
            assert_eq!(report["validation"]["report"]["complete"], false);
            assert!(
                report["validation"]["report"]["summary"]["notChecked"]
                    .as_u64()
                    .unwrap()
                    > 0
            );
            assert_eq!(report["stages"]["comparison"], "completed");
            assert!(patch.exists());
        } else {
            assert_eq!(report["stages"][stage], "failed");
            assert_eq!(report["validation"]["status"], "not_run");
            assert_eq!(report["stages"]["comparison"], "not_run");
            assert_eq!(report["diff"], serde_json::Value::Null);
            assert!(!patch.exists());
            assert!(body.contains("Diff unavailable"));
        }
    }
}

#[test]
fn diff_tree_keeps_exporting_after_a_report_write_fails() {
    let (fixture, _destination, _seed, _) = publication_fixture();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .args(["publish-tree"])
        .assert()
        .success();
    configure_validation(fixture.path(), "string");
    let artifacts = TempDir::new().unwrap();
    for separate in [false, true] {
        let directory = artifacts.path().join(if separate { "validation" } else { "combined" });
        fs::create_dir(&directory).unwrap();
        let blocking_file = directory.join("parent");
        let blocked_output = blocking_file.join("child.json");
        let json = directory.join("complete.json");
        let option = if separate {
            "--validation-output"
        } else {
            "--stats-output"
        };
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(["diff-tree", "--output"])
            .arg(directory.join("rendered.diff"))
            .args([option, &format!("text:{}", blocking_file.display())])
            .args([option, &format!("json:{}", blocked_output.display())])
            .args(["--stats-output", &format!("json:{}", json.display())])
            .assert()
            .failure();
        let report: serde_json::Value = serde_json::from_slice(&fs::read(json).unwrap()).unwrap();
        assert_eq!(report["stages"]["comparison"], "completed");
        assert_eq!(report["validation"]["report"]["status"], "valid", "{report}");
        assert!(blocking_file.is_file());
    }
}

#[test]
fn desired_crds_default_to_tree_validation_and_support_opt_out() {
    let fixture = fixture();
    configure_validation(fixture.path(), "string");
    for (group, file, schema) in [
        (
            "apiextensions.k8s.io",
            "customresourcedefinition_v1.json",
            serde_json::json!({"type":"object"}),
        ),
        ("example.com", "widget_v1.json", serde_json::json!({"type":"object"})),
    ] {
        fs::create_dir_all(fixture.path().join("schemas").join(group)).unwrap();
        fs::write(
            fixture.path().join("schemas").join(group).join(file),
            schema.to_string(),
        )
        .unwrap();
    }
    let path = fixture.path().join("applications/workloads/api.yaml");
    let manifests = format!(
        "{}\n---\n{}\n---\n{}\n",
        fs::read_to_string(&path).unwrap(),
        serde_json::json!({"apiVersion":"apiextensions.k8s.io/v1","kind":"CustomResourceDefinition","metadata":{"name":"widgets.example.com"},"spec":{"group":"example.com","scope":"Namespaced","names":{"kind":"Widget","plural":"widgets"},"versions":[{"name":"v1","served":true,"storage":true,"schema":{"openAPIV3Schema":{"type":"object","properties":{"spec":{"type":"object","properties":{"count":{"type":"integer"}}}}}}}]}}),
        serde_json::json!({"apiVersion":"example.com/v1","kind":"Widget","metadata":{"name":"example","namespace":"api"},"spec":{"count":"invalid"}})
    );
    fs::write(&path, manifests).unwrap();
    let output = TempDir::new().unwrap();
    for flags in [vec![], vec!["--no-use-desired-crds"], vec!["--no-validate"]] {
        let mut command = Command::cargo_bin("nyl").unwrap();
        command
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(["render-tree", "--target", "production", "--output-dir"])
            .arg(output.path())
            .args(&flags);
        if flags.is_empty() {
            command.assert().failure().stderr(predicate::str::contains("1 invalid"));
        } else {
            command.assert().success();
        }
    }
    for explicit in [false, true] {
        let mut command = Command::cargo_bin("nyl").unwrap();
        command
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(30))
            .args([
                "render",
                "applications/workloads/api.yaml",
                "--offline",
                "--target",
                "production",
            ]);
        if explicit {
            command
                .arg("--use-desired-crds")
                .assert()
                .failure()
                .stderr(predicate::str::contains("1 invalid"));
        } else {
            command.assert().success();
        }
    }
}

#[test]
fn vendor_all_preserves_targeted_collections_and_prunes_unselected_versions() {
    use sha2::Digest as _;
    let fixture = fixture();
    configure_validation(fixture.path(), "string");
    let config_path = fixture.path().join("nyl.toml");
    let config = format!(
        "{}\n[vendor]\nmode='required'\n",
        fs::read_to_string(&config_path)
            .unwrap()
            .replace("vendor-used", "vendor-all")
    );
    fs::write(&config_path, &config).unwrap();
    let root = fixture.path().join("vendor/schemas");
    fs::create_dir_all(root.join("blobs")).unwrap();
    let write_blob = |value: &serde_json::Value| {
        let bytes = serde_json::to_vec(value).unwrap();
        let hash = hex::encode(sha2::Sha256::digest(&bytes));
        fs::write(root.join("blobs").join(format!("{hash}.json")), bytes).unwrap();
        hash
    };
    let mut schemas = BTreeMap::new();
    let mut collections = BTreeMap::new();
    let revision = "07b64c5376535fbbd6fb9910621e1a41f7613c14";
    for version in ["1.30.0", "1.31.4"] {
        let directory = format!(
            "https://raw.githubusercontent.com/yannh/kubernetes-json-schema/{revision}/v{version}-standalone-strict/"
        );
        for file in ["configmap-v1.json", "secret-v1.json"] {
            schemas.insert(
                format!("{directory}{file}"),
                write_blob(&serde_json::json!({"type":"object","description":format!("{version}/{file}")})),
            );
        }
        collections.insert(
            directory.clone(),
            write_blob(&serde_json::json!({"directory":directory,"files":["configmap-v1.json","secret-v1.json"]})),
        );
    }
    let index_path = root.join("builtins.json");
    fs::write(
        &index_path,
        serde_json::to_vec(&serde_json::json!({"version":1,"schemas":schemas,"collections":collections})).unwrap(),
    )
    .unwrap();
    let vendor = |arguments: &[&str]| {
        let mut command = Command::cargo_bin("nyl").unwrap();
        command
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(30))
            .arg("vendor")
            .args(arguments);
        command
    };
    vendor(&["--target", "production"]).assert().success();
    let index: serde_json::Value = serde_json::from_slice(&fs::read(&index_path).unwrap()).unwrap();
    assert_eq!(index["collections"].as_object().unwrap().len(), 2);
    vendor(&["--check"]).assert().success();
    vendor(&["--prune"]).assert().success();
    let index: serde_json::Value = serde_json::from_slice(&fs::read(&index_path).unwrap()).unwrap();
    assert_eq!(index["collections"].as_object().unwrap().len(), 1);
    assert_eq!(index["schemas"].as_object().unwrap().len(), 2);
    let secret = format!("https://raw.githubusercontent.com/yannh/kubernetes-json-schema/{revision}/v1.31.4-standalone-strict/secret-v1.json");
    let hash = index["schemas"][&secret].as_str().unwrap();
    fs::remove_file(root.join("blobs").join(format!("{hash}.json"))).unwrap();
    vendor(&["--check"]).assert().failure();
    let mut index = index;
    let invalid = write_blob(&serde_json::json!({"$ref":"https://example.invalid/schema.json"}));
    index["schemas"][&secret] = serde_json::json!(invalid);
    let before = serde_json::to_vec(&index).unwrap();
    fs::write(&index_path, &before).unwrap();
    vendor(&["--target", "production"]).assert().failure();
    assert_eq!(fs::read(&index_path).unwrap(), before);
}

#[test]
fn created_release_is_rendered_by_the_group_that_owns_its_directory() {
    let fixture = fixture();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "create",
            "release",
            "web",
            "--group",
            "workloads",
            "--additional-namespaces",
            "web-jobs,web-cache",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("applications/workloads/web.yaml"));

    let release = fs::read_to_string(fixture.path().join("applications/workloads/web.yaml")).unwrap();
    assert!(release.contains("namespace: web"));
    assert!(release.contains("- web-jobs"));

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            ".",
            "--output-dir",
            "deploy-worktree",
            "--color",
            "never",
        ])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Release workloads/web (applications/workloads/web.yaml)",
        ));

    let root = fixture.path().join("deploy-worktree/production");
    assert!(root
        .join("_nyl/catalog/application.argoproj.io/argocd-production/web.yaml")
        .is_file());
}

#[test]
fn group_without_a_declared_project_generates_a_least_privilege_app_project() {
    let fixture = fixture();
    // The group declares neither projectRef nor projectTemplate.
    fs::remove_file(fixture.path().join("config/projects/workloads.yaml")).unwrap();
    fs::write(
        fixture.path().join("config/application-groups/workloads.yaml"),
        r"apiVersion: k8s.gitops.nyl/v1
kind: ApplicationGroup
metadata:
  name: workloads
  labels:
    environment: production
spec:
  applicationNamespace: argocd
",
    )
    .unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            ".",
            "--output-dir",
            "deploy-worktree",
            "--color",
            "never",
        ])
        .assert()
        .success();

    let root = fixture.path().join("deploy-worktree/production");
    let project = nyl_render::yaml::parse_yaml_value_k8s_compatible(
        &fs::read_to_string(root.join("_nyl/catalog/appproject.argoproj.io/argocd/workloads.yaml")).unwrap(),
    )
    .unwrap();
    assert_eq!(project["metadata"]["name"], "workloads");
    assert_eq!(project["metadata"]["namespace"], "argocd");
    // The implied project admits exactly what the group's Applications deploy.
    assert_eq!(
        project["spec"],
        serde_json::json!({
            "sourceRepos": ["https://example.invalid/deploy.git"],
            "sourceNamespaces": ["argocd"],
            "destinations": [{"server": "https://kubernetes.default.svc", "namespace": "api"}],
            "clusterResourceWhitelist": [{"group": "", "kind": "Namespace"}],
            "namespaceResourceWhitelist": [{"group": "", "kind": "ConfigMap"}],
        })
    );

    let application = fs::read_to_string(root.join("_nyl/catalog/application.argoproj.io/argocd/api.yaml")).unwrap();
    assert!(application.contains("project: workloads"));
}

/// Where a nested project keeps its Release files.
enum NestedReleases {
    /// `nyl/applications/<group>`, the group's default source.
    Subdirectory,
    /// `applications/<group>` beside `nyl/`, named by this `spec.source.path`.
    Sibling(&'static str),
}

/// Move the fixture's project into `nyl/`, so `nyl.toml` sits beside the
/// configuration, and place the Releases as `releases` says.
fn nested_fixture(releases: NestedReleases) -> TempDir {
    let fixture = fixture();
    let root = fixture.path();
    fs::create_dir(root.join("nyl")).unwrap();
    fs::rename(root.join("nyl.toml"), root.join("nyl/nyl.toml")).unwrap();
    fs::rename(root.join("config"), root.join("nyl/config")).unwrap();
    match releases {
        NestedReleases::Subdirectory => fs::rename(root.join("applications"), root.join("nyl/applications")).unwrap(),
        NestedReleases::Sibling(path) => {
            let group = root.join("nyl/config/application-groups/workloads.yaml");
            let contents = fs::read_to_string(&group).unwrap().replace(
                "  projectRef: workloads\n",
                &format!("  projectRef: workloads\n  source:\n    path: {path}\n"),
            );
            fs::write(group, contents).unwrap();
        }
    }
    fixture
}

/// Render the fixture's target from the worktree root into a fresh directory.
fn render_from_worktree_root(fixture: &TempDir) -> (TempDir, BTreeMap<PathBuf, Vec<u8>>) {
    let output = TempDir::new().unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["render-tree", "--output-dir"])
        .arg(output.path())
        .args(["--color", "never", "--no-cache"])
        .assert()
        .success();
    let tree = read_tree(&output.path().join("production"));
    (output, tree)
}

#[test]
fn test_render_tree_with_nested_project_and_release_subdirectory_matches_root_layout() {
    let (_root_output, root_layout) = render_from_worktree_root(&fixture());
    let (_nested_output, nested_layout) = render_from_worktree_root(&nested_fixture(NestedReleases::Subdirectory));

    assert_eq!(nested_layout, root_layout);
}

#[test]
fn test_render_tree_with_nested_project_reads_sibling_releases_by_either_path_form() {
    let (_relative_output, relative) =
        render_from_worktree_root(&nested_fixture(NestedReleases::Sibling("../applications/workloads")));
    let (_rooted_output, rooted) =
        render_from_worktree_root(&nested_fixture(NestedReleases::Sibling("/applications/workloads")));

    // Only the group file differs between the two forms, so only its input
    // digest in the ownership index may differ.
    let index_path = PathBuf::from("_nyl/index.json");
    let without_index = |tree: &BTreeMap<PathBuf, Vec<u8>>| {
        tree.iter()
            .filter(|(path, _)| **path != index_path)
            .map(|(path, bytes)| (path.clone(), bytes.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(without_index(&relative), without_index(&rooted));
    let input_keys = |tree: &BTreeMap<PathBuf, Vec<u8>>| {
        let index: serde_json::Value = serde_json::from_slice(&tree[&index_path]).unwrap();
        index["inputs"].as_object().unwrap().keys().cloned().collect::<Vec<_>>()
    };
    assert_eq!(input_keys(&relative), input_keys(&rooted));
    let resources =
        String::from_utf8(relative[&PathBuf::from("workloads/api/configmap/api/api.yaml")].clone()).unwrap();
    assert!(
        resources.contains("# Nyl-Provenance: Source: /applications/workloads/api.yaml (document 2)"),
        "{resources}"
    );
    let index: serde_json::Value = serde_json::from_slice(&relative[&index_path]).unwrap();
    assert!(
        index["inputs"].get("/applications/workloads/api.yaml").is_some(),
        "{index}"
    );
    assert!(
        index["inputs"].get("config/targets/production.yaml").is_some(),
        "{index}"
    );
}

#[test]
fn test_render_tree_rejects_group_source_outside_the_worktree() {
    let fixture = nested_fixture(NestedReleases::Sibling("../../outside"));
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--check",
            "--no-cache",
            "--color",
            "never",
            "--output-dir",
        ])
        .arg(fixture.path().join("deploy"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("resolves outside the Git worktree"));
}

/// Move the fixture's project directory from `from` to `to` (both relative to
/// the worktree root; empty for the root itself).
fn move_project(root: &std::path::Path, from: &str, to: &str) {
    fs::create_dir_all(root.join(to)).unwrap();
    for entry in ["nyl.toml", "config", "applications"] {
        fs::rename(root.join(from).join(entry), root.join(to).join(entry)).unwrap();
    }
}

/// Diff the fixture's target against `commit`, run from `directory`.
fn diff_against_source(
    root: &std::path::Path,
    directory: &str,
    commit: &str,
    extra: &[&str],
) -> assert_cmd::assert::Assert {
    let artifacts = TempDir::new().unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(root.join(directory))
        .timeout(std::time::Duration::from_secs(60))
        .args([
            "diff-tree",
            "--against",
            "source",
            "--source-ref",
            commit,
            "--source-repository",
        ])
        .arg(root)
        .args(extra)
        .args([
            "--progress",
            "off",
            "--no-stats-stderr",
            "--stats-output",
            "json:-",
            "--output",
        ])
        .arg(artifacts.path().join("source.diff"))
        .assert()
}

fn baseline_location(assert: assert_cmd::assert::Assert) -> (String, String) {
    let report: serde_json::Value = serde_json::from_slice(&assert.success().get_output().stdout).unwrap();
    let baseline = &report["comparison"]["baseline"];
    (
        baseline["project_path"].as_str().unwrap().to_owned(),
        baseline["project_location"].as_str().unwrap().to_owned(),
    )
}

#[test]
fn test_diff_tree_against_source_follows_a_project_move_across_its_merge() {
    let fixture = fixture();
    let root = fixture.path();
    let repository = Repository::open(root).unwrap();
    let head = |repository: &Repository| repository.head().unwrap().peel_to_commit().unwrap().id().to_string();
    move_project(root, "", "infra/nyl-config");
    commit_all(&repository, "Project in infra/nyl-config");
    let before_move = head(&repository);
    move_project(root, "infra/nyl-config", "platform");
    fs::write(
        root.join("platform/nyl.toml"),
        "[project]\nprevious_paths = [\"/infra/nyl-config\"]\n",
    )
    .unwrap();
    commit_all(&repository, "Move the project to platform");
    let after_move = head(&repository);

    // The pull request that moves the project finds the baseline through the
    // earlier location it records.
    let located = baseline_location(diff_against_source(root, "platform", &before_move, &[]));
    assert_eq!(located, ("infra/nyl-config".to_owned(), "previous_path".to_owned()));

    // After the merge, the baseline has the project at the current location, and
    // the leftover setting and option change nothing.
    let located = baseline_location(diff_against_source(
        root,
        "platform",
        &after_move,
        &["--source-project-path", "infra/nyl-config"],
    ));
    assert_eq!(located, ("platform".to_owned(), "same".to_owned()));

    // Without a recorded location the baseline is not found, unless the
    // invocation names a candidate.
    fs::write(root.join("platform/nyl.toml"), "").unwrap();
    diff_against_source(root, "platform", &before_move, &[])
        .failure()
        .stderr(predicate::str::contains("/platform").and(predicate::str::contains("previous_paths")));
    let located = baseline_location(diff_against_source(
        root,
        "platform",
        &before_move,
        &[
            "--source-project-path",
            "gone",
            "--source-project-path",
            "infra/nyl-config",
        ],
    ));
    assert_eq!(located, ("infra/nyl-config".to_owned(), "candidate".to_owned()));
}

#[test]
fn test_publish_tree_verifies_an_uncommitted_project_move_against_the_committed_location() {
    let (fixture, destination, _seed, source_commit) = publication_fixture();
    let root = fixture.path();
    move_project(root, "", "platform");
    fs::write(root.join("platform/nyl.toml"), "[project]\nprevious_paths = [\"/\"]\n").unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(root.join("platform"))
        .args(["publish-tree", "--target", "production"])
        .assert()
        .success();

    let destination = Repository::open_bare(destination.path()).unwrap();
    let commit = published_commit(&destination, "deploy/production");
    let index: serde_json::Value =
        serde_json::from_slice(&published_file(&destination, &commit, "production/_nyl/index.json")).unwrap();
    assert_eq!(index["sourceCommit"], source_commit.to_string());
    assert_eq!(index["dirty"], false);
}

#[test]
fn test_publish_tree_removes_the_clean_head_worktree_when_the_committed_project_is_not_found() {
    let (fixture, _destination, _seed, _source_commit) = publication_fixture();
    let root = fixture.path();
    // Moved without recording the earlier location, so HEAD has no project
    // at any location the lookup tries.
    move_project(root, "", "platform");

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(root.join("platform"))
        .args(["publish-tree", "--target", "production"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("could not locate the committed project"));

    let worktrees = Repository::open(root).unwrap().worktrees().unwrap();
    assert_eq!(worktrees.len(), 0, "{:?}", worktrees.iter().collect::<Vec<_>>());
}

const API_RELEASE_WITH_INPUTS: &str = r#"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: api
  namespace: api
spec:
  include: [extra.yaml]
  inputs:
    image:
      type: string
      description: Immutable image reference
    replicas:
      type: integer
      default: 2
    database:
      type: object
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: api
  namespace: api
data:
  image: '{{ inputs.image }}'
  replicas: '{{ inputs.replicas }}'
  host: '{{ inputs.database.host }}'
  bindingsVisible: '{{ target.spec.releaseInputs is defined }}'
"#;

fn with_api_inputs(fixture: &TempDir, bindings: &str) {
    fs::write(
        fixture.path().join("applications/workloads/api.yaml"),
        API_RELEASE_WITH_INPUTS,
    )
    .unwrap();
    fs::write(
        fixture.path().join("applications/workloads/extra.yaml"),
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: api-extra\n  namespace: api\ndata:\n  image: '{{ inputs.image }}'\n",
    )
    .unwrap();
    let target_path = fixture.path().join("config/targets/production.yaml");
    let target = fs::read_to_string(&target_path).unwrap();
    fs::write(target_path, format!("{target}  releaseInputs:\n{bindings}")).unwrap();
}

fn render_production(fixture: &TempDir) -> assert_cmd::assert::Assert {
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            fixture.path().join("deploy").to_str().unwrap(),
        ])
        .assert()
}

fn nyl_render(fixture: &TempDir, args: &[&str]) -> assert_cmd::assert::Assert {
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .arg("render")
        .args(args)
        .assert()
}

fn with_production_api_bindings(fixture: &TempDir) {
    fs::create_dir_all(fixture.path().join("environments")).unwrap();
    fs::write(
        fixture.path().join("environments/database.yaml"),
        "database:\n  host: db.production.internal\n",
    )
    .unwrap();
    with_api_inputs(
        fixture,
        "    workloads/api:\n      image: registry.example.com/api@sha256:4f0c\n      database:\n        $fromFile:\n          path: environments/database.yaml\n          pointer: /database\n",
    );
}

#[test]
fn test_render_and_tree_reject_unit_in_workload_api_group() {
    let fixture = fixture();
    let path = fixture.path().join("applications/workloads/api.yaml");
    let source = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        format!("{source}\n---\napiVersion: k8s.nyl/v1\nkind: OciImage\nmetadata:\n  name: image\n"),
    )
    .unwrap();
    let expected = predicate::str::contains("set apiVersion to \"units.gitops.nyl/v1\"");
    nyl_render(&fixture, &["--target", "production", "applications/workloads/api.yaml"])
        .failure()
        .stderr(expected.clone());
    render_production(&fixture).failure().stderr(expected);
}

#[test]
fn test_render_with_target_applies_the_bindings_render_tree_applies() {
    let fixture = fixture();
    with_production_api_bindings(&fixture);
    let output = nyl_render(&fixture, &["--target", "production", "applications/workloads/api.yaml"]).success();
    let stdout = String::from_utf8_lossy(&output.get_output().stdout).into_owned();
    for expected in [
        "image: registry.example.com/api@sha256:4f0c",
        "replicas: \"2\"",
        "host: db.production.internal",
    ] {
        assert!(stdout.contains(expected), "{expected}: {stdout}");
    }
}

#[test]
fn test_render_overrides_win_over_input_files_and_bindings() {
    let fixture = fixture();
    with_production_api_bindings(&fixture);
    fs::write(fixture.path().join("overrides.yaml"), "image: from-file\nreplicas: 5\n").unwrap();
    let output = nyl_render(
        &fixture,
        &[
            "--target",
            "production",
            "--inputs",
            "overrides.yaml",
            "--input",
            "image=\"from-flag\"",
            "applications/workloads/api.yaml",
        ],
    )
    .success();
    let stdout = String::from_utf8_lossy(&output.get_output().stdout).into_owned();
    for expected in ["image: from-flag", "replicas: \"5\"", "host: db.production.internal"] {
        assert!(stdout.contains(expected), "{expected}: {stdout}");
    }
    nyl_render(
        &fixture,
        &[
            "--target",
            "production",
            "--input",
            "unknown=1",
            "applications/workloads/api.yaml",
        ],
    )
    .failure()
    .stderr(predicate::str::contains(
        "set unknown that Release \"api\" does not declare",
    ));
}

#[test]
fn test_render_without_target_uses_defaults_and_overrides_only() {
    let fixture = fixture();
    fs::create_dir_all(fixture.path().join("scratch")).unwrap();
    fs::write(
        fixture.path().join("scratch/local.yaml"),
        "apiVersion: k8s.nyl/v1\nkind: Release\nmetadata:\n  name: local\n  namespace: local\nspec:\n  inputs:\n    image: {type: string}\n    replicas: {type: integer, default: 2}\n---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: local\n  namespace: local\ndata:\n  image: '{{ inputs.image }}'\n  replicas: '{{ inputs.replicas }}'\n",
    )
    .unwrap();
    nyl_render(&fixture, &["scratch/local.yaml"])
        .failure()
        .stderr(predicate::str::contains("requires input \"image\""));
    let output = nyl_render(&fixture, &["--input", "image=\"local\"", "scratch/local.yaml"]).success();
    let stdout = String::from_utf8_lossy(&output.get_output().stdout).into_owned();
    assert!(
        stdout.contains("image: local") && stdout.contains("replicas: \"2\""),
        "{stdout}"
    );
}

#[test]
fn test_render_rejects_a_binding_for_an_undeclared_input_like_render_tree() {
    let fixture = fixture();
    with_api_inputs(
        &fixture,
        "    workloads/api:\n      imagee: typo\n      image: x\n      database: {host: h}\n",
    );
    nyl_render(&fixture, &["--target", "production", "applications/workloads/api.yaml"])
        .failure()
        .stderr(predicate::str::contains(
            "spec.releaseInputs.\"workloads/api\".imagee binds an input Release workloads/api does not declare",
        ));
}

#[test]
fn test_render_group_choice_follows_render_tree_file_selection() {
    let fixture = fixture();
    with_production_api_bindings(&fixture);
    // A Git-ignored copy inside the group's source is not rendered by
    // render-tree, so its bindings do not apply implicitly.
    fs::write(
        fixture.path().join(".gitignore"),
        "applications/workloads/api-local.yaml\n",
    )
    .unwrap();
    fs::write(
        fixture.path().join("applications/workloads/api-local.yaml"),
        API_RELEASE_WITH_INPUTS,
    )
    .unwrap();
    nyl_render(
        &fixture,
        &["--target", "production", "applications/workloads/api-local.yaml"],
    )
    .failure()
    .stderr(predicate::str::contains("--application-group"));
    // --defaults-only resolves no group source, so another selected group
    // with a missing source directory does not fail it.
    fs::write(
        fixture.path().join("config/application-groups/broken.yaml"),
        "apiVersion: k8s.gitops.nyl/v1\nkind: ApplicationGroup\nmetadata:\n  name: broken\n  labels:\n    environment: production\nspec:\n  projectRef: workloads\n  applicationNamespace: argocd\n  source:\n    path: applications/missing\n",
    )
    .unwrap();
    nyl_render(
        &fixture,
        &[
            "--target",
            "production",
            "--defaults-only",
            "--input",
            "image=\"x\"",
            "--input",
            "database={\"host\": \"h\"}",
            "applications/workloads/api-local.yaml",
        ],
    )
    .success();
}

#[test]
fn test_render_group_flags_need_a_target() {
    let fixture = fixture();
    with_production_api_bindings(&fixture);
    nyl_render(&fixture, &["--defaults-only", "applications/workloads/api.yaml"])
        .failure()
        .stderr(predicate::str::contains(
            "choose among a target's bindings; pass --target",
        ));
}

#[test]
fn test_render_does_not_read_the_publication_branch_for_overridden_inputs() {
    let fixture = fixture();
    // The fixture's publication repository is unreachable.
    with_api_inputs(
        &fixture,
        "    workloads/api:\n      image: {$fromPublication: {path: state.json}}\n      database: {host: h}\n",
    );
    let output = nyl_render(
        &fixture,
        &[
            "--target",
            "production",
            "--input",
            "image=\"override\"",
            "applications/workloads/api.yaml",
        ],
    )
    .success();
    assert!(String::from_utf8_lossy(&output.get_output().stdout).contains("image: override"));
}

#[test]
fn test_render_requires_a_group_choice_for_a_release_outside_the_targets_groups() {
    let fixture = fixture();
    with_production_api_bindings(&fixture);
    fs::create_dir_all(fixture.path().join("scratch")).unwrap();
    fs::write(fixture.path().join("scratch/api.yaml"), API_RELEASE_WITH_INPUTS).unwrap();
    fs::write(
        fixture.path().join("scratch/extra.yaml"),
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: api-extra\n  namespace: api\n",
    )
    .unwrap();
    nyl_render(&fixture, &["--target", "production", "scratch/api.yaml"])
        .failure()
        .stderr(predicate::str::contains("--defaults-only"));
    // The group's bindings apply when it is named.
    let output = nyl_render(
        &fixture,
        &[
            "--target",
            "production",
            "--application-group",
            "workloads",
            "scratch/api.yaml",
        ],
    )
    .success();
    assert!(String::from_utf8_lossy(&output.get_output().stdout).contains("host: db.production.internal"));
    nyl_render(
        &fixture,
        &[
            "--target",
            "production",
            "--defaults-only",
            "--input",
            "image=\"x\"",
            "--input",
            "database={\"host\": \"h\"}",
            "scratch/api.yaml",
        ],
    )
    .success();
}

#[test]
fn release_inputs_render_from_values_files_and_defaults() {
    let fixture = fixture();
    fs::create_dir_all(fixture.path().join("environments")).unwrap();
    fs::write(
        fixture.path().join("environments/database.yaml"),
        "database:\n  host: db.production.internal\n",
    )
    .unwrap();
    with_api_inputs(
        &fixture,
        r#"    workloads/api:
      image: registry.example.com/api@sha256:4f0c
      database:
        $fromFile:
          path: environments/database.yaml
          pointer: /database
"#,
    );
    render_production(&fixture).success();

    let tree = read_tree(&fixture.path().join("deploy/production"));
    let manifests = tree
        .iter()
        .filter(|(path, _)| path.starts_with("workloads/api"))
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        manifests.contains("image: registry.example.com/api@sha256:4f0c"),
        "{manifests}"
    );
    assert!(manifests.contains("replicas: \"2\""), "{manifests}");
    assert!(manifests.contains("host: db.production.internal"), "{manifests}");
    assert!(manifests.contains("bindingsVisible: \"false\""), "{manifests}");
    assert!(manifests.contains("name: api-extra"), "{manifests}");
    assert_eq!(manifests.matches("registry.example.com/api@sha256:4f0c").count(), 2);

    let index: serde_json::Value = serde_json::from_slice(&tree[&PathBuf::from("_nyl/index.json")]).unwrap();
    let inputs = index["inputs"].as_object().unwrap();
    assert!(inputs.contains_key("environments/database.yaml"), "{inputs:?}");
    for input in ["image", "replicas", "database"] {
        let digest = inputs[&format!("@input/workloads/api/{input}")].as_str().unwrap();
        assert_eq!(digest.len(), 64);
    }
}

#[test]
fn release_input_changes_reach_rendered_output_through_the_cache() {
    let fixture = fixture();
    fs::write(fixture.path().join("database.json"), r#"{"host": "one"}"#).unwrap();
    with_api_inputs(
        &fixture,
        "    workloads/api:\n      image: a\n      database: {$fromFile: {path: database.json}}\n",
    );
    render_production(&fixture).success();
    fs::write(fixture.path().join("database.json"), r#"{"host": "two"}"#).unwrap();
    render_production(&fixture).success();
    let tree = read_tree(&fixture.path().join("deploy/production"));
    let rendered = tree
        .iter()
        .filter(|(path, _)| path.starts_with("workloads/api"))
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
        .collect::<String>();
    assert!(rendered.contains("host: two"), "{rendered}");
}

#[test]
fn release_input_problems_are_reported_together_before_rendering() {
    let fixture = fixture();
    with_api_inputs(
        &fixture,
        r#"    workloads/api:
      replicas: "3"
      unknown: 1
      database: {$fromUnit: {unit: database, output: facts}}
    workloads/missing:
      image: x
"#,
    );
    render_production(&fixture)
        .failure()
        .stderr(predicate::str::contains(
            "DeploymentTarget \"production\" has invalid Release inputs",
        ))
        .stderr(predicate::str::contains(
            "requires input \"image\" (Immutable image reference)",
        ))
        .stderr(predicate::str::contains("expected integer, got string"))
        .stderr(predicate::str::contains("does not declare"))
        .stderr(predicate::str::contains("$fromUnit needs orchestrated execution"))
        .stderr(predicate::str::contains("\"workloads/missing\" names no Release"));
    assert!(!fixture.path().join("deploy").exists());
}

#[test]
fn release_input_bindings_of_disabled_groups_are_ignored() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap();
    fs::write(group_path, format!("{group}  enabled: false\n")).unwrap();
    with_api_inputs(&fixture, "    workloads/api:\n      image: x\n");
    render_production(&fixture).success();
}

#[test]
fn publication_bindings_of_disabled_groups_never_read_the_branch() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap();
    fs::write(group_path, format!("{group}  enabled: false\n")).unwrap();
    // The fixture's publication repository is unreachable.
    with_api_inputs(
        &fixture,
        "    workloads/api:\n      image: {$fromPublication: {path: state.json}}\n",
    );
    render_production(&fixture).success();
}

#[test]
fn release_input_files_under_at_prefixed_directories_enter_the_index() {
    let fixture = fixture();
    fs::create_dir_all(fixture.path().join("@shared")).unwrap();
    fs::write(fixture.path().join("@shared/database.json"), r#"{"host": "db"}"#).unwrap();
    with_api_inputs(
        &fixture,
        "    workloads/api:\n      image: a\n      database: {$fromFile: {path: '@shared/database.json'}}\n",
    );
    render_production(&fixture).success();
    let tree = read_tree(&fixture.path().join("deploy/production"));
    let index: serde_json::Value = serde_json::from_slice(&tree[&PathBuf::from("_nyl/index.json")]).unwrap();
    assert!(
        index["inputs"]["@shared/database.json"].is_string(),
        "{}",
        index["inputs"]
    );
}

#[test]
fn release_input_files_must_be_visible_to_git() {
    let fixture = fixture();
    fs::write(fixture.path().join(".gitignore"), "local.json\n").unwrap();
    fs::write(fixture.path().join("local.json"), r#"{"host": "db"}"#).unwrap();
    with_api_inputs(
        &fixture,
        "    workloads/api:\n      image: a\n      database: {$fromFile: {path: local.json}}\n",
    );
    render_production(&fixture)
        .failure()
        .stderr(predicate::str::contains("names no Git-visible YAML or JSON file"));
}

#[test]
fn release_inputs_must_be_declared_literally() {
    let fixture = fixture();
    with_api_inputs(&fixture, "    workloads/api:\n      image: x\n");
    let release_path = fixture.path().join("applications/workloads/api.yaml");
    let release = fs::read_to_string(&release_path)
        .unwrap()
        .replace("      default: 2\n", "      default: '{{ values.replicas }}'\n");
    fs::write(release_path, release).unwrap();
    render_production(&fixture)
        .failure()
        .stderr(predicate::str::contains("must declare spec.inputs literally"));
}

#[test]
fn remote_application_groups_receive_resolved_inputs_only() {
    let fixture = fixture();
    fs::write(
        fixture.path().join("image.json"),
        r#"{"image": "registry.example.com/api@sha256:remote"}"#,
    )
    .unwrap();
    let remote = TempDir::new().unwrap();
    let repository = Repository::init(remote.path()).unwrap();
    fs::create_dir(remote.path().join("releases")).unwrap();
    fs::write(
        remote.path().join("releases/api.yaml"),
        r#"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: api
  namespace: api
spec:
  inputs:
    image: {type: string}
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: api
  namespace: api
data:
  image: '{{ inputs.image }}'
"#,
    )
    .unwrap();
    commit_all(&repository, "Remote release");
    let commit = repository.head().unwrap().target().unwrap().to_string();
    let url = reqwest::Url::from_directory_path(remote.path()).unwrap().to_string();
    let group = fixture.path().join("config/application-groups/workloads.yaml");
    fs::write(
        &group,
        format!(
            "{}\n  source:\n    repository: {{repoURL: '{url}'}}\n    revision: HEAD\n    commit: '{commit}'\n    path: releases\n",
            fs::read_to_string(&group).unwrap()
        ),
    )
    .unwrap();
    let target_path = fixture.path().join("config/targets/production.yaml");
    let target = fs::read_to_string(&target_path).unwrap();
    fs::write(
        target_path,
        format!("{target}  releaseInputs:\n    workloads/api:\n      image: {{$fromFile: {{path: image.json, pointer: /image}}}}\n"),
    )
    .unwrap();
    let cache = TempDir::new().unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .env("NYL_CACHE_DIR", cache.path())
        .timeout(std::time::Duration::from_secs(30))
        .args(["render-tree", "--target", "production", "--output-dir"])
        .arg(fixture.path().join("deploy"))
        .assert()
        .success();
    let tree = read_tree(&fixture.path().join("deploy/production"));
    let rendered = tree
        .iter()
        .filter(|(path, _)| path.starts_with("workloads/api"))
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
        .collect::<String>();
    assert!(
        rendered.contains("image: registry.example.com/api@sha256:remote"),
        "{rendered}"
    );
}

/// A local state repository with a history on branch `deploy/dev`.
struct StateRepository {
    directory: TempDir,
    repository: Repository,
}

impl StateRepository {
    fn new() -> Self {
        let directory = TempDir::new().unwrap();
        let repository = Repository::init(directory.path()).unwrap();
        Self { directory, repository }
    }

    fn url(&self) -> String {
        reqwest::Url::from_directory_path(self.directory.path())
            .unwrap()
            .to_string()
    }

    /// Commit `contents` at `path` on top of HEAD and point `branch` at it.
    fn commit(&self, path: &str, contents: &str, message: &str, branch: &str) -> String {
        let file = self.directory.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, contents).unwrap();
        commit_all(&self.repository, message);
        let commit = self.repository.head().unwrap().peel_to_commit().unwrap();
        self.repository.branch(branch, &commit, true).unwrap();
        commit.id().to_string()
    }
}

fn with_image_binding(fixture: &TempDir, bindings: &str) {
    fs::write(
        fixture.path().join("applications/workloads/api.yaml"),
        r#"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: api
  namespace: api
spec:
  inputs:
    image: {type: string}
    tag: {type: string, default: none}
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: api
  namespace: api
data:
  image: '{{ inputs.image }}'
  tag: '{{ inputs.tag }}'
"#,
    )
    .unwrap();
    let target_path = fixture.path().join("config/targets/production.yaml");
    let target = fs::read_to_string(&target_path).unwrap();
    fs::write(
        target_path,
        format!("{target}  releaseInputs:\n    workloads/api:\n{bindings}"),
    )
    .unwrap();
}

fn update_source_locks(fixture: &TempDir, cache: &TempDir, args: &[&str]) -> assert_cmd::assert::Assert {
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .env("NYL_CACHE_DIR", cache.path())
        .timeout(std::time::Duration::from_secs(60))
        .args(["update", "source-locks"])
        .args(args)
        .assert()
}

#[test]
fn test_render_tree_from_git_reads_the_locked_commit() {
    let fixture = fixture();
    let state = StateRepository::new();
    let first = state.commit(
        "dev/images.json",
        r#"{"api": "registry.example.com/api@sha256:one"}"#,
        "One",
        "deploy/dev",
    );
    state.commit(
        "dev/images.json",
        r#"{"api": "registry.example.com/api@sha256:two"}"#,
        "Two",
        "deploy/dev",
    );
    let url = state.url();
    with_image_binding(
        &fixture,
        &format!(
            "      image:\n        $fromGit:\n          repository: {{repoURL: '{url}'}}\n          revision: deploy/dev\n          commit: {first}\n          path: dev/images.json\n          pointer: /api\n"
        ),
    );
    let cache = TempDir::new().unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .env("NYL_CACHE_DIR", cache.path())
        .timeout(std::time::Duration::from_secs(60))
        .args(["render-tree", "--target", "production", "--output-dir"])
        .arg(fixture.path().join("deploy"))
        .assert()
        .success();
    let tree = read_tree(&fixture.path().join("deploy/production"));
    let rendered = tree
        .iter()
        .filter(|(path, _)| path.starts_with("workloads/api"))
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
        .collect::<String>();
    assert!(
        rendered.contains("image: registry.example.com/api@sha256:one"),
        "{rendered}"
    );
    let index: serde_json::Value = serde_json::from_slice(&tree[&PathBuf::from("_nyl/index.json")]).unwrap();
    assert!(
        index["inputs"]
            .as_object()
            .unwrap()
            .contains_key(&format!("@git/{url}@{first}/dev/images.json")),
        "{index}"
    );
}

#[test]
fn test_vendor_captures_from_git_locks_for_required_offline_renders() {
    let fixture = fixture();
    fs::write(fixture.path().join("nyl.toml"), "[vendor]\nmode='required'\n").unwrap();
    let state = StateRepository::new();
    let commit = state.commit(
        "dev/images.json",
        r#"{"api": "registry.example.com/api@sha256:vendored"}"#,
        "Images",
        "deploy/dev",
    );
    let url = state.url();
    with_image_binding(
        &fixture,
        &format!(
            "      image:\n        $fromGit:\n          repository: {{repoURL: '{url}'}}\n          revision: deploy/dev\n          commit: {commit}\n          path: dev/images.json\n          pointer: /api\n"
        ),
    );
    let nyl = |cache: &TempDir, args: &[&str]| {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .env("NYL_CACHE_DIR", cache.path())
            .timeout(std::time::Duration::from_secs(60))
            .args(args)
            .assert()
    };
    let output = fixture.path().join("deploy");
    let render = [
        "render-tree",
        "--target",
        "production",
        "--output-dir",
        output.to_str().unwrap(),
    ];

    // Required mode never reads a locked file from the network.
    nyl(&TempDir::new().unwrap(), &render)
        .failure()
        .stderr(predicate::str::contains(format!(
            ".$fromGit: Remote artifact {url}@{commit}#dev/images.json is not present in the required vendor lock; run 'nyl vendor'"
        )));
    nyl(&TempDir::new().unwrap(), &["vendor"]).success();
    let lock = fs::read_to_string(fixture.path().join("vendor/lock.yaml")).unwrap();
    assert!(lock.contains("kind: git-blob"), "{lock}");
    nyl(&TempDir::new().unwrap(), &["vendor", "--check"]).success();

    // With the repository gone and an empty cache, the snapshot alone renders.
    drop(state);
    nyl(&TempDir::new().unwrap(), &render).success();
    let rendered = read_tree(&output.join("production"))
        .into_iter()
        .filter(|(path, _)| path.starts_with("workloads/api"))
        .map(|(_, bytes)| String::from_utf8_lossy(&bytes).into_owned())
        .collect::<String>();
    assert!(
        rendered.contains("image: registry.example.com/api@sha256:vendored"),
        "{rendered}"
    );
}

#[test]
fn test_update_source_locks_moves_from_git_groups_and_keeps_other_revisions() {
    let fixture = fixture();
    let state = StateRepository::new();
    let first = state.commit(
        "dev/images.json",
        r#"{"api": "one", "tag": "one"}"#,
        "One",
        "deploy/dev",
    );
    state
        .repository
        .branch(
            "pinned",
            &state
                .repository
                .find_commit(git2::Oid::from_str(&first).unwrap())
                .unwrap(),
            true,
        )
        .unwrap();
    let second = state.commit(
        "dev/images.json",
        r#"{"api": "two", "tag": "two"}"#,
        "Two",
        "deploy/dev",
    );
    let url = state.url();
    with_image_binding(
        &fixture,
        &format!(
            "      image:\n        $fromGit:\n          repository: {{repoURL: '{url}'}}\n          revision: deploy/dev\n          commit: {first}\n          path: dev/images.json\n          pointer: /api\n      tag:\n        $fromGit:\n          repository: {{repoURL: '{url}'}}\n          revision: pinned\n          commit: {first}\n          path: dev/images.json\n          pointer: /tag\n"
        ),
    );
    let cache = TempDir::new().unwrap();
    update_source_locks(&fixture, &cache, &["--target", "production", "--check"])
        .failure()
        .stdout(predicate::str::contains(format!("resolves to {second}")));

    update_source_locks(&fixture, &cache, &["--target", "production"]).success();
    let target = fs::read_to_string(fixture.path().join("config/targets/production.yaml")).unwrap();
    assert!(
        target.contains(&format!("revision: deploy/dev\n          commit: {second}")),
        "{target}"
    );
    assert!(
        target.contains(&format!("revision: pinned\n          commit: {first}")),
        "{target}"
    );

    update_source_locks(&fixture, &cache, &["--target", "production", "--check"]).success();
}

#[test]
fn test_update_source_locks_moves_publication_prefix_locks_to_the_branch_head() {
    let fixture = fixture();
    let state = StateRepository::new();
    state.commit(
        "dev/state/images.json",
        r#"{"api": "published"}"#,
        "Publish\n\nNyl-Deployment-Target: dev\n",
        "deploy/dev",
    );
    let head = state.commit(
        "dev/state/images.json",
        r#"{"api": "unpublished"}"#,
        "Write back",
        "deploy/dev",
    );
    let url = state.url();
    fs::write(
        fixture.path().join("config/targets/dev.yaml"),
        format!(
            "apiVersion: k8s.gitops.nyl/v1\nkind: DeploymentTarget\nmetadata:\n  name: dev\nspec:\n  reconciler: {{argocd: {{}}}}\n  clusterRef:\n    name: prod-eu-1\n  applicationGroupSelector:\n    matchLabels:\n      environment: dev\n  publication:\n    repository: {{repoURL: '{url}'}}\n    revision: deploy/dev\n    pathPrefix: dev\n"
        ),
    )
    .unwrap();
    let zero = "0".repeat(40);
    with_image_binding(
        &fixture,
        &format!(
            "      image:\n        $fromGit:\n          repository: {{repoURL: '{url}'}}\n          revision: deploy/dev\n          commit: '{zero}'\n          path: dev/state/images.json\n          pointer: /api\n      tag:\n        $fromGit:\n          repository: {{repoURL: '{url}'}}\n          revision: deploy/dev\n          commit: \"{zero}\"\n          path: shared/tag.json\n"
        ),
    );
    let cache = TempDir::new().unwrap();
    update_source_locks(&fixture, &cache, &["--target", "production"]).success();
    let target = fs::read_to_string(fixture.path().join("config/targets/production.yaml")).unwrap();
    // Choosing what another target runs is promotion's job: a lock on a file
    // in dev's publication prefix follows the branch head like any lock.
    assert_eq!(target.matches(&head).count(), 2, "{target}");
}

#[test]
fn test_render_tree_from_git_repository_ref_records_the_repository_from_a_subdirectory() {
    let fixture = fixture();
    let state = StateRepository::new();
    let commit = state.commit("images.json", r#"{"api": "one"}"#, "One", "main");
    fs::write(
        fixture.path().join("config/repositories/state.yaml"),
        format!(
            "apiVersion: gitops.nyl/v1\nkind: GitRepository\nmetadata:\n  name: state\nspec:\n  repoURL: '{}'\n",
            state.url()
        ),
    )
    .unwrap();
    with_image_binding(
        &fixture,
        &format!(
            "      image:\n        $fromGit:\n          repositoryRef: {{name: state}}\n          revision: main\n          commit: {commit}\n          path: images.json\n          pointer: /api\n"
        ),
    );
    let cache = TempDir::new().unwrap();
    // The GitRepository resource path is project-relative; the render cache
    // must read it from the project, not from the working directory.
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path().join("applications"))
        .env("NYL_CACHE_DIR", cache.path())
        .timeout(std::time::Duration::from_secs(60))
        .args(["render-tree", "--target", "production", "--output-dir"])
        .arg(fixture.path().join("deploy"))
        .assert()
        .success();
    let tree = read_tree(&fixture.path().join("deploy/production"));
    let rendered = tree
        .iter()
        .filter(|(path, _)| path.starts_with("workloads/api"))
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
        .collect::<String>();
    assert!(rendered.contains("image: one"), "{rendered}");
}

#[test]
fn test_render_tree_from_git_reports_an_unavailable_locked_commit() {
    let fixture = fixture();
    let state = StateRepository::new();
    state.commit("images.json", r#"{"api": "one"}"#, "One", "main");
    let url = state.url();
    let missing = "f".repeat(40);
    with_image_binding(
        &fixture,
        &format!(
            "      image:\n        $fromGit:\n          repository: {{repoURL: '{url}'}}\n          revision: main\n          commit: {missing}\n          path: images.json\n          pointer: /api\n"
        ),
    );
    let cache = TempDir::new().unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .env("NYL_CACHE_DIR", cache.path())
        .timeout(std::time::Duration::from_secs(60))
        .args(["render-tree", "--target", "production", "--check", "--output-dir"])
        .arg(fixture.path().join("deploy"))
        .assert()
        .failure()
        .stderr(predicate::str::contains(format!("at locked commit {missing}")))
        .stderr(predicate::str::contains("must already be in the local Git cache"));
}

#[test]
fn test_validate_rejects_application_name_templates_without_an_expression() {
    let fixture = fixture();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap().replace(
        "  projectRef: workloads\n",
        "  projectRef: workloads\n  applicationNameTemplate: '{% raw %}{{ release.metadata.name }}{% endraw %}'\n",
    );
    fs::write(group_path, group).unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["render-tree", "--target", "production", "--check", "--output-dir"])
        .arg(fixture.path().join("deploy"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("must contain at least one ${ … } expression"));
}

#[test]
fn test_update_source_locks_filtered_updates_agree_with_unfiltered_checks() {
    let fixture = fixture();
    let state = StateRepository::new();
    state.commit(
        "dev/state/images.json",
        r#"{"api": "published"}"#,
        "Publish\n\nNyl-Deployment-Target: dev\n",
        "deploy/dev",
    );
    let head = state.commit("releases/placeholder.txt", "x", "Write back", "deploy/dev");
    let url = state.url();
    let zero = "0".repeat(40);
    fs::write(
        fixture.path().join("config/targets/dev.yaml"),
        format!(
            "apiVersion: k8s.gitops.nyl/v1\nkind: DeploymentTarget\nmetadata:\n  name: dev\nspec:\n  reconciler: {{argocd: {{}}}}\n  clusterRef:\n    name: prod-eu-1\n  applicationGroupSelector:\n    matchLabels:\n      environment: dev\n  publication:\n    repository: {{repoURL: '{url}'}}\n    revision: deploy/dev\n    pathPrefix: dev\n"
        ),
    )
    .unwrap();
    fs::write(
        fixture.path().join("config/application-groups/workloads.yaml"),
        format!(
            "apiVersion: k8s.gitops.nyl/v1\nkind: ApplicationGroup\nmetadata:\n  name: workloads\n  labels:\n    environment: production\nspec:\n  projectRef: workloads\n  applicationNamespace: argocd\n  source:\n    repository: {{repoURL: '{url}'}}\n    revision: deploy/dev\n    commit: '{zero}'\n    path: releases\n"
        ),
    )
    .unwrap();
    with_image_binding(
        &fixture,
        &format!(
            "      image:\n        $fromGit:\n          repository: {{repoURL: '{url}'}}\n          revision: deploy/dev\n          commit: '{zero}'\n          path: dev/state/images.json\n          pointer: /api\n"
        ),
    );
    let cache = TempDir::new().unwrap();

    // The filter decides only which locks move; every lock moves to the head.
    update_source_locks(&fixture, &cache, &["workloads"]).success();
    let group = fs::read_to_string(fixture.path().join("config/application-groups/workloads.yaml")).unwrap();
    assert!(group.contains(&head), "{group}");
    let target = fs::read_to_string(fixture.path().join("config/targets/production.yaml")).unwrap();
    assert!(target.contains(&format!("commit: '{zero}'")), "{target}");

    update_source_locks(&fixture, &cache, &["--target", "production"]).success();
    let target = fs::read_to_string(fixture.path().join("config/targets/production.yaml")).unwrap();
    assert!(target.contains(&format!("commit: '{head}'")), "{target}");
    update_source_locks(&fixture, &cache, &["--check"]).success();
}

/// Commit `contents` at `path` on the publication branch `deploy/production`
/// through the seed clone and push it, as a tool outside Nyl would.
fn push_publication_state(seed: &TempDir, path: &str, contents: &str) -> git2::Oid {
    push_publication_change(seed, path, Some(contents))
}

/// Commit `contents` at `path`, or its deletion, on `deploy/production`.
fn push_publication_change(seed: &TempDir, path: &str, contents: Option<&str>) -> git2::Oid {
    let repository = Repository::open(seed.path()).unwrap();
    let branch = "deploy/production";
    let remote_branch = repository
        .find_remote("origin")
        .unwrap()
        .fetch(
            &[format!("+refs/heads/{branch}:refs/remotes/origin/{branch}")],
            None,
            None,
        )
        .ok()
        .and_then(|()| repository.find_reference(&format!("refs/remotes/origin/{branch}")).ok())
        .and_then(|reference| reference.peel_to_commit().ok());
    let base = remote_branch.unwrap_or_else(|| {
        repository
            .find_reference("refs/heads/main")
            .unwrap()
            .peel_to_commit()
            .unwrap()
    });
    // Detach first: the branch may be checked out from an earlier push.
    repository.set_head_detached(base.id()).unwrap();
    repository.branch(branch, &base, true).unwrap();
    repository.set_head(&format!("refs/heads/{branch}")).unwrap();
    repository
        .checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
        .unwrap();
    let file = seed.path().join(path);
    if let Some(contents) = contents {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, contents).unwrap();
    } else {
        fs::remove_file(file).unwrap();
    }
    commit_all(&repository, "Write state");
    repository
        .find_remote("origin")
        .unwrap()
        .push(&[format!("+refs/heads/{branch}:refs/heads/{branch}")], None)
        .unwrap();
    let head = repository.head().unwrap().peel_to_commit().unwrap().id();
    head
}

/// Bind the `api` Release's `image` input from publication state and commit
/// the source change.
fn with_publication_binding(fixture: &TempDir, binding: &str) {
    with_image_binding(fixture, &format!("      image:\n        $fromPublication:\n{binding}"));
    commit_all(&Repository::open(fixture.path()).unwrap(), "Bind publication state");
}

fn publish_production(fixture: &TempDir) -> assert_cmd::assert::Assert {
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["publish-tree", "--target", "production"])
        .assert()
}

fn published_api_manifests(destination: &TempDir) -> String {
    let repository = Repository::open_bare(destination.path()).unwrap();
    let commit = published_commit(&repository, "deploy/production");
    let tree = commit.tree().unwrap();
    let mut rendered = String::new();
    tree.walk(git2::TreeWalkMode::PreOrder, |root, entry| {
        if root.starts_with("production/workloads/api") && entry.kind() == Some(git2::ObjectType::Blob) {
            rendered.push_str(&String::from_utf8_lossy(
                repository.find_blob(entry.id()).unwrap().content(),
            ));
        }
        git2::TreeWalkResult::Ok
    })
    .unwrap();
    rendered
}

/// One target renders from every non-orchestrated binding kind through both
/// tree commands, and publishes the carried state with the manifests rendered
/// from it in one commit on top of the committed state.
#[test]
fn test_tree_commands_render_every_non_orchestrated_input_kind() {
    let (fixture, destination, seed, _) = publication_fixture();
    let cache = TempDir::new().unwrap();
    let locked = StateRepository::new();
    let commit = locked.commit("sizing.json", r#"{"web": {"tier": "large"}}"#, "Sizing", "main");
    push_publication_state(
        &seed,
        "production/state/committed.json",
        r#"{"api": "committed-value"}"#,
    );
    fs::write(
        fixture.path().join("applications/workloads/api.yaml"),
        r#"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: api
  namespace: api
spec:
  inputs:
    static: {type: string}
    file: {type: string}
    locked: {type: string}
    committed: {type: string}
    carried: {type: string}
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: api
  namespace: api
data:
  static: '{{ inputs.static }}'
  file: '{{ inputs.file }}'
  locked: '{{ inputs.locked }}'
  committed: '{{ inputs.committed }}'
  carried: '{{ inputs.carried }}'
"#,
    )
    .unwrap();
    let target_path = fixture.path().join("config/targets/production.yaml");
    let target = fs::read_to_string(&target_path).unwrap();
    fs::write(
        &target_path,
        format!(
            "{target}  releaseInputs:\n    workloads/api:\n      static: static-value\n      file:\n        $fromFile:\n          path: config/values/file.json\n          pointer: /api\n      locked:\n        $fromGit:\n          repository: {{repoURL: '{}'}}\n          revision: main\n          commit: '{commit}'\n          path: sizing.json\n          pointer: /web/tier\n      committed:\n        $fromPublication:\n          path: state/committed.json\n          pointer: /api\n      carried:\n        $fromPublication:\n          path: state/carried.json\n          pointer: /api\n          carryFileFromWorktree: build/carried.json\n",
            locked.url()
        ),
    )
    .unwrap();
    fs::create_dir_all(fixture.path().join("config/values")).unwrap();
    fs::write(
        fixture.path().join("config/values/file.json"),
        r#"{"api": "file-value"}"#,
    )
    .unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Bind every input kind");
    let nyl = |args: &[&str]| {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .env("NYL_CACHE_DIR", cache.path())
            .timeout(std::time::Duration::from_secs(60))
            .args(args)
            .assert()
    };
    let output_dir = fixture.path().join("deploy");
    fs::create_dir_all(fixture.path().join("build")).unwrap();
    fs::write(fixture.path().join("build/carried.json"), r#"{"api": "carried-value"}"#).unwrap();

    let expected = [
        "static: static-value",
        "file: file-value",
        "locked: large",
        "committed: committed-value",
        "carried: carried-value",
    ];
    nyl(&[
        "render-tree",
        "--target",
        "production",
        "--output-dir",
        output_dir.to_str().unwrap(),
    ])
    .success();
    let rendered = read_tree(&fixture.path().join("deploy/production"))
        .into_iter()
        .filter(|(path, _)| path.starts_with("workloads/api"))
        .map(|(_, bytes)| String::from_utf8_lossy(&bytes).into_owned())
        .collect::<String>();
    for line in expected {
        assert!(rendered.contains(line), "{line} missing from:\n{rendered}");
    }

    let base = published_commit(&Repository::open_bare(destination.path()).unwrap(), "deploy/production").id();
    nyl(&["publish-tree", "--target", "production"]).success();
    let published = published_api_manifests(&destination);
    for line in expected {
        assert!(published.contains(line), "{line} missing from:\n{published}");
    }
    let repository = Repository::open_bare(destination.path()).unwrap();
    let head = published_commit(&repository, "deploy/production");
    // One commit on the base holds the manifests, the carried state rendered
    // into them, and the committed state it left in place.
    assert_eq!(head.parent_id(0).unwrap(), base);
    assert_eq!(
        published_file(&repository, &head, "production/state/committed.json"),
        br#"{"api": "committed-value"}"#
    );
    assert_eq!(
        published_file(&repository, &head, "production/state/carried.json"),
        br#"{"api": "carried-value"}"#
    );
    let index: serde_json::Value =
        serde_json::from_slice(&published_file(&repository, &head, "production/_nyl/index.json")).unwrap();
    for key in [
        "@input/workloads/api/static",
        "@input/workloads/api/file",
        "@input/workloads/api/locked",
        "@publication/state/committed.json",
        "@carried/state/carried.json",
    ] {
        assert!(index["inputs"].get(key).is_some(), "{key} missing from {index}");
    }
}

/// Output of a project without Release inputs. Release inputs must not change
/// it: the fixture first held the output of the release before them, and now
/// holds today's layout of the same bytes. Only `sourceCommit` in the index
/// varies per run. Regenerate deliberately with `render-tree --target
/// production` on this fixture when an intended change alters it.
#[test]
fn test_render_tree_without_inputs_keeps_its_output() {
    let fixture = fixture();
    render_production(&fixture).success();
    let mut rendered = read_tree(&fixture.path().join("deploy/production"));
    let index = rendered.get_mut(&PathBuf::from("_nyl/index.json")).unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(index).unwrap();
    value["sourceCommit"] = serde_json::Value::Null;
    *index = serde_json::to_vec_pretty(&value).unwrap();
    let golden =
        read_tree(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/render-tree-without-inputs"));
    assert_eq!(
        rendered.keys().collect::<Vec<_>>(),
        golden.keys().collect::<Vec<_>>(),
        "rendered file set changed"
    );
    for (path, bytes) in &golden {
        assert_eq!(
            String::from_utf8_lossy(&rendered[path]),
            String::from_utf8_lossy(bytes),
            "{} changed",
            path.display()
        );
    }
}

/// A state push that lands while `publish-tree` renders makes publication
/// fail instead of publishing manifests rendered from older state. A fake
/// `helm` on the command's PATH pushes the state during `helm template`.
#[cfg(unix)]
#[test]
fn test_publish_tree_fails_when_state_is_pushed_while_rendering() {
    use std::os::unix::fs::PermissionsExt;

    let (fixture, destination, seed, _) = publication_fixture();
    push_publication_state(
        &seed,
        "production/state/images.json",
        r#"{"api": "read-before-render"}"#,
    );
    with_publication_binding(&fixture, "          path: state/images.json\n          pointer: /api\n");
    let release = fixture.path().join("applications/workloads/api.yaml");
    let bundle = fs::read_to_string(&release).unwrap();
    fs::write(
        &release,
        format!("{bundle}---\napiVersion: k8s.nyl/v1\nkind: HelmChart\nmetadata:\n  name: chart\n  namespace: api\nspec:\n  chart:\n    name: ./charts/chart\n"),
    )
    .unwrap();
    fs::create_dir_all(fixture.path().join("charts/chart/templates")).unwrap();
    fs::write(
        fixture.path().join("charts/chart/Chart.yaml"),
        "apiVersion: v2\nname: chart\nversion: 0.1.0\n",
    )
    .unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Render a chart");

    let bin = TempDir::new().unwrap();
    let helm = bin.path().join("helm");
    fs::write(
        &helm,
        format!(
            "#!/bin/sh\nset -e\ncase \"$1\" in\n  version) echo v3.15.0 ;;\n  template)\n    cd '{seed}'\n    git checkout -q deploy/production\n    git pull -q origin deploy/production\n    echo '{{\"api\": \"pushed-while-rendering\"}}' > production/state/images.json\n    git -c user.name=ci -c user.email=ci@example.invalid commit -qam 'Concurrent state' >&2\n    git push -q origin deploy/production >&2\n    printf 'apiVersion: v1\\nkind: ConfigMap\\nmetadata:\\n  name: from-chart\\n  namespace: api\\n' ;;\nesac\n",
            seed = seed.path().display()
        ),
    )
    .unwrap();
    fs::set_permissions(&helm, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.path().display(), std::env::var("PATH").unwrap_or_default());

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .env("PATH", path)
        .timeout(std::time::Duration::from_secs(60))
        .args(["publish-tree", "--target", "production"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("another writer pushed while rendering"));
    // The branch holds the concurrent state and no publication built on it.
    let repository = Repository::open_bare(destination.path()).unwrap();
    let head = published_commit(&repository, "deploy/production");
    assert_eq!(head.summary().unwrap(), Some("Concurrent state"));
    assert!(head
        .tree()
        .unwrap()
        .get_path(std::path::Path::new("production/_nyl/index.json"))
        .is_err());
}

#[test]
fn test_vendor_check_reads_cached_publication_state_offline() {
    let (fixture, destination, seed, _) = publication_fixture();
    push_publication_state(
        &seed,
        "production/state/images.json",
        r#"{"api": "registry.example.com/api@sha256:state"}"#,
    );
    with_publication_binding(&fixture, "          path: state/images.json\n          pointer: /api\n");
    fs::write(fixture.path().join("nyl.toml"), "[vendor]\nmode='required'\n").unwrap();
    let nyl = |cache: &TempDir, args: &[&str]| {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .env("NYL_CACHE_DIR", cache.path())
            .timeout(std::time::Duration::from_secs(60))
            .args(args)
            .assert()
    };
    let cache = TempDir::new().unwrap();
    nyl(&cache, &["vendor"]).success();
    // Nothing from the publication branch enters the snapshot.
    let lock = fs::read_to_string(fixture.path().join("vendor/lock.yaml")).unwrap();
    assert!(!lock.contains("images.json"), "{lock}");

    // Offline, the check renders the cached state the next render reads.
    fs::remove_dir_all(destination.path()).unwrap();
    nyl(&cache, &["vendor", "--check"])
        .success()
        .stderr(predicate::str::contains("(cached head; the refresh failed)"));
    // With no cached copy either, the bootstrap rule applies and names why.
    nyl(&TempDir::new().unwrap(), &["vendor", "--check"])
        .failure()
        .stderr(predicate::str::contains("state file state/images.json is unavailable"));
}

#[test]
fn test_render_offline_reads_publication_state_at_the_cached_head() {
    let (fixture, destination, seed, _) = publication_fixture();
    push_publication_state(
        &seed,
        "production/state/images.json",
        r#"{"api": "registry.example.com/api@sha256:cached"}"#,
    );
    with_publication_binding(&fixture, "          path: state/images.json\n          pointer: /api\n");
    let cache = TempDir::new().unwrap();
    let render = |offline: bool| {
        let mut command = Command::cargo_bin("nyl").unwrap();
        command
            .current_dir(fixture.path())
            .env("NYL_CACHE_DIR", cache.path())
            .args(["render", "--target", "production"]);
        if offline {
            command.arg("--offline");
        }
        command.arg("applications/workloads/api.yaml").assert()
    };
    render(false).success();
    fs::remove_dir_all(destination.path()).unwrap();
    let output = render(true)
        .success()
        .stderr(predicate::str::contains("(cached head, --offline)"));
    assert!(String::from_utf8_lossy(&output.get_output().stdout).contains("registry.example.com/api@sha256:cached"));
}

#[test]
fn test_validate_reads_cached_publication_state_offline() {
    let (fixture, destination, seed, _) = publication_fixture();
    push_publication_state(
        &seed,
        "production/state/images.json",
        r#"{"api": "registry.example.com/api@sha256:state"}"#,
    );
    with_publication_binding(&fixture, "          path: state/images.json\n          pointer: /api\n");
    let validate = |cache: &TempDir| {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .env("NYL_CACHE_DIR", cache.path())
            .timeout(std::time::Duration::from_secs(60))
            .arg("validate")
            .assert()
    };
    let cache = TempDir::new().unwrap();
    validate(&cache).success();

    // Offline, validation falls back to the cached branch head.
    fs::remove_dir_all(destination.path()).unwrap();
    validate(&cache)
        .success()
        .stdout(predicate::str::contains("GitOps configuration is valid"));
}

#[test]
fn test_publish_tree_renders_committed_publication_state_at_the_base_commit() {
    let (fixture, destination, seed, _) = publication_fixture();
    push_publication_state(
        &seed,
        "production/state/images.json",
        r#"{"api": "registry.example.com/api@sha256:committed"}"#,
    );
    with_publication_binding(&fixture, "          path: state/images.json\n          pointer: /api\n");

    publish_production(&fixture)
        .success()
        .stdout(predicate::str::contains("Published deployment target production"));
    assert!(published_api_manifests(&destination).contains("image: registry.example.com/api@sha256:committed"));
    let repository = Repository::open_bare(destination.path()).unwrap();
    let commit = published_commit(&repository, "deploy/production");
    let index: serde_json::Value =
        serde_json::from_slice(&published_file(&repository, &commit, "production/_nyl/index.json")).unwrap();
    // The committed state file stays in the tree, unowned, and its digest is provenance.
    assert!(published_file(&repository, &commit, "production/state/images.json").starts_with(b"{"));
    assert!(index["files"].get("state/images.json").is_none(), "{index}");
    assert!(
        index["inputs"].get("@publication/state/images.json").is_some(),
        "{index}"
    );

    publish_production(&fixture)
        .success()
        .stdout(predicate::str::contains("is already published"));
}

#[test]
fn test_diff_tree_accepts_an_unindexed_prefix_only_with_declared_state() {
    let (fixture, _destination, seed, _) = publication_fixture();
    push_publication_state(
        &seed,
        "production/state/images.json",
        r#"{"api": "registry.example.com/api@sha256:committed"}"#,
    );
    with_publication_binding(&fixture, "          path: state/images.json\n          pointer: /api\n");
    let diff = || {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .args([
                "diff-tree",
                "--target",
                "production",
                "--against",
                "published",
                "--color",
                "never",
            ])
            .assert()
    };
    // Before the first publication the prefix holds only declared state.
    diff()
        .success()
        .stdout(predicate::str::contains("production/workloads/api"));

    // A file no binding declares means the prefix belongs to something else.
    push_publication_state(&seed, "production/hand-written.yaml", "kind: ConfigMap\n");
    diff()
        .failure()
        .stderr(predicate::str::contains("has no ownership index"))
        .stderr(predicate::str::contains("- hand-written.yaml"));
}

#[test]
fn test_diff_tree_source_baseline_reads_its_own_publication_after_a_move() {
    let (fixture, _destination, seed, _) = publication_fixture();
    push_publication_state(
        &seed,
        "production/state/images.json",
        r#"{"api": "registry.example.com/api@sha256:before"}"#,
    );
    push_publication_state(
        &seed,
        "moved/state/images.json",
        r#"{"api": "registry.example.com/api@sha256:after"}"#,
    );
    with_publication_binding(&fixture, "          path: state/images.json\n          pointer: /api\n");
    let baseline = Repository::open(fixture.path())
        .unwrap()
        .head()
        .unwrap()
        .peel_to_commit()
        .unwrap()
        .id()
        .to_string();
    let target = fixture.path().join("config/targets/production.yaml");
    let moved = fs::read_to_string(&target)
        .unwrap()
        .replace("pathPrefix: production", "pathPrefix: moved");
    fs::write(&target, moved).unwrap();

    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(60))
        .args([
            "diff-tree",
            "--target",
            "production",
            "--against",
            "source",
            "--source-ref",
            &baseline,
            "--source-repository",
            fixture.path().to_str().unwrap(),
            "--progress",
            "off",
            "--color",
            "never",
        ])
        .assert()
        .success()
        // Each side reads the state of the prefix it publishes to.
        .stdout(predicate::str::contains(
            "-  image: registry.example.com/api@sha256:before",
        ))
        .stdout(predicate::str::contains(
            "+  image: registry.example.com/api@sha256:after",
        ))
        .stderr(predicate::str::contains("WARNING (publication_moved)"))
        .stderr(predicate::str::contains("workflow/move-publication/"));
}

#[test]
fn test_publish_tree_carries_state_through_a_dirty_worktree_check() {
    let (fixture, destination, _seed, _) = publication_fixture();
    with_publication_binding(
        &fixture,
        "          path: state/images.json\n          pointer: /api\n          carryFileFromWorktree: build/images.json\n",
    );
    fs::create_dir_all(fixture.path().join("build")).unwrap();
    let carried = r#"{"api": "registry.example.com/api@sha256:carried"}"#;
    fs::write(fixture.path().join("build/images.json"), carried).unwrap();
    // An unrelated local change makes the worktree dirty, so publish-tree
    // verifies against a clean render of HEAD, which must see the carry file.
    fs::write(fixture.path().join("untracked-note.txt"), "local note\n").unwrap();

    publish_production(&fixture).success();
    assert!(published_api_manifests(&destination).contains("image: registry.example.com/api@sha256:carried"));
    let repository = Repository::open_bare(destination.path()).unwrap();
    let commit = published_commit(&repository, "deploy/production");
    assert_eq!(
        published_file(&repository, &commit, "production/state/images.json"),
        carried.as_bytes()
    );
    let index: serde_json::Value =
        serde_json::from_slice(&published_file(&repository, &commit, "production/_nyl/index.json")).unwrap();
    assert!(index["files"].get("state/images.json").is_some(), "{index}");
    assert!(index["inputs"].get("@carried/state/images.json").is_some(), "{index}");
    assert_eq!(index["dirty"], false);
}

#[test]
fn test_publish_tree_adopts_an_existing_state_file_when_carry_is_declared() {
    let (fixture, destination, seed, _) = publication_fixture();
    let existing = r#"{"api": "registry.example.com/api@sha256:existing"}"#;
    push_publication_state(&seed, "production/state/images.json", existing);
    with_publication_binding(
        &fixture,
        "          path: state/images.json\n          pointer: /api\n          carryFileFromWorktree: build/images.json\n",
    );

    // No carry file: the base copy is written back and becomes owned.
    publish_production(&fixture).success();
    let repository = Repository::open_bare(destination.path()).unwrap();
    let commit = published_commit(&repository, "deploy/production");
    assert_eq!(
        published_file(&repository, &commit, "production/state/images.json"),
        existing.as_bytes()
    );
    let index: serde_json::Value =
        serde_json::from_slice(&published_file(&repository, &commit, "production/_nyl/index.json")).unwrap();
    assert!(index["files"].get("state/images.json").is_some(), "{index}");
    assert!(published_api_manifests(&destination).contains("image: registry.example.com/api@sha256:existing"));
}

#[test]
fn test_publish_tree_keeps_state_committed_after_carry_is_dropped() {
    let (fixture, destination, _seed, _) = publication_fixture();
    with_publication_binding(
        &fixture,
        "          path: state/images.json\n          pointer: /api\n          carryFileFromWorktree: build/images.json\n",
    );
    fs::create_dir_all(fixture.path().join("build")).unwrap();
    let carried = r#"{"api": "registry.example.com/api@sha256:carried"}"#;
    fs::write(fixture.path().join("build/images.json"), carried).unwrap();
    publish_production(&fixture).success();

    // Without carry the file is committed state that other tools maintain:
    // the target renders from it and releases ownership instead of deleting it.
    fs::remove_file(fixture.path().join("build/images.json")).unwrap();
    let target_path = fixture.path().join("config/targets/production.yaml");
    let target = fs::read_to_string(&target_path).unwrap();
    fs::write(
        &target_path,
        target.replace("          carryFileFromWorktree: build/images.json\n", ""),
    )
    .unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Stop carrying state");
    publish_production(&fixture).success();
    let repository = Repository::open_bare(destination.path()).unwrap();
    let commit = published_commit(&repository, "deploy/production");
    assert_eq!(
        published_file(&repository, &commit, "production/state/images.json"),
        carried.as_bytes()
    );
    let index: serde_json::Value =
        serde_json::from_slice(&published_file(&repository, &commit, "production/_nyl/index.json")).unwrap();
    assert!(index["files"].get("state/images.json").is_none(), "{index}");
    assert!(published_api_manifests(&destination).contains("image: registry.example.com/api@sha256:carried"));
}

#[test]
fn test_publish_tree_republishes_owned_files_under_line_ending_conversion() {
    let (fixture, destination, _seed, _) = publication_fixture();
    // A user Git config that converts line endings on checkout, as on Windows.
    let home = TempDir::new().unwrap();
    fs::write(home.path().join(".gitconfig"), "[core]\n\tautocrlf = true\n").unwrap();
    let publish = || {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .args(["publish-tree", "--target", "production"])
            .assert()
    };
    with_image_binding(&fixture, "      image: registry.example.com/api@sha256:first\n");
    commit_all(&Repository::open(fixture.path()).unwrap(), "First image");
    publish().success();

    // Republishing reconciles over the owned files the clone checked out.
    let target = fixture.path().join("config/targets/production.yaml");
    let changed = fs::read_to_string(&target)
        .unwrap()
        .replace("sha256:first", "sha256:second");
    fs::write(&target, changed).unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Second image");
    publish().success();
    assert!(published_api_manifests(&destination).contains("image: registry.example.com/api@sha256:second"));
}

#[test]
fn test_publish_tree_deletes_carried_state_when_the_binding_is_removed() {
    let (fixture, destination, _seed, _) = publication_fixture();
    with_publication_binding(
        &fixture,
        "          path: state/images.json\n          pointer: /api\n          carryFileFromWorktree: build/images.json\n",
    );
    fs::create_dir_all(fixture.path().join("build")).unwrap();
    fs::write(
        fixture.path().join("build/images.json"),
        r#"{"api": "registry.example.com/api@sha256:carried"}"#,
    )
    .unwrap();
    publish_production(&fixture).success();

    // No binding names the path any more, so the target stops producing it.
    with_image_binding(&fixture, "      image: registry.example.com/api@sha256:fixed\n");
    let target_path = fixture.path().join("config/targets/production.yaml");
    let target = fs::read_to_string(&target_path).unwrap();
    let (before, after) = target.split_once("  releaseInputs:\n").unwrap();
    let (_, replacement) = after.split_once("  releaseInputs:\n").unwrap();
    fs::write(&target_path, format!("{before}  releaseInputs:\n{replacement}")).unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Drop publication binding");
    publish_production(&fixture).success();

    let repository = Repository::open_bare(destination.path()).unwrap();
    let commit = published_commit(&repository, "deploy/production");
    assert!(commit
        .tree()
        .unwrap()
        .get_path(std::path::Path::new("production/state/images.json"))
        .is_err());
    assert!(published_api_manifests(&destination).contains("image: registry.example.com/api@sha256:fixed"));
}

#[test]
fn test_publish_tree_keeps_carried_state_while_its_group_is_disabled() {
    let (fixture, destination, _seed, _) = publication_fixture();
    // The project cache holds Git worktrees once the branch exists.
    fs::write(fixture.path().join(".gitignore"), ".nyl/\n").unwrap();
    with_publication_binding(
        &fixture,
        "          path: state/images.json\n          pointer: /api\n          carryFileFromWorktree: build/images.json\n",
    );
    fs::create_dir_all(fixture.path().join("build")).unwrap();
    let carried = r#"{"api": "registry.example.com/api@sha256:carried"}"#;
    fs::write(fixture.path().join("build/images.json"), carried).unwrap();
    publish_production(&fixture).success();
    fs::remove_file(fixture.path().join("build/images.json")).unwrap();

    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let group = fs::read_to_string(&group_path).unwrap();
    fs::write(&group_path, format!("{group}  enabled: false\n")).unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Disable workloads");
    // Disabling the sole group also retires its project; this test exercises state retention with that risk explicitly accepted.
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "publish-tree",
            "--target",
            "production",
            "--ignore-project-scope-contraction",
        ])
        .assert()
        .success();
    let repository = Repository::open_bare(destination.path()).unwrap();
    let commit = published_commit(&repository, "deploy/production");
    assert_eq!(
        published_file(&repository, &commit, "production/state/images.json"),
        carried.as_bytes()
    );

    // Re-enabled, the carried binding adopts the kept file and renders from it.
    fs::write(&group_path, group).unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Enable workloads");
    publish_production(&fixture).success();
    assert!(published_api_manifests(&destination).contains("image: registry.example.com/api@sha256:carried"));
    let commit = published_commit(&repository, "deploy/production");
    let index: serde_json::Value =
        serde_json::from_slice(&published_file(&repository, &commit, "production/_nyl/index.json")).unwrap();
    assert!(index["files"].get("state/images.json").is_some(), "{index}");
}

#[test]
fn test_publish_tree_rejects_an_owned_state_file_deleted_outside_nyl() {
    let (fixture, _destination, seed, _) = publication_fixture();
    with_publication_binding(
        &fixture,
        "          path: state/images.json\n          pointer: /api\n          carryFileFromWorktree: build/images.json\n",
    );
    fs::create_dir_all(fixture.path().join("build")).unwrap();
    fs::write(
        fixture.path().join("build/images.json"),
        r#"{"api": "registry.example.com/api@sha256:carried"}"#,
    )
    .unwrap();
    publish_production(&fixture).success();

    push_publication_change(&seed, "production/state/images.json", None);
    fs::remove_file(fixture.path().join("build/images.json")).unwrap();
    publish_production(&fixture).failure().stderr(predicate::str::contains(
        "deleted from the publication branch outside Nyl",
    ));
}

#[test]
fn test_render_tree_leaves_publication_inputs_unbound_before_the_branch_exists() {
    let fixture = fixture();
    let (destination, _seed) = seeded_bare_repository();
    fs::write(
        fixture.path().join("config/repositories/deploy.yaml"),
        format!(
            "apiVersion: gitops.nyl/v1\nkind: GitRepository\nmetadata:\n  name: deploy\nspec:\n  repoURL: {}\n",
            destination.path().display()
        ),
    )
    .unwrap();
    with_image_binding(
        &fixture,
        "      image: registry.example.com/api@sha256:fixed\n      tag:\n        $fromPublication:\n          path: state/tag.json\n",
    );
    render_production(&fixture)
        .success()
        .stderr(predicate::str::contains("does not exist yet"));
    let tree = read_tree(&fixture.path().join("deploy/production"));
    let rendered = tree
        .iter()
        .filter(|(path, _)| path.starts_with("workloads/api"))
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
        .collect::<String>();
    // The Release default applies while the state file does not exist.
    assert!(rendered.contains("tag: none"), "{rendered}");
}

fn assert_git_helm_chart_offline_command(tree: bool) {
    let fixture = fixture();
    let remote = TempDir::new().unwrap();
    let repository = Repository::init(remote.path()).unwrap();
    repository.set_head("refs/heads/main").unwrap();
    let chart = remote.path().join("chart");
    fs::create_dir_all(chart.join("templates")).unwrap();
    fs::write(chart.join("templates/config.yaml"), "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: git-chart\n  namespace: '{{ .Release.Namespace }}'\ndata:\n  chartVersion: '{{ .Chart.Version }}'\n").unwrap();
    let commit_chart = |version: &str| {
        fs::write(
            chart.join("Chart.yaml"),
            format!("apiVersion: v2\nname: application\nversion: {version}\n"),
        )
        .unwrap();
        commit_all(&repository, version);
    };
    commit_chart("1.0.0");
    fs::write(
        fixture.path().join("applications/workloads/api.yaml"),
        format!(
            r#"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: api
  namespace: api
---
apiVersion: k8s.nyl/v1
kind: HelmChart
metadata:
  name: api
  namespace: api
spec:
  chart:
    repository: git+file://{}
    version: main
    name: chart
"#,
            remote.path().display()
        ),
    )
    .unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Git Helm release");
    let output = TempDir::new().unwrap();
    let render = |offline: bool, version: Option<&str>| {
        let mut command = Command::cargo_bin("nyl").unwrap();
        command
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(30));
        if tree {
            command
                .args(["render-tree", "--target", "production", "--output-dir"])
                .arg(output.path());
        } else {
            command.args(["render", "applications/workloads/api.yaml", "--target", "production"]);
        }
        command.arg("--no-validate");
        if offline {
            command.arg("--offline");
        }
        let assertion = command.assert();
        if let Some(version) = version {
            let assertion = assertion.success();
            let rendered = if tree {
                read_resources(&output.path().join("production/workloads/api"))
            } else {
                String::from_utf8(assertion.get_output().stdout.clone()).unwrap()
            };
            assert!(rendered.contains(version), "{rendered}");
        } else {
            assertion.failure().stderr(predicate::str::contains("No cached copy"));
        }
    };
    render(true, None);
    render(false, Some("1.0.0"));
    commit_chart("2.0.0");
    render(true, Some("1.0.0"));
    render(false, Some("2.0.0"));
    drop(repository);
    fs::remove_dir_all(remote.path()).unwrap();
    render(true, Some("2.0.0"));
}

#[test]
fn test_render_git_helm_chart_obeys_offline_and_refreshes_moved_refs() {
    assert_git_helm_chart_offline_command(false);
}

#[test]
fn test_render_tree_git_helm_chart_obeys_offline_and_refreshes_moved_refs() {
    assert_git_helm_chart_offline_command(true);
}

/// Cluster and Release moved to `k8s.nyl/v1`. A project still on their old API
/// version renders the same manifests and is told to migrate.
#[test]
fn test_render_tree_accepts_deprecated_cluster_and_release_api_versions_with_a_warning() {
    let current = fixture();
    render_production(&current).success();

    let deprecated = fixture();
    for file in ["config/clusters/prod-eu-1.yaml", "applications/workloads/api.yaml"] {
        let path = deprecated.path().join(file);
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("apiVersion: k8s.nyl/v1"),
            "{file} uses the current version"
        );
        fs::write(
            &path,
            text.replacen("apiVersion: k8s.nyl/v1", "apiVersion: k8s.gitops.nyl/v1", 1),
        )
        .unwrap();
    }
    render_production(&deprecated)
        .success()
        .stderr(predicate::str::contains(
            "Cluster \"prod-eu-1\" uses deprecated apiVersion k8s.gitops.nyl/v1; set apiVersion to k8s.nyl/v1",
        ))
        .stderr(predicate::str::contains(
            "Release \"api\" uses deprecated apiVersion k8s.gitops.nyl/v1; set apiVersion to k8s.nyl/v1",
        ));

    // Only the ownership index differs: it records the digests of the edited sources.
    let mut expected = read_tree(&current.path().join("deploy/production"));
    let mut actual = read_tree(&deprecated.path().join("deploy/production"));
    let index = PathBuf::from("_nyl/index.json");
    assert!(expected.remove(&index).is_some() && actual.remove(&index).is_some());
    assert_eq!(actual, expected);
}

/// Parse a multi-document YAML stream into its documents, sorted by content.
fn sorted_documents(yaml: &str) -> Vec<serde_json::Value> {
    let mut documents = serde_saphyr::from_multiple::<serde_json::Value>(yaml)
        .unwrap()
        .into_iter()
        .filter(|document| !document.is_null())
        .collect::<Vec<_>>();
    documents.sort_by_key(|document| document.to_string());
    documents
}

fn with_namespaced_api_release(fixture: &TempDir) {
    fs::write(
        fixture.path().join("applications/workloads/api.yaml"),
        "apiVersion: k8s.nyl/v1\nkind: Release\nmetadata:\n  name: api\n  namespace: api\nspec:\n  additionalNamespaces: [api-jobs]\n---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: api\ndata:\n  environment: '{{ values.environment }}'\n---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: jobs\n  namespace: api-jobs\n",
    )
    .unwrap();
}

#[test]
fn test_render_with_target_renders_what_render_tree_publishes_for_the_release() {
    let fixture = fixture();
    with_namespaced_api_release(&fixture);
    let output = TempDir::new().unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["render-tree", "--target", "production", "--output-dir"])
        .arg(output.path())
        .assert()
        .success();
    let published = sorted_documents(&read_resources(&output.path().join("production/workloads/api")));

    for extra in [&[][..], &["--release-only"][..]] {
        let mut args = vec!["--target", "production"];
        args.extend_from_slice(extra);
        args.push("applications/workloads/api.yaml");
        let rendered = nyl_render(&fixture, &args).success();
        let rendered = sorted_documents(&String::from_utf8_lossy(&rendered.get_output().stdout));
        assert_eq!(rendered, published, "nyl render {args:?}");
    }
    // Both namespaces get a managed Namespace awaiting prune confirmation, and
    // the ConfigMap without a namespace keeps none, as Argo CD's destination
    // gives it one.
    let namespaces = published
        .iter()
        .filter(|document| document["kind"] == "Namespace")
        .map(|document| {
            (
                document["metadata"]["name"].as_str().unwrap().to_owned(),
                document["metadata"]["annotations"]["argocd.argoproj.io/sync-options"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        namespaces,
        [
            ("api".to_owned(), "Delete=confirm,Prune=confirm".to_owned()),
            ("api-jobs".to_owned(), "Delete=confirm,Prune=confirm".to_owned()),
        ]
    );
    assert!(published
        .iter()
        .any(|document| document["metadata"]["name"] == "api" && document["metadata"].get("namespace").is_none()));
}

#[test]
fn test_render_reports_shared_namespace_conflicts_unless_the_release_renders_alone() {
    let fixture = fixture();
    // A second Release of the same target uses namespace api without a
    // sharedNamespaces declaration, which render-tree rejects.
    fs::write(
        fixture.path().join("applications/workloads/worker.yaml"),
        "apiVersion: k8s.nyl/v1\nkind: Release\nmetadata:\n  name: worker\n  namespace: api\n",
    )
    .unwrap();
    nyl_render(&fixture, &["--target", "production", "applications/workloads/api.yaml"])
        .failure()
        .stderr(predicate::str::contains(
            "Namespace \"api\" is consumed by multiple workload Applications",
        ));
    nyl_render(
        &fixture,
        &[
            "--target",
            "production",
            "--release-only",
            "applications/workloads/api.yaml",
        ],
    )
    .success();
}

#[test]
fn test_render_never_connects_to_the_cluster() {
    let fixture = fixture();
    // The Cluster names a context that does not exist; a namespaced resource
    // without a namespace once made render resolve it from the live cluster.
    let cluster = fixture.path().join("config/clusters/prod-eu-1.yaml");
    fs::write(
        &cluster,
        fs::read_to_string(&cluster)
            .unwrap()
            .replace("spec:\n", "spec:\n  live:\n    context: missing\n"),
    )
    .unwrap();
    fs::write(
        fixture.path().join("plain.yaml"),
        "apiVersion: v1\nkind: ServiceAccount\nmetadata:\n  name: plain\n",
    )
    .unwrap();
    let output = nyl_render(&fixture, &["--target", "production", "plain.yaml"]).success();
    assert_eq!(
        sorted_documents(&String::from_utf8_lossy(&output.get_output().stdout)),
        [serde_json::json!({"apiVersion": "v1", "kind": "ServiceAccount", "metadata": {"name": "plain"}})]
    );
}

#[test]
fn test_render_admits_secret_inputs_only_when_allowed() {
    let fixture = fixture();
    fs::write(
        fixture.path().join("plain.yaml"),
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: plain\n  namespace: api\ndata:\n  value: '{{ env.NYL_GREETING | default(\"absent\") }}'\n",
    )
    .unwrap();
    let render = |extra: &[&str]| {
        let output = Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .env("NYL_GREETING", "hello")
            .arg("render")
            .args(extra)
            .arg("plain.yaml")
            .assert()
            .success();
        String::from_utf8_lossy(&output.get_output().stdout).into_owned()
    };
    assert!(render(&[]).contains("value: absent"));
    assert!(render(&["--allow-secret-inputs"]).contains("value: hello"));
}

#[test]
fn test_render_with_a_source_kind_filter_renders_only_the_selected_resources() {
    let fixture = fixture();
    with_namespaced_api_release(&fixture);
    // A filtered render differs from the published Release, so it keeps only
    // what the filter selects, not the Namespaces of the compiled target.
    let output = nyl_render(
        &fixture,
        &[
            "--target",
            "production",
            "--only-source-kind",
            "ConfigMap",
            "applications/workloads/api.yaml",
        ],
    )
    .success();
    let kinds = sorted_documents(&String::from_utf8_lossy(&output.get_output().stdout))
        .into_iter()
        .map(|document| document["kind"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(kinds, ["ConfigMap", "ConfigMap"]);
}

/// Write a Postgres-style component that imports platform defaults, and an App
/// component whose chart renders a nested PostgresDb invocation.
fn value_import_fixture() -> TempDir {
    let fixture = fixture();
    let cluster_path = fixture.path().join("config/clusters/prod-eu-1.yaml");
    let cluster = fs::read_to_string(&cluster_path).unwrap().replace(
        "spec:\n  destination:",
        r"spec:
  values:
    postgres:
      scheduling:
        nodeSelector:
          scheduling.example.com/pool: compute
      storageClass: local-path-retain
      backup:
        destinationPath: s3://example-backups/postgresql
        retentionPolicy: 30d
  destination:",
    );
    fs::write(&cluster_path, cluster).unwrap();
    let target_path = fixture.path().join("config/targets/production.yaml");
    let target = fs::read_to_string(&target_path).unwrap().replace(
        "  values:\n    environment: production\n",
        "  values:\n    environment: production\n    postgres:\n      backup:\n        retentionPolicy: 14d\n",
    );
    fs::write(&target_path, target).unwrap();

    let postgres = fixture.path().join("components/example/v1/PostgresDb");
    fs::create_dir_all(postgres.join("templates")).unwrap();
    fs::write(
        postgres.join("Chart.yaml"),
        "apiVersion: v2\nname: postgres-db\nversion: 1.0.0\n",
    )
    .unwrap();
    fs::write(postgres.join("values.yaml"), "storage:\n  size: 10Gi\n").unwrap();
    // Strict: every property an import supplies is required, and nothing else is allowed.
    fs::write(
        postgres.join("values.schema.json"),
        r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["storage", "backup"],
  "properties": {
    "scheduling": {"type": "object"},
    "storage": {
      "type": "object",
      "additionalProperties": false,
      "required": ["storageClass", "size"],
      "properties": {"storageClass": {"type": "string"}, "size": {"type": "string"}}
    },
    "backup": {
      "type": "object",
      "additionalProperties": false,
      "required": ["destinationPath", "retentionPolicy"],
      "properties": {"destinationPath": {"type": "string"}, "retentionPolicy": {"type": "string"}}
    }
  }
}"#,
    )
    .unwrap();
    fs::write(
        postgres.join("templates/configmap.yaml"),
        r#"apiVersion: v1
kind: ConfigMap
metadata:
  name: {{ .Release.Name }}
data:
  storageClass: {{ .Values.storage.storageClass | quote }}
  size: {{ .Values.storage.size | quote }}
  backup: {{ printf "%s/%s" .Values.backup.destinationPath .Release.Name | quote }}
  retention: {{ .Values.backup.retentionPolicy | quote }}
  nodeSelector: {{ (.Values.scheduling | default dict).nodeSelector | default dict | toJson | quote }}
"#,
    )
    .unwrap();
    fs::write(
        postgres.join("nyl-component.yaml"),
        r"apiVersion: components.nyl/v1alpha1
valueImports:
  - name: scheduling
    from: /postgres/scheduling
    to: /scheduling
  - name: storageClass
    from: /postgres/storageClass
    to: /storage/storageClass
  - name: backup
    from: /postgres/backup
    to: /backup
    required: true
",
    )
    .unwrap();

    let app = fixture.path().join("components/example/v1/App");
    fs::create_dir_all(app.join("templates")).unwrap();
    fs::write(app.join("Chart.yaml"), "apiVersion: v2\nname: app\nversion: 1.0.0\n").unwrap();
    fs::write(
        app.join("templates/database.yaml"),
        r"apiVersion: components.k8s.nyl/v1
kind: example/v1/PostgresDb
metadata:
  name: {{ .Release.Name }}-db
  namespace: {{ .Release.Namespace }}
spec:
  storage:
    size: {{ .Values.databaseSize }}
",
    )
    .unwrap();

    fs::write(
        fixture.path().join("applications/workloads/db.yaml"),
        r"apiVersion: k8s.nyl/v1
kind: Release
metadata:
  name: db
  namespace: app
---
apiVersion: components.k8s.nyl/v1
kind: example/v1/PostgresDb
metadata:
  name: inherited-db
  namespace: app
---
apiVersion: components.k8s.nyl/v1
kind: example/v1/PostgresDb
metadata:
  name: tuned-db
  namespace: app
spec:
  storage:
    size: 20Gi
  backup:
    retentionPolicy: 7d
---
apiVersion: components.k8s.nyl/v1
kind: example/v1/App
metadata:
  name: web
  namespace: app
spec:
  databaseSize: 5Gi
",
    )
    .unwrap();
    fixture
}

fn rendered_config_maps(stdout: &[u8]) -> BTreeMap<String, serde_json::Value> {
    nyl_render::yaml::parse_yaml_documents_k8s_compatible(std::str::from_utf8(stdout).unwrap())
        .unwrap()
        .into_iter()
        .filter(|document| document["kind"] == "ConfigMap")
        .map(|document| {
            (
                document["metadata"]["name"].as_str().unwrap().to_owned(),
                document["data"].clone(),
            )
        })
        .collect()
}

fn render_db_release(fixture: &TempDir, target: Option<&str>) -> assert_cmd::assert::Assert {
    let mut command = Command::cargo_bin("nyl").unwrap();
    command.current_dir(fixture.path()).args(["render", "--offline"]);
    match target {
        Some(target) => command.args(["--target", target]),
        None => command.args(["--kube-version", "1.31.4", "--kube-api-versions", "v1"]),
    };
    command.arg("applications/workloads/db.yaml").assert()
}

#[test]
fn component_value_imports_supply_platform_defaults_beneath_invocation_values() {
    let fixture = value_import_fixture();
    let output = render_db_release(&fixture, Some("production")).success();
    let config_maps = rendered_config_maps(&output.get_output().stdout);

    assert_eq!(
        config_maps["inherited-db"],
        serde_json::json!({
            "storageClass": "local-path-retain",
            "size": "10Gi",
            "backup": "s3://example-backups/postgresql/inherited-db",
            "retention": "14d",
            "nodeSelector": r#"{"scheduling.example.com/pool":"compute"}"#,
        })
    );
    assert_eq!(config_maps["tuned-db"]["size"], "20Gi");
    assert_eq!(config_maps["tuned-db"]["retention"], "7d");
    assert_eq!(
        config_maps["tuned-db"]["backup"],
        "s3://example-backups/postgresql/tuned-db"
    );
    // The nested invocation applies its own component's contract.
    assert_eq!(config_maps["web-db"]["size"], "5Gi");
    assert_eq!(config_maps["web-db"]["storageClass"], "local-path-retain");
    assert_eq!(config_maps["web-db"]["retention"], "14d");
}

#[test]
fn component_value_imports_fail_clearly_without_target_or_with_invalid_values() {
    let fixture = value_import_fixture();
    render_db_release(&fixture, None).failure().stderr(
        predicate::str::contains("components.k8s.nyl/v1 example/v1/PostgresDb app/inherited-db")
            .and(predicate::str::contains(r#"required value import "backup""#))
            .and(predicate::str::contains("this render has no target")),
    );

    // The chart schema validates the merged values, imported ones included.
    let cluster_path = fixture.path().join("config/clusters/prod-eu-1.yaml");
    fs::write(
        &cluster_path,
        fs::read_to_string(&cluster_path)
            .unwrap()
            .replace("storageClass: local-path-retain", "storageClass: 5"),
    )
    .unwrap();
    render_db_release(&fixture, Some("production"))
        .failure()
        .stderr(predicate::str::contains(
            "at '/storage/storageClass': got number, want string",
        ));
}

#[test]
fn component_value_import_changes_invalidate_cached_tree_renders() {
    let fixture = value_import_fixture();
    let output = fixture.path().join("deploy");
    let render_tree = || {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .args(["render-tree", "--target", "production", "--output-dir"])
            .arg(&output)
            .assert()
            .success();
        read_resources(&output)
    };
    let first = render_tree();
    assert!(first.contains("retention: 14d"), "{first}");
    assert_eq!(render_tree(), first);

    let target_path = fixture.path().join("config/targets/production.yaml");
    fs::write(
        &target_path,
        fs::read_to_string(&target_path)
            .unwrap()
            .replace("retentionPolicy: 14d", "retentionPolicy: 60d"),
    )
    .unwrap();
    let retargeted = render_tree();
    assert!(retargeted.contains("retention: 60d"), "{retargeted}");
    assert!(retargeted.contains("retention: 7d"), "{retargeted}");

    let contract_path = fixture
        .path()
        .join("components/example/v1/PostgresDb/nyl-component.yaml");
    fs::write(
        &contract_path,
        fs::read_to_string(&contract_path).unwrap().replace(
            "  - name: scheduling\n    from: /postgres/scheduling\n    to: /scheduling\n",
            "",
        ),
    )
    .unwrap();
    let recontracted = render_tree();
    assert!(!recontracted.contains("scheduling.example.com/pool"), "{recontracted}");
}

fn scoped_publish(fixture: &TempDir, selectors: &[&str]) -> assert_cmd::assert::Assert {
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["publish-tree", "--target", "production"])
        .args(selectors)
        .assert()
}

fn add_partial_worker(fixture: &TempDir) {
    fs::write(fixture.path().join("applications/workloads/worker.yaml"),
        "apiVersion: k8s.nyl/v1\nkind: Release\nmetadata: {name: worker, namespace: worker}\n---\napiVersion: v1\nkind: ConfigMap\nmetadata: {name: worker, namespace: worker}\ndata: {version: old}\n").unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Add worker");
}

fn publication_files(destination: &TempDir) -> BTreeMap<PathBuf, Vec<u8>> {
    let repository = Repository::open_bare(destination.path()).unwrap();
    let commit = published_commit(&repository, "deploy/production");
    let mut files = BTreeMap::new();
    commit
        .tree()
        .unwrap()
        .walk(git2::TreeWalkMode::PreOrder, |root, entry| {
            if entry.kind() == Some(git2::ObjectType::Blob) {
                files.insert(
                    PathBuf::from(format!("{root}{}", entry.name().unwrap())),
                    repository.find_blob(entry.id()).unwrap().content().to_vec(),
                );
            }
            git2::TreeWalkResult::Ok
        })
        .unwrap();
    files
}

fn change_partial_api(fixture: &TempDir) {
    let path = fixture.path().join("applications/workloads/api.yaml");
    let source = fs::read_to_string(&path)
        .unwrap()
        .replace("'{{ values.environment }}'", "updated");
    fs::write(path, source).unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Update api");
}

#[test]
fn partial_publication_retains_bytes_and_provenance_without_rendering_other_releases() {
    let (fixture, destination, _, _) = publication_fixture();
    add_partial_worker(&fixture);
    publish_production(&fixture).success();
    let before = publication_files(&destination);
    // An unselected Release with a failing template must not be evaluated,
    // including during the dirty worktree's clean-HEAD comparison.
    let worker = fixture.path().join("applications/workloads/worker.yaml");
    fs::write(
        &worker,
        fs::read_to_string(&worker)
            .unwrap()
            .replace("old", "'{{ missing.required }}'"),
    )
    .unwrap();
    change_partial_api(&fixture);
    scoped_publish(&fixture, &["--release", "workloads/api"])
        .success()
        .stdout(predicate::str::contains("1 rendered, 1 retained"));
    let after = publication_files(&destination);
    for (path, bytes) in &before {
        if path.starts_with("production/workloads/worker") {
            assert_eq!(after.get(path), Some(bytes));
        }
    }
    assert!(published_api_manifests(&destination).contains("updated"));
    let old: serde_json::Value = serde_json::from_slice(&before[&PathBuf::from("production/_nyl/index.json")]).unwrap();
    let new: serde_json::Value = serde_json::from_slice(&after[&PathBuf::from("production/_nyl/index.json")]).unwrap();
    assert_eq!(new["version"], 3);
    assert_eq!(new["sourceCommit"], serde_json::Value::Null);
    assert_eq!(
        new["compilation"]["releases"]["workloads/worker"],
        old["compilation"]["releases"]["workloads/worker"]
    );
    assert_ne!(
        new["compilation"]["releases"]["workloads/api"]["sourceCommit"],
        old["compilation"]["releases"]["workloads/api"]["sourceCommit"]
    );
    let commit = published_commit(&Repository::open_bare(destination.path()).unwrap(), "deploy/production").id();
    scoped_publish(&fixture, &["--release", "workloads/api"])
        .success()
        .stdout(predicate::str::contains("already published"));
    assert_eq!(
        published_commit(&Repository::open_bare(destination.path()).unwrap(), "deploy/production").id(),
        commit
    );
}

#[test]
fn partial_group_publication_removes_only_selected_membership() {
    let (fixture, destination, _, _) = publication_fixture();
    add_partial_worker(&fixture);
    publish_production(&fixture).success();
    fs::remove_file(fixture.path().join("applications/workloads/worker.yaml")).unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Remove worker");
    scoped_publish(&fixture, &["--release", "workloads/worker"])
        .failure()
        .stderr(predicate::str::contains("removal requires"));
    scoped_publish(&fixture, &["--application-group", "workloads"])
        .success()
        .stdout(predicate::str::contains("1 removed"));
    assert!(!publication_files(&destination)
        .keys()
        .any(|path| path.starts_with("production/workloads/worker")));
}

#[test]
fn partial_publication_rejects_conflicts_with_retained_resources() {
    let (fixture, _destination, _seed, _) = publication_fixture();
    add_partial_worker(&fixture);
    publish_production(&fixture).success();
    // The selected Release claims the retained worker Release's namespace.
    fs::write(
        fixture.path().join("applications/workloads/api.yaml"),
        "apiVersion: k8s.nyl/v1\nkind: Release\nmetadata: {name: api, namespace: worker}\n---\napiVersion: v1\nkind: ConfigMap\nmetadata: {name: worker, namespace: worker}\n",
    )
    .unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Conflict with worker");
    scoped_publish(&fixture, &["--release", "workloads/api"])
        .failure()
        .stderr(predicate::str::contains(
            "Namespace \"worker\" is consumed by multiple workload Applications [workloads/worker, workloads/api]",
        ));
}

#[test]
fn partial_publication_requires_a_seeded_verified_baseline() {
    let (fixture, destination, seed, _) = publication_fixture();
    scoped_publish(&fixture, &["--release", "workloads/api"])
        .failure()
        .stderr(predicate::str::contains("full target first"));
    publish_production(&fixture).success();
    let files = publication_files(&destination);
    let mut legacy: serde_json::Value =
        serde_json::from_slice(&files[&PathBuf::from("production/_nyl/index.json")]).unwrap();
    legacy["version"] = 2.into();
    legacy.as_object_mut().unwrap().remove("compilation");
    push_publication_state(
        &seed,
        "production/_nyl/index.json",
        &serde_json::to_string(&legacy).unwrap(),
    );
    scoped_publish(&fixture, &["--release", "workloads/api"])
        .failure()
        .stderr(predicate::str::contains("legacy ownership index"));
    // Even byte-identical manifests must perform the full index migration.
    publish_production(&fixture).success();
    scoped_publish(&fixture, &["--release", "workloads/api"]).success();
    let path = publication_files(&destination)
        .keys()
        .find(|path| path.starts_with("production/workloads/api/configmap"))
        .unwrap()
        .clone();
    push_publication_state(&seed, path.to_str().unwrap(), "tampered\n");
    scoped_publish(&fixture, &["--release", "workloads/api"])
        .failure()
        .stderr(predicate::str::contains("modified outside Nyl"));
}

#[test]
fn partial_publication_dry_run_and_unknown_selectors_leave_destination_unchanged() {
    let (fixture, destination, _, _) = publication_fixture();
    publish_production(&fixture).success();
    let before = publication_files(&destination);
    scoped_publish(&fixture, &["--application-group", "missing"])
        .failure()
        .stderr(predicate::str::contains("Unknown ApplicationGroup"));
    scoped_publish(&fixture, &["--release", "workloads/missing"])
        .failure()
        .stderr(predicate::str::contains("Unknown Release"));
    change_partial_api(&fixture);
    scoped_publish(&fixture, &["--release", "workloads/api", "--dry-run"])
        .success()
        .stdout(predicate::str::contains("without pushing"));
    assert_eq!(publication_files(&destination), before);
}

#[test]
fn partial_publication_uses_retained_crd_scope_for_generated_projects() {
    let (fixture, destination, _, _) = publication_fixture();
    let group = fixture.path().join("config/application-groups/workloads.yaml");
    fs::write(
        &group,
        fs::read_to_string(&group)
            .unwrap()
            .replace("  projectRef: workloads\n", ""),
    )
    .unwrap();
    let cluster = fixture.path().join("config/clusters/prod-eu-1.yaml");
    fs::write(
        &cluster,
        fs::read_to_string(&cluster).unwrap().replace(
            "      - core/Namespace",
            "      - core/Namespace\n      - apiextensions.k8s.io/CustomResourceDefinition",
        ),
    )
    .unwrap();
    fs::write(
        fixture.path().join("applications/workloads/crds.yaml"),
        r#"apiVersion: k8s.nyl/v1
kind: Release
metadata: {name: crds, namespace: platform}
---
apiVersion: apiextensions.k8s.io/v1
kind: CustomResourceDefinition
metadata: {name: widgets.example.com}
spec:
  group: example.com
  scope: Namespaced
  names: {kind: Widget, plural: widgets}
  versions:
    - name: v1
      served: true
      storage: true
      schema:
        openAPIV3Schema: {type: object}
"#,
    )
    .unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Publish CRD contract");
    publish_production(&fixture).success();
    let before = publication_files(&destination);
    let api = fixture.path().join("applications/workloads/api.yaml");
    fs::write(
        &api,
        format!(
            "{}---\napiVersion: example.com/v1\nkind: Widget\nmetadata: {{name: selected, namespace: api}}\n",
            fs::read_to_string(&api).unwrap()
        ),
    )
    .unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Use retained CRD");
    scoped_publish(&fixture, &["--release", "workloads/api"])
        .success()
        .stdout(predicate::str::contains("Shared artifact:"));
    let after = publication_files(&destination);
    for (path, bytes) in &before {
        if path.starts_with("production/workloads/crds") {
            assert_eq!(after.get(path), Some(bytes));
        }
    }
    let project = after
        .iter()
        .find(|(path, _)| path.starts_with("production/_nyl/catalog/appproject.argoproj.io"))
        .unwrap()
        .1;
    assert!(String::from_utf8_lossy(project).contains("Widget"));
}

fn bind_carried_images(fixture: &TempDir, worker_file: &str) {
    let binding = |file: &str| {
        format!("          path: state/{file}.json\n          pointer: /api\n          carryFileFromWorktree: build/{file}.json\n")
    };
    with_publication_binding(fixture, &binding("images"));
    let api_path = fixture.path().join("applications/workloads/api.yaml");
    let api = fs::read_to_string(&api_path)
        .unwrap()
        .replace("image: {type: string}", "image: {type: string, default: initial}");
    fs::write(api_path, &api).unwrap();
    fs::write(
        fixture.path().join("applications/workloads/worker.yaml"),
        api.replace("name: api", "name: worker")
            .replace("namespace: api", "namespace: worker"),
    )
    .unwrap();
    let target = fixture.path().join("config/targets/production.yaml");
    fs::write(
        &target,
        format!(
            "{}    workloads/worker:\n      image:\n        $fromPublication:\n{}",
            fs::read_to_string(&target).unwrap(),
            binding(worker_file)
        ),
    )
    .unwrap();
    fs::write(fixture.path().join(".gitignore"), ".nyl/\nbuild/\n").unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Bind carried images");
    fs::create_dir_all(fixture.path().join("build")).unwrap();
}

#[test]
fn partial_publication_retains_a_default_without_creating_carried_state() {
    let (fixture, destination, _, _) = publication_fixture();
    bind_carried_images(&fixture, "worker");
    scoped_publish(&fixture, &["--require-clean"]).success();
    let before = publication_files(&destination);

    let carried = r#"{"api":"updated"}"#;
    fs::write(fixture.path().join("build/images.json"), carried).unwrap();
    scoped_publish(&fixture, &["--release", "workloads/api", "--require-clean"]).success();

    let after = publication_files(&destination);
    assert!(published_api_manifests(&destination).contains("image: updated"));
    assert_eq!(
        after[&PathBuf::from("production/state/images.json")],
        carried.as_bytes()
    );
    assert!(!after.contains_key(&PathBuf::from("production/state/worker.json")));
    let index = PathBuf::from("production/_nyl/index.json");
    let old: serde_json::Value = serde_json::from_slice(&before[&index]).unwrap();
    let new: serde_json::Value = serde_json::from_slice(&after[&index]).unwrap();
    let worker = &old["compilation"]["releases"]["workloads/worker"];
    assert_eq!(&new["compilation"]["releases"]["workloads/worker"], worker);
    for file in worker["files"].as_array().unwrap() {
        let path = PathBuf::from("production").join(file.as_str().unwrap());
        assert_eq!(after[&path], before[&path]);
    }
}

#[test]
fn partial_publication_requires_verified_state_for_a_retained_input() {
    let (fixture, destination, seed, _) = publication_fixture();
    bind_carried_images(&fixture, "worker");
    let path = "production/state/worker.json";
    push_publication_state(&seed, path, r#"{"api":"published"}"#);
    publish_production(&fixture).success();
    let publish_api = || scoped_publish(&fixture, &["--release", "workloads/api"]);

    push_publication_state(&seed, path, r#"{"api":"tampered"}"#);
    publish_api()
        .failure()
        .stderr(predicate::str::contains("modified outside Nyl"));
    push_publication_change(&seed, path, None);
    publish_api().failure().stderr(predicate::str::contains("is missing"));

    // Even without the ownership entry, the worker's input evidence records the read.
    let index_path = "production/_nyl/index.json";
    let mut index: serde_json::Value =
        serde_json::from_slice(&publication_files(&destination)[&PathBuf::from(index_path)]).unwrap();
    index["files"].as_object_mut().unwrap().remove("state/worker.json");
    push_publication_state(&seed, index_path, &index.to_string());
    publish_api()
        .failure()
        .stderr(predicate::str::contains("state/worker.json"));
}

#[test]
fn partial_publication_rejects_shared_carried_state_updates_until_consumers_are_selected() {
    let (fixture, destination, _, _) = publication_fixture();
    bind_carried_images(&fixture, "images");
    let carried = fixture.path().join("build/images.json");
    publish_production(&fixture).success();
    fs::write(&carried, r#"{"api":"old"}"#).unwrap();
    scoped_publish(&fixture, &["--release", "workloads/api"])
        .failure()
        .stderr(predicate::str::contains("retained Release workloads/worker"));
    publish_production(&fixture).success();
    let before = publication_files(&destination);
    fs::write(&carried, r#"{"api":"new"}"#).unwrap();
    scoped_publish(&fixture, &["--release", "workloads/api"])
        .failure()
        .stderr(predicate::str::contains("retained Release workloads/worker"));
    assert_eq!(publication_files(&destination), before);
    scoped_publish(
        &fixture,
        &["--release", "workloads/api", "--release", "workloads/worker"],
    )
    .success();
    assert!(published_api_manifests(&destination).contains("image: new"));
}

#[test]
fn partial_group_publication_preserves_other_groups_with_unavailable_sources() {
    let (fixture, destination, _, _) = publication_fixture();
    fs::write(fixture.path().join("config/application-groups/extras.yaml"),
        "apiVersion: k8s.gitops.nyl/v1\nkind: ApplicationGroup\nmetadata:\n  name: extras\n  labels: {environment: production}\nspec:\n  projectRef: workloads\n  applicationNamespace: argocd\n").unwrap();
    fs::create_dir_all(fixture.path().join("applications/extras")).unwrap();
    fs::write(
        fixture.path().join("applications/extras/extra.yaml"),
        "apiVersion: k8s.nyl/v1\nkind: Release\nmetadata: {name: extra, namespace: extra}\n",
    )
    .unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Add extra group");
    publish_production(&fixture).success();
    let before = publication_files(&destination);
    fs::remove_dir_all(fixture.path().join("applications/extras")).unwrap();
    change_partial_api(&fixture);
    scoped_publish(&fixture, &["--application-group", "workloads"]).success();
    let after = publication_files(&destination);
    for (path, bytes) in before {
        if path.starts_with("production/extras") {
            assert_eq!(after.get(&path), Some(&bytes));
        }
    }
}

#[test]
fn partial_publication_shared_api_refuses_a_destination_move_without_publication_inputs() {
    use nyl_render::gitops::publication::{prepare_target_publication, render_target, PublicationAuthor, TargetRender};
    use nyl_render::gitops::tree::partial::PublicationSelection;
    let (fixture, destination, seed, _) = publication_fixture();
    publish_production(&fixture).success();
    // Publication metadata must work in a later checkout, including through
    // the shared API whose lexical paths may differ from the CLI's cwd.
    let checkout = TempDir::new().unwrap();
    Repository::clone(fixture.path().to_str().unwrap(), checkout.path()).unwrap();
    change_partial_api(&checkout);
    let rendered = render_target(&TargetRender {
        instances: &nyl_core::orchestration::instance::NO_INSTANCES,
        source_commit: None,
        inline: None,
        owner: None,
        resource_catalogue: nyl_cli::resource_catalogue(),
        worktree: checkout.path(),
        project_dir: checkout.path(),
        target: "production",
        selection: PublicationSelection {
            releases: ["workloads/api".to_owned()].into(),
            ..Default::default()
        },
        publication_base: None,
        inputs: &BTreeMap::new(),
        placeholders: false,
        publication_read: nyl_render::gitops::inputs::PublicationRead::Fresh,
        cache_dir: None,
        source_cache_dir: None,
    })
    .unwrap();
    let concurrent = push_publication_state(&seed, "production/unowned.txt", "concurrent\n");
    let author = PublicationAuthor {
        identity: nyl_core::orchestration::ports::CommitIdentity {
            name: "Test".to_owned(),
            email: "test@example.invalid".to_owned(),
        },
        time: chrono::DateTime::from_timestamp(0, 0).unwrap(),
    };
    let error = prepare_target_publication(&rendered, checkout.path(), "Scoped update", &author, &|_| None)
        .err()
        .unwrap();
    assert!(
        error.to_string().contains("another writer pushed while rendering"),
        "{error}"
    );
    assert_eq!(
        published_commit(&Repository::open_bare(destination.path()).unwrap(), "deploy/production").id(),
        concurrent
    );
    // Portability must not hide a real change in project-wide rendering policy.
    fs::write(
        checkout.path().join("nyl.toml"),
        "[project]\ncomponents_search_paths=['other']\n",
    )
    .unwrap();
    scoped_publish(&checkout, &["--release", "workloads/api"])
        .failure()
        .stderr(predicate::str::contains("Target-wide configuration changed"));
}

#[test]
fn partial_publication_requires_full_target_for_shared_control_changes() {
    let (fixture, destination, _, _) = publication_fixture();
    publish_production(&fixture).success();
    let before = publication_files(&destination);
    let target = fixture.path().join("config/targets/production.yaml");
    fs::write(
        &target,
        fs::read_to_string(&target).unwrap().replace(
            "    environment: production\n  publication:",
            "    environment: changed\n  publication:",
        ),
    )
    .unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Change target values");
    scoped_publish(&fixture, &["--release", "workloads/api"])
        .failure()
        .stderr(predicate::str::contains("Target-wide configuration changed"));
    assert_eq!(publication_files(&destination), before);
}

/// Catches a change to the index format: version 3 (compilation metadata and
/// an optional owning unit incarnation) must read and write back as the same
/// JSON document, an index without an owner and the released version 2
/// envelope must stay readable so the first orchestrated publication can
/// adopt them, and only version 3 may name an owner.
#[test]
fn index_format_roundtrips_versioned_golden_and_reads_the_ownerless_and_legacy_envelopes() {
    use nyl_render::gitops::reconcile::parse_index;
    use nyl_render::gitops::tree::partial::PublicationSnapshot;
    let read = |value: &serde_json::Value, origin: &str| parse_index(&serde_json::to_vec(value).unwrap(), origin);
    let golden: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/partial-publication/index-v3.json")).unwrap();
    let index = read(&golden, "index-v3.json").unwrap();
    assert_eq!(serde_json::to_value(&index).unwrap(), golden);
    assert_eq!(
        golden["owner"],
        serde_json::json!({"environment": "dev", "unit": "kubernetes", "uid": "0192f0c4-8d0a-7c3e-9a51-3c1f0e7d2b90"})
    );
    let metadata: PublicationSnapshot = serde_json::from_value(index.compilation.unwrap()).unwrap();
    assert_eq!(serde_json::to_value(metadata).unwrap(), golden["compilation"]);

    // Without the owner it is the index `publish-tree` writes.
    let mut ownerless = golden.clone();
    ownerless.as_object_mut().unwrap().remove("owner");
    let index = read(&ownerless, "index-v3.json").unwrap();
    assert!(index.owner.is_none());
    assert_eq!(serde_json::to_value(index).unwrap(), ownerless);

    // Version 2 carries neither compilation metadata nor an owner.
    let mut legacy = ownerless;
    legacy["version"] = 2.into();
    legacy.as_object_mut().unwrap().remove("compilation");
    let index = read(&legacy, "index-v2.json").unwrap();
    assert_eq!(serde_json::to_value(index).unwrap(), legacy);
    legacy["owner"] = golden["owner"].clone();
    assert!(read(&legacy, "index-v2.json").is_err());

    // A shared catalog's tree names the string `catalog:<name>` as its owner.
    let catalog: serde_json::Value = serde_json::from_str(include_str!(
        "../fixtures/partial-publication/index-v3-shared-catalog.json"
    ))
    .unwrap();
    let index = read(&catalog, "index-v3-shared-catalog.json").unwrap();
    assert_eq!(
        index.owner,
        Some(nyl_render::gitops::reconcile::RenderIndexOwner::catalog("previews"))
    );
    assert_eq!(serde_json::to_value(&index).unwrap(), catalog);
    // Only the `catalog:<name>` string form is an owner besides an object.
    for text in ["previews", "catalog:", "unit:previews"] {
        let mut other = catalog.clone();
        other["owner"] = text.into();
        assert!(read(&other, "bad-owner.json").is_err(), "{text}");
    }
    let mut v2 = catalog;
    v2["version"] = 2.into();
    v2.as_object_mut().unwrap().remove("compilation");
    assert!(read(&v2, "index-v2.json").is_err());
}

#[test]
fn partial_publication_metadata_keeps_input_evidence_without_unused_private_values() {
    let (fixture, destination, _, _) = publication_fixture();
    let release = fixture.path().join("applications/workloads/api.yaml");
    fs::write(
        &release,
        fs::read_to_string(&release).unwrap().replacen(
            "  namespace: api\n---",
            "  namespace: api\nspec:\n  inputs:\n    unused: {type: string, default: do-not-publish-default}\n---",
            1,
        ),
    )
    .unwrap();
    let target = fixture.path().join("config/targets/production.yaml");
    fs::write(
        &target,
        format!(
            "{}  releaseInputs:\n    workloads/api:\n      unused: do-not-publish-inline\n",
            fs::read_to_string(&target).unwrap()
        ),
    )
    .unwrap();
    commit_all(
        &Repository::open(fixture.path()).unwrap(),
        "Declare private unused input",
    );
    publish_production(&fixture).success();
    change_partial_api(&fixture);
    scoped_publish(&fixture, &["--release", "workloads/api"]).success();
    let files = publication_files(&destination);
    let bytes = &files[&PathBuf::from("production/_nyl/index.json")];
    let index = String::from_utf8(bytes.clone()).unwrap();
    assert!(!index.contains("do-not-publish-default"));
    assert!(!index.contains("do-not-publish-inline"));
    let index: serde_json::Value = serde_json::from_slice(bytes).unwrap();
    assert!(index["compilation"]["releases"]["workloads/api"]["inputs"]
        .get("@input/workloads/api/unused")
        .is_some());
}

#[test]
fn partial_publication_rejects_retained_state_inside_a_new_release() {
    for carried in [false, true] {
        for path in [
            "workloads/worker/state.json",
            "workloads/worker/configmap/worker/worker.yaml",
        ] {
            let (fixture, destination, seed, _) = publication_fixture();
            let carry = if carried {
                "          carryFileFromWorktree: build/images.json\n"
            } else {
                ""
            };
            with_publication_binding(
                &fixture,
                &format!("          path: {path}\n          pointer: /api\n{carry}"),
            );
            fs::write(fixture.path().join(".gitignore"), "build/\n.nyl/\n").unwrap();
            commit_all(&Repository::open(fixture.path()).unwrap(), "Ignore generated state");
            if carried {
                fs::create_dir_all(fixture.path().join("build")).unwrap();
                fs::write(fixture.path().join("build/images.json"), r#"{"api":"old"}"#).unwrap();
            } else {
                push_publication_state(&seed, &format!("production/{path}"), r#"{"api":"old"}"#);
            }
            publish_production(&fixture).success();
            let before = publication_files(&destination);
            add_partial_worker(&fixture);
            scoped_publish(&fixture, &["--release", "workloads/worker"])
                .failure()
                .stderr(predicate::str::contains("inside workload Release directory"));
            assert_eq!(publication_files(&destination), before);
        }
    }
}

#[test]
fn publication_history_limit_is_orthogonal_to_full_and_partial_publishing() {
    use nyl_render::gitops::publication::{publish_target, render_target, PublicationAuthor, TargetRender};
    let (fixture, destination, _, _) = publication_fixture();
    fs::write(fixture.path().join(".gitignore"), ".nyl/\n").unwrap();
    add_partial_worker(&fixture);
    publish_production(&fixture).success();
    let before = publication_files(&destination);
    let commit = published_commit(&Repository::open_bare(destination.path()).unwrap(), "deploy/production").id();
    fs::write(fixture.path().join("nyl.toml"), "[release]\nhistory_limit=10\n").unwrap();
    commit_all(
        &Repository::open(fixture.path()).unwrap(),
        "Change imperative history retention",
    );
    publish_production(&fixture)
        .success()
        .stdout(predicate::str::contains("already published"));
    scoped_publish(&fixture, &["--release", "workloads/api"])
        .success()
        .stdout(predicate::str::contains("already published"));
    assert_eq!(publication_files(&destination), before);

    // The shared publication API also keeps the published generation when only
    // imperative settings and the source revision change.
    let rendered = render_target(&TargetRender {
        instances: &nyl_core::orchestration::instance::NO_INSTANCES,
        source_commit: None,
        inline: None,
        owner: None,
        resource_catalogue: nyl_cli::resource_catalogue(),
        worktree: fixture.path(),
        project_dir: fixture.path(),
        target: "production",
        selection: Default::default(),
        publication_base: None,
        inputs: &BTreeMap::new(),
        placeholders: false,
        publication_read: nyl_render::gitops::inputs::PublicationRead::Fresh,
        cache_dir: None,
        source_cache_dir: None,
    })
    .unwrap();
    let author = PublicationAuthor {
        identity: nyl_core::orchestration::ports::CommitIdentity {
            name: "Test".to_owned(),
            email: "test@example.invalid".to_owned(),
        },
        time: chrono::DateTime::from_timestamp(0, 0).unwrap(),
    };
    let published = publish_target(&rendered, fixture.path(), "History only", &author, &|_| None).unwrap();
    assert_eq!(published.commit, commit.to_string());
    assert_eq!(publication_files(&destination), before);

    change_partial_api(&fixture);
    scoped_publish(&fixture, &["--release", "workloads/api"]).success();
    let after = publication_files(&destination);
    for (path, bytes) in before {
        if path.starts_with("production/workloads/worker") {
            assert_eq!(after.get(&path), Some(&bytes));
        }
    }
}

#[test]
fn publication_updates_policy_metadata_when_manifest_bytes_are_unchanged() {
    for group_policy in [false, true] {
        let (fixture, destination, _, _) = publication_fixture();
        fs::write(fixture.path().join(".gitignore"), ".nyl/\n").unwrap();
        commit_all(&Repository::open(fixture.path()).unwrap(), "Ignore local cache");
        publish_production(&fixture).success();
        let before = publication_files(&destination);
        let original_index: serde_json::Value =
            serde_json::from_slice(&before[&PathBuf::from("production/_nyl/index.json")]).unwrap();
        if group_policy {
            let group = fixture.path().join("config/application-groups/workloads.yaml");
            fs::write(
                &group,
                format!(
                    "{}  releaseCustomization:\n    allowedSyncOptions: [CreateNamespace=true]\n",
                    fs::read_to_string(&group).unwrap()
                ),
            )
            .unwrap();
        } else {
            let target = fixture.path().join("config/targets/production.yaml");
            fs::write(
                &target,
                fs::read_to_string(&target).unwrap().replace(
                    "    environment: production\n  publication:",
                    "    environment: production\n    unusedPolicy: changed\n  publication:",
                ),
            )
            .unwrap();
        }
        commit_all(
            &Repository::open(fixture.path()).unwrap(),
            "Change rendering policy without changing artifacts",
        );
        scoped_publish(&fixture, &["--release", "workloads/api"]).failure();
        if group_policy {
            scoped_publish(&fixture, &["--application-group", "workloads"]).success();
        } else {
            publish_production(&fixture).success();
        }
        let after = publication_files(&destination);
        let updated_index: serde_json::Value =
            serde_json::from_slice(&after[&PathBuf::from("production/_nyl/index.json")]).unwrap();
        assert_ne!(original_index["compilation"], updated_index["compilation"]);
        assert_eq!(original_index["files"], updated_index["files"]);
        for (path, bytes) in before {
            if path != std::path::Path::new("production/_nyl/index.json") {
                assert_eq!(after.get(&path), Some(&bytes));
            }
        }
        scoped_publish(&fixture, &["--release", "workloads/api"])
            .success()
            .stdout(predicate::str::contains("already published"));
    }
}

#[test]
fn retirement_scope_fails_mr_diff_and_publication_until_namespaces_are_retained() {
    let (fixture, destination, _seed, _) = publication_fixture();
    fs::write(fixture.path().join(".gitignore"), ".nyl/\n").unwrap();
    let group_path = fixture.path().join("config/application-groups/workloads.yaml");
    let mut group = serde_json::json!({"apiVersion":"k8s.gitops.nyl/v1", "kind":"ApplicationGroup",
        "metadata":{"name":"workloads", "labels":{"environment":"production"}},
        "spec":{"applicationNamespace":"argocd-production"}});
    fs::write(&group_path, serde_saphyr::to_string(&group).unwrap()).unwrap();
    let api_path = fixture.path().join("applications/workloads/api.yaml");
    fs::write(
        fixture.path().join("applications/workloads/active.yaml"),
        fs::read_to_string(&api_path).unwrap().replace(": api\n", ": active\n"),
    )
    .unwrap();
    let source = Repository::open(fixture.path()).unwrap();
    commit_all(&source, "Declare workloads");
    let baseline = source.head().unwrap().peel_to_commit().unwrap().id().to_string();
    let run = |command: &str| {
        let mut cmd = Command::cargo_bin("nyl").unwrap();
        cmd.current_dir(fixture.path())
            .args([command, "--target", "production", "--color", "never"]);
        cmd
    };
    run("publish-tree").assert().success();
    let published = Repository::open_bare(destination.path()).unwrap();
    let before = published_commit(&published, "deploy/production").id();
    fs::remove_file(api_path).unwrap();
    commit_all(&source, "Retire api");
    for mode in ["published", "source"] {
        let mut cmd = run("diff-tree");
        cmd.args(["--against", mode]);
        if mode == "source" {
            cmd.args([
                "--source-ref",
                &baseline,
                "--source-repository",
                fixture.path().to_str().unwrap(),
            ]);
        }
        cmd.assert()
            .failure()
            .stderr(predicate::str::contains("NYL_PROJECT_SCOPE_CONTRACTION"))
            .stderr(predicate::str::contains("retainedProjectNamespaces"))
            .stderr(predicate::str::contains("argocd-production/api"));
    }
    run("publish-tree")
        .assert()
        .failure()
        .stderr(predicate::str::contains("NYL_PROJECT_SCOPE_CONTRACTION"));
    assert_eq!(published_commit(&published, "deploy/production").id(), before);
    run("diff-tree")
        .arg("--ignore-project-scope-contraction")
        .assert()
        .success()
        .stderr(predicate::str::contains("potentially leaving them orphaned"));
    run("publish-tree")
        .args(["--dry-run", "--ignore-project-scope-contraction"])
        .assert()
        .success();
    assert_eq!(published_commit(&published, "deploy/production").id(), before);

    group["spec"]["retainedProjectNamespaces"] = serde_json::json!(["other-retained", "api", "api"]);
    fs::write(&group_path, serde_saphyr::to_string(&group).unwrap()).unwrap();
    commit_all(&source, "Retain cleanup scope");
    run("diff-tree").assert().success();
    run("publish-tree").assert().success();
    let commit = published_commit(&published, "deploy/production");
    let project: serde_json::Value = nyl_render::yaml::parse_yaml_value_k8s_compatible(
        std::str::from_utf8(&published_file(
            &published,
            &commit,
            "production/_nyl/catalog/appproject.argoproj.io/argocd/workloads.yaml",
        ))
        .unwrap(),
    )
    .unwrap();
    let namespaces = project["spec"]["destinations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["namespace"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(namespaces, vec!["active", "api", "other-retained"]);
    assert!(commit
        .tree()
        .unwrap()
        .get_path(std::path::Path::new("production/workloads/api"))
        .is_err());
    let index: serde_json::Value =
        serde_json::from_slice(&published_file(&published, &commit, "production/_nyl/index.json")).unwrap();
    let workload_files = index["files"]
        .as_object()
        .unwrap()
        .keys()
        .filter(|path| path.starts_with("workloads/"))
        .map(String::as_str)
        .collect::<Vec<_>>();
    assert_eq!(
        workload_files,
        vec![
            "workloads/active/configmap/active/active.yaml",
            "workloads/active/namespace/active.yaml"
        ]
    );
    // The next publication cannot determine whether the live api Application was manually pruned.
    group["spec"]
        .as_object_mut()
        .unwrap()
        .remove("retainedProjectNamespaces");
    fs::write(&group_path, serde_saphyr::to_string(&group).unwrap()).unwrap();
    commit_all(&source, "Release retained scope after operator verification");
    run("publish-tree").assert().success();
}

#[test]
fn file_backed_values_reach_tree_and_direct_renders_with_warm_caches() {
    let fixture = fixture();
    let project = fixture.path().join("nyl");
    fs::create_dir(&project).unwrap();
    for path in ["nyl.toml", "config", "applications"] {
        fs::rename(fixture.path().join(path), project.join(path)).unwrap();
    }
    let shared = fixture.path().join("shared");
    fs::create_dir(&shared).unwrap();
    fs::write(shared.join("cluster.yaml"), "region: west\n").unwrap();
    fs::write(shared.join("platform.yaml"), "environment: first\n").unwrap();
    for (path, source) in [
        ("config/clusters/prod-eu-1.yaml", "{file: ../../../shared/cluster.yaml}"),
        (
            "config/targets/production.yaml",
            "{file: ../../../shared/platform.yaml, key: platform}",
        ),
    ] {
        let path = project.join(path);
        let contents = fs::read_to_string(&path)
            .unwrap()
            .replace("spec:\n", &format!("spec:\n  valuesFrom: [{source}]\n"));
        fs::write(path, contents).unwrap();
    }
    let release_path = project.join("applications/workloads/api.yaml");
    fs::write(
        &release_path,
        fs::read_to_string(&release_path).unwrap().replace(
            "{{ values.environment }}",
            "{{ values.platform.environment }}-{{ values.region }}",
        ),
    )
    .unwrap();
    let cache = TempDir::new().unwrap();
    let output = TempDir::new().unwrap();
    let tree = |cwd: &std::path::Path| {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(cwd)
            .env("NYL_CACHE_DIR", cache.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(["render-tree", "--offline", "--target", "production", "--output-dir"])
            .arg(output.path())
            .assert()
            .success();
        read_tree(output.path())
    };
    let first = tree(&project);
    assert!(read_resources(output.path()).contains("environment: first-west"));
    assert_eq!(tree(&project.join("config/targets")), first);
    let index: serde_json::Value =
        serde_json::from_slice(&first[&PathBuf::from("production/_nyl/index.json")]).unwrap();
    for path in ["/shared/cluster.yaml", "/shared/platform.yaml"] {
        assert!(index["inputs"][path].is_string(), "{index}");
    }

    for (args, expected) in [
        (
            vec![
                "render",
                "--offline",
                "--target",
                "production",
                "applications/workloads/api.yaml",
            ],
            "environment: first-west",
        ),
        (
            vec![
                "render",
                "--offline",
                "--release-only",
                "--target",
                "production",
                "applications/workloads/api.yaml",
            ],
            "environment: first-west",
        ),
        (vec!["validate"], "GitOps configuration is valid"),
    ] {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(&project)
            .env("NYL_CACHE_DIR", cache.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(args)
            .assert()
            .success()
            .stdout(predicate::str::contains(expected));
    }
    fs::write(shared.join("platform.yaml"), "environment: second\n").unwrap();
    fs::write(shared.join("cluster.yaml"), "region: east\n").unwrap();
    let second = tree(&project.join("config"));
    assert!(read_resources(output.path()).contains("environment: second-east"));
    assert_eq!(tree(&project), second);
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(&project)
        .env("NYL_CACHE_DIR", cache.path())
        .timeout(std::time::Duration::from_secs(30))
        .args([
            "render",
            "--offline",
            "--release-only",
            "--target",
            "production",
            "applications/workloads/api.yaml",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("environment: second-east"));

    fs::write(project.join("nyl.toml"), "[vendor]\nmode='preferred'\n").unwrap();
    for args in [vec!["vendor"], vec!["vendor", "--check"]] {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(&project)
            .env("NYL_CACHE_DIR", cache.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(args)
            .assert()
            .success()
            .stdout(predicate::str::contains("Vendor snapshot"));
    }
}

#[test]
fn file_backed_values_enforce_publication_reproducibility() {
    let (fixture, destination, _seed, _) = publication_fixture();
    let data = fixture.path().join("shared.yaml");
    fs::write(&data, "environment: committed\n").unwrap();
    let target = fixture.path().join("config/targets/production.yaml");
    fs::write(
        &target,
        fs::read_to_string(&target).unwrap().replace(
            "  values:\n    environment: production\n",
            "  valuesFrom: [{file: ../../shared.yaml}]\n",
        ),
    )
    .unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Declare shared values");
    let publish = || {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(["publish-tree", "--target", "production"])
            .assert()
    };
    publish().success();
    let repository = Repository::open_bare(destination.path()).unwrap();
    let committed = published_commit(&repository, "deploy/production").id();
    fs::write(&data, "environment: uncommitted\n").unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .timeout(std::time::Duration::from_secs(30))
        .args([
            "diff-tree",
            "--target",
            "production",
            "--against",
            "published",
            "--color",
            "never",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("+  environment: uncommitted"));
    publish()
        .failure()
        .stderr(predicate::str::contains("Local changes affect deployment target"));
    assert_eq!(published_commit(&repository, "deploy/production").id(), committed);
}

#[test]
fn partial_publication_keeps_input_evidence_of_retained_releases() {
    let (fixture, destination, _, _) = publication_fixture();
    with_publication_binding(
        &fixture,
        "          path: state/images.json\n          pointer: /api\n          carryFileFromWorktree: build/images.json\n",
    );
    add_partial_worker(&fixture);
    fs::create_dir_all(fixture.path().join("build")).unwrap();
    fs::write(fixture.path().join("build/images.json"), r#"{"api":"v1"}"#).unwrap();
    publish_production(&fixture).success();
    let index = |destination: &TempDir| -> serde_json::Value {
        serde_json::from_slice(&publication_files(destination)[&PathBuf::from("production/_nyl/index.json")]).unwrap()
    };
    let before = index(&destination);
    let evidence = before["inputs"]["@carried/state/images.json"].clone();
    assert!(evidence.is_string(), "{before}");
    let worker = fixture.path().join("applications/workloads/worker.yaml");
    fs::write(&worker, fs::read_to_string(&worker).unwrap().replace("old", "new")).unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Update worker");
    scoped_publish(&fixture, &["--release", "workloads/worker"]).success();
    let after = index(&destination);
    assert_eq!(after["inputs"]["@carried/state/images.json"], evidence);
    assert_eq!(
        after["compilation"]["releases"]["workloads/api"]["inputs"]["@carried/state/images.json"],
        evidence
    );
}

#[test]
fn partial_publication_reports_unselected_new_releases() {
    let (fixture, destination, _, _) = publication_fixture();
    publish_production(&fixture).success();
    add_partial_worker(&fixture);
    change_partial_api(&fixture);
    scoped_publish(&fixture, &["--release", "workloads/api"])
        .success()
        .stdout(predicate::str::contains(
            "Not published (unselected new Release): workloads/worker",
        ));
    assert!(!publication_files(&destination)
        .keys()
        .any(|path| path.starts_with("production/workloads/worker")));
}

/// Catches a direct target generating Argo CD objects, needing an ArgoCDInstance,
/// or losing its ownership identity: with explicit instances declared, a target
/// that declares `reconciler: {direct: {}}` needs no `instanceRef`, renders its
/// Release directories and index, and no catalog, Application, or AppProject.
#[test]
fn direct_targets_render_a_tree_without_argocd_objects_and_need_no_instance() {
    let fixture = fixture();
    fs::create_dir_all(fixture.path().join("config/argocd-instances")).unwrap();
    fs::write(
        fixture.path().join("config/argocd-instances/central.yaml"),
        "apiVersion: k8s.gitops.nyl/v1\nkind: ArgoCDInstance\nmetadata:\n  name: central\nspec:\n  clusterRef:\n    name: prod-eu-1\n",
    )
    .unwrap();
    let target_path = fixture.path().join("config/targets/production.yaml");
    let target = fs::read_to_string(&target_path)
        .unwrap()
        .replace("  reconciler: {argocd: {}}\n", "  reconciler:\n    direct: {}\n");
    fs::write(&target_path, target).unwrap();
    // The cluster is declared with the context a direct target is applied through.
    let cluster_path = fixture.path().join("config/clusters/prod-eu-1.yaml");
    let cluster = fs::read_to_string(&cluster_path).unwrap();
    fs::write(cluster_path, format!("{cluster}  live:\n    context: prod\n")).unwrap();

    let output = fixture.path().join("deploy");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();
    let tree = read_tree(&output);
    let paths = tree
        .keys()
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(
        paths.iter().any(|path| path.starts_with("production/workloads/api/")),
        "{paths:?}"
    );
    assert!(
        !paths
            .iter()
            .any(|path| path.contains("_nyl/catalog") || path.contains("appproject")),
        "{paths:?}"
    );
    let index = String::from_utf8(tree[&PathBuf::from("production/_nyl/index.json")].clone()).unwrap();
    assert!(index.contains("\"reconciler\": \"direct\""), "{index}");
}

/// Catches the exclusivity of the declaration going unvalidated: a target
/// that names both reconcilers, or a direct one that customizes a catalog it
/// does not generate, is refused with what to remove.
#[test]
fn a_target_with_two_reconcilers_or_a_direct_catalog_is_rejected() {
    for (reconciler, extra, message) in [
        (
            "  reconciler: {argocd: {}, direct: {}}\n",
            "",
            "NYL-TARGET-RECONCILER-AMBIGUOUS",
        ),
        (
            "  reconciler: {direct: {}}\n",
            "  catalogApplication:\n    enabled: false\n",
            "generates no catalog Application",
        ),
    ] {
        let fixture = fixture();
        let target_path = fixture.path().join("config/targets/production.yaml");
        let target = fs::read_to_string(&target_path)
            .unwrap()
            .replace("  reconciler: {argocd: {}}\n", &format!("{reconciler}{extra}"));
        fs::write(&target_path, target).unwrap();
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .args(["validate"])
            .assert()
            .failure()
            .stderr(predicate::str::contains(message));
    }
}

/// Catches a target whose reconciler is implied or spelled the removed way
/// being accepted: the command refuses it with the stable code and a fix that
/// shows the explicit form, and a reconciler that names no member is the same
/// as none.
#[test]
fn a_target_must_declare_its_reconciler_explicitly() {
    for (reconciler, code, fix) in [
        ("", "NYL-TARGET-RECONCILER-MISSING", "reconciler: {direct: {}}"),
        (
            "  reconciler: {}\n",
            "NYL-TARGET-RECONCILER-MISSING",
            "reconciler: {argocd: {}}",
        ),
        (
            "  argocdRef:\n    name: central\n",
            "NYL-TARGET-ARGOCD-REF-REMOVED",
            "reconciler: {argocd: {instanceRef: {name: <instance>}}}",
        ),
    ] {
        let fixture = fixture();
        let target_path = fixture.path().join("config/targets/production.yaml");
        let target = fs::read_to_string(&target_path)
            .unwrap()
            .replace("  reconciler: {argocd: {}}\n", reconciler);
        fs::write(&target_path, target).unwrap();
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .args(["validate"])
            .assert()
            .failure()
            .stderr(predicate::str::contains(code))
            .stderr(predicate::str::contains(fix));
    }
}

/// Catches `argocd: {}` ceasing to select the implicit target-local instance,
/// or an instance being named where none is declared: without explicit
/// instances, the Argo CD target renders its catalog Application into the
/// workload Cluster's `argocd` namespace, and `instanceRef` has nothing to
/// refer to.
#[test]
fn an_argocd_reconciler_without_explicit_instances_uses_the_implicit_instance() {
    let fixture = fixture();
    let output = fixture.path().join("deploy");
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.to_str().unwrap(),
        ])
        .assert()
        .success();
    let catalog = fs::read_to_string(
        output.join("production/_nyl/catalog/application.argoproj.io/argocd/production-catalog.yaml"),
    )
    .unwrap();
    assert!(catalog.contains("namespace: argocd"), "{catalog}");

    let target_path = fixture.path().join("config/targets/production.yaml");
    let target = fs::read_to_string(&target_path).unwrap().replace(
        "  reconciler: {argocd: {}}\n",
        "  reconciler: {argocd: {instanceRef: {name: central}}}\n",
    );
    fs::write(target_path, target).unwrap();
    Command::cargo_bin("nyl")
        .unwrap()
        .current_dir(fixture.path())
        .args(["validate"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("NYL-TARGET-ARGOCD-INSTANCE-UNDECLARED"))
        .stderr(predicate::str::contains("reconciler: {argocd: {}}"));
}

/// Catches a target changing reconciler by a publication: removing an Argo CD
/// target's catalog could make its self-managing catalog delete the workloads, so
/// the index refuses the other reconciler's tree with a stable code.
#[test]
fn a_target_does_not_change_reconciler_by_a_publication() {
    let fixture = fixture();
    let output = fixture.path().join("deploy");
    let render = |fixture: &TempDir| {
        Command::cargo_bin("nyl")
            .unwrap()
            .current_dir(fixture.path())
            .args([
                "render-tree",
                "--target",
                "production",
                "--output-dir",
                output.to_str().unwrap(),
            ])
            .assert()
    };
    render(&fixture).success();
    let target_path = fixture.path().join("config/targets/production.yaml");
    let target = fs::read_to_string(&target_path)
        .unwrap()
        .replace("  reconciler: {argocd: {}}\n", "  reconciler:\n    direct: {}\n");
    fs::write(&target_path, target).unwrap();
    render(&fixture)
        .failure()
        .stderr(predicate::str::contains("NYL-TREE-RECONCILER-CHANGED"));
}

// Helm `lookup` from the target's last publication. These tests run the real
// `helm` binary the project pins.

const LOOKUP_CA_TEMPLATE: &str = r#"{{- $ca := lookup "v1" "Secret" .Release.Namespace "lookup-ca" }}
apiVersion: v1
kind: Secret
metadata:
  name: lookup-ca
  namespace: {{ .Release.Namespace }}
type: Opaque
data:
{{- if $ca }}
  ca.crt: {{ index $ca.data "ca.crt" }}
{{- else }}
  ca.crt: {{ (genCA "lookup-ca" 365).Cert | b64enc }}
{{- end }}
"#;

/// Reads another Release's Secret, which `lookup` must not see.
const LOOKUP_SCOPE_TEMPLATE: &str = r#"{{- $other := lookup "v1" "Secret" "plain" "lookup-ca" }}
apiVersion: v1
kind: ConfigMap
metadata:
  name: scope
  namespace: {{ .Release.Namespace }}
data:
  otherReleaseSecretVisible: {{ not (empty $other) | quote }}
"#;

/// A target whose `lookup` Release declares `spec.lookup` and whose `plain`
/// Release renders the same chart without it, with a committed source.
fn lookup_fixture() -> (TempDir, TempDir, TempDir) {
    let (fixture, destination, seed, _) = publication_fixture();
    let chart = fixture.path().join("charts/ca-chart");
    fs::create_dir_all(chart.join("templates")).unwrap();
    fs::write(
        chart.join("Chart.yaml"),
        "apiVersion: v2\nname: ca-chart\nversion: 0.1.0\n",
    )
    .unwrap();
    fs::write(chart.join("templates/ca.yaml"), LOOKUP_CA_TEMPLATE).unwrap();
    fs::write(chart.join("templates/scope.yaml"), LOOKUP_SCOPE_TEMPLATE).unwrap();
    for (release, lookup) in [("lookup", "  lookup: true\n"), ("plain", "")] {
        fs::write(
            fixture.path().join(format!("applications/workloads/{release}.yaml")),
            format!(
                "apiVersion: k8s.nyl/v1\nkind: Release\nmetadata:\n  name: {release}\n  namespace: {release}\n---\napiVersion: k8s.nyl/v1\nkind: HelmChart\nmetadata:\n  name: {release}\n  namespace: {release}\nspec:\n  chart:\n    name: ./charts/ca-chart\n{lookup}"
            ),
        )
        .unwrap();
    }
    commit_all(&Repository::open(fixture.path()).unwrap(), "Add the lookup releases");
    (fixture, destination, seed)
}

/// The CA a release published: the `ca.crt` of its Secret.
fn published_ca(destination: &TempDir, release: &str) -> String {
    let repository = Repository::open_bare(destination.path()).unwrap();
    let commit = published_commit(&repository, "deploy/production");
    let bytes = published_file(
        &repository,
        &commit,
        &format!("production/workloads/{release}/secret/{release}/lookup-ca.yaml"),
    );
    let secret: serde_json::Value = serde_saphyr::from_str(&String::from_utf8(bytes).unwrap()).unwrap();
    secret["data"]["ca.crt"]
        .as_str()
        .expect("the Secret holds a CA")
        .to_owned()
}

fn nyl_with_cache(fixture: &TempDir, cache: &TempDir) -> Command {
    let mut command = Command::cargo_bin("nyl").unwrap();
    command
        .current_dir(fixture.path())
        .env("NYL_CACHE_DIR", cache.path())
        .timeout(std::time::Duration::from_secs(120));
    command
}

/// The CA of a release as `nyl render` prints it.
fn rendered_ca(fixture: &TempDir, cache: &TempDir, release: &str, extra: &[&str]) -> String {
    let assert = nyl_with_cache(fixture, cache)
        .args([
            "render",
            &format!("applications/workloads/{release}.yaml"),
            "--target",
            "production",
        ])
        .args(extra)
        .assert()
        .success();
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let secret = serde_saphyr::from_multiple::<serde_json::Value>(&stdout)
        .unwrap()
        .into_iter()
        .find(|document| document["kind"] == "Secret")
        .expect("the release renders its Secret");
    secret["data"]["ca.crt"].as_str().unwrap().to_owned()
}

fn publish_with_cache(fixture: &TempDir, cache: &TempDir) {
    nyl_with_cache(fixture, cache)
        .args(["publish-tree", "--target", "production"])
        .assert()
        .success();
}

/// Catches a Cilium-style CA being regenerated whenever the render cache is
/// cold: once the CA is published, every command that renders the target reads
/// it back, whether it is cold-cache `publish-tree`, `render`, or `diff-tree`.
#[test]
fn test_lookup_keeps_a_published_ca_across_cold_cache_renders() {
    let (fixture, destination, _seed) = lookup_fixture();
    publish_with_cache(&fixture, &TempDir::new().unwrap());
    let ca = published_ca(&destination, "lookup");
    assert!(!ca.is_empty());

    // A source change elsewhere, published from a cold cache, keeps the CA.
    let api = fixture.path().join("applications/workloads/api.yaml");
    let changed = fs::read_to_string(&api)
        .unwrap()
        .replace("\ndata:\n", "\ndata:\n  revision: second\n");
    fs::write(&api, changed).unwrap();
    commit_all(&Repository::open(fixture.path()).unwrap(), "Change the api");
    publish_with_cache(&fixture, &TempDir::new().unwrap());
    assert_eq!(published_ca(&destination, "lookup"), ca);

    // `lookup` sees only its own Release: the `plain` Release's published
    // Secret is invisible to it, though the publication holds it.
    assert!(!published_ca(&destination, "plain").is_empty());
    let repository = Repository::open_bare(destination.path()).unwrap();
    let scope = published_file(
        &repository,
        &published_commit(&repository, "deploy/production"),
        "production/workloads/lookup/configmap/lookup/scope.yaml",
    );
    let scope: serde_json::Value = serde_saphyr::from_str(&String::from_utf8(scope).unwrap()).unwrap();
    assert_eq!(scope["data"]["otherReleaseSecretVisible"], "false");

    // Direct commands read the same publication.
    assert_eq!(rendered_ca(&fixture, &TempDir::new().unwrap(), "lookup", &[]), ca);
    nyl_with_cache(&fixture, &TempDir::new().unwrap())
        .args([
            "diff-tree",
            "--target",
            "production",
            "--against",
            "published",
            "--color",
            "never",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("workloads/plain/secret/plain/lookup-ca.yaml"))
        .stdout(predicate::str::contains("workloads/lookup/").not());

    // A release that does not declare `lookup` regenerates its CA every render.
    assert_ne!(
        rendered_ca(&fixture, &TempDir::new().unwrap(), "plain", &[]),
        rendered_ca(&fixture, &TempDir::new().unwrap(), "plain", &[])
    );
}

/// Catches a render made outside every group (`--defaults-only`, which finds nothing and so
/// generates a CA) being reused for the published Release by a warm cache: the Helm layer's
/// record names where the Release was published, and that must be part of its key, or the
/// next `publish-tree` would publish the generated CA and rotate it.
#[test]
fn test_a_scopeless_render_is_never_reused_for_the_published_release() {
    let (fixture, destination, _seed) = lookup_fixture();
    publish_with_cache(&fixture, &TempDir::new().unwrap());
    let ca = published_ca(&destination, "lookup");

    let warm = TempDir::new().unwrap();
    let scopeless = rendered_ca(&fixture, &warm, "lookup", &["--defaults-only"]);
    assert_ne!(
        scopeless, ca,
        "outside every group nothing is found, so a CA is generated"
    );
    assert_eq!(
        rendered_ca(&fixture, &warm, "lookup", &[]),
        ca,
        "the published Release reads its CA, whatever the warm cache holds"
    );
    // The cache that holds the scope-less record publishes nothing new.
    publish_with_cache(&fixture, &warm);
    assert_eq!(published_ca(&destination, "lookup"), ca);
}

/// Catches rotation being impossible, or leaking into other renders: the named
/// object reads as absent for one render, so the CA regenerates; the next
/// publication then keeps the new CA.
#[test]
fn test_refresh_lookup_regenerates_one_object_for_one_render() {
    let (fixture, destination, _seed) = lookup_fixture();
    publish_with_cache(&fixture, &TempDir::new().unwrap());
    let ca = published_ca(&destination, "lookup");
    let rotated = rendered_ca(
        &fixture,
        &TempDir::new().unwrap(),
        "lookup",
        &["--refresh-lookup", "Secret/lookup/lookup-ca"],
    );
    assert_ne!(rotated, ca, "the refreshed CA is generated again");
    assert_eq!(rendered_ca(&fixture, &TempDir::new().unwrap(), "lookup", &[]), ca);

    // Rotation through the publication: the new CA is published and then kept.
    nyl_with_cache(&fixture, &TempDir::new().unwrap())
        .args([
            "publish-tree",
            "--target",
            "production",
            "--refresh-lookup",
            "Secret/lookup/lookup-ca",
        ])
        .assert()
        .success();
    let published = published_ca(&destination, "lookup");
    assert_ne!(published, ca);
    publish_with_cache(&fixture, &TempDir::new().unwrap());
    assert_eq!(published_ca(&destination, "lookup"), published);
}

/// Catches a mistyped `--refresh-lookup` being silent: a reference that hides no object a chart
/// looked up changes nothing, so the command says so, once, with a stable code. A reference
/// that does hide one is not reported.
#[test]
fn test_an_unmatched_refresh_lookup_reference_is_reported() {
    let (fixture, _destination, _seed) = lookup_fixture();
    publish_with_cache(&fixture, &TempDir::new().unwrap());
    let render = |reference: &str| {
        nyl_with_cache(&fixture, &TempDir::new().unwrap())
            .args([
                "render",
                "applications/workloads/lookup.yaml",
                "--target",
                "production",
                "--refresh-lookup",
                reference,
            ])
            .assert()
            .success()
    };
    render("Secret/lookup/lookup-cs")
        .stderr(predicate::str::contains("NYL-HELM-LOOKUP-REFRESH-UNMATCHED"))
        .stderr(predicate::str::contains("Secret/lookup/lookup-cs"));
    render("Secret/lookup/lookup-ca").stderr(predicate::str::contains("NYL-HELM-LOOKUP-REFRESH-UNMATCHED").not());
}

/// Catches the first render, before anything is published, failing: with no
/// publication the lookups are absent and the chart generates.
#[test]
fn test_lookup_generates_before_the_release_is_published() {
    let (fixture, _destination, _seed) = lookup_fixture();
    let ca = rendered_ca(&fixture, &TempDir::new().unwrap(), "lookup", &[]);
    assert!(!ca.is_empty());
}

/// Catches an unreadable publication reading as an absent one, which would
/// silently regenerate a CA: a publication that was never fetched for an
/// offline render, or whose files do not match its index, is an error with a
/// stable code.
#[test]
fn test_lookup_reports_a_publication_it_cannot_read() {
    let (fixture, destination, _seed) = lookup_fixture();
    publish_with_cache(&fixture, &TempDir::new().unwrap());

    nyl_with_cache(&fixture, &TempDir::new().unwrap())
        .args([
            "render",
            "applications/workloads/lookup.yaml",
            "--target",
            "production",
            "--offline",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("NYL-HELM-LOOKUP-SNAPSHOT-UNAVAILABLE"));

    // Corrupt: a published file no longer matches the ownership index.
    let checkout = TempDir::new().unwrap();
    let clone = Repository::clone(destination.path().to_str().unwrap(), checkout.path()).unwrap();
    let mut config = clone.config().unwrap();
    config.set_str("user.name", "Nyl Tests").unwrap();
    config.set_str("user.email", "nyl-tests@example.invalid").unwrap();
    let remote_branch = clone
        .find_branch("origin/deploy/production", git2::BranchType::Remote)
        .unwrap();
    let commit = remote_branch.get().peel_to_commit().unwrap();
    clone.branch("deploy/production", &commit, true).unwrap();
    clone.set_head("refs/heads/deploy/production").unwrap();
    clone
        .checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
        .unwrap();
    fs::write(
        checkout.path().join("production/workloads/lookup/secret/lookup/lookup-ca.yaml"),
        "apiVersion: v1\nkind: Secret\nmetadata:\n  name: lookup-ca\n  namespace: lookup\ndata:\n  ca.crt: dGFtcGVyZWQ=\n",
    )
    .unwrap();
    commit_all(&clone, "Tamper");
    clone
        .find_remote("origin")
        .unwrap()
        .push(&["refs/heads/deploy/production:refs/heads/deploy/production"], None)
        .unwrap();
    nyl_with_cache(&fixture, &TempDir::new().unwrap())
        .args(["render", "applications/workloads/lookup.yaml", "--target", "production"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("NYL-HELM-LOOKUP-SNAPSHOT-UNAVAILABLE"))
        .stderr(predicate::str::contains("does not match its digest"));
}

/// Catches a cached render depending on an assumed lookup result: a render
/// cached before the CA was published is not reused once the publication holds
/// one, while an unchanged publication keeps being served from the cache.
#[test]
fn test_cached_renders_revalidate_what_their_charts_looked_up() {
    let (fixture, destination, _seed) = lookup_fixture();
    let warm = TempDir::new().unwrap();
    let before_publication = rendered_ca(&fixture, &warm, "lookup", &[]);

    publish_with_cache(&fixture, &TempDir::new().unwrap());
    let published = published_ca(&destination, "lookup");
    assert_ne!(
        published, before_publication,
        "the cold publication generated its own CA"
    );
    assert_eq!(
        rendered_ca(&fixture, &warm, "lookup", &[]),
        published,
        "the warm cache holds a render from before the publication, which its lookups no longer match"
    );

    nyl_with_cache(&fixture, &warm)
        .env("RUST_LOG", "nyl_render=debug")
        .args(["render", "applications/workloads/lookup.yaml", "--target", "production"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Reusing cached"));
}

/// Catches a chart that declares `lookup` failing where there is nothing to read:
/// without a target the lookups are absent, and the chart generates.
#[test]
fn test_lookup_without_a_target_finds_nothing_and_generates() {
    let fixture = TempDir::new().unwrap();
    fs::write(fixture.path().join("nyl.toml"), "").unwrap();
    let chart = fixture.path().join("charts/ca-chart");
    fs::create_dir_all(chart.join("templates")).unwrap();
    fs::write(
        chart.join("Chart.yaml"),
        "apiVersion: v2\nname: ca-chart\nversion: 0.1.0\n",
    )
    .unwrap();
    fs::write(chart.join("templates/ca.yaml"), LOOKUP_CA_TEMPLATE).unwrap();
    fs::write(
        fixture.path().join("lookup.yaml"),
        "apiVersion: k8s.nyl/v1\nkind: HelmChart\nmetadata:\n  name: lookup\n  namespace: lookup\nspec:\n  chart:\n    name: ./charts/ca-chart\n  lookup: true\n",
    )
    .unwrap();
    let cache = TempDir::new().unwrap();
    let assert = nyl_with_cache(&fixture, &cache)
        .args([
            "render",
            "lookup.yaml",
            "--kube-version",
            "1.31.4",
            "--kube-api-versions",
            "v1",
        ])
        .assert()
        .success();
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    assert!(
        stdout.contains("kind: Secret") && stdout.contains("ca.crt: "),
        "{stdout}"
    );
}

/// The `lookup` fixture plus a local component `example/v1/CaChart` (the same chart as the
/// HelmChart releases) invoked by a `comp` Release. `contract` is the component's
/// `nyl-component.yaml` content, `annotation` the invocation's `k8s.nyl/helm-lookup`.
fn component_lookup_fixture(contract: Option<&str>, annotation: Option<&str>) -> (TempDir, TempDir, TempDir) {
    let (fixture, destination, seed) = lookup_fixture();
    let component = fixture.path().join("components/example/v1/CaChart");
    fs::create_dir_all(component.join("templates")).unwrap();
    fs::write(
        component.join("Chart.yaml"),
        "apiVersion: v2\nname: ca-chart\nversion: 0.1.0\n",
    )
    .unwrap();
    fs::write(component.join("templates/ca.yaml"), LOOKUP_CA_TEMPLATE).unwrap();
    if let Some(contract) = contract {
        fs::write(
            component.join("nyl-component.yaml"),
            format!("apiVersion: components.nyl/v1alpha1\n{contract}"),
        )
        .unwrap();
    }
    write_component_release(&fixture, annotation);
    commit_all(&Repository::open(fixture.path()).unwrap(), "Add the lookup component");
    (fixture, destination, seed)
}

fn write_component_release(fixture: &TempDir, annotation: Option<&str>) {
    let annotations = annotation.map_or(String::new(), |value| {
        format!("  annotations:\n    k8s.nyl/helm-lookup: {value}\n")
    });
    fs::write(
        fixture.path().join("applications/workloads/comp.yaml"),
        format!(
            "apiVersion: k8s.nyl/v1\nkind: Release\nmetadata:\n  name: comp\n  namespace: comp\n---\napiVersion: components.k8s.nyl/v1\nkind: example/v1/CaChart\nmetadata:\n  name: comp\n  namespace: comp\n{annotations}"
        ),
    )
    .unwrap();
}

fn render_stderr(fixture: &TempDir, release: &str) -> String {
    let assert = nyl_with_cache(fixture, &TempDir::new().unwrap())
        .args([
            "render",
            &format!("applications/workloads/{release}.yaml"),
            "--target",
            "production",
        ])
        .assert()
        .success();
    String::from_utf8(assert.get_output().stderr.clone()).unwrap()
}

/// Catches a component's `lookup: true` in nyl-component.yaml not reaching the lookup
/// machinery: the published CA must be read back by every later render.
#[test]
fn test_a_component_enables_lookup_in_nyl_component_yaml() {
    let (fixture, destination, _seed) = component_lookup_fixture(Some("lookup: true\n"), None);
    publish_with_cache(&fixture, &TempDir::new().unwrap());
    let ca = published_ca(&destination, "comp");
    assert_eq!(rendered_ca(&fixture, &TempDir::new().unwrap(), "comp", &[]), ca);
}

/// Catches the annotation not taking precedence: `"false"` turns off what nyl-component.yaml
/// enables, so the CA generates again, and the render cache keeps the two apart.
#[test]
fn test_the_false_annotation_overrides_nyl_component_yaml() {
    let (fixture, destination, _seed) = component_lookup_fixture(Some("lookup: true\n"), None);
    publish_with_cache(&fixture, &TempDir::new().unwrap());
    let ca = published_ca(&destination, "comp");
    let warm = TempDir::new().unwrap();
    assert_eq!(rendered_ca(&fixture, &warm, "comp", &[]), ca);

    write_component_release(&fixture, Some("\"false\""));
    assert_ne!(
        rendered_ca(&fixture, &warm, "comp", &[]),
        ca,
        "a warm cache from the enabled render is not reused for the disabled one"
    );
    write_component_release(&fixture, None);
    assert_eq!(rendered_ca(&fixture, &warm, "comp", &[]), ca);
}

/// Catches the annotation working only for local components with a contract: a Component
/// whose chart ships no nyl-component.yaml is enabled by the annotation alone.
#[test]
fn test_the_true_annotation_enables_lookup_without_nyl_component_yaml() {
    let (fixture, destination, _seed) = component_lookup_fixture(None, Some("\"true\""));
    publish_with_cache(&fixture, &TempDir::new().unwrap());
    let ca = published_ca(&destination, "comp");
    assert_eq!(rendered_ca(&fixture, &TempDir::new().unwrap(), "comp", &[]), ca);
}

/// Catches an annotation value Nyl cannot read being guessed at.
#[test]
fn test_an_invalid_helm_lookup_annotation_fails_with_its_code() {
    let (fixture, _destination, _seed) = component_lookup_fixture(None, Some("\"yes\""));
    nyl_with_cache(&fixture, &TempDir::new().unwrap())
        .args(["render", "applications/workloads/comp.yaml", "--target", "production"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("NYL-HELM-LOOKUP-ANNOTATION-INVALID"));
}

/// Catches a chart that calls `lookup` without opting in rendering silently, and the opt-outs
/// (and opt-ins) not silencing the warning.
#[test]
fn test_a_chart_calling_lookup_without_opting_in_warns_until_declared() {
    // A target renders all of its Releases, so each assertion names its owner.
    let (fixture, _destination, _seed) = component_lookup_fixture(None, None);
    let warns =
        |owner: &str| render_stderr(&fixture, "plain").contains(&format!("NYL-HELM-LOOKUP-UNDECLARED: {owner}"));
    let stderr = render_stderr(&fixture, "plain");
    assert!(
        stderr.contains("NYL-HELM-LOOKUP-UNDECLARED: HelmChart 'plain'"),
        "{stderr}"
    );
    assert!(
        stderr.contains("NYL-HELM-LOOKUP-UNDECLARED: Component 'comp'"),
        "{stderr}"
    );
    assert!(
        stderr.contains("spec.lookup") && stderr.contains("k8s.nyl/helm-lookup"),
        "{stderr}"
    );
    assert!(
        !stderr.contains("NYL-HELM-LOOKUP-UNDECLARED: HelmChart 'lookup'"),
        "a chart that enables lookup does not warn: {stderr}"
    );

    // Opting out renders without lookup and says nothing.
    let plain = fixture.path().join("applications/workloads/plain.yaml");
    let declared = fs::read_to_string(&plain).unwrap() + "  lookup: false\n";
    fs::write(&plain, declared).unwrap();
    assert!(!warns("HelmChart 'plain'"));
    assert!(warns("Component 'comp'"));
    for annotation in ["\"false\"", "\"true\""] {
        write_component_release(&fixture, Some(annotation));
        assert!(!warns("Component 'comp'"), "{annotation}");
    }
}

/// An HTTP server for the files of a directory, on 127.0.0.1, until dropped.
struct StaticServer {
    port: u16,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl StaticServer {
    fn start(directory: PathBuf) -> Self {
        use std::io::{Read, Write};
        use std::sync::atomic::Ordering;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") && stream.read_exact(&mut byte).is_ok() {
                    head.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&head);
                let path = head.split_whitespace().nth(1).unwrap_or("/").trim_start_matches('/');
                let response = match fs::read(directory.join(path)) {
                    Ok(body) => [
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .into_bytes(),
                        body,
                    ]
                    .concat(),
                    Err(_) => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
                };
                let _ = stream.write_all(&response);
            }
        });
        Self {
            port,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for StaticServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// A Helm repository (`index.yaml` and `ca-chart-0.1.0.tgz`) of the fixture's `ca-chart`, so
/// the chart is pulled as a packaged `.tgz`, as a repository or OCI chart is.
fn ca_chart_repository(fixture: &TempDir) -> (TempDir, StaticServer) {
    let repository = TempDir::new().unwrap();
    let status = std::process::Command::new("helm")
        .arg("package")
        .arg(fixture.path().join("charts/ca-chart"))
        .arg("-d")
        .arg(repository.path())
        .output()
        .unwrap();
    assert!(status.status.success(), "{}", String::from_utf8_lossy(&status.stderr));
    fs::write(
        repository.path().join("index.yaml"),
        "apiVersion: v1\nentries:\n  ca-chart:\n    - apiVersion: v2\n      name: ca-chart\n      version: 0.1.0\n      urls:\n        - ca-chart-0.1.0.tgz\ngenerated: \"2024-01-01T00:00:00Z\"\n",
    )
    .unwrap();
    let server = StaticServer::start(repository.path().to_path_buf());
    (repository, server)
}

fn write_release_file(fixture: &TempDir, release: &str, resource: &str) {
    fs::write(
        fixture.path().join(format!("applications/workloads/{release}.yaml")),
        format!(
            "apiVersion: k8s.nyl/v1\nkind: Release\nmetadata:\n  name: {release}\n  namespace: {release}\n---\n{resource}"
        ),
    )
    .unwrap();
}

/// Catches the undeclared warning being blind to charts a repository or registry provides, which
/// Nyl holds as a packaged `.tgz` named by a hash, and an annotation not reaching a remote
/// shortcut Component.
#[test]
fn test_a_repository_chart_calling_lookup_warns_by_its_chart_name_and_a_shortcut_opts_in() {
    let (fixture, destination, _seed) = lookup_fixture();
    let (_repository, server) = ca_chart_repository(&fixture);
    let url = server.url();
    let repo_chart = |lookup: &str| {
        format!(
            "apiVersion: k8s.nyl/v1\nkind: HelmChart\nmetadata:\n  name: repo\n  namespace: repo\nspec:\n  chart:\n    repository: {url}\n    name: ca-chart\n    version: 0.1.0\n{lookup}"
        )
    };
    let shortcut = |annotation: &str| {
        format!(
            "apiVersion: components.k8s.nyl/v1\nkind: \"{url}#ca-chart@0.1.0\"\nmetadata:\n  name: shortcut\n  namespace: shortcut\n{annotation}"
        )
    };
    write_release_file(&fixture, "repo", &repo_chart(""));
    write_release_file(&fixture, "shortcut", &shortcut(""));
    commit_all(
        &Repository::open(fixture.path()).unwrap(),
        "Add the repository releases",
    );

    let stderr = render_stderr(&fixture, "repo");
    assert!(
        stderr.contains("NYL-HELM-LOOKUP-UNDECLARED: HelmChart 'repo' renders chart 'ca-chart'"),
        "{stderr}"
    );
    assert!(stderr.contains("ca-chart/templates/ca.yaml"), "{stderr}");
    assert!(
        stderr.contains("NYL-HELM-LOOKUP-UNDECLARED: Component 'shortcut' (")
            && stderr.contains("renders chart 'ca-chart'"),
        "{stderr}"
    );

    write_release_file(&fixture, "repo", &repo_chart("  lookup: false\n"));
    assert!(
        !render_stderr(&fixture, "repo").contains("NYL-HELM-LOOKUP-UNDECLARED: HelmChart 'repo'"),
        "declaring lookup: false silences it for a repository chart too"
    );

    write_release_file(
        &fixture,
        "shortcut",
        &shortcut("  annotations:\n    k8s.nyl/helm-lookup: \"true\"\n"),
    );
    assert!(!render_stderr(&fixture, "repo").contains("NYL-HELM-LOOKUP-UNDECLARED: Component 'shortcut'"));
    commit_all(&Repository::open(fixture.path()).unwrap(), "Declare lookup");
    publish_with_cache(&fixture, &TempDir::new().unwrap());
    let ca = published_ca(&destination, "shortcut");
    assert_eq!(
        rendered_ca(&fixture, &TempDir::new().unwrap(), "shortcut", &[]),
        ca,
        "the annotation turned lookup on for the remote shortcut"
    );
}

/// Catches an unquoted `k8s.nyl/helm-lookup: true` failing in the generic annotation parse
/// without the code or the fix.
#[test]
fn test_an_unquoted_helm_lookup_annotation_fails_with_its_code() {
    let (fixture, _destination, _seed) = component_lookup_fixture(None, Some("true"));
    nyl_with_cache(&fixture, &TempDir::new().unwrap())
        .args(["render", "applications/workloads/comp.yaml", "--target", "production"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("NYL-HELM-LOOKUP-ANNOTATION-INVALID"))
        .stderr(predicate::str::contains("quoted"));
}

/// An alias `aliases.example/v1/CaAlias` for the fixture's component, invoked by an `alias`
/// Release with the given `k8s.nyl/helm-lookup` annotation.
fn add_alias_release(fixture: &TempDir, annotation: Option<&str>) {
    let config = fixture.path().join("nyl.toml");
    let existing = fs::read_to_string(&config).unwrap();
    if !existing.contains("aliases") {
        fs::write(
            &config,
            format!("{existing}\n[project.aliases]\n\"aliases.example/v1/CaAlias\" = \"example/v1/CaChart\"\n"),
        )
        .unwrap();
    }
    let annotations = annotation.map_or(String::new(), |value| {
        format!("  annotations:\n    k8s.nyl/helm-lookup: {value}\n")
    });
    write_release_file(
        fixture,
        "alias",
        &format!(
            "apiVersion: aliases.example/v1\nkind: CaAlias\nmetadata:\n  name: alias\n  namespace: alias\n{annotations}"
        ),
    );
    commit_all(&Repository::open(fixture.path()).unwrap(), "Add the alias release");
}

/// Catches the annotation (and the undeclared warning) not applying to an aliased kind.
#[test]
fn test_the_annotation_applies_to_an_aliased_component() {
    let (fixture, destination, _seed) = component_lookup_fixture(None, None);
    add_alias_release(&fixture, None);
    assert!(
        render_stderr(&fixture, "alias").contains("NYL-HELM-LOOKUP-UNDECLARED: Component 'alias'"),
        "an aliased component that calls lookup undeclared warns"
    );
    add_alias_release(&fixture, Some("\"true\""));
    publish_with_cache(&fixture, &TempDir::new().unwrap());
    let ca = published_ca(&destination, "alias");
    assert_eq!(rendered_ca(&fixture, &TempDir::new().unwrap(), "alias", &[]), ca);

    add_alias_release(&fixture, Some("\"false\""));
    assert_ne!(rendered_ca(&fixture, &TempDir::new().unwrap(), "alias", &[]), ca);
}

/// Flipping `lookup` in a component's nyl-component.yaml from `false` to `true` under a warm
/// cache must not reuse the render made without lookup.
fn assert_contract_flip_invalidates_a_warm_cache(release: &str) {
    let (fixture, destination, _seed) = component_lookup_fixture(Some("lookup: false\n"), None);
    add_alias_release(&fixture, None);
    publish_with_cache(&fixture, &TempDir::new().unwrap());
    let published = published_ca(&destination, release);
    let warm = TempDir::new().unwrap();
    assert_ne!(
        rendered_ca(&fixture, &warm, release, &[]),
        published,
        "with lookup off the CA is generated, not read back"
    );
    fs::write(
        fixture.path().join("components/example/v1/CaChart/nyl-component.yaml"),
        "apiVersion: components.nyl/v1alpha1\nlookup: true\n",
    )
    .unwrap();
    assert_eq!(
        rendered_ca(&fixture, &warm, release, &[]),
        published,
        "the warm cache holds a render made before nyl-component.yaml turned lookup on"
    );
}

#[test]
fn test_flipping_lookup_in_nyl_component_yaml_invalidates_a_warm_cache() {
    assert_contract_flip_invalidates_a_warm_cache("comp");
}

/// Catches the Release cache recording the directory of a component but not of an aliased one.
#[test]
fn test_flipping_lookup_in_an_aliased_components_contract_invalidates_a_warm_cache() {
    assert_contract_flip_invalidates_a_warm_cache("alias");
}

/// Catches a Component emitted by a chart (depth 2) not reading the Release's objects, or its
/// cached render not being revalidated against the publication.
#[test]
fn test_a_nested_component_with_lookup_reads_the_release_and_is_revalidated() {
    let (fixture, destination, _seed) = component_lookup_fixture(None, None);
    let outer = fixture.path().join("components/example/v1/Outer");
    fs::create_dir_all(outer.join("templates")).unwrap();
    fs::write(
        outer.join("Chart.yaml"),
        "apiVersion: v2\nname: outer\nversion: 0.1.0\n",
    )
    .unwrap();
    fs::write(
        outer.join("templates/inner.yaml"),
        "apiVersion: components.k8s.nyl/v1\nkind: example/v1/CaChart\nmetadata:\n  name: {{ .Release.Name }}\n  namespace: {{ .Release.Namespace }}\n  annotations:\n    k8s.nyl/helm-lookup: \"true\"\n",
    )
    .unwrap();
    write_release_file(
        &fixture,
        "nested",
        "apiVersion: components.k8s.nyl/v1\nkind: example/v1/Outer\nmetadata:\n  name: nested\n  namespace: nested\n",
    );
    commit_all(&Repository::open(fixture.path()).unwrap(), "Add the nested component");

    let warm = TempDir::new().unwrap();
    let before_publication = rendered_ca(&fixture, &warm, "nested", &[]);
    publish_with_cache(&fixture, &TempDir::new().unwrap());
    let published = published_ca(&destination, "nested");
    assert_ne!(published, before_publication);
    assert_eq!(
        rendered_ca(&fixture, &warm, "nested", &[]),
        published,
        "the nested chart's lookups are recorded, so the warm cache is revalidated"
    );
    assert_eq!(
        rendered_ca(&fixture, &TempDir::new().unwrap(), "nested", &[]),
        published
    );
}

/// Catches the removed object form `spec.lookup: {}` still rendering, or failing without its
/// code and the fix.
#[test]
fn test_the_object_form_of_spec_lookup_is_removed() {
    let (fixture, _destination, _seed) = lookup_fixture();
    let file = fixture.path().join("applications/workloads/lookup.yaml");
    let original = fs::read_to_string(&file).unwrap();
    for object in ["{}", "{source: live}"] {
        fs::write(&file, original.replace("lookup: true", &format!("lookup: {object}"))).unwrap();
        nyl_with_cache(&fixture, &TempDir::new().unwrap())
            .args(["render", "applications/workloads/lookup.yaml", "--target", "production"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("NYL-HELM-LOOKUP-OBJECT-REMOVED"))
            .stderr(predicate::str::contains("lookup: true"));
    }
}

/// Catches a HelmChart accepting the Component annotation, which would give it two homes.
#[test]
fn test_a_helm_chart_with_the_lookup_annotation_points_to_spec_lookup() {
    let (fixture, _destination, _seed) = lookup_fixture();
    let file = fixture.path().join("applications/workloads/plain.yaml");
    let annotated = fs::read_to_string(&file).unwrap().replace(
        "kind: HelmChart\nmetadata:\n  name: plain\n",
        "kind: HelmChart\nmetadata:\n  annotations:\n    k8s.nyl/helm-lookup: \"true\"\n  name: plain\n",
    );
    fs::write(&file, annotated).unwrap();
    nyl_with_cache(&fixture, &TempDir::new().unwrap())
        .args(["render", "applications/workloads/plain.yaml", "--target", "production"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("NYL-HELM-LOOKUP-ANNOTATION-MISPLACED"))
        .stderr(predicate::str::contains("spec.lookup"));
}

/// Catches a tree or publication depending on what a cluster holds today:
/// every command that renders a tree for Git refuses `--lookup=live` with its
/// code, before it renders anything, while naming the default source is fine.
#[test]
fn test_tree_commands_refuse_live_lookups() {
    let (fixture, _destination, _seed) = lookup_fixture();
    let output = TempDir::new().unwrap();
    for args in [
        vec![
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.path().to_str().unwrap(),
        ],
        vec!["diff-tree", "--target", "production", "--against", "published"],
        vec!["publish-tree", "--target", "production"],
    ] {
        nyl_with_cache(&fixture, &TempDir::new().unwrap())
            .args(&args)
            .arg("--lookup=live")
            .assert()
            .failure()
            .stderr(predicate::str::contains("NYL-HELM-LOOKUP-LIVE-REFUSED"));
    }
    nyl_with_cache(&fixture, &TempDir::new().unwrap())
        .args([
            "render-tree",
            "--target",
            "production",
            "--output-dir",
            output.path().to_str().unwrap(),
            "--lookup=snapshot",
        ])
        .assert()
        .success();
}

/// Catches `--lookup=live` rendering with nothing to read: without a target or a
/// context there is no cluster, which the error says.
#[test]
fn test_live_lookup_needs_a_cluster() {
    let fixture = TempDir::new().unwrap();
    fs::write(fixture.path().join("nyl.toml"), "").unwrap();
    fs::write(
        fixture.path().join("app.yaml"),
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: app\n",
    )
    .unwrap();
    nyl_with_cache(&fixture, &TempDir::new().unwrap())
        .args(["render", "app.yaml", "--lookup=live"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("NYL-HELM-LOOKUP-LIVE-NEEDS-CLUSTER"));
}

/// `render-tree --offline` reads a remote ApplicationGroup source at its
/// pinned commit from the Git cache only: before anything cached it, the
/// render fails naming the cache, although the remote is reachable; once an
/// online render cached it, an offline render succeeds after the remote is
/// gone. Catches `--offline` reaching the network for a group source.
#[test]
fn render_tree_offline_reads_remote_group_sources_from_the_cache_only() {
    let fixture = fixture();
    let remote = TempDir::new().unwrap();
    let repository = Repository::init(remote.path()).unwrap();
    fs::create_dir(remote.path().join("releases")).unwrap();
    fs::copy(
        fixture.path().join("applications/workloads/api.yaml"),
        remote.path().join("releases/api.yaml"),
    )
    .unwrap();
    commit_all(&repository, "Remote release");
    let commit = repository.head().unwrap().target().unwrap().to_string();
    let url = reqwest::Url::from_directory_path(remote.path()).unwrap().to_string();
    let group = fixture.path().join("config/application-groups/workloads.yaml");
    fs::write(
        &group,
        format!(
            "{}\n  source:\n    repository: {{repoURL: '{url}'}}\n    revision: HEAD\n    commit: '{commit}'\n    path: releases\n",
            fs::read_to_string(&group).unwrap()
        ),
    )
    .unwrap();
    let output = TempDir::new().unwrap();
    let cache = TempDir::new().unwrap();
    let render = |offline: bool| {
        let mut command = Command::cargo_bin("nyl").unwrap();
        command
            .current_dir(fixture.path())
            .env("NYL_CACHE_DIR", cache.path())
            .timeout(std::time::Duration::from_secs(30))
            .args(["render-tree", "--check", "--output-dir"])
            .arg(output.path());
        if offline {
            command.arg("--offline");
        }
        command.assert()
    };
    render(true)
        .failure()
        .stderr(predicate::str::contains("No cached copy").and(predicate::str::contains("--offline")));
    render(false).success();
    drop(repository);
    drop(remote);
    render(true).success();
}
