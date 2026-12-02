//! Argo CD instance resolution, catalog application synthesis, and target collision checks.

use super::{
    app_project_name, build_directory_application, join_posix, project_collision_fix, render_effective_group,
    resolve_cluster, resolve_effective_project, AppProjectManagement, ArgoCDAccess, ArgoCDInstance, ArgoCDInstanceSpec,
    BTreeMap, CatalogApplicationDefaults, Cluster, CompiledTargetTree, DeploymentTarget, DirectoryApplicationInput,
    EffectiveArgoCDInstance, GitOpsInventory, GitOpsResource, GitOpsResourceKind, InlineGitRepository, LocalReference,
    ManagedResourceDeletionPolicy, NylError, Path, PathBuf, RenderSession, Result, TreeRenderOptions, Value,
    CATALOG_DIRECTORY, TARGET_ARGOCD_INSTANCE_REF_REQUIRED, TARGET_ARGOCD_INSTANCE_UNDECLARED,
};

pub(in crate::gitops) fn target_selects_group(
    target: &DeploymentTarget,
    group_labels: &BTreeMap<String, String>,
) -> bool {
    target
        .spec
        .application_group_selector
        .match_labels
        .iter()
        .all(|(key, value)| group_labels.get(key) == Some(value))
}

/// Where `target`'s Argo CD instance is and how Nyl reads it: the instance,
/// its namespace, its control-plane Cluster with that Cluster's local
/// context, and the declared access (the Kubernetes API unless the instance
/// says otherwise).
///
/// Contract: [Kubernetes publications](../../../../design/promotion.md#kubernetes-publications), observer.
pub(in crate::gitops) fn delivery_of(
    inventory: &GitOpsInventory,
    target: &DeploymentTarget,
) -> Result<super::super::observation::Delivery> {
    if target.is_direct() {
        let (cluster, _) = resolve_cluster(inventory, target.cluster_name())?;
        return Ok(super::super::observation::Delivery::Direct(
            super::super::observation::DirectLocation {
                cluster: cluster.metadata.name,
                context: cluster.spec.live.map(|live| live.context),
                server: cluster
                    .spec
                    .destination
                    .server
                    .filter(|server| crate::kubernetes::verifiable_cluster_server(server)),
            },
        ));
    }
    argocd_location(inventory, target).map(super::super::observation::Delivery::ArgoCd)
}

fn argocd_location(
    inventory: &GitOpsInventory,
    target: &DeploymentTarget,
) -> Result<super::super::observation::ArgoCdLocation> {
    let instance_count = inventory
        .resources
        .values()
        .filter(|resource| resource.identity.kind == GitOpsResourceKind::ArgoCDInstance)
        .count();
    let argocd = resolve_argocd_instance(inventory, target, instance_count)?;
    Ok(super::super::observation::ArgoCdLocation {
        instance: argocd.identity,
        namespace: argocd.resource.spec.namespace,
        cluster: argocd.cluster.metadata.name,
        context: argocd.cluster.spec.live.map(|live| live.context),
        access: argocd.access,
    })
}

/// The workload Cluster `target` renders into, with its declared local
/// context (`spec.live.context`), read from the declaration like
/// [`argocd_location`] so that a render served from a cache holds the
/// context as it stands.
pub(in crate::gitops) fn workload_cluster(
    inventory: &GitOpsInventory,
    target: &DeploymentTarget,
) -> Result<super::super::observation::WorkloadCluster> {
    let (cluster, _) = resolve_cluster(inventory, target.cluster_name())?;
    Ok(super::super::observation::WorkloadCluster {
        cluster: cluster.metadata.name,
        context: cluster.spec.live.map(|live| live.context),
    })
}

/// The Cluster running a target's effective ArgoCDInstance and the namespace
/// its Applications live in: the referenced instance, or the implicit one on
/// the target's own Cluster in `argocd` when no instance is declared. A target
/// with the direct reconciler has no Argo CD Applications.
pub fn target_argocd_location(inventory: &GitOpsInventory, target: &DeploymentTarget) -> Result<(Cluster, String)> {
    if target.is_direct() {
        return Err(NylError::config(format!(
            "DeploymentTarget {:?} uses the direct reconciler and has no Argo CD Applications",
            target.metadata.name
        )));
    }
    let instance_count = inventory
        .resources
        .values()
        .filter(|resource| resource.identity.kind == GitOpsResourceKind::ArgoCDInstance)
        .count();
    let instance = resolve_argocd_instance(inventory, target, instance_count)?;
    Ok((instance.cluster, instance.resource.spec.namespace))
}

pub(in crate::gitops) fn resolve_argocd_instance(
    inventory: &GitOpsInventory,
    target: &DeploymentTarget,
    instance_count: usize,
) -> Result<EffectiveArgoCDInstance> {
    // A direct target generates no Argo CD object, so it needs no instance and
    // never joins the explicit-instance rule; the compile still carries an
    // implicit one for the settings it shares with every target.
    if instance_count == 0 || target.is_direct() {
        if let Some(reference) = target.argocd_instance_ref() {
            return Err(NylError::config(format!(
                "{TARGET_ARGOCD_INSTANCE_UNDECLARED}: DeploymentTarget {:?} references ArgoCDInstance {:?} in \
                 spec.reconciler.argocd.instanceRef, but no ArgoCDInstance resources are defined; \
                 write `reconciler: {{argocd: {{}}}}` to use the implicit target-local instance, or declare the ArgoCDInstance",
                target.metadata.name, reference.name
            )));
        }
        let (cluster, cluster_path) = resolve_cluster(inventory, target.cluster_name())?;
        return Ok(EffectiveArgoCDInstance {
            identity: format!(
                "{}:{}",
                if target.is_direct() { "direct" } else { "implicit" },
                target.metadata.name
            ),
            resource: ArgoCDInstance {
                api_version: nyl_core::constants::API_VERSION_K8S_GITOPS.to_owned(),
                kind: crate::resources::KIND_ARGOCD_INSTANCE.to_owned(),
                metadata: nyl_core::resources::GitOpsResourceMetadata {
                    name: format!("{}-implicit", target.metadata.name),
                    labels: BTreeMap::new(),
                },
                spec: ArgoCDInstanceSpec {
                    cluster_ref: LocalReference {
                        name: target.cluster_name().to_owned(),
                    },
                    namespace: "argocd".to_owned(),
                    catalog_application_defaults: CatalogApplicationDefaults::default(),
                    access: None,
                },
            },
            access: ArgoCDAccess::kubernetes(),
            source_path: None,
            cluster,
            cluster_path,
        });
    }

    let reference = target.argocd_instance_ref().ok_or_else(|| {
        NylError::config(format!(
            "{TARGET_ARGOCD_INSTANCE_REF_REQUIRED}: DeploymentTarget {:?} must set spec.reconciler.argocd.instanceRef \
             because explicit ArgoCDInstance resources are defined; write `reconciler: {{argocd: {{instanceRef: {{name: <instance>}}}}}}`",
            target.metadata.name
        ))
    })?;
    let discovered = inventory
        .get(GitOpsResourceKind::ArgoCDInstance, &reference.name)
        .ok_or_else(|| NylError::config(format!("ArgoCDInstance {:?} was not found", reference.name)))?;
    let Some(GitOpsResource::ArgoCDInstance(instance)) = &discovered.resource else {
        return Err(NylError::config(format!(
            "ArgoCDInstance {:?} must be static",
            reference.name
        )));
    };
    let (cluster, cluster_path) = resolve_cluster(inventory, &instance.spec.cluster_ref.name)?;
    let mut resource = instance.clone();
    let access = resource.spec.access.take().unwrap_or_else(ArgoCDAccess::kubernetes);
    Ok(EffectiveArgoCDInstance {
        identity: reference.name.clone(),
        resource,
        access,
        source_path: Some(discovered.source_path.clone()),
        cluster,
        cluster_path,
    })
}

pub(in crate::gitops) fn build_catalog_application(
    target: &DeploymentTarget,
    repository: &InlineGitRepository,
    argocd: &EffectiveArgoCDInstance,
) -> Result<Value> {
    let defaults = &argocd.resource.spec.catalog_application_defaults;
    let overrides = &target.spec.catalog_application;
    let name = overrides
        .name
        .clone()
        .unwrap_or_else(|| format!("{}-catalog", target.metadata.name));
    let project = overrides.project.clone().unwrap_or_else(|| defaults.project.clone());
    let sync_policy = overrides
        .sync_policy
        .clone()
        .unwrap_or_else(|| defaults.sync_policy.clone());
    let deletion_policy = overrides
        .application_deletion_policy
        .unwrap_or(defaults.application_deletion_policy);
    let self_prune_policy = overrides.self_prune_policy.unwrap_or(defaults.self_prune_policy);
    let mut labels = defaults.labels.clone();
    labels.extend(overrides.labels.clone());
    let mut annotations = defaults.annotations.clone();
    annotations.extend(overrides.annotations.clone());
    set_catalog_prune_option(&mut annotations, self_prune_policy);
    let rendered_path = join_posix(target.publication_path_prefix(), Path::new(CATALOG_DIRECTORY))?;
    let application = build_directory_application(&DirectoryApplicationInput {
        name: name.clone(),
        application_namespace: argocd.resource.spec.namespace.clone(),
        project,
        repo_url: repository.repo_url.clone(),
        revision: target.spec.publication.revision.clone(),
        rendered_path,
        destination: argocd.cluster.spec.destination.clone(),
        destination_namespace: argocd.resource.spec.namespace.clone(),
        sync_policy: Some(sync_policy),
        deletion_policy,
        labels,
        annotations,
    })?;
    Ok(application)
}

pub(in crate::gitops) fn set_catalog_prune_option(
    annotations: &mut BTreeMap<String, String>,
    policy: ManagedResourceDeletionPolicy,
) {
    const KEY: &str = "argocd.argoproj.io/sync-options";
    let mut options = annotations
        .get(KEY)
        .into_iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.starts_with("Prune="))
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    match policy {
        ManagedResourceDeletionPolicy::Automatic => {}
        ManagedResourceDeletionPolicy::Confirm => options.push("Prune=confirm".to_owned()),
        ManagedResourceDeletionPolicy::Retain => options.push("Prune=false".to_owned()),
    }
    if options.is_empty() {
        annotations.remove(KEY);
    } else {
        annotations.insert(KEY.to_owned(), options.join(","));
    }
}

/// Names generated into one Argo CD namespace must be unambiguous across targets.
///
/// Contract: [Environments and DeploymentTargets](../../../../design/release-inputs.md#environments-and-deploymenttargets).
/// Targets collide when their instances resolve to the same control-plane
/// Cluster and namespace, including the implicit per-target instances, not only
/// when they share an explicit ArgoCDInstance.
// Keep the cross-target checks together so every generated Argo CD identity is
// audited in one pass over each target's effective configuration.
#[allow(clippy::too_many_lines)]
pub(in crate::gitops) fn validate_argocd_name_collisions(
    inventory: &GitOpsInventory,
    instance_count: usize,
    options: TreeRenderOptions,
) -> Result<()> {
    let targets = inventory
        .resources
        .values()
        .filter_map(|resource| match &resource.resource {
            Some(GitOpsResource::DeploymentTarget(target)) => Some(target),
            _ => None,
        })
        .collect::<Vec<_>>();
    let groups = inventory
        .resources
        .values()
        .filter(|resource| resource.identity.kind == GitOpsResourceKind::ApplicationGroup)
        .collect::<Vec<_>>();
    let mut parent_owners = BTreeMap::<(String, String, String), String>::new();
    let mut shared_owners = BTreeMap::<(String, String, String), String>::new();
    let mut project_owners = BTreeMap::<(String, String, String), (String, String, bool, String)>::new();
    let mut default_application_owners = BTreeMap::<(String, String, String), String>::new();

    for target in targets.into_iter().filter(|target| !target.is_direct()) {
        let argocd = resolve_argocd_instance(inventory, target, instance_count)?;
        // Argo CD names live in one namespace of one control-plane cluster,
        // whichever instance or Cluster resource, explicit or implicit, put them
        // there. Clusters are compared by their Argo CD destination.
        let control_plane = control_plane_identity(&argocd.cluster);
        let control_cluster = argocd.cluster.metadata.name.clone();
        let control_namespace = argocd.resource.spec.namespace.clone();
        if let Some(shared) = &target.spec.catalog_application.shared {
            let key = (control_plane.clone(), control_namespace.clone(), shared.name.clone());
            if let Some(previous) = parent_owners.get(&key) {
                return Err(NylError::config(format!(
                    "DeploymentTarget {previous:?} generates a catalog Application named {control_namespace}/{} in Argo CD on Cluster {control_cluster:?}, which is also the name of the shared catalog of DeploymentTarget {:?}; rename one of them",
                    shared.name, target.metadata.name
                )));
            }
            // Targets that share a catalog must render the same manifest, which
            // `validate_shared_catalogs` checks across them.
            shared_owners.entry(key).or_insert_with(|| target.metadata.name.clone());
        }
        if target.spec.catalog_application.generates_application() {
            let parent_name = target
                .spec
                .catalog_application
                .name
                .clone()
                .unwrap_or_else(|| format!("{}-catalog", target.metadata.name));
            let key = (control_plane.clone(), control_namespace.clone(), parent_name.clone());
            if let Some(shared) = shared_owners.get(&key) {
                return Err(NylError::config(format!(
                    "DeploymentTarget {:?} generates a catalog Application named {control_namespace}/{parent_name} in Argo CD on Cluster {control_cluster:?}, which is also the name of the shared catalog of DeploymentTarget {shared:?}; customize spec.catalogApplication.name",
                    target.metadata.name
                )));
            }
            if let Some(previous) = parent_owners.insert(key, target.metadata.name.clone()) {
                return Err(NylError::config(format!(
                    "DeploymentTargets {previous:?} and {:?} generate the same catalog Application {control_namespace}/{parent_name} in Argo CD on Cluster {control_cluster:?}; customize spec.catalogApplication.name",
                    target.metadata.name
                )));
            }
        }
        let (cluster, _) = resolve_cluster(inventory, target.cluster_name())?;
        let session = if options.allow_secret_inputs {
            RenderSession::for_target_with_secret_inputs(
                &inventory.project_root,
                &inventory.project_config,
                target,
                &cluster,
            )?
        } else {
            RenderSession::for_target(&inventory.project_root, &inventory.project_config, target, &cluster)?
        };
        for discovered in &groups {
            if !target_selects_group(target, &discovered.static_labels) {
                continue;
            }
            let Some(group) = render_effective_group(discovered, &session)? else {
                continue;
            };
            if !group.spec.enabled {
                continue;
            }
            if group.spec.application_name_template.is_none() {
                let key = (
                    control_plane.clone(),
                    group.spec.application_namespace.clone(),
                    group.metadata.name.clone(),
                );
                if let Some(previous) = default_application_owners.insert(key, target.metadata.name.clone()) {
                    return Err(NylError::config(format!(
                        "DeploymentTargets {previous:?} and {:?} select ApplicationGroup {:?} with Argo CD Applications in namespace {:?} on Cluster {control_cluster:?} while using the default Release Application names; set ApplicationGroup.spec.applicationNameTemplate, for example '${{ target.metadata.name }}-${{ release.metadata.name }}'",
                        target.metadata.name, group.metadata.name, group.spec.application_namespace
                    )));
                }
            }
            let (catalog_id, project_name, rendered, referenced) = if let Some(reference) = &group.spec.project_ref {
                let (_, _, project) = resolve_effective_project(inventory, reference, &session)?;
                (
                    reference.clone(),
                    app_project_name(&project)?,
                    project.spec.management == AppProjectManagement::Rendered,
                    true,
                )
            } else {
                // An implied project carries the group name, like an unnamed template.
                let name = group
                    .spec
                    .project_template
                    .as_ref()
                    .and_then(|template| template.name.clone())
                    .unwrap_or_else(|| group.metadata.name.clone());
                (group.metadata.name.clone(), name, true, false)
            };
            if rendered {
                let key = (control_plane.clone(), control_namespace.clone(), project_name.clone());
                let owner = (
                    target.metadata.name.clone(),
                    group.metadata.name.clone(),
                    referenced,
                    catalog_id.clone(),
                );
                if let Some(previous) = project_owners.get(&key) {
                    if referenced && previous.2 && previous.0 == target.metadata.name && previous.3 == catalog_id {
                        continue;
                    }
                    let field = project_collision_fix(&group);
                    return Err(NylError::config(format!(
                        "{}/{} and {}/{} generate the same AppProject {control_namespace}/{project_name} in Argo CD on Cluster {control_cluster:?} (catalog id {catalog_id:?}); customize {field}",
                        previous.0,
                        previous.1,
                        target.metadata.name,
                        group.metadata.name,
                    )));
                }
                project_owners.insert(key, owner);
            }
        }
    }
    Ok(())
}

/// The Argo CD control plane a Cluster names, by its destination rather than
/// its resource name, so two Cluster resources for one API server compare equal.
fn control_plane_identity(cluster: &Cluster) -> String {
    match (&cluster.spec.destination.server, &cluster.spec.destination.name) {
        (Some(server), _) => format!("server:{}", server.trim_end_matches('/')),
        (None, Some(name)) => format!("name:{name}"),
        (None, None) => format!("cluster:{}", cluster.metadata.name),
    }
}

/// Generated Argo CD objects of every target must have distinct names on each
/// control plane, checked on the compiled trees.
///
/// Contract: [Environments and DeploymentTargets](../../../../design/release-inputs.md#environments-and-deploymenttargets).
/// The static check in `validate_argocd_name_collisions` explains the common
/// cases before rendering; this check compares the names actually generated,
/// including templated workload names, Releases of different groups, and
/// namespace-owner Applications.
pub fn validate_compiled_argocd_names(inventory: &GitOpsInventory, trees: &[CompiledTargetTree]) -> Result<()> {
    let instance_count = inventory
        .resources
        .values()
        .filter(|resource| resource.identity.kind == GitOpsResourceKind::ArgoCDInstance)
        .count();
    let mut owners = BTreeMap::<(String, String, String, String), (String, PathBuf)>::new();
    for tree in trees.iter().filter(|tree| !tree.target.is_direct()) {
        let argocd = resolve_argocd_instance(inventory, &tree.target, instance_count)?;
        let control_plane = control_plane_identity(&argocd.cluster);
        for (path, bytes) in tree.files.range(PathBuf::from(CATALOG_DIRECTORY)..) {
            if !path.starts_with(CATALOG_DIRECTORY) {
                break;
            }
            let text = std::str::from_utf8(bytes)
                .map_err(|_| NylError::config(format!("generated catalog file {} is not UTF-8", path.display())))?;
            for manifest in serde_saphyr::from_multiple::<Value>(text).map_err(NylError::Yaml)? {
                let field = |pointer: &str| manifest.pointer(pointer).and_then(Value::as_str).unwrap_or_default();
                let kind = field("/kind").to_owned();
                let namespace = field("/metadata/namespace");
                let namespace = if namespace.is_empty() {
                    argocd.resource.spec.namespace.clone()
                } else {
                    namespace.to_owned()
                };
                let name = field("/metadata/name").to_owned();
                let key = (control_plane.clone(), kind.clone(), namespace.clone(), name.clone());
                let owner = (tree.target.metadata.name.clone(), path.clone());
                if let Some(previous) = owners.get(&key) {
                    if previous != &owner {
                        return Err(NylError::config(format!(
                            "DeploymentTargets {:?} ({}) and {:?} ({}) generate the same Argo CD {kind} {namespace}/{name} on Cluster {:?}; give each target its own names, for example ApplicationGroup.spec.applicationNameTemplate '${{ target.metadata.name }}-${{ release.metadata.name }}'",
                            previous.0,
                            previous.1.display(),
                            owner.0,
                            owner.1.display(),
                            argocd.cluster.metadata.name
                        )));
                    }
                    continue;
                }
                owners.insert(key, owner);
            }
        }
    }
    Ok(())
}

/// An object a direct target renders, for the cross-target check, as (the
/// Release key or the destination, group, kind, namespace, name).
type DirectObject = (String, String, String, Option<String>, String);

/// What the cross-target check of direct targets needs of one compiled tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectFacts {
    pub target: String,
    /// The cluster the target is applied to, by its declared destination
    /// (server or name), so two Cluster resources for one cluster are one.
    pub destination: String,
    /// The Releases: state identity and group.
    pub releases: Vec<super::super::observation::PublishedDirectRelease>,
    /// Every object the Releases render: (Release key, group, kind, namespace, name).
    pub objects: Vec<DirectObject>,
}

/// Fail when two Releases of direct targets that reach one cluster share a
/// state identity (namespace and name), or two of them render one object:
/// release state is stored under the Release's name in its namespace, and one
/// object has one owner. Argo CD's generated-name rule does not apply to
/// direct targets.
///
/// Contract: [Direct reconciler](../../../../design/orchestration-core.md#declaration), collisions.
pub fn check_direct_collisions(facts: &[DirectFacts]) -> Result<()> {
    let mut identities: BTreeMap<(String, String, String), (String, String)> = BTreeMap::new();
    let mut objects: BTreeMap<DirectObject, (String, String)> = BTreeMap::new();
    for fact in facts {
        // `https://Cluster.example/` and `https://cluster.example` are one cluster.
        let destination = crate::kubernetes::normalize_cluster_url(&fact.destination);
        for release in &fact.releases {
            let (namespace, name) = release.identity();
            let key = (destination.clone(), namespace.to_owned(), name.to_owned());
            if let Some(previous) = identities.insert(key, (fact.target.clone(), release.key.clone())) {
                let message = if previous.0 == fact.target {
                    format!(
                        "NYL-KUBERNETES-DIRECT-RELEASE-COLLISION: Releases {} and {} of DeploymentTarget {:?} are both named {name:?} in namespace {namespace:?}, so they would share one release state; rename one or give it another namespace",
                        previous.1, release.key, fact.target
                    )
                } else {
                    format!(
                        "NYL-KUBERNETES-DIRECT-RELEASE-COLLISION: Release {} of DeploymentTarget {:?} and Release {} of {:?} are applied to the same cluster ({}) as {name:?} in namespace {namespace:?}, so they would share one release state; give each target its own Release namespace or name, for example from `${{ target.metadata.name }}`",
                        release.key, fact.target, previous.1, previous.0, fact.destination
                    )
                };
                return Err(NylError::config(message));
            }
        }
        for (release, group, kind, namespace, name) in &fact.objects {
            let key = (
                destination.clone(),
                group.clone(),
                kind.clone(),
                namespace.clone(),
                name.clone(),
            );
            if let Some(previous) = objects.insert(key, (fact.target.clone(), release.clone())) {
                if previous != (fact.target.clone(), release.clone()) {
                    return Err(NylError::config(format!(
                        "{kind} {}{name} is rendered by Release {release} of DeploymentTarget {:?} and by Release {} of {:?}, which are applied to the same cluster ({}); one object has one owner",
                        namespace.as_deref().map(|namespace| format!("{namespace}/")).unwrap_or_default(),
                        fact.target,
                        previous.1,
                        previous.0,
                        fact.destination
                    )));
                }
            }
        }
    }
    Ok(())
}

/// [`check_direct_collisions`] over compiled trees: the direct ones among `trees`.
pub fn validate_compiled_direct_targets(trees: &[CompiledTargetTree]) -> Result<()> {
    let mut facts = Vec::new();
    for tree in trees.iter().filter(|tree| tree.target.is_direct()) {
        let compilation = tree
            .publication_snapshot
            .as_ref()
            .map(serde_json::to_value)
            .transpose()?;
        let releases = super::super::observation::direct_releases_of(compilation.as_ref());
        let destination = {
            let destination = &tree.cluster.spec.destination;
            destination
                .server
                .clone()
                .or_else(|| destination.name.clone())
                .unwrap_or_default()
        };
        let mut objects = Vec::new();
        for release in &releases {
            for (path, bytes) in tree.files.range(PathBuf::from(&release.directory)..) {
                if !path.starts_with(&release.directory) {
                    break;
                }
                let text = std::str::from_utf8(bytes)
                    .map_err(|_| NylError::config(format!("rendered file {} is not UTF-8", path.display())))?;
                for manifest in serde_saphyr::from_multiple::<Value>(text).map_err(NylError::Yaml)? {
                    let key = crate::kubernetes::ResourceKey::from_json_value(&manifest)?;
                    let namespace = if crate::kubernetes::is_known_cluster_scoped_gvk(&key.gvk) {
                        None
                    } else {
                        key.namespace
                            .or_else(|| Some(release.release.destination_namespace.clone()))
                    };
                    objects.push((release.key.clone(), key.gvk.group, key.gvk.kind, namespace, key.name));
                }
            }
        }
        facts.push(DirectFacts {
            target: tree.target.metadata.name.clone(),
            destination,
            releases,
            objects,
        });
    }
    check_direct_collisions(&facts)
}
