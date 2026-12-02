//! AppProject resolution, generated AppProject derivation, and scope validation.

use super::{
    render_effective_control, AppProjectDefinition, AppProjectDestination, AppProjectManagement,
    AppProjectResourcePattern, AppProjectTemplate, ApplicationGroup, ArgoCDInstance, BTreeMap, BTreeSet, Cluster,
    ClusterDestination, EffectiveProject, GitOpsInventory, GitOpsResource, GitOpsResourceKind, InlineGitRepository,
    LocalReference, NylError, PathBuf, Pattern, ProjectManifest, RenderSession, Result, ScopeResolver, Serialize,
    Value,
};

pub(super) fn resolve_project(inventory: &GitOpsInventory, project_ref: &str) -> Result<()> {
    inventory
        .get(GitOpsResourceKind::AppProjectDefinition, project_ref)
        .ok_or_else(|| NylError::config(format!("AppProjectDefinition {project_ref:?} was not found")))?;
    Ok(())
}

pub(super) fn resolve_effective_project(
    inventory: &GitOpsInventory,
    project_ref: &str,
    session: &RenderSession,
) -> Result<(String, PathBuf, AppProjectDefinition)> {
    let discovered = inventory
        .get(GitOpsResourceKind::AppProjectDefinition, project_ref)
        .ok_or_else(|| NylError::config(format!("AppProjectDefinition {project_ref:?} was not found")))?;
    let Some(GitOpsResource::AppProjectDefinition(project)) = render_effective_control(discovered, session)? else {
        return Err(NylError::config(format!(
            "AppProjectDefinition {project_ref:?} is omitted for target {}",
            session.target_name()
        )));
    };
    Ok((project_ref.to_string(), discovered.source_path.clone(), project))
}

pub(super) fn resolve_effective_group_project(
    inventory: &GitOpsInventory,
    group: &ApplicationGroup,
    session: &RenderSession,
    publication_repository: &InlineGitRepository,
    target_cluster: &Cluster,
    argocd: &ArgoCDInstance,
) -> Result<EffectiveProject> {
    if let Some(project_ref) = &group.spec.project_ref {
        let (project_id, project_path, project) = resolve_effective_project(inventory, project_ref, session)?;
        let name = app_project_name(&project)?;
        let mut source_paths = vec![project_path];
        let manifest = if project.spec.management == AppProjectManagement::Rendered {
            let mut manifest = project.spec.manifest;
            source_paths.extend(resolve_project_source_repositories(
                inventory,
                &project.spec.source_repository_refs,
                &mut manifest,
            )?);
            manifest["metadata"]["namespace"] = argocd.spec.namespace.clone().into();
            ProjectManifest::Fixed(manifest)
        } else {
            ProjectManifest::External
        };
        return Ok(EffectiveProject {
            catalog_id: project_id,
            source_paths,
            name,
            manifest,
            destination_namespaces: None,
        });
    }

    build_generated_project(group, publication_repository, target_cluster, argocd)
}

/// What to change when `group`'s AppProject name collides with another
/// target's in the same Argo CD namespace.
pub(super) fn project_collision_fix(group: &ApplicationGroup) -> &'static str {
    if group.spec.project_ref.is_some() {
        "a target-specific AppProjectDefinition name or management: External"
    } else if group.spec.project_template.is_some() {
        "ApplicationGroup.spec.projectTemplate.name"
    } else {
        // The implied project is named after the group, and only a declared
        // template or reference can name it otherwise.
        "the implied AppProject's name by declaring ApplicationGroup.spec.projectTemplate with a target-qualified name, or set spec.projectRef"
    }
}

/// Prepare the AppProject a group generates for itself, from `spec.projectTemplate`
/// or, when it declares none, from the implied project.
///
/// Declared fields are kept as written. Omitted fields default to the least the
/// group's Applications need: the target publication repository, and the target
/// Cluster's destinations and resource kinds that the group renders, which
/// [`GeneratedProject::finish`] fills in once the group has rendered.
pub(super) fn build_generated_project(
    group: &ApplicationGroup,
    publication_repository: &InlineGitRepository,
    target_cluster: &Cluster,
    argocd: &ArgoCDInstance,
) -> Result<EffectiveProject> {
    let default_template = AppProjectTemplate::default();
    let template = group.spec.project_template.as_ref().unwrap_or(&default_template);
    let name = template.name.clone().unwrap_or_else(|| group.metadata.name.clone());
    let declared_destinations = generated_destinations(group, template, target_cluster)?;

    // Applications live in applicationNamespace, so the project must admit it.
    let mut source_namespaces = template.source_namespaces.clone().unwrap_or_default();
    if !namespace_matches_any(&group.spec.application_namespace, &source_namespaces) {
        source_namespaces.push(group.spec.application_namespace.clone());
    }

    let mut metadata = serde_json::json!({"name": name, "namespace": argocd.spec.namespace});
    for (field, value) in [
        ("labels", serde_json::to_value(&template.labels)?),
        ("annotations", serde_json::to_value(&template.annotations)?),
        ("finalizers", serde_json::to_value(&template.finalizers)?),
    ] {
        if value.as_object().is_some_and(|map| !map.is_empty()) || value.as_array().is_some_and(|list| !list.is_empty())
        {
            metadata[field] = value;
        }
    }
    let destination_namespaces = declared_destinations.as_ref().map(|(_, namespaces)| namespaces.clone());
    let spec = AppProjectTemplate {
        name: None,
        labels: BTreeMap::new(),
        annotations: BTreeMap::new(),
        finalizers: Vec::new(),
        source_repos: Some(
            template
                .source_repos
                .clone()
                .unwrap_or_else(|| vec![publication_repository.repo_url.clone()]),
        ),
        source_namespaces: Some(source_namespaces),
        destinations: declared_destinations.map(|(destinations, _)| destinations),
        ..template.clone()
    };
    Ok(EffectiveProject {
        catalog_id: group.metadata.name.clone(),
        source_paths: Vec::new(),
        name,
        manifest: ProjectManifest::Generated(Box::new(GeneratedProject {
            metadata,
            spec,
            group: group.metadata.name.clone(),
            cluster: target_cluster.metadata.name.clone(),
            destination: target_cluster.spec.destination.clone(),
            namespace_create: group.spec.namespace.create,
            declared_namespaces: destination_namespaces.clone(),
            retained_namespaces: group.spec.retained_project_namespaces.iter().cloned().collect(),
            retained_namespaced_kinds: group.spec.retained_namespace_resource_whitelist.clone(),
            retained_cluster_kinds: group.spec.retained_cluster_resource_whitelist.clone(),
        })),
        destination_namespaces,
    })
}

/// A generated AppProject whose omitted fields are derived from what its group renders.
#[derive(Debug, Serialize)]
pub(super) struct GeneratedProject {
    pub(super) metadata: Value,
    /// Declared spec fields; omitted ones that are derived remain `None`.
    pub(super) spec: AppProjectTemplate,
    pub(super) group: String,
    pub(super) cluster: String,
    pub(super) destination: ClusterDestination,
    pub(super) namespace_create: bool,
    pub(super) retained_namespaces: BTreeSet<String>,
    /// Cleanup permissions appended to the namespaced and cluster resource whitelists.
    pub(super) retained_namespaced_kinds: Vec<AppProjectResourcePattern>,
    pub(super) retained_cluster_kinds: Vec<AppProjectResourcePattern>,
    /// Namespace patterns declared destinations admit on the target Cluster.
    pub(super) declared_namespaces: Option<Vec<String>>,
}

/// What a project's Applications deploy on the target Cluster.
#[derive(Debug, Default)]
pub(super) struct ProjectUsage {
    pub(super) namespaces: BTreeSet<String>,
    /// API group and kind of every rendered resource, with `""` for the core group.
    pub(super) kinds: BTreeSet<(String, String)>,
}

impl ProjectUsage {
    pub(super) fn record(&mut self, manifest: &Value) {
        let api_version = manifest.get("apiVersion").and_then(Value::as_str).unwrap_or_default();
        let group = api_version.split_once('/').map_or("", |(group, _)| group);
        if let Some(kind) = manifest.get("kind").and_then(Value::as_str) {
            self.kinds.insert((group.to_owned(), kind.to_owned()));
        }
    }
}

impl GeneratedProject {
    /// The AppProject manifest, with omitted fields derived from the group's usage.
    pub(super) fn finish(&self, usage: &ProjectUsage, scopes: &ScopeResolver) -> Result<Value> {
        let mut spec = self.spec.clone();
        let namespaces = usage
            .namespaces
            .union(&self.retained_namespaces)
            .cloned()
            .collect::<BTreeSet<_>>();
        if spec.destinations.is_none() {
            spec.destinations = Some(
                namespaces
                    .iter()
                    .map(|namespace| AppProjectDestination {
                        server: self.destination.server.clone(),
                        name: self.destination.name.clone(),
                        namespace: namespace.clone(),
                    })
                    .collect(),
            );
        }
        let derive_cluster = spec.cluster_resource_whitelist.is_none();
        let derive_namespaced = spec.namespace_resource_whitelist.is_none();
        if derive_cluster || derive_namespaced {
            let mut cluster_kinds = Vec::new();
            let mut namespaced_kinds = Vec::new();
            for (group, kind) in &usage.kinds {
                let pattern = AppProjectResourcePattern {
                    group: group.clone(),
                    kind: kind.clone(),
                    name: None,
                };
                match scopes.scope(group, kind) {
                    Some(crate::resources::ResourceScope::Cluster) => cluster_kinds.push(pattern),
                    Some(crate::resources::ResourceScope::Namespaced) => namespaced_kinds.push(pattern),
                    None => {
                        return Err(NylError::config(format!(
                            "Cannot tell whether {} rendered by ApplicationGroup {:?} is cluster-scoped: Cluster {:?} does not record its scope; run nyl capture cluster {}, render its CRD in this target, or declare projectTemplate.clusterResourceWhitelist and namespaceResourceWhitelist",
                            crate::resources::group_kind_key(group, kind),
                            self.group,
                            self.cluster,
                            self.cluster
                        )))
                    }
                }
            }
            if derive_cluster
                && self.namespace_create
                && !self.retained_namespaces.is_empty()
                && !cluster_kinds
                    .iter()
                    .any(|pattern| pattern.group.is_empty() && pattern.kind == "Namespace")
            {
                cluster_kinds.extend(
                    self.retained_namespaces
                        .iter()
                        .map(|namespace| AppProjectResourcePattern {
                            group: String::new(),
                            kind: "Namespace".to_owned(),
                            name: Some(namespace.clone()),
                        }),
                );
            }
            if derive_cluster {
                spec.cluster_resource_whitelist = Some(cluster_kinds);
            }
            if derive_namespaced {
                spec.namespace_resource_whitelist = Some(namespaced_kinds);
            }
        }
        // A declared cluster-resource whitelist still admits the Namespaces Nyl creates.
        if !derive_cluster && self.namespace_create {
            let whitelist = spec.cluster_resource_whitelist.get_or_insert_with(Vec::new);
            let permits_every_resource = whitelist.iter().any(|pattern| {
                pattern.group == PERMISSIVE_PATTERN && pattern.kind == PERMISSIVE_PATTERN && pattern.name.is_none()
            });
            if !permits_every_resource {
                let namespaces = self
                    .declared_namespaces
                    .clone()
                    .unwrap_or_else(|| namespaces.iter().cloned().collect());
                for namespace in namespaces {
                    let permission = AppProjectResourcePattern {
                        group: String::new(),
                        kind: "Namespace".to_owned(),
                        name: Some(namespace),
                    };
                    if !whitelist.contains(&permission) {
                        whitelist.push(permission);
                    }
                }
            }
        }
        // Retained cleanup permissions are additive to derived and declared whitelists alike.
        append_retained(&mut spec.namespace_resource_whitelist, &self.retained_namespaced_kinds);
        append_retained(&mut spec.cluster_resource_whitelist, &self.retained_cluster_kinds);
        Ok(serde_json::json!({
            "apiVersion": "argoproj.io/v1alpha1",
            "kind": "AppProject",
            "metadata": self.metadata,
            "spec": serde_json::to_value(spec)?,
        }))
    }
}

/// Append retained patterns a whitelist lacks, unless it admits every resource.
fn append_retained(whitelist: &mut Option<Vec<AppProjectResourcePattern>>, retained: &[AppProjectResourcePattern]) {
    if retained.is_empty() {
        return;
    }
    let whitelist = whitelist.get_or_insert_with(Vec::new);
    let permits_every_resource = whitelist.iter().any(|pattern| {
        pattern.group == PERMISSIVE_PATTERN && pattern.kind == PERMISSIVE_PATTERN && pattern.name.is_none()
    });
    if permits_every_resource {
        return;
    }
    for pattern in retained {
        if !whitelist.contains(pattern) {
            whitelist.push(pattern.clone());
        }
    }
}

/// Declared destinations of a generated AppProject and the namespace patterns
/// they admit on the target workload Cluster, which bound the group's Releases.
/// `None` when the template omits destinations, which are then derived.
fn generated_destinations(
    group: &ApplicationGroup,
    template: &AppProjectTemplate,
    target_cluster: &Cluster,
) -> Result<Option<(Vec<AppProjectDestination>, Vec<String>)>> {
    let cluster = &target_cluster.spec.destination;
    let Some(mut destinations) = template.destinations.clone() else {
        return Ok(None);
    };
    // Only entries admitting the target workload Cluster bound its Releases.
    let target_namespaces = |destinations: &[AppProjectDestination]| {
        destinations
            .iter()
            .filter(|destination| destination_admits_cluster(destination, cluster))
            .map(|destination| destination.namespace.clone())
            .collect::<Vec<_>>()
    };
    for namespace in group
        .spec
        .destination_namespace
        .iter()
        .chain(group.spec.retained_project_namespaces.iter().collect::<BTreeSet<_>>())
    {
        if !namespace_matches_any(namespace, &target_namespaces(&destinations)) {
            destinations.push(AppProjectDestination {
                server: cluster.server.clone(),
                name: cluster.name.clone(),
                namespace: namespace.clone(),
            });
        }
    }
    let mut destination_namespaces = target_namespaces(&destinations);
    if destination_namespaces.is_empty() {
        return Err(NylError::config(format!(
            "ApplicationGroup {:?} projectTemplate.destinations admits no namespace on Cluster {:?}; add an entry for it, or omit destinations to derive them from the group's Releases",
            group.metadata.name, target_cluster.metadata.name
        )));
    }
    destination_namespaces.sort();
    destination_namespaces.dedup();
    Ok(Some((destinations, destination_namespaces)))
}

/// Whether an AppProject destination's server or name pattern admits a Cluster.
/// A Cluster without a server or name matches only patterns admitting any value.
pub(super) fn destination_admits_cluster(destination: &AppProjectDestination, cluster: &ClusterDestination) -> bool {
    let matches = |pattern: &Option<String>, value: &Option<String>| {
        pattern.as_deref().is_some_and(|pattern| {
            Pattern::new(pattern).is_ok_and(|pattern| pattern.matches(value.as_deref().unwrap_or_default()))
        })
    };
    matches(&destination.server, &cluster.server) || matches(&destination.name, &cluster.name)
}

fn resolve_project_source_repositories(
    inventory: &GitOpsInventory,
    references: &[LocalReference],
    manifest: &mut Value,
) -> Result<Vec<PathBuf>> {
    if references.is_empty() {
        return Ok(Vec::new());
    }
    let spec = manifest
        .get_mut("spec")
        .and_then(Value::as_object_mut)
        .expect("AppProjectDefinition validation requires manifest.spec to be an object");
    let source_repos = spec
        .entry("sourceRepos")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .expect("AppProjectDefinition validation requires sourceRepos to be an array of strings");
    let mut seen = source_repos
        .iter()
        .filter_map(Value::as_str)
        .map(ToOwned::to_owned)
        .collect::<BTreeSet<_>>();
    let mut source_paths = Vec::new();
    for reference in references {
        let discovered = inventory
            .get(GitOpsResourceKind::GitRepository, &reference.name)
            .ok_or_else(|| {
                NylError::config(format!(
                    "AppProjectDefinition references GitRepository {:?}, but it was not found",
                    reference.name
                ))
            })?;
        let Some(GitOpsResource::GitRepository(repository)) = &discovered.resource else {
            unreachable!("inventory kind key and resource variant must agree");
        };
        if seen.insert(repository.spec.repo_url.clone()) {
            source_repos.push(Value::String(repository.spec.repo_url.clone()));
        }
        source_paths.push(discovered.source_path.clone());
    }
    source_paths.sort();
    source_paths.dedup();
    Ok(source_paths)
}

/// The Argo CD glob that admits every namespace, group, or kind.
const PERMISSIVE_PATTERN: &str = "*";

/// Whether an Argo CD namespace glob list admits a namespace.
pub fn namespace_matches_any(namespace: &str, patterns: &[String]) -> bool {
    patterns
        .iter()
        .any(|pattern| Pattern::new(pattern).is_ok_and(|pattern| pattern.matches(namespace)))
}

pub(super) fn validate_project_namespace_scope(
    group: &ApplicationGroup,
    release: &crate::resources::Release,
    destination_namespace: &str,
    patterns: &[String],
) -> Result<()> {
    for namespace in
        std::iter::once(destination_namespace).chain(release.spec.additional_namespaces.iter().map(String::as_str))
    {
        if !namespace_matches_any(namespace, patterns) {
            return Err(NylError::config(format!(
                "Release {}/{} uses namespace {namespace:?}, which is outside ApplicationGroup.spec.projectTemplate.destinations [{}] for the target Cluster",
                group.metadata.name,
                release.metadata.name,
                patterns.iter().map(|value| format!("{value:?}")).collect::<Vec<_>>().join(", ")
            )));
        }
    }
    Ok(())
}

pub(super) fn app_project_name(project: &AppProjectDefinition) -> Result<String> {
    project
        .spec
        .manifest
        .pointer("/metadata/name")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| NylError::config("AppProjectDefinition spec.manifest.metadata.name must be a string"))
}
