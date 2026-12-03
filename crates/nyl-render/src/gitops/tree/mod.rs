//! Compilation of one effective deployment target into a rendered file tree.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use glob::{MatchOptions, Pattern};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use walkdir::WalkDir;

use crate::git::GitManager;
use crate::kubernetes::ScopeResolver;
use crate::render::cache::{CacheLayer, CacheOutcome};
use crate::resources::release_inputs::ReleaseKey;
use crate::resources::{
    is_supported_application_field_path, path_matches_glob, AppProjectDefinition, AppProjectDestination,
    AppProjectManagement, AppProjectResourcePattern, AppProjectTemplate, ApplicationGroup, ApplicationGroupSource,
    ArgoCDAccess, ArgoCDInstance, ArgoCDInstanceSpec, CatalogApplicationDefaults, Cluster, ClusterDestination,
    DeploymentTarget, GitOpsResource, GitOpsResourceKind, GitPublication, ManagedResourceDeletionPolicy,
    RendererConfig, RendererConfigMode, SharedNamespaceOwner, TARGET_ARGOCD_INSTANCE_REF_REQUIRED,
    TARGET_ARGOCD_INSTANCE_UNDECLARED,
};
use crate::template::{TemplateEngine, TemplateValueExpander};
use crate::util::SourceContext;
use crate::{NylError, Result};
use nyl_core::resources::{DenyUnknownFields, GitSource, InlineGitRepository, LocalReference};

use super::{
    build_directory_application, ensure_managed_namespace, merge_sync_options, render_manifest_layout_with_provenance,
    take_managed_namespace, DirectoryApplicationInput, GitOpsCache, GitOpsInventory, RenderSession, CATALOG_DIRECTORY,
};

mod argocd;
mod cache;
mod namespaces;
pub mod partial;
mod project;

use argocd::{build_catalog_application, resolve_argocd_instance, validate_argocd_name_collisions};
pub use argocd::{
    check_direct_collisions, target_argocd_location, validate_compiled_argocd_names, validate_compiled_direct_targets,
    DirectFacts,
};
pub(super) use argocd::{delivery_of, set_catalog_prune_option, target_selects_group, workload_cluster};
use cache::{load_cached_target, prepare_target_cache, store_cached_target, TargetCacheInputs};
use namespaces::{format_namespace_scope_issues, resolve_namespace_ownership, validate_release_namespace_scope};
pub use namespaces::{settle_standalone_release, StandaloneRelease};
pub use project::namespace_matches_any;
use project::{
    app_project_name, project_collision_fix, resolve_effective_group_project, resolve_effective_project,
    resolve_project, validate_project_namespace_scope, GeneratedProject, ProjectUsage,
};

const TARGET_CACHE_ACTION: &str = "target-provenance-v7";

/// Inputs admitted while compiling a rendered deployment tree.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TreeRenderOptions {
    /// Explicit replacement authority; empty means the complete target.
    pub selection: partial::PublicationSelection,
    /// Allow the trusted central project to read its secrets provider and
    /// `NYL_*` process environment.
    pub allow_secret_inputs: bool,
    /// How `$fromPublication` state is read from the publication branch.
    /// Not part of the render-cache key: the publication state it reads is
    /// recorded through the resolved inputs' digests.
    #[serde(skip)]
    pub publication_read: super::inputs::PublicationRead,
    /// Read `$fromPublication` state at this base instead of resolving the
    /// branch head, so a second compile of the same publication, such as the
    /// clean-`HEAD` verification, reads the same state.
    #[serde(skip)]
    pub publication_base: Option<super::inputs::PublicationBase>,
    /// State bytes that `carryFileFromWorktree` bindings read instead of the
    /// worktree, keyed by path relative to the prefix; set with
    /// `publication_base` for a comparison baseline. Not part of the cache
    /// key: the state enters it through the resolved inputs.
    #[serde(skip)]
    pub pinned_state_files: Option<BTreeMap<PathBuf, Vec<u8>>>,
    /// Values of the bindings only orchestration resolves; `None` rejects
    /// them. Part of the render-cache key, since the values are rendered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orchestrated_inputs: Option<super::inputs::OrchestratedInputs>,
    /// Objects the Helm `lookup` of the target's charts treats as absent for
    /// this render, which regenerates what a chart reads from them (a CA, for
    /// rotation). Part of the cache key, since it changes what renders.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub refresh_lookup: BTreeSet<crate::helm::lookup::ObjectRef>,
    /// Where the Helm `lookup` of the target's charts reads from instead of the
    /// target's publication: the live cluster, for `render`, `diff`, and
    /// `apply` only. Tree and publication commands never set it. A render that
    /// used it is never cached.
    #[serde(skip)]
    pub lookup_backend: Option<super::lookup::LookupBackendOverride>,
}

/// Pure output of compiling one target. Paths are relative to the target prefix.
#[derive(Debug, Deserialize, Serialize)]
pub struct CompiledTargetTree {
    /// Portable publication metadata for retaining unselected Releases.
    #[serde(default)]
    pub publication_snapshot: Option<partial::PublicationSnapshot>,
    #[serde(default)]
    pub publication_report: partial::PublicationReport,
    pub target: DeploymentTarget,
    pub cluster: Cluster,
    pub repository_name: Option<String>,
    pub repository: InlineGitRepository,
    pub files: BTreeMap<PathBuf, Vec<u8>>,
    /// Per-document provenance, keyed by target-relative output path.
    pub provenance: BTreeMap<PathBuf, Vec<crate::render::Provenance>>,
    pub inputs: BTreeSet<PathBuf>,
    /// Ownership-index input entries that are not project paths, such as
    /// `@input/<group>/<release>/<input>` digests of resolved Release inputs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub input_digests: BTreeMap<String, String>,
    /// `$fromPublication` state files this target writes, keyed by path
    /// relative to the prefix. They are owned and published with `files` but
    /// are not Kubernetes manifests.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub state_files: BTreeMap<PathBuf, Vec<u8>>,
    /// `$fromPublication` state paths declared without `carryFileFromWorktree`. Other tools
    /// commit them, so reconciliation never deletes them, even when a previous
    /// generation owned them through `carryFileFromWorktree`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub committed_state_paths: BTreeSet<PathBuf>,
    /// Publication branch head that `$fromPublication` bindings read; `None`
    /// when the target has none. Never cached: it is re-resolved every run.
    #[serde(skip)]
    pub publication_base: Option<super::inputs::PublicationBase>,
    /// The catalog Application this target shares with other targets, when
    /// `catalogApplication.shared` is declared. It is published beside the
    /// targets, never in this tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_catalog: Option<super::shared_catalog::SharedCatalogManifest>,
}

impl CompiledTargetTree {
    /// Every file this target owns in its prefix: rendered files and state
    /// files. Reconciliation, the ownership index, and tree comparisons use it.
    /// The map borrows the compiled bytes; nothing is copied.
    pub fn owned_files(&self) -> super::reconcile::DesiredFiles<'_> {
        self.files
            .iter()
            .chain(&self.state_files)
            .map(|(path, bytes)| (path.as_path(), bytes.as_slice()))
            .collect()
    }

    /// Every `$fromPublication` state path the target declares, carried or
    /// committed, relative to the prefix.
    pub fn declared_state_paths(&self) -> BTreeSet<PathBuf> {
        self.state_files
            .keys()
            .chain(&self.committed_state_paths)
            .cloned()
            .collect()
    }

    /// State files this target may adopt when they already exist unowned in
    /// the publication tree: declaring `carryFileFromWorktree` makes the target their owner.
    pub fn adoptable_paths(&self) -> BTreeSet<PathBuf> {
        self.state_files.keys().cloned().collect()
    }

    /// Reconciliation options for this tree: adopt carried state files and
    /// release committed ones instead of deleting them.
    pub fn reconcile_options(&self, force_owned: bool) -> super::reconcile::ReconcileOptions {
        super::reconcile::ReconcileOptions {
            force_owned,
            adopt: self.adoptable_paths(),
            release: self.committed_state_paths.clone(),
            take_over_from: None,
        }
    }
}

/// Stable source identity for one Release as it enters tree compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseProgress {
    pub application_group: String,
    pub name: Option<String>,
    pub source_path: PathBuf,
}

/// Receives progress events from the sequential target-tree compiler.
pub trait TreeRenderObserver {
    fn started(&mut self, _total: usize) {}
    fn release_started(&mut self, _current: usize, _total: usize, _release: &ReleaseProgress) {}
    fn release_finished(&mut self, _completed: usize) {}
    fn finished(&mut self) {}
}

struct NoTreeRenderObserver;

impl TreeRenderObserver for NoTreeRenderObserver {}

#[derive(Debug, Deserialize, Serialize)]
struct CachedTargetTree {
    compiled: CompiledTargetTree,
    releases: usize,
    helm_renders: usize,
}

#[derive(Serialize)]
struct CachedTargetTreeRef<'a> {
    compiled: &'a CompiledTargetTree,
    releases: usize,
    helm_renders: usize,
}

#[derive(Debug, Clone, PartialEq)]
struct ManagedNamespaceOwner {
    manifest: Value,
    provenance: crate::render::Provenance,
    application_namespace: String,
    project: String,
    destination: ClusterDestination,
    sync_policy: Option<crate::resources::GitOpsSyncPolicy>,
    deletion_policy: crate::resources::ApplicationDeletionPolicy,
    labels: BTreeMap<String, String>,
    annotations: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct PendingWorkload {
    group: ApplicationGroup,
    release: crate::resources::Release,
    #[serde(skip)]
    manifests: Vec<Value>,
    #[serde(skip)]
    manifest_provenance: HashMap<crate::kubernetes::ResourceKey, crate::render::Provenance>,
    #[serde(skip)]
    release_provenance: Option<crate::render::Provenance>,
    destination_namespace: String,
    argocd_project_name: String,
    release_directory: PathBuf,
    application_name: String,
    input_paths: BTreeSet<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NamespaceScopeIssue {
    release: String,
    allowed_namespaces: BTreeSet<String>,
    resource: String,
    violation: NamespaceScopeViolation,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum NamespaceScopeViolation {
    UnexpectedNamespace(String),
    InvalidResourceNamespace,
    InvalidNamespaceName,
}

struct EffectiveProject {
    catalog_id: String,
    source_paths: Vec<PathBuf>,
    name: String,
    manifest: ProjectManifest,
    destination_namespaces: Option<Vec<String>>,
}

/// How a group's AppProject reaches the target catalog.
#[derive(Debug, Serialize)]
enum ProjectManifest {
    /// The AppProject is managed outside Nyl.
    External,
    /// A rendered AppProjectDefinition manifest, emitted as declared.
    Fixed(Value),
    /// A generated AppProject, finished from what the group renders.
    Generated(Box<GeneratedProject>),
}

#[derive(Serialize)]
struct EffectiveProjectCacheInput<'a> {
    catalog_id: &'a str,
    name: &'a str,
    manifest: &'a ProjectManifest,
    destination_namespaces: &'a Option<Vec<String>>,
}

impl EffectiveProject {
    fn cache_input(&self) -> EffectiveProjectCacheInput<'_> {
        EffectiveProjectCacheInput {
            catalog_id: &self.catalog_id,
            name: &self.name,
            manifest: &self.manifest,
            destination_namespaces: &self.destination_namespaces,
        }
    }
}

struct PreparedGroup {
    group_resource_path: PathBuf,
    group: ApplicationGroup,
    project: EffectiveProject,
    source: ResolvedGroupSource,
}

pub(super) struct EffectiveArgoCDInstance {
    identity: String,
    /// The instance as rendering sees it: without `spec.access`, which never
    /// affects rendered bytes and so stays out of every render input.
    pub(super) resource: ArgoCDInstance,
    /// How Nyl reads the instance's Applications; see [`argocd_observation`].
    access: ArgoCDAccess,
    source_path: Option<PathBuf>,
    pub(super) cluster: Cluster,
    cluster_path: PathBuf,
}

/// Validate cross-resource references and target-prefix ownership without rendering releases.
pub fn validate_gitops_inventory(inventory: &GitOpsInventory) -> Result<()> {
    validate_gitops_inventory_with_options(inventory, TreeRenderOptions::default())
}

fn validate_gitops_inventory_with_options(inventory: &GitOpsInventory, options: TreeRenderOptions) -> Result<()> {
    let mut publications = Vec::new();
    let instance_count = inventory
        .resources
        .values()
        .filter(|resource| resource.identity.kind == GitOpsResourceKind::ArgoCDInstance)
        .count();
    for discovered in inventory.resources.values() {
        match discovered.resource.as_ref() {
            Some(GitOpsResource::Cluster(cluster)) => {
                super::resolve_cluster_contract(inventory, &cluster.metadata.name)?;
            }
            Some(GitOpsResource::DeploymentTarget(target)) => {
                resolve_cluster(inventory, target.cluster_name())?;
                resolve_argocd_instance(inventory, target, instance_count)?;
                let (_, repository, _) = resolve_git_publication(inventory, &target.spec.publication)?;
                publications.push((
                    target.metadata.name.as_str(),
                    crate::git::normalize_git_url_for_equality(&repository.repo_url),
                    crate::git::normalize_git_url_for_equality(
                        repository.publish_url.as_deref().unwrap_or(&repository.repo_url),
                    ),
                    repository.repo_url,
                    normalize_branch_revision(&target.spec.publication.revision),
                    target.publication_path_prefix(),
                ));
            }
            Some(GitOpsResource::ArgoCDInstance(instance)) => {
                resolve_cluster(inventory, &instance.spec.cluster_ref.name)?;
            }
            Some(GitOpsResource::ApplicationGroup(group)) => {
                if let Some(project_ref) = &group.spec.project_ref {
                    resolve_project(inventory, project_ref)?;
                }
                if let Some(source) = &group.spec.source {
                    if source.is_remote() {
                        resolve_source_repository(inventory, source)?;
                    }
                }
            }
            _ => {}
        }
    }
    for (index, left) in publications.iter().enumerate() {
        for right in &publications[index + 1..] {
            if (left.1 == right.1 || left.2 == right.2) && left.4 == right.4 && paths_overlap(left.5, right.5) {
                return Err(NylError::config(format!(
                    "DeploymentTarget {:?} and {:?} have overlapping publication path prefixes {:?} and {:?} on {}@{}",
                    left.0, right.0, left.5, right.5, left.3, left.4
                )));
            }
        }
    }
    super::shared_catalog::validate_shared_catalogs(inventory)?;
    validate_argocd_name_collisions(inventory, instance_count, options)?;
    Ok(())
}

/// The shared catalog Application `target` declares, rendered from the
/// ArgoCDInstance and publication repository it resolves to, or `None` for a
/// target that shares none. Targets that name one catalog must render equal ones.
pub(super) fn shared_manifest_of(
    inventory: &GitOpsInventory,
    target: &DeploymentTarget,
) -> Result<Option<super::shared_catalog::SharedCatalogManifest>> {
    let Some(shared) = target.spec.catalog_application.shared.as_deref() else {
        return Ok(None);
    };
    let instance_count = inventory
        .resources
        .values()
        .filter(|resource| resource.identity.kind == GitOpsResourceKind::ArgoCDInstance)
        .count();
    let argocd = resolve_argocd_instance(inventory, target, instance_count)?;
    let (_, repository, _) = resolve_git_publication(inventory, &target.spec.publication)?;
    super::shared_catalog::manifest(shared, target, &repository, &argocd).map(Some)
}

pub(super) fn normalize_branch_revision(revision: &str) -> &str {
    revision.strip_prefix("refs/heads/").unwrap_or(revision)
}

fn paths_overlap(left: &str, right: &str) -> bool {
    left.is_empty()
        || right.is_empty()
        || left == right
        || left.strip_prefix(right).is_some_and(|rest| rest.starts_with('/'))
        || right.strip_prefix(left).is_some_and(|rest| rest.starts_with('/'))
}

/// Compile all applicable groups and releases for one target.
// The orchestration stays linear so ownership and policy checks remain visibly ordered.
#[allow(clippy::too_many_lines)]
pub async fn compile_target_tree(inventory: &GitOpsInventory, target_name: &str) -> Result<CompiledTargetTree> {
    compile_target_tree_with_options(inventory, target_name, TreeRenderOptions::default()).await
}

/// Compile all applicable groups and releases with explicit input policy.
pub async fn compile_target_tree_with_options(
    inventory: &GitOpsInventory,
    target_name: &str,
    options: TreeRenderOptions,
) -> Result<CompiledTargetTree> {
    compile_target_tree_inner(inventory, target_name, None, &mut NoTreeRenderObserver, options).await
}

/// Compile one target while reusing a verified content-addressed result when possible.
pub async fn compile_target_tree_cached(
    inventory: &GitOpsInventory,
    target_name: &str,
    cache: &GitOpsCache,
) -> Result<CompiledTargetTree> {
    compile_target_tree_cached_with_options(inventory, target_name, cache, TreeRenderOptions::default()).await
}

/// Compile one target with cache reuse and explicit input policy.
pub async fn compile_target_tree_cached_with_options(
    inventory: &GitOpsInventory,
    target_name: &str,
    cache: &GitOpsCache,
    options: TreeRenderOptions,
) -> Result<CompiledTargetTree> {
    compile_target_tree_inner(inventory, target_name, Some(cache), &mut NoTreeRenderObserver, options).await
}

/// Compile one target with cache reuse and observable Release progress.
pub async fn compile_target_tree_cached_with_observer(
    inventory: &GitOpsInventory,
    target_name: &str,
    cache: &GitOpsCache,
    observer: &mut dyn TreeRenderObserver,
) -> Result<CompiledTargetTree> {
    compile_target_tree_cached_with_observer_and_options(
        inventory,
        target_name,
        cache,
        observer,
        TreeRenderOptions::default(),
    )
    .await
}

/// Compile one target with cache reuse, progress, and explicit input policy.
pub async fn compile_target_tree_cached_with_observer_and_options(
    inventory: &GitOpsInventory,
    target_name: &str,
    cache: &GitOpsCache,
    observer: &mut dyn TreeRenderObserver,
    options: TreeRenderOptions,
) -> Result<CompiledTargetTree> {
    compile_target_tree_inner(inventory, target_name, Some(cache), observer, options).await
}

/// Every input one target compile read, from its dependency recorder: file
/// contents and directory membership, effective resources and their
/// locations, the template context, resolved Release inputs and source
/// identities, Kubernetes capabilities, and renderer tool fingerprints.
///
/// Names and digests are as the recorder holds them, so file entries name
/// machine paths and sensitive context carries cache-local keyed
/// fingerprints; callers that persist the record make it portable first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetDependencies {
    pub dependencies: BTreeMap<String, crate::render::cache::RecordedDependency>,
    /// False when some input could not be observed completely; such a
    /// render must be treated as changed every time.
    pub cacheable: bool,
}

/// Compile one target like [`compile_target_tree_cached_with_options`] and
/// also return the compile's complete dependency record. The record is kept
/// even when `cache` is disabled.
pub async fn compile_target_tree_recorded(
    inventory: &GitOpsInventory,
    target_name: &str,
    cache: &GitOpsCache,
    options: TreeRenderOptions,
) -> Result<(CompiledTargetTree, TargetDependencies)> {
    let (compiled, dependencies) = compile_target_tree_recording(
        inventory,
        target_name,
        Some(cache),
        &mut NoTreeRenderObserver,
        options,
        true,
    )
    .await?;
    Ok((
        compiled,
        dependencies.expect("a recording compile returns its dependency record"),
    ))
}

async fn compile_target_tree_inner(
    inventory: &GitOpsInventory,
    target_name: &str,
    cache: Option<&GitOpsCache>,
    observer: &mut dyn TreeRenderObserver,
    options: TreeRenderOptions,
) -> Result<CompiledTargetTree> {
    compile_target_tree_recording(inventory, target_name, cache, observer, options, false)
        .await
        .map(|(compiled, _)| compiled)
}

#[allow(clippy::too_many_lines)]
async fn compile_target_tree_recording(
    inventory: &GitOpsInventory,
    target_name: &str,
    cache: Option<&GitOpsCache>,
    observer: &mut dyn TreeRenderObserver,
    options: TreeRenderOptions,
    record: bool,
) -> Result<(CompiledTargetTree, Option<TargetDependencies>)> {
    validate_gitops_inventory_with_options(inventory, options.clone())?;
    let target_discovered = inventory
        .get(GitOpsResourceKind::DeploymentTarget, target_name)
        .ok_or_else(|| NylError::config(format!("DeploymentTarget {target_name:?} was not found")))?;
    let target = match &target_discovered
        .resource
        .as_ref()
        .ok_or_else(|| NylError::config(format!("DeploymentTarget {target_name:?} must be static")))?
    {
        GitOpsResource::DeploymentTarget(target) => target.clone(),
        _ => unreachable!("inventory kind key and resource variant must agree"),
    };
    let (cluster, cluster_path) = resolve_cluster(inventory, target.cluster_name())?;
    let instance_count = inventory
        .resources
        .values()
        .filter(|resource| resource.identity.kind == GitOpsResourceKind::ArgoCDInstance)
        .count();
    let argocd = resolve_argocd_instance(inventory, &target, instance_count)?;
    let direct = target.is_direct();
    if argocd.source_path.is_none() && !direct {
        // The implicit instance is the documented default, so it is not news on
        // every compile; `--verbose` still shows which instance a target uses.
        tracing::debug!(
            target = %target.metadata.name,
            cluster = %target.cluster_name(),
            "Using the implicit target-local ArgoCDInstance"
        );
    }
    let (repository_name, repository, repository_path) = resolve_git_publication(inventory, &target.spec.publication)?;
    // Every Release of the target reads its lookups from the target's own
    // publication, which is read the first time a chart's lookup needs it.
    let lookup = super::lookup::PublicationLookup::for_target(
        inventory,
        &target,
        &cluster,
        options.publication_read,
        cache,
        options.publication_base.as_ref(),
    )?;
    let lookup_config = match &options.lookup_backend {
        Some(backend) => crate::helm::lookup::LookupConfig::new(backend.0.clone(), options.refresh_lookup.clone()),
        None => {
            crate::helm::lookup::LookupConfig::new(std::sync::Arc::new(lookup.clone()), options.refresh_lookup.clone())
        }
    };
    let central_session = if options.allow_secret_inputs {
        RenderSession::for_target_with_secret_inputs(
            &inventory.project_root,
            &inventory.project_config,
            &target,
            &cluster,
        )?
    } else {
        RenderSession::for_target(&inventory.project_root, &inventory.project_config, &target, &cluster)?
    }
    .with_cache(cache.cloned())
    .with_git_offline(options.publication_read == super::inputs::PublicationRead::Cached)
    .with_lookup(Some(lookup_config.clone()));
    let selection = options.selection.clone();
    selection.validate()?;
    let control_digest = partial::control_digest(inventory, &target, &cluster, &argocd, &repository)?;
    let baseline_reader = super::inputs::CachedGitBlobSource::new(
        None,
        &inventory.project_root,
        &inventory.project_config,
        cache.cloned(),
    );
    let partial_base = if selection.is_full() {
        None
    } else {
        let url = repository.publish_url.as_deref().unwrap_or(&repository.repo_url);
        let branch = &target.spec.publication.revision;
        let prefix = target.publication_path_prefix();
        Some(match &options.publication_base {
            Some(base) if base.is_for(url, branch, prefix) => base.clone(),
            _ => super::inputs::PublicationBase::resolve(
                &baseline_reader,
                url,
                branch,
                prefix,
                options.publication_read,
            )?,
        })
    };
    let mut baseline = partial_base
        .as_ref()
        .map(|base| {
            partial::load_baseline(
                &baseline_reader,
                base,
                &target,
                &cluster,
                repository_name.as_deref().unwrap_or(&repository.repo_url),
            )
        })
        .transpose()?;
    if baseline
        .as_ref()
        .is_some_and(|base| base.snapshot.control_digest != control_digest)
    {
        return Err(NylError::config(
            "Target-wide configuration changed; publish the full target first",
        ));
    }
    let mut git_manager = None;

    let (groups, disabled_groups) = selected_groups(inventory, &target, &central_session)?;

    let known_groups = groups
        .iter()
        .map(|(_, group)| group.metadata.name.clone())
        .chain(disabled_groups.iter().cloned())
        .chain(baseline.iter().flat_map(|base| base.snapshot.groups.keys().cloned()))
        .collect::<BTreeSet<_>>();
    for name in &selection.application_groups {
        if !known_groups.contains(name) {
            return Err(NylError::config(format!("Unknown ApplicationGroup selector {name:?}")));
        }
    }
    let mut group_digests = BTreeMap::new();
    let mut skipped_releases = BTreeSet::new();
    let mut prepared_groups = Vec::new();
    for (group_resource_path, group) in groups {
        let project = resolve_effective_group_project(
            inventory,
            &group,
            &central_session,
            &repository,
            &cluster,
            &argocd.resource,
        )?;
        let group_digest = partial::group_digest(&group, &project)?;
        if let Some(base) = &baseline {
            if !selection.application_groups.contains(&group.metadata.name)
                && base.snapshot.groups.get(&group.metadata.name) != Some(&group_digest)
            {
                return Err(NylError::config(format!(
                    "ApplicationGroup {:?} configuration changed; select the entire group or publish the full target",
                    group.metadata.name
                )));
            }
        }
        group_digests.insert(group.metadata.name.clone(), group_digest);
        let mut source = if selection.touches_group(&group.metadata.name) {
            resolve_group_source(
                inventory,
                &group_resource_path,
                &group,
                &target,
                &mut git_manager,
                cache,
                options.publication_read == super::inputs::PublicationRead::Cached,
            )?
        } else {
            ResolvedGroupSource::empty(inventory.project_root.clone())
        };
        if !selection.is_full() && !selection.application_groups.contains(&group.metadata.name) {
            source.files.retain(|file| {
                let Some(name) = &file.name else {
                    return false;
                };
                if selection.includes(&group.metadata.name, name) {
                    return true;
                }
                let key = format!("{}/{name}", group.metadata.name);
                if baseline
                    .as_ref()
                    .is_some_and(|base| !base.snapshot.releases.contains_key(&key))
                {
                    skipped_releases.insert(key);
                }
                false
            });
        }
        if let Some(session) = &mut source.source_session {
            session.set_cache(cache.cloned());
            session.set_git_offline(options.publication_read == super::inputs::PublicationRead::Cached);
            session.set_lookup(Some(lookup_config.clone()));
        }
        prepared_groups.push(PreparedGroup {
            group_resource_path,
            group,
            project,
            source,
        });
    }

    if let Some(base) = &baseline {
        for name in base.snapshot.groups.keys() {
            if !group_digests.contains_key(name) && !selection.application_groups.contains(name) {
                return Err(NylError::config(format!("Retained ApplicationGroup {name:?} is missing or disabled; select the group or publish the full target")));
            }
        }
    }
    for key in &selection.releases {
        let key = ReleaseKey::parse(key)?;
        if !prepared_groups.iter().any(|group| {
            group.group.metadata.name == key.group
                && group
                    .source
                    .files
                    .iter()
                    .any(|file| file.name.as_ref() == Some(&key.release))
        }) {
            return Err(NylError::config(format!(
                "Unknown Release selector {key}; removal requires selecting its ApplicationGroup"
            )));
        }
    }
    // Boxed: it holds the lazy artifact resolver across the compile's awaits.
    let git_blobs = Box::new(super::inputs::CachedGitBlobSource::new(
        git_manager.take(),
        &inventory.project_root,
        &inventory.project_config,
        cache.cloned(),
    ));
    let publication_base = if partial_base.is_some() {
        partial_base
    } else if target
        .spec
        .release_inputs
        .iter()
        // Keys of disabled groups are ignored, so they never need the branch.
        .filter(|(key, _)| {
            crate::resources::release_inputs::ReleaseKey::parse(key)
                .map_or(true, |key| !disabled_groups.contains(&key.group))
        })
        .flat_map(|(_, bindings)| bindings.values())
        .any(|binding| !binding.publications().is_empty())
    {
        // The state is read where publish-tree pushes, so the base it
        // verifies against its clone is the commit the state came from.
        let url = repository.publish_url.as_deref().unwrap_or(&repository.repo_url);
        let (branch, prefix) = (&target.spec.publication.revision, target.publication_path_prefix());
        match &options.publication_base {
            Some(base) if base.is_for(url, branch, prefix) => Some(base.clone()),
            // A base passed on for another publication, such as a diff
            // baseline from before the target moved, is not this target's.
            _ => Some(super::inputs::PublicationBase::resolve(
                git_blobs.as_ref(),
                url,
                branch,
                prefix,
                options.publication_read,
            )?),
        }
    } else {
        None
    };
    lookup.adopt_base(publication_base.as_ref());
    // Pinned state is relative to the prefix of the base it came with.
    let pinned_state_files = options.pinned_state_files.as_ref().filter(|_| {
        options
            .publication_base
            .as_ref()
            .is_none_or(|passed| publication_base.as_ref() == Some(passed))
    });
    let mut input_target = target.clone();
    if !selection.is_full() {
        input_target
            .spec
            .release_inputs
            .retain(|key, _| ReleaseKey::parse(key).is_ok_and(|key| selection.includes(&key.group, &key.release)));
    }
    let release_inputs = resolve_prepared_release_inputs(
        inventory,
        &input_target,
        &prepared_groups,
        &disabled_groups,
        git_blobs.as_ref(),
        publication_base.as_ref(),
        pinned_state_files,
        options.orchestrated_inputs.as_ref(),
    )?;

    let target_cache_inputs = TargetCacheInputs {
        options: options.clone(),
        target: &target,
        target_source_path: &target_discovered.source_path,
        cluster: &cluster,
        cluster_source_path: &cluster_path,
        argocd: &argocd,
        repository_name: repository_name.as_deref(),
        repository: &repository,
        repository_source_path: repository_path.as_deref(),
        record,
        lookup: &lookup_config,
    };
    let input_digests = release_inputs.index_entries()?;
    let mut cache_probe = prepare_target_cache(
        inventory,
        &target_cache_inputs,
        &central_session,
        cache,
        &prepared_groups,
        &release_inputs,
        &input_digests,
    )?;
    let progress_total = prepared_groups.iter().map(|prepared| prepared.source.files.len()).sum();
    observer.started(progress_total);
    if let Some(mut compiled) = if selection.is_full() {
        load_cached_target(cache, cache_probe.as_ref())?
    } else {
        None
    } {
        compiled.publication_base = publication_base.or_else(|| lookup.resolved_base());
        observer.finished();
        // A hit's probe holds exactly the stored record's inputs, re-read.
        let dependencies = cache_probe.filter(|_| record).map(|probe| TargetDependencies {
            dependencies: probe.recorder.dependencies().clone(),
            cacheable: probe.cacheable,
        });
        return Ok((compiled, dependencies));
    }
    // A recording miss records what this render reads, without the previous
    // record's replayed entries, so the record never keeps inputs a former
    // render read and this one does not.
    if let Some(probe) = &mut cache_probe {
        if let Some(base) = probe.base.take() {
            probe.recorder = base;
        }
    }
    if let (Some(base), Some(probe)) = (&baseline, &mut cache_probe) {
        probe.recorder.record_value("publication-baseline", &base.index)?;
    }
    let mut target_cacheable = selection.is_full() && cache_probe.as_ref().is_some_and(|probe| probe.cacheable);
    let mut target_cache_bypass_reasons = BTreeSet::new();
    let mut files = BTreeMap::new();
    let mut inputs = BTreeSet::from([
        target_discovered.source_path.clone(),
        cluster_path,
        argocd.cluster_path.clone(),
    ]);
    inputs.extend(target_discovered.values_inputs.iter().cloned());
    for name in [cluster.metadata.name.as_str(), argocd.cluster.metadata.name.as_str()] {
        inputs.extend(super::resolve_cluster_contract(inventory, name)?.inputs);
    }
    if let Some(path) = &argocd.source_path {
        inputs.insert(path.clone());
    }
    if let Some(repository_path) = repository_path {
        inputs.insert(repository_path);
    }
    for path in release_inputs.files() {
        inputs.insert(inventory.paths().key(&path).unwrap_or(path));
    }
    let mut provenance_by_key = HashMap::new();
    let mut emitted_projects = BTreeSet::new();
    let mut generated_projects: BTreeMap<String, (String, Box<GeneratedProject>)> = BTreeMap::new();
    let mut catalog_manifests = Vec::new();
    let mut namespace_owners = BTreeMap::<(String, String), ManagedNamespaceOwner>::new();
    let mut workload_owners = HashMap::new();
    let mut application_owners = BTreeMap::<(String, String), ApplicationOwner>::new();
    let mut pending_workloads = baseline
        .as_mut()
        .map(|base| base.retained_workloads(&selection))
        .transpose()?
        .unwrap_or_default();
    let mut namespace_scope_errors = Vec::new();
    let mut release_count = 0;
    let mut progress_completed = 0;
    let mut helm_render_count = 0;
    let template_values = TemplateEngine::new().template_values();

    let mut project_contexts = BTreeMap::new();
    let mut group_sources = BTreeMap::new();
    for PreparedGroup {
        group_resource_path,
        group,
        project,
        source,
    } in prepared_groups
    {
        // Recorded in published bytes, so the separator must not depend on the platform.
        let group_source = group_resource_path.to_string_lossy().replace('\\', "/");
        group_sources.insert(group.metadata.name.clone(), group_source.clone());
        inputs.insert(group_resource_path.clone());
        inputs.extend(project.source_paths.iter().cloned());
        let argocd_project_name = project.name;
        project_contexts.entry(argocd_project_name.clone()).or_insert_with(|| {
            serde_json::json!({
                "group": group.metadata.name, "source": group_source,
                "projectNamespace": argocd.resource.spec.namespace,
                "cluster": cluster.metadata.name, "destination": cluster.spec.destination,
                "generated": group.spec.project_ref.is_none(), "namespaceCreate": group.spec.namespace.create,
            })
        });
        match project.manifest {
            ProjectManifest::Fixed(manifest) => {
                // A direct target generates no AppProject, whatever its group names.
                if !direct && emitted_projects.insert(project.catalog_id.clone()) {
                    catalog_manifests.push(manifest);
                }
            }
            // Generated projects are finished once every Release has rendered.
            ProjectManifest::Generated(generated) => {
                generated_projects.insert(argocd_project_name.clone(), (project.catalog_id.clone(), generated));
            }
            ProjectManifest::External => {}
        }
        inputs.extend(source.provenance_inputs.iter().cloned());
        let session = match source.renderer_mode {
            RendererConfigMode::Central if !source.remote => &central_session,
            _ => source
                .source_session
                .as_ref()
                .expect("remote source must carry a restricted rendering session"),
        };
        let mut claimed_source_files = BTreeSet::new();
        let project_paths = inventory.paths();
        let lookup_scope = super::lookup::group_scope(&group);

        for source_file in &source.files {
            claimed_source_files.insert(manifest_path_identity(&source_file.path));
            let input_path = if source.remote {
                PathBuf::from("@remote").join(source_file.path.strip_prefix(&source.root).unwrap_or(&source_file.path))
            } else {
                project_paths
                    .key(&source_file.path)
                    .unwrap_or_else(|| source_file.path.clone())
            };
            let current = progress_completed + 1;
            observer.release_started(
                current,
                progress_total,
                &ReleaseProgress {
                    application_group: group.metadata.name.clone(),
                    name: source_file.name.clone(),
                    source_path: input_path.clone(),
                },
            );
            let mut workload_inputs = BTreeSet::from([input_path.clone(), group_resource_path.clone()]);
            if let Some(name) = &source_file.name {
                if let Some(resolved) = release_inputs.releases.get(&ReleaseKey {
                    group: group.metadata.name.clone(),
                    release: name.clone(),
                }) {
                    for input in resolved.inputs.values() {
                        if let super::inputs::InputOrigin::File(path) = &input.origin {
                            workload_inputs.insert(inventory.paths().key(path).unwrap_or_else(|| path.clone()));
                        }
                    }
                }
            }
            inputs.insert(input_path);
            let provenance_root = &source.provenance_root;
            let worktree_root = (!source.remote).then_some(inventory.worktree_root.as_path());
            let resolved_release = source_file
                .name
                .as_ref()
                .filter(|_| !source_file.inputs.is_empty())
                .and_then(|name| {
                    release_inputs.releases.get(&ReleaseKey {
                        group: group.metadata.name.clone(),
                        release: name.clone(),
                    })
                });
            let resolved_inputs = resolved_release.map(super::inputs::ResolvedReleaseInputs::values);
            let mut rendered = session
                .render_release_file_with_inputs(
                    &source_file.path,
                    provenance_root,
                    worktree_root,
                    resolved_inputs.as_ref(),
                    resolved_release.map(|resolved| &resolved.unknown),
                    Some(lookup_scope.clone()),
                    group.spec.destination_namespace.as_deref(),
                    source.remote.then_some(provenance_root.as_path()),
                )
                .await?;
            if let (Some(repository), Some(revision)) = (
                &source.repository,
                group
                    .spec
                    .source
                    .as_ref()
                    .and_then(|source| source.git.commit.as_deref()),
            ) {
                for provenance in rendered.manifest_provenance.values_mut() {
                    provenance.remote(&repository.repo_url, revision);
                }
                if let Some(provenance) = &mut rendered.release_provenance {
                    provenance.remote(&repository.repo_url, revision);
                }
            }
            progress_completed += 1;
            observer.release_finished(progress_completed);
            helm_render_count += rendered.helm_render_count;
            if let Some(probe) = &mut cache_probe {
                probe
                    .recorder
                    .extend_filesystem_dependencies(&rendered.cache_dependencies);
            }
            target_cacheable &= rendered.cacheable;
            target_cache_bypass_reasons.extend(rendered.cache_bypass_reasons.iter().cloned());
            for bundle_input in &rendered.inputs {
                claimed_source_files.insert(manifest_path_identity(bundle_input));
                let input_path = if source.remote {
                    PathBuf::from("@remote").join(bundle_input.strip_prefix(&source.root).unwrap_or(bundle_input))
                } else {
                    project_paths.key(bundle_input).unwrap_or_else(|| bundle_input.clone())
                };
                workload_inputs.insert(input_path.clone());
                inputs.insert(input_path);
            }
            let Some(release) = rendered.release.take() else {
                continue;
            };
            super::inputs::verify_rendered_declarations(&source_file.path, &source_file.inputs, &release)?;
            release_count += 1;
            let destination_namespace = group
                .spec
                .destination_namespace
                .clone()
                .unwrap_or_else(|| release.metadata.namespace.clone());
            namespace_scope_errors.extend(validate_release_namespace_scope(
                &rendered.manifests,
                &release,
                &destination_namespace,
            ));
            if let Some(patterns) = project.destination_namespaces.as_ref().filter(|_| !direct) {
                validate_project_namespace_scope(&group, &release, &destination_namespace, patterns)?;
            }

            let group_output = group.spec.output_path.as_deref().unwrap_or(&group.metadata.name);
            nyl_core::resources::validate_relative_path("ApplicationGroup outputPath", group_output, false, false)?;
            validate_path_segment("Release metadata.name", &release.metadata.name)?;
            if release.metadata.name == "_namespaces" {
                return Err(NylError::config(
                    "Release metadata.name \"_namespaces\" is reserved by the Kubernetes GitOps layout",
                ));
            }
            let release_directory = PathBuf::from(group_output).join(&release.metadata.name);
            let application_name = render_application_name(&template_values, session, &group, &release)?;
            validate_path_segment("rendered Application name", &application_name)?;
            pending_workloads.push(PendingWorkload {
                group: group.clone(),
                release,
                manifests: rendered.manifests,
                manifest_provenance: rendered.manifest_provenance,
                release_provenance: rendered.release_provenance,
                destination_namespace,
                argocd_project_name: argocd_project_name.clone(),
                release_directory,
                application_name,
                input_paths: workload_inputs,
            });
        }
        if selection.is_full() || selection.application_groups.contains(&group.metadata.name) {
            warn_unclaimed_group_manifests(&group, &source, &claimed_source_files);
        }
    }

    for key in &selection.releases {
        if !pending_workloads
            .iter()
            .any(|workload| format!("{}/{}", workload.group.metadata.name, workload.release.metadata.name) == *key)
        {
            return Err(NylError::config(format!(
                "Selected Release {key} did not render; select its ApplicationGroup for removal"
            )));
        }
    }

    if !namespace_scope_errors.is_empty() {
        return Err(NylError::validation(format_namespace_scope_issues(
            &namespace_scope_errors,
        )));
    }

    resolve_namespace_ownership(&mut pending_workloads, &mut namespace_owners, &cluster)?;
    // What each project's Applications deploy decides its derived defaults.
    let mut project_usage: BTreeMap<String, ProjectUsage> = BTreeMap::new();
    for workload in &pending_workloads {
        let usage = project_usage.entry(workload.argocd_project_name.clone()).or_default();
        usage.namespaces.insert(workload.destination_namespace.clone());
        usage
            .namespaces
            .extend(workload.release.spec.additional_namespaces.iter().cloned());
        for manifest in &workload.manifests {
            usage.record(manifest);
        }
    }
    for ((_, namespace), owner) in &namespace_owners {
        let usage = project_usage.entry(owner.project.clone()).or_default();
        usage.namespaces.insert(namespace.clone());
        usage.record(&owner.manifest);
    }
    let scopes = ScopeResolver::new(
        cluster.spec.kubernetes.as_ref(),
        pending_workloads.iter().flat_map(|workload| workload.manifests.iter()),
    );
    let empty_usage = ProjectUsage::default();
    for (name, (catalog_id, generated)) in generated_projects.iter().filter(|_| !direct) {
        if emitted_projects.insert(catalog_id.clone()) {
            catalog_manifests.push(generated.finish(project_usage.get(name).unwrap_or(&empty_usage), &scopes)?);
        }
    }
    let release_directories = pending_workloads
        .iter()
        .map(|workload| workload.release_directory.clone())
        .collect::<Vec<_>>();

    let snapshot_workloads = pending_workloads.clone();
    for workload in pending_workloads {
        for manifest in &workload.manifests {
            let key = crate::kubernetes::ResourceKey::from_json_value(manifest)?;
            if let Some(previous) = workload_owners.insert(
                (cluster.metadata.name.clone(), key.clone()),
                application_name_hint(&workload.group, &workload.release),
            ) {
                return Err(NylError::config(format!(
                    "Rendered resource {key} is owned by more than one workload Application ({previous:?} and {:?})",
                    workload.release.metadata.name
                )));
            }
        }
        // Every file of the release shares one provenance map.
        let manifest_provenance = std::sync::Arc::new(workload.manifest_provenance);
        for (relative, bytes) in render_manifest_layout_with_provenance(&workload.manifests, &manifest_provenance)? {
            let path = workload.release_directory.join(relative);
            provenance_by_key.insert(path.clone(), manifest_provenance.clone());
            insert_file(&mut files, path, bytes)?;
        }

        if direct {
            continue;
        }
        let rendered_path = join_posix(target.publication_path_prefix(), &workload.release_directory)?;
        let mut application = build_directory_application(&DirectoryApplicationInput {
            name: workload.application_name.clone(),
            application_namespace: workload.group.spec.application_namespace.clone(),
            project: workload.argocd_project_name,
            repo_url: repository.repo_url.clone(),
            revision: target.spec.publication.revision.clone(),
            rendered_path,
            destination: cluster.spec.destination.clone(),
            destination_namespace: workload.destination_namespace,
            sync_policy: workload.group.spec.sync_policy.clone(),
            deletion_policy: workload.group.spec.application_deletion_policy,
            labels: workload.group.spec.labels.clone(),
            annotations: workload.group.spec.annotations.clone(),
        })?;
        apply_release_application_override(&mut application, &workload.release, &workload.group)?;
        let publication_context = serde_json::json!({
            "group": workload.group.metadata.name,
            "source": group_sources[&workload.group.metadata.name],
            "projectNamespace": argocd.resource.spec.namespace,
            "cluster": cluster.metadata.name, "destination": cluster.spec.destination,
            "generated": workload.group.spec.project_ref.is_none(),
        });
        super::project_scope::annotate(&mut application, &publication_context)?;
        claim_application(
            &mut application_owners,
            &target.metadata.name,
            &workload.group.spec.application_namespace,
            &workload.application_name,
            ApplicationOwner::Release {
                group: workload.group.metadata.name.clone(),
                release: workload.release.metadata.name.clone(),
            },
        )?;
        catalog_manifests.push(application);
    }

    if direct {
        if let Some(((_, namespace), _)) = namespace_owners.iter().next() {
            return Err(NylError::config(format!(
                "Namespace {namespace:?} has a Dedicated owner, which generates an Application of its own; a direct \
                 target has none and no Release to hold release state for it. Own the Namespace by a Release \
                 (sharedNamespaces owner kind Release) or declare it External"
            )));
        }
    }
    for ((cluster, namespace), owner) in namespace_owners {
        let digest = nyl_core::digest::sha256_hex(format!("{cluster}\0{namespace}").as_bytes());
        let suffix = &digest[..20];
        let application_name = format!("nyl-namespace-{suffix}");
        let namespace_directory = PathBuf::from("_nyl/namespaces").join(suffix);
        let key = crate::kubernetes::ResourceKey::from_json_value(&owner.manifest)?;
        let provenance = std::sync::Arc::new(HashMap::from([(key, owner.provenance.clone())]));
        for (relative, bytes) in render_manifest_layout_with_provenance(&[owner.manifest], &provenance)? {
            let path = namespace_directory.join(relative);
            provenance_by_key.insert(path.clone(), provenance.clone());
            insert_file(&mut files, path, bytes)?;
        }
        let rendered_path = join_posix(target.publication_path_prefix(), &namespace_directory)?;
        let application = build_directory_application(&DirectoryApplicationInput {
            name: application_name.clone(),
            application_namespace: owner.application_namespace.clone(),
            project: owner.project,
            repo_url: repository.repo_url.clone(),
            revision: target.spec.publication.revision.clone(),
            rendered_path,
            destination: owner.destination,
            destination_namespace: namespace.clone(),
            sync_policy: owner.sync_policy,
            deletion_policy: owner.deletion_policy,
            labels: owner.labels,
            annotations: owner.annotations,
        })?;
        claim_application(
            &mut application_owners,
            &target.metadata.name,
            &owner.application_namespace,
            &application_name,
            ApplicationOwner::Namespace(namespace.clone()),
        )?;
        catalog_manifests.push(application);
    }

    let shared_catalog = match &target.spec.catalog_application.shared {
        Some(shared) => {
            let manifest = super::shared_catalog::manifest(shared, &target, &repository, &argocd)?;
            claim_application(
                &mut application_owners,
                &target.metadata.name,
                &argocd.resource.spec.namespace,
                &shared.name,
                ApplicationOwner::SharedCatalog,
            )?;
            Some(manifest)
        }
        None => None,
    };
    if target.spec.catalog_application.generates_application() && !direct {
        let application = build_catalog_application(&target, &repository, &argocd)?;
        let parent_name = application
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        claim_application(
            &mut application_owners,
            &target.metadata.name,
            &argocd.resource.spec.namespace,
            &parent_name,
            ApplicationOwner::Catalog,
        )?;
        catalog_manifests.push(application);
    }
    // The catalog uses the per-resource layout of every rendered Application.
    for manifest in &mut catalog_manifests {
        let project_name = if manifest["kind"] == "AppProject" {
            manifest["metadata"]["name"].as_str()
        } else {
            manifest["spec"]["project"].as_str()
        };
        if let Some(context) = project_name.and_then(|name| project_contexts.get(name)) {
            if manifest["metadata"]["annotations"]
                .get(super::project_scope::CONTEXT_ANNOTATION)
                .is_none()
            {
                super::project_scope::annotate(manifest, context)?;
            }
        }
    }
    for (relative, bytes) in render_manifest_layout_with_provenance(&catalog_manifests, &HashMap::new())? {
        insert_file(&mut files, Path::new(CATALOG_DIRECTORY).join(relative), bytes)?;
    }

    let mut state_files = super::inputs::place_state_files(&release_inputs, &release_directories, &files)?;
    let mut state_paths = release_inputs.state_paths.clone();
    let mut committed_state_paths = release_inputs
        .committed_state_paths()
        .into_iter()
        .map(PathBuf::from)
        .collect::<BTreeSet<_>>();
    let mut publication_snapshot = partial::PublicationSnapshot {
        version: partial::COMPILATION_METADATA_VERSION,
        control_digest,
        groups: group_digests,
        releases: BTreeMap::new(),
        bindings: input_target
            .spec
            .release_inputs
            .iter()
            .filter_map(|(key, bindings)| {
                let sources = bindings
                    .values()
                    .flat_map(nyl_core::bindings::InputBinding::publications)
                    .collect::<Vec<_>>();
                (!sources.is_empty()).then(|| (key.clone(), sources))
            })
            .collect(),
    };
    if let Some(base) = &baseline {
        base.verify_retention(&selection, &mut files)?;
        for (key, bindings) in &base.snapshot.bindings {
            let release = ReleaseKey::parse(key)?;
            if selection.includes(&release.group, &release.release) {
                continue;
            }
            publication_snapshot.bindings.insert(key.clone(), bindings.clone());
            for source in bindings {
                state_paths
                    .entry(source.path.clone())
                    .or_insert(source.carry_file_from_worktree.is_some());
                let path = PathBuf::from(&source.path);
                if let Some(bytes) = state_files.get(&path) {
                    if base.files.get(&path) != Some(bytes) {
                        return Err(NylError::config(format!(
                            "Shared state {:?} would change for retained Release {key}; select it as well",
                            source.path
                        )));
                    }
                }
                if source.carry_file_from_worktree.is_some() {
                    let bytes = base.files.get(&path).ok_or_else(|| {
                        NylError::config("Retained carried state is missing; publish the full target")
                    })?;
                    state_files.insert(path, bytes.clone());
                } else {
                    committed_state_paths.insert(path);
                }
            }
        }
    }
    super::inputs::validate_state_placement(&state_paths, &release_directories, &files)?;
    for workload in &snapshot_workloads {
        let key = format!("{}/{}", workload.group.metadata.name, workload.release.metadata.name);
        let retained = baseline
            .as_ref()
            .and_then(|base| base.snapshot.releases.get(&key))
            .filter(|_| !selection.includes(&workload.group.metadata.name, &workload.release.metadata.name));
        let release = match retained {
            Some(retained) => retained.clone(),
            None => partial::snapshot_release(
                workload,
                &files,
                release_inputs.release_index_entries(&ReleaseKey {
                    group: workload.group.metadata.name.clone(),
                    release: workload.release.metadata.name.clone(),
                })?,
            ),
        };
        publication_snapshot.releases.insert(key, release);
    }
    publication_snapshot
        .bindings
        .retain(|key, _| publication_snapshot.releases.contains_key(key));
    // Retained bytes are part of the candidate, including their original input evidence.
    let mut input_digests = input_digests;
    if let Some(base) = &baseline {
        input_digests.extend(base.retained_input_digests(&selection));
    }

    let provenance = files
        .iter()
        .map(|(path, bytes)| {
            let documents = serde_saphyr::from_multiple::<Value>(std::str::from_utf8(bytes).unwrap_or_default())
                .map_err(NylError::Yaml)?;
            let frames = documents
                .iter()
                .map(|manifest| {
                    let key = crate::kubernetes::ResourceKey::from_json_value(manifest)?;
                    Ok(provenance_by_key
                        .get(path)
                        .and_then(|entries| entries.get(&key))
                        .cloned()
                        .unwrap_or_else(|| {
                            crate::render::Provenance::default().generated(format!(
                                "Argo CD catalog resource for DeploymentTarget {:?}: {key}",
                                target.metadata.name
                            ))
                        }))
                })
                .collect::<Result<Vec<_>>>()?;
            Ok((path.clone(), frames))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    let publication_report = partial::report(
        &selection,
        skipped_releases,
        baseline.as_ref(),
        publication_base.as_ref(),
        &publication_snapshot,
        &files,
    );
    // What the lookups read is state read from the publication, so the
    // publication must not move under it.
    let publication_base = publication_base.or_else(|| lookup.resolved_base());
    let compiled = CompiledTargetTree {
        publication_report,
        publication_snapshot: Some(publication_snapshot),
        target,
        cluster,
        repository_name,
        repository,
        files,
        provenance,
        inputs,
        input_digests,
        state_files,
        committed_state_paths,
        publication_base,
        shared_catalog,
    };
    let dependencies = cache_probe.as_ref().filter(|_| record).map(|probe| TargetDependencies {
        dependencies: probe.recorder.dependencies().clone(),
        cacheable: target_cacheable && probe.recorder.is_cacheable(),
    });
    store_cached_target(
        cache,
        cache_probe,
        target_cacheable,
        &target_cache_bypass_reasons,
        &compiled,
        release_count,
        helm_render_count,
    )?;
    observer.finished();
    Ok((compiled, dependencies))
}

/// What generates one Argo CD Application of a target's catalog.
enum ApplicationOwner {
    Release { group: String, release: String },
    Namespace(String),
    Catalog,
    SharedCatalog,
}

impl std::fmt::Display for ApplicationOwner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Release { group, release } => write!(formatter, "Release {group}/{release}"),
            Self::Namespace(namespace) => write!(formatter, "the owner Application of namespace {namespace:?}"),
            Self::Catalog => formatter.write_str("the catalog Application"),
            Self::SharedCatalog => formatter.write_str("the shared catalog Application"),
        }
    }
}

/// Record that `owner` generates Application `namespace`/`name`, failing with
/// the fix when another Application of the target already has that name.
fn claim_application(
    owners: &mut BTreeMap<(String, String), ApplicationOwner>,
    target: &str,
    namespace: &str,
    name: &str,
    owner: ApplicationOwner,
) -> Result<()> {
    let key = (namespace.to_owned(), name.to_owned());
    let Some(previous) = owners.get(&key) else {
        owners.insert(key, owner);
        return Ok(());
    };
    // Only a Release's name can be changed, through its group's template.
    // The example keeps the target, because a target-independent name can
    // collide with another target's Application in a shared namespace.
    let fix = match (previous, &owner) {
        (ApplicationOwner::Release { group: first, .. }, ApplicationOwner::Release { group: second, .. })
            if first == second =>
        {
            format!(
                "ApplicationGroup {first:?} needs an applicationNameTemplate that gives each Release its own name, for example '${{ target.metadata.name }}-${{ release.metadata.name }}'"
            )
        }
        (ApplicationOwner::Release { group: first, .. }, ApplicationOwner::Release { group: second, .. }) => {
            format!(
                "set applicationNameTemplate on ApplicationGroup {first:?} or {second:?} so their names differ, for example '${{ target.metadata.name }}-{second}-${{ release.metadata.name }}'"
            )
        }
        (ApplicationOwner::Release { group, .. }, _) | (_, ApplicationOwner::Release { group, .. }) => format!(
            "rename the Release Application with ApplicationGroup {group:?} applicationNameTemplate, for example '${{ target.metadata.name }}-${{ release.metadata.name }}'"
        ),
        _ => "rename the catalog Application with DeploymentTarget.spec.catalogApplication.name".to_owned(),
    };
    Err(NylError::config(format!(
        "{previous} and {owner} of DeploymentTarget {target:?} generate the same Argo CD Application {namespace}/{name}; {fix}"
    )))
}

fn application_name_hint(group: &ApplicationGroup, release: &crate::resources::Release) -> String {
    format!("{}/{}", group.metadata.name, release.metadata.name)
}

pub(super) fn resolve_git_publication(
    inventory: &GitOpsInventory,
    publication: &GitPublication,
) -> Result<(Option<String>, InlineGitRepository, Option<PathBuf>)> {
    let (repository, path) =
        inventory.resolve_git_repository(publication.repository_ref.as_ref(), publication.repository.as_ref())?;
    let name = publication
        .repository_ref
        .as_ref()
        .map(|reference| reference.name.clone());
    Ok((name.filter(|_| path.is_some()), repository, path))
}

pub(super) fn resolve_cluster(inventory: &GitOpsInventory, name: &str) -> Result<(Cluster, PathBuf)> {
    let discovered = inventory
        .get(GitOpsResourceKind::Cluster, name)
        .ok_or_else(|| NylError::config(format!("Cluster {name:?} was not found")))?;
    let effective = super::resolve_cluster_contract(inventory, name)?;
    Ok((effective.cluster, discovered.source_path.clone()))
}

pub(super) fn render_effective_control(
    discovered: &super::DiscoveredGitOpsResource,
    session: &RenderSession,
) -> Result<Option<GitOpsResource>> {
    let rendered = TemplateEngine::new().render_named(
        &discovered.source_path.display().to_string(),
        &discovered.raw_document,
        &session.template_context().to_json(),
    )?;
    let documents = SourceContext::new(discovered.source_path.clone()).parse_yaml_documents(&rendered)?;
    if documents.is_empty() {
        return Ok(None);
    }
    if documents.len() != 1 {
        return Err(NylError::config(format!(
            "GitOps resource {} document {} renders more than one document",
            discovered.source_path.display(),
            discovered.document_index
        )));
    }
    let effective = crate::resources::parse_gitops_resource(&documents[0])
        .map_err(|error| {
            NylError::from_core_at(
                error,
                format!(
                    "{}#document-{}",
                    discovered.source_path.display(),
                    discovered.document_index
                ),
            )
        })?
        .ok_or_else(|| {
            NylError::config(format!(
                "GitOps resource {} document {} does not retain its static envelope after target rendering",
                discovered.source_path.display(),
                discovered.document_index
            ))
        })?;
    let effective_identity = match &effective {
        GitOpsResource::GitRepository(resource) => (GitOpsResourceKind::GitRepository, &resource.metadata.name),
        GitOpsResource::Cluster(resource) => (GitOpsResourceKind::Cluster, &resource.metadata.name),
        GitOpsResource::ArgoCDInstance(resource) => (GitOpsResourceKind::ArgoCDInstance, &resource.metadata.name),
        GitOpsResource::DeploymentTarget(resource) => (GitOpsResourceKind::DeploymentTarget, &resource.metadata.name),
        GitOpsResource::AppProjectDefinition(resource) => {
            (GitOpsResourceKind::AppProjectDefinition, &resource.metadata.name)
        }
        GitOpsResource::ApplicationGroup(resource) => (GitOpsResourceKind::ApplicationGroup, &resource.metadata.name),
        GitOpsResource::Environment(resource) => (GitOpsResourceKind::Environment, &resource.metadata.name),
        GitOpsResource::EnvironmentGroup(resource) => (GitOpsResourceKind::EnvironmentGroup, &resource.metadata.name),
        GitOpsResource::EnvironmentTemplate(resource) => {
            (GitOpsResourceKind::EnvironmentTemplate, &resource.metadata.name)
        }
        GitOpsResource::PromotionPath(resource) => (GitOpsResourceKind::PromotionPath, &resource.metadata.name),
    };
    if effective_identity.0 != discovered.identity.kind || effective_identity.1 != &discovered.identity.name {
        return Err(NylError::config(format!(
            "GitOps resource {} document {} must retain static identity {}/{} after target rendering",
            discovered.source_path.display(),
            discovered.document_index,
            discovered.identity.kind.as_str(),
            discovered.identity.name
        )));
    }
    Ok(Some(effective))
}

/// The ApplicationGroup `discovered` is for the target `session` renders, or
/// `None` when its document renders to no document, which omits the group for
/// that target.
///
/// Contract: [Structural templating](../../../../nyl/book/src/content/docs/kubernetes-gitops/resource-guides/application-group.md#structural-templating)
/// and [unit documents](../../../../design/orchestration-core.md), where an
/// ApplicationGroup that renders to nothing counts as `enabled: false`. This is
/// the only way a selected group leaves a target without an error: a template
/// that fails to render, or renders anything but one ApplicationGroup with the
/// static identity, is an error.
///
/// Targets selected the group by its literal labels before rendering, so the
/// rendered `metadata.labels` must equal them; this is where that invariant is
/// enforced for every reader of discovery's labels.
pub(super) fn render_effective_group(
    discovered: &super::DiscoveredGitOpsResource,
    session: &RenderSession,
) -> Result<Option<ApplicationGroup>> {
    // `render_effective_control` already checks that the kind is unchanged, so
    // the other variants are unreachable; the error keeps this total.
    let group = match render_effective_control(discovered, session)? {
        None => return Ok(None),
        Some(GitOpsResource::ApplicationGroup(group)) => *group,
        Some(_) => {
            return Err(NylError::config(format!(
                "GitOps resource {} document {} is not an ApplicationGroup after target rendering",
                discovered.source_path.display(),
                discovered.document_index
            )))
        }
    };
    if group.metadata.labels != discovered.static_labels {
        return Err(NylError::config(format!(
            "ApplicationGroup {:?} renders metadata.labels {:?}, but targets selected it by the literal labels {:?} in {}; write metadata.labels literally, without templating, because targets select on them before rendering",
            group.metadata.name,
            group.metadata.labels,
            discovered.static_labels,
            discovered.source_path.display()
        )));
    }
    Ok(Some(group))
}

struct ResolvedGroupSource {
    root: PathBuf,
    provenance_root: PathBuf,
    candidate_files: Vec<PathBuf>,
    files: Vec<StaticReleaseFile>,
    renderer_mode: RendererConfigMode,
    source_session: Option<RenderSession>,
    remote: bool,
    provenance_inputs: Vec<PathBuf>,
    repository: Option<nyl_core::resources::ReadGitRepository>,
    /// The resolver a remote checkout was materialized by: without a render
    /// cache it owns the temporary directory the checkout lives in, which
    /// must outlive every reader of `root`.
    _checkout: Option<Box<crate::render::artifact::ArtifactResolver>>,
}

impl ResolvedGroupSource {
    /// A source without Release files, for groups a partial selection leaves untouched.
    fn empty(root: PathBuf) -> Self {
        Self {
            root,
            provenance_root: PathBuf::new(),
            candidate_files: Vec::new(),
            files: Vec::new(),
            renderer_mode: RendererConfigMode::Central,
            source_session: None,
            remote: false,
            provenance_inputs: Vec::new(),
            repository: None,
            _checkout: None,
        }
    }
}

struct StaticReleaseFile {
    path: PathBuf,
    name: Option<String>,
    /// Literal input declarations; empty when the Release declares none.
    inputs: BTreeMap<String, nyl_core::bindings::InputDeclaration>,
}

/// Resolve the target's Release inputs before any Release renders, so every
/// binding problem of the target is reported together.
#[allow(clippy::too_many_arguments)] // Each is one independent input source of the bindings.
fn resolve_prepared_release_inputs(
    inventory: &GitOpsInventory,
    target: &DeploymentTarget,
    groups: &[PreparedGroup],
    disabled_groups: &BTreeSet<String>,
    git: &dyn super::inputs::GitBlobSource,
    publication: Option<&super::inputs::PublicationBase>,
    pinned_state: Option<&BTreeMap<PathBuf, Vec<u8>>>,
    orchestrated: Option<&super::inputs::OrchestratedInputs>,
) -> Result<super::inputs::ResolvedTargetInputs> {
    let releases = groups
        .iter()
        .flat_map(|prepared| {
            prepared.source.files.iter().filter_map(|file| {
                file.name.as_ref().map(|name| super::inputs::ReleaseDeclaration {
                    key: ReleaseKey {
                        group: prepared.group.metadata.name.clone(),
                        release: name.clone(),
                    },
                    declarations: &file.inputs,
                    source: &file.path,
                })
            })
        })
        .collect::<Vec<_>>();
    let paths = inventory.paths();
    let repositories = |reference: &nyl_core::resources::LocalReference| {
        let (repository, source) = inventory.resolve_git_repository(Some(reference), None)?;
        let source = source.expect("a referenced GitRepository has a source file");
        // Absolute, like `$fromFile` paths, so the cache recorder reads the
        // file wherever the command runs.
        Ok((repository, inventory.project_root.join(source)))
    };
    super::inputs::resolve_target_inputs(
        target,
        &releases,
        disabled_groups,
        &super::inputs::InputSources {
            paths: &paths,
            repositories: &repositories,
            git,
            publication,
            pinned_state,
            orchestrated,
            visible_files: &inventory.worktree_data_files,
        },
    )
}

fn resolve_remote_group_source(
    inventory: &GitOpsInventory,
    source: &ApplicationGroupSource,
    git_manager: &mut Option<GitManager>,
    cache: Option<&GitOpsCache>,
    cached_only: bool,
    provenance_inputs: &mut Vec<PathBuf>,
) -> Result<(
    PathBuf,
    PathBuf,
    nyl_core::resources::ReadGitRepository,
    crate::render::artifact::ArtifactResolver,
)> {
    let (repository, repository_path) = resolve_source_repository(inventory, source)?;
    if let Some(repository_path) = repository_path {
        provenance_inputs.push(repository_path);
    }
    let commit = source
        .git
        .commit
        .as_deref()
        .expect("validated remote source has commit");
    let revision = source
        .git
        .revision
        .as_deref()
        .expect("validated remote source has revision");
    let artifacts = crate::render::artifact::ArtifactResolver::new(
        &inventory.project_root,
        &inventory.project_config,
        cache.cloned(),
    )?;
    let request = crate::render::artifact::ArtifactRequest::GitSource {
        repository: repository.repo_url.clone(),
        revision: revision.to_owned(),
        commit: Some(commit.to_owned()),
        subpath: None,
    };
    let checkout = if let Some(artifact) = artifacts.lookup(&request)? {
        artifacts.materialize_git(&artifact)?
    } else {
        let manager = if let Some(manager) = git_manager {
            manager
        } else {
            git_manager.insert(GitManager::for_cache(cache).map_err(NylError::Git)?)
        };
        // Offline, the pinned commit comes from the Git cache or not at all.
        let checkout = if cached_only {
            manager.resolve_ref_cached(&repository.repo_url, Some(commit), None)
        } else {
            manager.resolve_ref(&repository.repo_url, Some(commit), None)
        }
        .map_err(NylError::Git)?;
        let archive = tempfile::NamedTempFile::new()?;
        crate::render::artifact::ArtifactResolver::archive_git_tree(&checkout, archive.path())?;
        let artifact = artifacts.store(
            &request,
            archive.path(),
            crate::render::artifact::ArtifactFormat::GitArchive,
            Some(commit.to_owned()),
        )?;
        artifacts.materialize_git(&artifact)?
    };
    let selected = checked_checkout_subpath(&checkout, source.checkout_path(), "ApplicationGroup source.path")?;
    Ok((selected, checkout, repository, artifacts))
}

/// The literal input declarations of one ApplicationGroup's Releases: by
/// Release name, each declared input by its name.
pub type GroupReleaseInputs = BTreeMap<String, BTreeMap<String, nyl_core::bindings::InputDeclaration>>;

/// The declared inputs of the Releases `target_name` selects, by
/// ApplicationGroup, read with only the group selection and group-source
/// steps of a target compile: nothing renders, and a disabled group is not
/// listed. A group whose source cannot be read, such as a remote source
/// that is neither cached nor fetchable, is `Err` with why, so one group
/// leaves the others readable.
///
/// Remote sources are read from the artifacts of `cache` first, then from
/// the Git cache at `git_cache_dir` (beneath `cache` without one): with
/// `offline` from there only, otherwise fetched when missing, falling back to
/// the cached copy when the fetch fails, as `nyl validate` reads them.
///
/// Contract: [Declarations](../../../../design/release-inputs.md#declarations),
/// read by promotion validation ([PromotionPath](../../../../design/promotion.md#promotionpath)).
pub fn declared_release_inputs(
    inventory: &GitOpsInventory,
    target_name: &str,
    cache: Option<&GitOpsCache>,
    git_cache_dir: Option<&Path>,
    offline: bool,
) -> Result<BTreeMap<String, std::result::Result<GroupReleaseInputs, String>>> {
    let target = match inventory
        .get(GitOpsResourceKind::DeploymentTarget, target_name)
        .and_then(|discovered| discovered.resource.as_ref())
    {
        Some(GitOpsResource::DeploymentTarget(target)) => target.clone(),
        _ => {
            return Err(NylError::config(format!(
                "DeploymentTarget {target_name:?} was not found or is not static"
            )))
        }
    };
    let (cluster, _) = resolve_cluster(inventory, target.cluster_name())?;
    let session = RenderSession::for_target(&inventory.project_root, &inventory.project_config, &target, &cluster)?
        .with_cache(cache.cloned())
        .with_git_offline(offline);
    let (groups, _) = selected_groups(inventory, &target, &session)?;
    let mut git_manager =
        git_cache_dir.map(|directory| GitManager::with_cache_dir(directory).with_render_cache(cache.cloned()));
    let mut declared = BTreeMap::new();
    for (group_resource_path, group) in groups {
        let inputs = resolve_group_source(
            inventory,
            &group_resource_path,
            &group,
            &target,
            &mut git_manager,
            cache,
            offline,
        )
        .map(|source| {
            source
                .files
                .into_iter()
                .filter_map(|file| Some((file.name?, file.inputs)))
                .collect::<GroupReleaseInputs>()
        })
        .map_err(|error| error.to_string());
        declared.insert(group.metadata.name.clone(), inputs);
    }
    Ok(declared)
}

/// Enabled groups with their resource paths, and the names of disabled ones.
pub(super) type SelectedGroups = (Vec<(PathBuf, ApplicationGroup)>, BTreeSet<String>);

/// The ApplicationGroups `target` selects: the enabled ones with their
/// resource paths, sorted by name, and the names of the disabled ones.
/// Effective `spec.enabled` is evaluated after selection.
pub(super) fn selected_groups(
    inventory: &GitOpsInventory,
    target: &DeploymentTarget,
    session: &RenderSession,
) -> Result<SelectedGroups> {
    let mut groups = Vec::new();
    let mut disabled = BTreeSet::new();
    for discovered in inventory.resources.values() {
        if discovered.identity.kind != GitOpsResourceKind::ApplicationGroup
            || !target_selects_group(target, &discovered.static_labels)
        {
            continue;
        }
        match render_effective_group(discovered, session)? {
            Some(group) if group.spec.enabled => groups.push((discovered.source_path.clone(), group)),
            Some(group) => {
                disabled.insert(group.metadata.name.clone());
            }
            // Omitted for this target, which counts as `enabled: false`.
            None => {
                disabled.insert(discovered.identity.name.clone());
            }
        }
    }
    groups.sort_by(|left, right| left.1.metadata.name.cmp(&right.1.metadata.name));
    Ok((groups, disabled))
}

/// The root and file selection of a local ApplicationGroup source, or `None`
/// for a remote one. The root must exist.
pub(super) fn local_group_source(
    inventory: &GitOpsInventory,
    group_resource_path: &Path,
    group: &ApplicationGroup,
) -> Result<Option<(PathBuf, ApplicationGroupSource)>> {
    let (root, source) = match &group.spec.source {
        Some(source) if source.is_remote() => return Ok(None),
        Some(source) => (
            local_group_source_root(inventory, &group.metadata.name, source.git.path())?,
            source.clone(),
        ),
        None => (
            crate::gitops::derived_group_source_root(
                &inventory.project_root,
                group_resource_path,
                &group.metadata.name,
            ),
            default_group_source(),
        ),
    };
    ensure_group_source_root(&group.metadata.name, &root)?;
    Ok(Some((root, source)))
}

fn ensure_group_source_root(group: &str, root: &Path) -> Result<()> {
    if root.is_dir() {
        Ok(())
    } else {
        Err(NylError::config(format!(
            "ApplicationGroup {group:?} source directory does not exist: {}",
            root.display()
        )))
    }
}

/// The files a local group source renders: Git-visible YAML beneath `root`,
/// selected by the source, excluding control resources.
pub(super) fn local_candidate_files(
    inventory: &GitOpsInventory,
    root: &Path,
    source: &ApplicationGroupSource,
) -> Vec<PathBuf> {
    let files = inventory
        .worktree_yaml_files
        .iter()
        .map(|path| inventory.worktree_root.join(path))
        .filter(|path| path.starts_with(root))
        .collect();
    select_candidate_files(inventory, root, source, files)
}

fn select_candidate_files(
    inventory: &GitOpsInventory,
    root: &Path,
    source: &ApplicationGroupSource,
    mut files: Vec<PathBuf>,
) -> Vec<PathBuf> {
    let control_files = inventory
        .resources
        .values()
        .map(|resource| inventory.project_root.join(&resource.source_path))
        .collect::<BTreeSet<_>>();
    files.retain(|path| !control_files.contains(path) && source_matches(root, path, source));
    files.sort();
    files
}

fn resolve_group_source(
    inventory: &GitOpsInventory,
    group_resource_path: &Path,
    group: &ApplicationGroup,
    target: &DeploymentTarget,
    git_manager: &mut Option<GitManager>,
    cache: Option<&GitOpsCache>,
    cached_only: bool,
) -> Result<ResolvedGroupSource> {
    let mut provenance_inputs = Vec::new();
    let (root, source, remote_root, source_repository, candidate_files, checkout) = match &group.spec.source {
        Some(source) if source.is_remote() => {
            let (selected, checkout, repository, artifacts) = resolve_remote_group_source(
                inventory,
                source,
                git_manager,
                cache,
                cached_only,
                &mut provenance_inputs,
            )?;
            ensure_group_source_root(&group.metadata.name, &selected)?;
            let files = select_candidate_files(inventory, &selected, source, collect_checkout_yaml(&selected)?);
            (
                selected,
                source.clone(),
                Some(checkout),
                Some(repository),
                files,
                Some(Box::new(artifacts)),
            )
        }
        _ => {
            let (root, source) = local_group_source(inventory, group_resource_path, group)?
                .expect("a source that is not remote is local");
            let files = local_candidate_files(inventory, &root, &source);
            (root, source, None, None, files, None)
        }
    };
    let files = static_release_files(&candidate_files)?;

    let source_session = build_group_source_session(inventory, target, remote_root.as_deref(), &source)?;

    Ok(ResolvedGroupSource {
        root,
        provenance_root: remote_root.clone().unwrap_or_else(|| inventory.project_root.clone()),
        candidate_files,
        files,
        renderer_mode: source.renderer_config.mode,
        source_session,
        remote: remote_root.is_some(),
        provenance_inputs,
        repository: source_repository,
        _checkout: checkout,
    })
}

/// Resolve a local ApplicationGroup `spec.source.path` under the shared local
/// path rule ([`crate::util::project_path`]).
pub(crate) fn local_group_source_root(inventory: &GitOpsInventory, group: &str, path: &str) -> Result<PathBuf> {
    let root = inventory.paths().resolve("spec.source.path", path)?;
    if !root.is_dir() {
        return Err(NylError::config(format!(
            "ApplicationGroup {group:?} source directory does not exist: {} (spec.source.path {path:?} is relative \
             to {}; start it with '/' to name a path from the Git worktree root)",
            root.display(),
            inventory.project_root.display()
        )));
    }
    Ok(root)
}

use crate::util::project_path::checkout_subpath as checked_checkout_subpath;

fn build_group_source_session(
    inventory: &GitOpsInventory,
    target: &DeploymentTarget,
    remote_root: Option<&Path>,
    source: &ApplicationGroupSource,
) -> Result<Option<RenderSession>> {
    Ok(match (remote_root, source.renderer_config.mode) {
        (Some(remote_root), RendererConfigMode::Remote) => {
            let project_root = checked_checkout_subpath(
                remote_root,
                source.renderer_config.project_path.as_deref().unwrap_or("."),
                "ApplicationGroup source.rendererConfig.projectPath",
            )?;
            let (cluster, _) = resolve_cluster(inventory, target.cluster_name())?;
            Some(RenderSession::for_remote_target(
                &project_root,
                target,
                &cluster,
                inventory.project_config.resource_catalogue.clone(),
            )?)
        }
        (Some(_), RendererConfigMode::Central) => {
            let (cluster, _) = resolve_cluster(inventory, target.cluster_name())?;
            Some(RenderSession::for_untrusted_source(
                &inventory.project_root,
                &inventory.project_config,
                target,
                &cluster,
            )?)
        }
        (None, _) => None,
    })
}

fn static_release_files(files: &[PathBuf]) -> Result<Vec<StaticReleaseFile>> {
    let mut release_files = Vec::new();
    for path in files {
        if let Some(envelope) = crate::render::static_release_envelope(path)? {
            release_files.push(StaticReleaseFile {
                path: path.clone(),
                name: envelope.name,
                inputs: envelope.inputs,
            });
        }
    }
    Ok(release_files)
}

fn manifest_path_identity(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn unclaimed_group_manifests<'a>(
    source: &'a ResolvedGroupSource,
    claimed_source_files: &BTreeSet<PathBuf>,
) -> Vec<&'a Path> {
    source
        .candidate_files
        .iter()
        .filter(|path| !claimed_source_files.contains(&manifest_path_identity(path)))
        .map(PathBuf::as_path)
        .collect()
}

fn warn_unclaimed_group_manifests(
    group: &ApplicationGroup,
    source: &ResolvedGroupSource,
    claimed_source_files: &BTreeSet<PathBuf>,
) {
    for path in unclaimed_group_manifests(source, claimed_source_files) {
        let display_path = path.strip_prefix(&source.root).unwrap_or(path);
        tracing::warn!(
            application_group = %group.metadata.name,
            manifest = %display_path.display(),
            "ApplicationGroup ignored manifest because it contains no literal k8s.gitops.nyl/v1 Release and is not included by another Release"
        );
    }
}

fn resolve_source_repository(
    inventory: &GitOpsInventory,
    source: &ApplicationGroupSource,
) -> Result<(nyl_core::resources::ReadGitRepository, Option<PathBuf>)> {
    inventory.resolve_git_source(&source.git)
}

fn collect_checkout_yaml(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in WalkDir::new(root).follow_links(false) {
        let entry = entry.map_err(|error| NylError::config(format!("Failed to scan remote source: {error}")))?;
        if entry.file_type().is_file()
            && entry
                .path()
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| matches!(value, "yaml" | "yml"))
        {
            files.push(entry.path().to_path_buf());
        }
    }
    Ok(files)
}

/// The source of an ApplicationGroup that declares none: every YAML file
/// beneath its derived root.
pub(super) fn default_group_source() -> ApplicationGroupSource {
    ApplicationGroupSource {
        git: GitSource {
            path: Some(String::new()),
            ..GitSource::default()
        },
        include: vec!["*.yaml".to_string(), "*.yml".to_string()],
        exclude: Vec::new(),
        recursive: true,
        renderer_config: RendererConfig::default(),
        unknown_fields: DenyUnknownFields,
    }
}

/// Whether an ApplicationGroup source selects a file below its root.
pub fn source_matches(root: &Path, path: &Path, source: &ApplicationGroupSource) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    if !source.recursive && relative.parent().is_some_and(|parent| !parent.as_os_str().is_empty()) {
        return false;
    }
    let options = MatchOptions {
        case_sensitive: true,
        require_literal_separator: false,
        require_literal_leading_dot: true,
    };
    let included = source
        .include
        .iter()
        .any(|pattern| Pattern::new(pattern).is_ok_and(|pattern| pattern.matches_path_with(relative, options)));
    included
        && !source
            .exclude
            .iter()
            .any(|pattern| Pattern::new(pattern).is_ok_and(|pattern| pattern.matches_path_with(relative, options)))
}

fn render_application_name(
    template_values: &TemplateValueExpander,
    session: &RenderSession,
    group: &ApplicationGroup,
    release: &crate::resources::Release,
) -> Result<String> {
    let Some(template) = &group.spec.application_name_template else {
        return Ok(release.metadata.name.clone());
    };
    let mut context = session
        .template_context()
        .to_json()
        .as_object()
        .cloned()
        .expect("template context is an object");
    context.insert("release".to_string(), serde_json::to_value(release)?);
    template_values.expand(
        "ApplicationGroup.spec.applicationNameTemplate",
        template,
        &Value::Object(context),
    )
}

fn apply_release_application_override(
    application: &mut Value,
    release: &crate::resources::Release,
    group: &ApplicationGroup,
) -> Result<()> {
    let Some(mut override_value) = release
        .spec
        .argocd
        .as_ref()
        .and_then(|argocd| argocd.application_override.clone())
    else {
        return Ok(());
    };
    let sync_options = take_release_sync_option_additions(&mut override_value, release, group)?;
    let mut paths = Vec::new();
    if !override_value.is_empty() {
        collect_leaf_paths(&Value::Object(override_value.clone()), &mut Vec::new(), &mut paths);
    }
    for path in &paths {
        const IMMUTABLE_PATHS: &[&str] = &[
            "apiVersion",
            "kind",
            "metadata.name",
            "metadata.namespace",
            "metadata.finalizers.**",
            "spec.project",
            "spec.source.**",
            "spec.sources.**",
            "spec.destination.**",
            "spec.syncPolicy.**",
        ];
        if !is_supported_application_field_path(path) {
            return Err(NylError::config(format!(
                "Release {:?} attempts to customize unsupported Argo CD Application field {path:?}",
                release.metadata.name
            )));
        }
        if IMMUTABLE_PATHS
            .iter()
            .any(|pattern| path_matches_glob(path, pattern).unwrap_or(false))
        {
            return Err(NylError::config(format!(
                "Release {:?} cannot customize platform-owned Argo CD Application field {path:?}",
                release.metadata.name
            )));
        }
        if group
            .spec
            .release_customization
            .denied_paths
            .iter()
            .any(|pattern| path_matches_glob(path, pattern).unwrap_or(false))
            || !group
                .spec
                .release_customization
                .allowed_paths
                .iter()
                .any(|pattern| path_matches_glob(path, pattern).unwrap_or(false))
        {
            return Err(NylError::config(format!(
                "Release {:?} is not allowed to customize Argo CD Application field {path:?}",
                release.metadata.name
            )));
        }
    }
    *application = crate::util::deep_merge_value(Some(application.clone()), Value::Object(override_value));
    merge_release_sync_options(application, sync_options)?;
    Ok(())
}

fn take_release_sync_option_additions(
    application_override: &mut serde_json::Map<String, Value>,
    release: &crate::resources::Release,
    group: &ApplicationGroup,
) -> Result<Vec<String>> {
    let Some(spec) = application_override.get_mut("spec").and_then(Value::as_object_mut) else {
        return Ok(Vec::new());
    };
    let Some(sync_policy) = spec.get_mut("syncPolicy").and_then(Value::as_object_mut) else {
        return Ok(Vec::new());
    };
    let Some(value) = sync_policy.remove("+syncOptions") else {
        return Ok(Vec::new());
    };
    let values = value.as_array().ok_or_else(|| {
        NylError::config(format!(
            "Release {:?} spec.argocd.applicationOverride.spec.syncPolicy.+syncOptions must be an array of strings",
            release.metadata.name
        ))
    })?;
    let mut additions = Vec::new();
    for value in values {
        let option = value.as_str().ok_or_else(|| {
            NylError::config(format!(
                "Release {:?} spec.argocd.applicationOverride.spec.syncPolicy.+syncOptions must be an array of strings",
                release.metadata.name
            ))
        })?;
        if !group
            .spec
            .release_customization
            .allowed_sync_options
            .iter()
            .any(|allowed| allowed == option)
        {
            return Err(NylError::config(format!(
                "Release {:?} is not allowed to add Argo CD sync option {option:?}",
                release.metadata.name
            )));
        }
        if !additions.iter().any(|existing| existing == option) {
            additions.push(option.to_owned());
        }
    }
    if sync_policy.is_empty() {
        spec.remove("syncPolicy");
    }
    if spec.is_empty() {
        application_override.remove("spec");
    }
    Ok(additions)
}

fn merge_release_sync_options(application: &mut Value, additions: Vec<String>) -> Result<()> {
    if additions.is_empty() {
        return Ok(());
    }
    let spec = application
        .get_mut("spec")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| NylError::config("Generated Argo CD Application is missing spec"))?;
    let sync_policy = spec
        .entry("syncPolicy")
        .or_insert_with(|| Value::Object(serde_json::Map::new()))
        .as_object_mut()
        .ok_or_else(|| NylError::config("Generated Argo CD Application spec.syncPolicy is not an object"))?;
    let sync_options = sync_policy
        .entry("syncOptions")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| NylError::config("Generated Argo CD Application spec.syncPolicy.syncOptions is not an array"))?;
    let mut merged = sync_options
        .iter()
        .map(|option| {
            option
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| NylError::config("Generated Argo CD Application sync option is not a string"))
        })
        .collect::<Result<Vec<_>>>()?;
    merge_sync_options(&mut merged, additions);
    *sync_options = merged.into_iter().map(Value::String).collect();
    Ok(())
}

fn collect_leaf_paths(value: &Value, segments: &mut Vec<String>, output: &mut Vec<String>) {
    match value {
        Value::Object(object) if !object.is_empty() => {
            for (key, value) in object {
                segments.push(key.clone());
                collect_leaf_paths(value, segments, output);
                segments.pop();
            }
        }
        Value::Array(values) if !values.is_empty() => {
            for (index, value) in values.iter().enumerate() {
                segments.push(index.to_string());
                collect_leaf_paths(value, segments, output);
                segments.pop();
            }
        }
        _ => output.push(crate::resources::join_field_path_segments(segments)),
    }
}

fn insert_file(files: &mut BTreeMap<PathBuf, Vec<u8>>, path: PathBuf, bytes: Vec<u8>) -> Result<()> {
    nyl_core::resources::relative_path_to_posix("rendered path", &path)?;
    if files.insert(path.clone(), bytes).is_some() {
        return Err(NylError::config(format!(
            "More than one rendered resource owns {}",
            path.display()
        )));
    }
    Ok(())
}

fn join_posix(prefix: &str, relative: &Path) -> Result<String> {
    let relative = relative
        .to_str()
        .ok_or_else(|| NylError::config("Rendered path is not valid UTF-8"))?
        .replace('\\', "/");
    if prefix.is_empty() {
        Ok(relative)
    } else {
        Ok(format!("{prefix}/{relative}"))
    }
}

fn validate_path_segment(field: &str, value: &str) -> Result<()> {
    if value.is_empty() || matches!(value, "." | "..") || value.contains(['/', '\\', '\0']) {
        Err(NylError::config(format!(
            "{field} {value:?} is not a safe path segment"
        )))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::observation::{DirectRelease, PublishedDirectRelease};
    use super::namespaces::is_namespace;
    use super::project::{build_generated_project, destination_admits_cluster};

    fn release(group: &str, name: &str, namespace: &str) -> PublishedDirectRelease {
        PublishedDirectRelease {
            key: format!("{group}/{name}"),
            group: group.to_owned(),
            release: DirectRelease {
                name: name.to_owned(),
                namespace: namespace.to_owned(),
                destination_namespace: namespace.to_owned(),
            },
            directory: format!("{group}/{name}"),
        }
    }

    fn facts(target: &str, destination: &str, releases: Vec<PublishedDirectRelease>) -> DirectFacts {
        DirectFacts {
            target: target.to_owned(),
            destination: destination.to_owned(),
            releases,
            objects: Vec::new(),
        }
    }

    /// Catches two Releases sharing one release state: within a target, and
    /// across two targets that reach one cluster, however their Cluster
    /// resources are named; targets on other clusters never collide.
    #[test]
    fn test_direct_releases_collide_by_state_identity_on_one_destination() {
        let one = facts("a", "https://kind:6443", vec![release("web", "api", "api")]);
        let same_cluster = facts("b", "https://kind:6443", vec![release("web", "api", "api")]);
        let error = check_direct_collisions(&[one.clone(), same_cluster])
            .unwrap_err()
            .to_string();
        assert!(error.contains("NYL-KUBERNETES-DIRECT-RELEASE-COLLISION"), "{error}");
        let other_cluster = facts("b", "https://other:6443", vec![release("web", "api", "api")]);
        assert!(check_direct_collisions(&[one.clone(), other_cluster]).is_ok());
        // Two spellings of one server are one cluster.
        let respelled = facts("b", "HTTPS://Kind:6443/", vec![release("web", "api", "api")]);
        assert!(check_direct_collisions(&[one.clone(), respelled]).is_err());
        let twice = facts(
            "a",
            "https://kind:6443",
            vec![release("web", "api", "api"), release("jobs", "api", "api")],
        );
        assert!(check_direct_collisions(&[twice]).is_err());
        let other_namespace = facts("b", "https://kind:6443", vec![release("web", "api", "b-api")]);
        assert!(check_direct_collisions(&[one, other_namespace]).is_ok());
    }

    /// Catches one object being rendered by Releases of two direct targets
    /// on one cluster, where the last writer would win silently.
    #[test]
    fn test_one_object_has_one_owner_across_direct_targets_on_a_cluster() {
        let object = |release: &str| {
            (
                release.to_owned(),
                String::new(),
                "ConfigMap".to_owned(),
                Some("shared".to_owned()),
                "settings".to_owned(),
            )
        };
        let mut a = facts("a", "https://kind:6443", vec![release("web", "a", "a")]);
        a.objects.push(object("web/a"));
        let mut b = facts("b", "https://kind:6443", vec![release("web", "b", "b")]);
        b.objects.push(object("web/b"));
        let error = check_direct_collisions(&[a, b]).unwrap_err().to_string();
        assert!(error.contains("ConfigMap shared/settings"), "{error}");
    }

    use super::*;

    #[test]
    fn test_settle_standalone_release_leaves_delegated_namespaces_to_their_owner() {
        let group: ApplicationGroup = serde_json::from_value(serde_json::json!({
            "apiVersion": "k8s.gitops.nyl/v1", "kind": "ApplicationGroup", "metadata": {"name": "web"},
            "spec": {"applicationNamespace": "argocd", "sharedNamespaces": {
                "shared": {"owner": {"kind": "Dedicated", "applicationGroup": "platform"}}}}
        }))
        .unwrap();
        let release: crate::resources::Release = serde_json::from_value(serde_json::json!({
            "apiVersion": "k8s.nyl/v1", "kind": "Release", "metadata": {"name": "api", "namespace": "shared"},
            "spec": {"additionalNamespaces": ["kube-system", "jobs"]}
        }))
        .unwrap();
        let settled = settle_standalone_release(Some(&group), &release, Vec::new(), HashMap::new(), None).unwrap();
        let namespaces = settled
            .manifests
            .iter()
            .filter(|manifest| is_namespace(manifest))
            .map(|manifest| manifest["metadata"]["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        // The Dedicated owner and the bootstrap namespace are not this Release's.
        assert_eq!(namespaces, ["jobs"]);
        assert_eq!(settled.destination_namespace, "shared");

        let authored =
            vec![serde_json::json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "shared"}})];
        let error = settle_standalone_release(Some(&group), &release, authored, HashMap::new(), None).unwrap_err();
        assert!(
            error.to_string().contains("its configured owner kind is Dedicated"),
            "{error}"
        );
    }

    fn generated_project(spec: AppProjectTemplate) -> GeneratedProject {
        GeneratedProject {
            metadata: serde_json::json!({"name": "web", "namespace": "argocd"}),
            spec,
            group: "web".into(),
            cluster: "production".into(),
            destination: ClusterDestination {
                server: Some("https://kubernetes.default.svc".into()),
                name: None,
            },
            namespace_create: true,
            declared_namespaces: None,
            retained_namespaces: BTreeSet::new(),
            retained_namespaced_kinds: Vec::new(),
            retained_cluster_kinds: Vec::new(),
        }
    }

    fn scoped_cluster() -> Cluster {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "k8s.nyl/v1", "kind": "Cluster", "metadata": {"name": "production"},
            "spec": {"destination": {"server": "https://kubernetes.default.svc"},
                "kubernetes": {"kubeVersion": "1.31.4",
                    "apiVersions": ["v1", "v1/Namespace", "v1/ConfigMap", "rbac.authorization.k8s.io/v1/ClusterRole"],
                    "clusterScopedKinds": ["core/Namespace", "rbac.authorization.k8s.io/ClusterRole"]}}
        }))
        .unwrap()
    }

    fn usage(kinds: &[(&str, &str)]) -> ProjectUsage {
        ProjectUsage {
            namespaces: BTreeSet::from(["web".to_owned()]),
            kinds: kinds
                .iter()
                .map(|(group, kind)| ((*group).to_owned(), (*kind).to_owned()))
                .collect(),
        }
    }

    #[test]
    fn test_retention_augments_inferred_and_declared_project_scope() {
        let cluster = scoped_cluster();
        let scopes = ScopeResolver::new(cluster.spec.kubernetes.as_ref(), []);
        for declared in [false, true] {
            let mut group: ApplicationGroup = serde_json::from_value(serde_json::json!({
                "apiVersion":"k8s.gitops.nyl/v1", "kind":"ApplicationGroup", "metadata":{"name":"web"},
                "spec":{"applicationNamespace":"argocd", "retainedProjectNamespaces":["retired", "retired"],
                    "retainedNamespaceResourceWhitelist":[{"group":"batch", "kind":"CronJob"}, {"group":"", "kind":"ConfigMap"}],
                    "retainedClusterResourceWhitelist":[{"group":"rbac.authorization.k8s.io", "kind":"ClusterRole", "name":"reader"}]}
            }))
            .unwrap();
            if declared {
                group.spec.project_template = Some(AppProjectTemplate {
                    destinations: Some(vec![AppProjectDestination {
                        server: cluster.spec.destination.server.clone(),
                        name: None,
                        namespace: "web".into(),
                    }]),
                    cluster_resource_whitelist: Some(vec![]),
                    ..Default::default()
                });
            }
            let argocd: ArgoCDInstance = serde_json::from_value(serde_json::json!({
                "apiVersion":"k8s.gitops.nyl/v1", "kind":"ArgoCDInstance", "metadata":{"name":"control"},
                "spec":{"clusterRef":{"name":"production"}, "namespace":"argocd"}
            }))
            .unwrap();
            let repository = InlineGitRepository {
                repo_url: "https://repo".into(),
                publish_url: None,
            };
            let effective = build_generated_project(&group, &repository, &cluster, &argocd).unwrap();
            let ProjectManifest::Generated(generated) = effective.manifest else {
                panic!("expected generated project")
            };
            let manifest = generated.finish(&usage(&[("", "ConfigMap")]), &scopes).unwrap();
            let namespaces = manifest["spec"]["destinations"]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| d["namespace"].as_str().unwrap())
                .collect::<BTreeSet<_>>();
            assert_eq!(namespaces, BTreeSet::from(["web", "retired"]));
            assert_eq!(manifest["spec"]["destinations"].as_array().unwrap().len(), 2);
            // Retained kinds join the derived namespaced list without duplicating rendered ones.
            assert_eq!(
                manifest["spec"]["namespaceResourceWhitelist"],
                serde_json::json!([{"group":"", "kind":"ConfigMap"}, {"group":"batch", "kind":"CronJob"}])
            );
            assert!(manifest["spec"]["clusterResourceWhitelist"]
                .as_array()
                .unwrap()
                .contains(
                    &serde_json::json!({"group":"rbac.authorization.k8s.io", "kind":"ClusterRole", "name":"reader"})
                ));
            assert!(manifest["spec"]["clusterResourceWhitelist"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["kind"] == "Namespace" && p["name"] == "retired"));
            group.spec.retained_project_namespaces.clear();
            let ProjectManifest::Generated(empty) = build_generated_project(&group, &repository, &cluster, &argocd)
                .unwrap()
                .manifest
            else {
                panic!("expected generated project")
            };
            let empty_manifest = empty.finish(&usage(&[("", "ConfigMap")]), &scopes).unwrap();
            assert_eq!(empty_manifest["spec"]["destinations"].as_array().unwrap().len(), 1);
        }
    }

    #[test]
    fn test_generated_project_derives_whitelists_from_rendered_kinds_by_scope() {
        let cluster = scoped_cluster();
        // A CRD rendered in the target decides its kind's scope.
        let crd = serde_json::json!({"apiVersion": "apiextensions.k8s.io/v1", "kind": "CustomResourceDefinition",
            "spec": {"group": "example.com", "scope": "Cluster", "names": {"kind": "Widget"}}});
        let scopes = ScopeResolver::new(cluster.spec.kubernetes.as_ref(), [&crd]);
        let project = generated_project(AppProjectTemplate::default())
            .finish(
                &usage(&[
                    ("", "ConfigMap"),
                    ("", "Namespace"),
                    ("rbac.authorization.k8s.io", "ClusterRole"),
                    ("example.com", "Widget"),
                ]),
                &scopes,
            )
            .unwrap();
        assert_eq!(
            project["spec"]["clusterResourceWhitelist"],
            serde_json::json!([
                {"group": "", "kind": "Namespace"},
                {"group": "example.com", "kind": "Widget"},
                {"group": "rbac.authorization.k8s.io", "kind": "ClusterRole"},
            ])
        );
        assert_eq!(
            project["spec"]["namespaceResourceWhitelist"],
            serde_json::json!([{"group": "", "kind": "ConfigMap"}])
        );
        assert_eq!(
            project["spec"]["destinations"],
            serde_json::json!([{"server": "https://kubernetes.default.svc", "namespace": "web"}])
        );
    }

    #[test]
    fn test_generated_project_requires_known_scopes_only_for_derived_whitelists() {
        let cluster = scoped_cluster();
        let scopes = ScopeResolver::new(cluster.spec.kubernetes.as_ref(), []);
        let unknown = usage(&[("example.com", "Widget")]);
        let error = generated_project(AppProjectTemplate::default())
            .finish(&unknown, &scopes)
            .unwrap_err()
            .to_string();
        assert!(error.contains("example.com/Widget"), "{error}");
        assert!(error.contains("nyl capture cluster production"), "{error}");
        // Declaring both whitelists needs no scope knowledge.
        let declared = AppProjectTemplate {
            cluster_resource_whitelist: Some(Vec::new()),
            namespace_resource_whitelist: Some(vec![AppProjectResourcePattern {
                group: "example.com".into(),
                kind: "Widget".into(),
                name: None,
            }]),
            ..AppProjectTemplate::default()
        };
        let project = generated_project(declared).finish(&unknown, &scopes).unwrap();
        // Namespace creation stays admitted under a declared cluster whitelist.
        assert_eq!(
            project["spec"]["clusterResourceWhitelist"],
            serde_json::json!([{"group": "", "kind": "Namespace", "name": "web"}])
        );
    }

    #[test]
    fn test_destination_admits_cluster_by_server_or_name_pattern() {
        let destination = |server: Option<&str>, name: Option<&str>| AppProjectDestination {
            server: server.map(ToOwned::to_owned),
            name: name.map(ToOwned::to_owned),
            namespace: "*".to_owned(),
        };
        let by_server = ClusterDestination {
            server: Some("https://kubernetes.default.svc".to_owned()),
            name: None,
        };
        let by_name = ClusterDestination {
            server: None,
            name: Some("production".to_owned()),
        };
        // The default `server: '*'` admits clusters addressed either way.
        assert!(destination_admits_cluster(&destination(Some("*"), None), &by_server));
        assert!(destination_admits_cluster(&destination(Some("*"), None), &by_name));
        assert!(destination_admits_cluster(&destination(None, Some("prod*")), &by_name));
        assert!(!destination_admits_cluster(
            &destination(Some("https://*"), None),
            &by_name
        ));
        assert!(!destination_admits_cluster(
            &destination(None, Some("staging")),
            &by_name
        ));
    }

    #[test]
    fn included_manifests_are_not_reported_as_unclaimed() {
        let temporary = tempfile::TempDir::new().unwrap();
        let entry = temporary.path().join("release.yaml");
        let included = temporary.path().join("deployment.yaml");
        let ignored = temporary.path().join("notes.yaml");
        for path in [&entry, &included, &ignored] {
            std::fs::write(path, "---\n").unwrap();
        }
        let source = ResolvedGroupSource {
            candidate_files: vec![entry.clone(), included.clone(), ignored.clone()],
            files: vec![StaticReleaseFile {
                path: entry.clone(),
                name: Some("test".to_string()),
                inputs: BTreeMap::new(),
            }],
            ..ResolvedGroupSource::empty(temporary.path().to_path_buf())
        };
        let claimed = BTreeSet::from([manifest_path_identity(&entry), manifest_path_identity(&included)]);

        assert_eq!(unclaimed_group_manifests(&source, &claimed), vec![ignored.as_path()]);
    }

    const PLATFORM: &str = r"apiVersion: gitops.nyl/v1
kind: GitRepository
metadata:
  name: deploy
spec:
  repoURL: https://example.invalid/deploy.git
  publishURL: ssh://git@example.invalid/deploy.git
---
apiVersion: k8s.nyl/v1
kind: Cluster
metadata:
  name: prod-eu-1
spec:
  destination:
    server: https://kubernetes.default.svc
  kubernetes:
    kubeVersion: 1.31.4
    apiVersions: [v1, v1/ConfigMap, v1/Namespace]
    clusterScopedKinds: [core/Namespace]
---
apiVersion: k8s.gitops.nyl/v1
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
  publication:
    repositoryRef:
      name: deploy
    revision: deploy/production
    pathPrefix: production
";

    /// A Git project with the platform above, `group` as the only ApplicationGroup,
    /// and one Release in the group's derived source directory.
    fn templated_group_project(group: &str) -> tempfile::TempDir {
        let directory = tempfile::TempDir::new().unwrap();
        let root = directory.path();
        git2::Repository::init(root).unwrap();
        for (path, contents) in [
            ("nyl.toml", ""),
            ("config/platform.yaml", PLATFORM),
            ("config/group.yaml", group),
            (
                "applications/workloads/api.yaml",
                "apiVersion: k8s.nyl/v1\nkind: Release\nmetadata:\n  name: api\n  namespace: api\n---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: api\n  namespace: api\ndata:\n  stage: '{{ target.metadata.labels.environment }}'\n",
            ),
        ] {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        directory
    }

    fn group_document(labels: &str, spec: &str) -> String {
        format!(
            "apiVersion: k8s.gitops.nyl/v1\nkind: ApplicationGroup\nmetadata:\n  name: workloads\n{labels}spec:\n  applicationNamespace: argocd\n{spec}"
        )
    }

    const BLOCK_LABELS: &str = "  labels:\n    environment: production\n";

    fn compile_production(directory: &tempfile::TempDir) -> Result<CompiledTargetTree> {
        let inventory =
            crate::gitops::discover_gitops_inventory(directory.path(), None, crate::config::test_catalogue())?;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(compile_target_tree(&inventory, "production"))
    }

    fn file<'a>(tree: &'a CompiledTargetTree, path: &str) -> &'a str {
        let bytes = tree.files.get(Path::new(path)).unwrap_or_else(|| {
            panic!(
                "{path} was not rendered; got {:?}",
                tree.files.keys().collect::<Vec<_>>()
            )
        });
        std::str::from_utf8(bytes).unwrap()
    }

    /// Structural templating in `projectTemplate` renders per target without
    /// dropping the group, whichever YAML form its labels are written in.
    #[test]
    fn test_compile_renders_a_group_with_a_templated_project_template() {
        let spec = "  projectTemplate:\n    name: '{{ target.metadata.name }}-web'\n    labels:\n      team: '{{ cluster.metadata.name }}'\n";
        for (index, labels) in [
            BLOCK_LABELS,
            "  labels: {environment: production}\n",
            "  labels: # targets select on these\n    environment: production\n",
        ]
        .into_iter()
        .enumerate()
        {
            let directory = templated_group_project(&group_document(labels, spec));
            let tree = compile_production(&directory).unwrap_or_else(|error| panic!("form {index}: {error}"));

            let project = file(&tree, "_nyl/catalog/appproject.argoproj.io/argocd/production-web.yaml");
            assert!(project.contains("name: production-web"), "form {index}: {project}");
            assert!(project.contains("team: prod-eu-1"), "form {index}: {project}");
            let application = file(&tree, "_nyl/catalog/application.argoproj.io/argocd/api.yaml");
            assert!(
                application.contains("project: production-web"),
                "form {index}: {application}"
            );
            let release = file(&tree, "workloads/api/configmap/api/api.yaml");
            assert!(release.contains("stage: production"), "form {index}: {release}");
        }
    }

    /// An ApplicationGroup whose document renders to nothing is omitted for the
    /// target and counts as disabled; every other selected group is kept.
    #[test]
    fn test_selected_groups_records_a_group_that_renders_to_nothing_as_omitted() {
        let omitted = format!(
            "{{% if target.metadata.name != 'production' %}}\n{}{{% endif %}}\n",
            group_document(BLOCK_LABELS, "")
        );
        for (document, enabled) in [
            (omitted, false),
            (
                group_document(
                    BLOCK_LABELS,
                    "  projectTemplate:\n    name: '{{ target.metadata.name }}-web'\n",
                ),
                true,
            ),
        ] {
            let directory = templated_group_project(&document);
            let inventory =
                crate::gitops::discover_gitops_inventory(directory.path(), None, crate::config::test_catalogue())
                    .unwrap();
            let Some(GitOpsResource::DeploymentTarget(target)) = &inventory
                .get(GitOpsResourceKind::DeploymentTarget, "production")
                .unwrap()
                .resource
            else {
                panic!("the target is static");
            };
            let (cluster, _) = resolve_cluster(&inventory, target.cluster_name()).unwrap();
            let session =
                RenderSession::for_target(&inventory.project_root, &inventory.project_config, target, &cluster)
                    .unwrap();

            let (groups, disabled) = selected_groups(&inventory, target, &session).unwrap();

            let names = groups
                .iter()
                .map(|(_, group)| group.metadata.name.as_str())
                .collect::<Vec<_>>();
            assert_eq!(names, if enabled { vec!["workloads"] } else { vec![] });
            assert_eq!(disabled.contains("workloads"), !enabled, "{disabled:?}");
        }
    }

    /// A selected group whose effective spec cannot be rendered is an error that
    /// names the field, never an omission.
    #[test]
    fn test_selected_group_with_an_unrenderable_spec_is_an_error() {
        for (spec, fragment) in [
            // Renders to '-web', which is not a DNS subdomain.
            (
                "  projectTemplate:\n    name: '{{ target.name }}-web'\n",
                "spec.projectTemplate.name",
            ),
            (
                "  projectTemplate:\n    name: '{{ target.metadata.name | nosuchfilter }}'\n",
                "nosuchfilter",
            ),
        ] {
            let directory = templated_group_project(&group_document(BLOCK_LABELS, spec));
            let error = compile_production(&directory).unwrap_err().to_string();
            assert!(error.contains(fragment), "{error}");
        }
    }

    /// Targets select on the labels discovery read; a group whose rendered labels
    /// differ from them is an error rather than a silently different selection.
    #[test]
    fn test_selected_group_whose_rendered_labels_differ_from_the_selected_ones_is_an_error() {
        // The labels sit below a template expression, which discovery's scanner
        // cannot see through: it reads none, the render has `environment`.
        let document = "apiVersion: k8s.gitops.nyl/v1\nkind: ApplicationGroup\nmetadata:\n  name: workloads\n{{ \"  labels: {environment: production}\" }}\nspec:\n  applicationNamespace: argocd\n";
        let directory = templated_group_project(document);
        let inventory =
            crate::gitops::discover_gitops_inventory(directory.path(), None, crate::config::test_catalogue()).unwrap();
        let discovered = inventory
            .get(GitOpsResourceKind::ApplicationGroup, "workloads")
            .unwrap();
        assert!(discovered.static_labels.is_empty());
        let Some(GitOpsResource::DeploymentTarget(target)) = &inventory
            .get(GitOpsResourceKind::DeploymentTarget, "production")
            .unwrap()
            .resource
        else {
            panic!("the target is static");
        };
        let (cluster, _) = resolve_cluster(&inventory, target.cluster_name()).unwrap();
        let session =
            RenderSession::for_target(&inventory.project_root, &inventory.project_config, target, &cluster).unwrap();

        let error = render_effective_group(discovered, &session).unwrap_err().to_string();
        assert!(error.contains("targets selected it by the literal labels"), "{error}");
        assert!(error.contains("environment"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn remote_checkout_subpaths_cannot_traverse_symlinks() {
        use std::os::unix::fs::symlink;

        let checkout = tempfile::TempDir::new().unwrap();
        let outside = tempfile::TempDir::new().unwrap();
        symlink(outside.path(), checkout.path().join("linked")).unwrap();

        let error = checked_checkout_subpath(checkout.path(), "linked", "source.path").unwrap_err();
        assert!(error.to_string().contains("symbolic link"));
    }
}
