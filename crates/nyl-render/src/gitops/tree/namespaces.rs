//! Release and group namespace ownership, standalone settlement, and scope validation.

use super::*;

pub(super) fn resolve_namespace_ownership(
    workloads: &mut [PendingWorkload],
    namespace_owners: &mut BTreeMap<(String, String), ManagedNamespaceOwner>,
    cluster: &Cluster,
) -> Result<()> {
    let mut consumers = BTreeMap::<String, BTreeSet<usize>>::new();
    for (index, workload) in workloads.iter().enumerate() {
        for namespace in namespaces_used(&workload.destination_namespace, &workload.release, &workload.manifests) {
            consumers.entry(namespace).or_default().insert(index);
        }
    }

    for (namespace, consumer_indexes) in consumers {
        let consumer_indexes = consumer_indexes.into_iter().collect::<Vec<_>>();
        let owner = resolve_shared_namespace_owner(workloads, &namespace, &consumer_indexes)?;
        match owner {
            None => manage_namespace_in_release(&mut workloads[consumer_indexes[0]], &namespace)?,
            Some(SharedNamespaceOwner::Release {
                application_group,
                release,
            }) => {
                let owner_index = resolve_release_namespace_owner(
                    workloads,
                    &namespace,
                    &consumer_indexes,
                    &application_group,
                    &release,
                )?;
                reject_namespace_manifests_from_non_owner(workloads, &namespace, &consumer_indexes, owner_index)?;
                manage_namespace_in_release(&mut workloads[owner_index], &namespace)?;
            }
            Some(SharedNamespaceOwner::Dedicated { application_group }) => {
                reject_all_workload_namespace_manifests(workloads, &namespace, &consumer_indexes, "Dedicated")?;
                let owner_index =
                    resolve_group_namespace_owner(workloads, &namespace, &consumer_indexes, &application_group)?;
                let workload = &workloads[owner_index];
                if !workload.group.spec.namespace.create {
                    return Err(NylError::config(format!(
                        "Shared namespace {namespace:?} uses a Dedicated owner, but ApplicationGroup {application_group:?} has spec.namespace.create disabled"
                    )));
                }
                let mut resources = Vec::new();
                let manifest = take_managed_namespace(&mut resources, &namespace, &workload.group.spec.namespace)?
                    .expect("Dedicated ownership with namespace creation yields a manifest");
                register_namespace_owner(
                    namespace_owners,
                    cluster,
                    &workload.group,
                    &workload.argocd_project_name,
                    &namespace,
                    manifest,
                    generated_namespace_provenance(workload, &namespace),
                )?;
            }
            Some(SharedNamespaceOwner::External) => {
                reject_all_workload_namespace_manifests(workloads, &namespace, &consumer_indexes, "External")?;
            }
        }
    }
    Ok(())
}

/// The namespaces a workload uses: its destination, its additional
/// namespaces, the namespaces its resources name, and its Namespace objects.
pub(super) fn namespaces_used(
    destination_namespace: &str,
    release: &crate::resources::Release,
    manifests: &[Value],
) -> BTreeSet<String> {
    let mut namespaces = BTreeSet::from([destination_namespace.to_owned()]);
    namespaces.extend(release.spec.additional_namespaces.iter().cloned());
    for manifest in manifests {
        if let Some(namespace) = manifest.pointer("/metadata/namespace").and_then(Value::as_str) {
            if !namespace.is_empty() {
                namespaces.insert(namespace.to_owned());
            }
        }
        if is_namespace(manifest) {
            let namespace = manifest
                .pointer("/metadata/name")
                .and_then(Value::as_str)
                .expect("Namespace names were validated before ownership resolution");
            namespaces.insert(namespace.to_owned());
        }
    }
    namespaces
}

/// One Release's resources as its workload Application deploys them.
#[derive(Debug)]
pub struct StandaloneRelease {
    /// The namespace Argo CD's destination gives resources that set none.
    pub destination_namespace: String,
    pub manifests: Vec<Value>,
    pub manifest_provenance: HashMap<crate::kubernetes::ResourceKey, crate::render::Provenance>,
}

/// Settle the namespaces of one Release without compiling the rest of its
/// target, for direct commands that skip it.
///
/// It applies the per-workload rules of [`resolve_namespace_ownership`]: the
/// destination is the group's `destinationNamespace` or the Release namespace,
/// resources stay within the namespaces the Release may use, and each
/// namespace it uses gets a managed Namespace by the group's `namespace`
/// policy, unless `sharedNamespaces` gives it to another owner or it is a
/// Kubernetes bootstrap namespace. Without a group, the default policy applies.
/// Conflicts with other Releases of the target are not detected; `render-tree`
/// and a direct command that compiles the target report them.
pub fn settle_standalone_release(
    group: Option<&ApplicationGroup>,
    release: &crate::resources::Release,
    mut manifests: Vec<Value>,
    mut manifest_provenance: HashMap<crate::kubernetes::ResourceKey, crate::render::Provenance>,
    release_provenance: Option<&crate::render::Provenance>,
) -> Result<StandaloneRelease> {
    let destination_namespace = group
        .and_then(|group| group.spec.destination_namespace.clone())
        .unwrap_or_else(|| release.metadata.namespace.clone());
    let issues = validate_release_namespace_scope(&manifests, release, &destination_namespace);
    if !issues.is_empty() {
        return Err(NylError::validation(format_namespace_scope_issues(&issues)));
    }
    let default_policy = crate::resources::ManagedNamespacePolicy::default();
    let policy = group.map_or(&default_policy, |group| &group.spec.namespace);
    for namespace in namespaces_used(&destination_namespace, release, &manifests) {
        let owner = group.and_then(|group| group.spec.shared_namespaces.get(&namespace).map(|policy| &policy.owner));
        let delegated = match owner {
            None if is_kubernetes_bootstrap_namespace(&namespace) => Some("External"),
            None => None,
            Some(SharedNamespaceOwner::Release {
                application_group,
                release: owner,
            }) if group.is_some_and(|group| &group.metadata.name == application_group)
                && owner == &release.metadata.name =>
            {
                None
            }
            Some(SharedNamespaceOwner::Release { .. }) => Some("Release"),
            Some(SharedNamespaceOwner::Dedicated { .. }) => Some("Dedicated"),
            Some(SharedNamespaceOwner::External) => Some("External"),
        };
        let renders = |manifests: &[Value]| {
            manifests.iter().any(|manifest| {
                is_namespace(manifest)
                    && manifest.pointer("/metadata/name").and_then(Value::as_str) == Some(namespace.as_str())
            })
        };
        if let Some(owner_kind) = delegated {
            if renders(&manifests) {
                return Err(NylError::config(format!(
                    "Release {:?} renders Namespace {namespace:?}, but its configured owner kind is {owner_kind}",
                    release.metadata.name
                )));
            }
            continue;
        }
        let existed = renders(&manifests);
        ensure_managed_namespace(&mut manifests, &namespace, policy)?;
        if !existed && renders(&manifests) {
            let manifest = manifests
                .iter()
                .rev()
                .find(|manifest| is_namespace(manifest))
                .expect("managed Namespace was added");
            manifest_provenance.insert(
                crate::kubernetes::ResourceKey::from_json_value(manifest)?,
                release_provenance.cloned().unwrap_or_default().generated(format!(
                    "Namespace {namespace:?} for Release {:?}",
                    release.metadata.name
                )),
            );
        }
    }
    Ok(StandaloneRelease {
        destination_namespace,
        manifests,
        manifest_provenance,
    })
}

fn resolve_shared_namespace_owner(
    workloads: &[PendingWorkload],
    namespace: &str,
    consumer_indexes: &[usize],
) -> Result<Option<SharedNamespaceOwner>> {
    let group_indexes = consumer_indexes
        .iter()
        .map(|index| (workloads[*index].group.metadata.name.as_str(), *index))
        .collect::<BTreeMap<_, _>>();
    let declarations = group_indexes
        .values()
        .filter_map(|index| {
            workloads[*index]
                .group
                .spec
                .shared_namespaces
                .get(namespace)
                .map(|policy| (workloads[*index].group.metadata.name.as_str(), &policy.owner))
        })
        .collect::<Vec<_>>();

    if declarations.is_empty() {
        if is_kubernetes_bootstrap_namespace(namespace) {
            return Ok(Some(SharedNamespaceOwner::External));
        }
        if consumer_indexes.len() == 1 {
            return Ok(None);
        }
        return Err(NylError::config(format!(
            "Namespace {namespace:?} is consumed by multiple workload Applications [{}]; every contributing ApplicationGroup must declare the same spec.sharedNamespaces.{namespace} owner",
            consumer_indexes
                .iter()
                .map(|index| application_name_hint(&workloads[*index].group, &workloads[*index].release))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    if declarations.len() != group_indexes.len() {
        let declared = declarations.iter().map(|(group, _)| *group).collect::<BTreeSet<_>>();
        let missing = group_indexes
            .keys()
            .filter(|group| !declared.contains(**group))
            .copied()
            .collect::<Vec<_>>();
        return Err(NylError::config(format!(
            "Namespace {namespace:?} is shared across ApplicationGroups, but [{}] do not declare spec.sharedNamespaces.{namespace}",
            missing.join(", ")
        )));
    }
    let owner = declarations[0].1;
    if declarations.iter().any(|(_, candidate)| *candidate != owner) {
        return Err(NylError::config(format!(
            "ApplicationGroups declare conflicting owners for shared namespace {namespace:?}"
        )));
    }
    Ok(Some(owner.clone()))
}

fn is_kubernetes_bootstrap_namespace(namespace: &str) -> bool {
    matches!(namespace, "default" | "kube-system" | "kube-public" | "kube-node-lease")
}

fn resolve_release_namespace_owner(
    workloads: &[PendingWorkload],
    namespace: &str,
    consumer_indexes: &[usize],
    application_group: &str,
    release: &str,
) -> Result<usize> {
    let matches = consumer_indexes
        .iter()
        .copied()
        .filter(|index| {
            workloads[*index].group.metadata.name == application_group
                && workloads[*index].release.metadata.name == release
        })
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [index] => Ok(*index),
        [] => Err(NylError::config(format!(
            "Shared namespace {namespace:?} owner references Release {application_group}/{release}, which does not consume that namespace"
        ))),
        _ => Err(NylError::config(format!(
            "Shared namespace {namespace:?} owner Release {application_group}/{release} is ambiguous"
        ))),
    }
}

fn resolve_group_namespace_owner(
    workloads: &[PendingWorkload],
    namespace: &str,
    consumer_indexes: &[usize],
    application_group: &str,
) -> Result<usize> {
    consumer_indexes
        .iter()
        .copied()
        .find(|index| workloads[*index].group.metadata.name == application_group)
        .ok_or_else(|| {
            NylError::config(format!(
                "Shared namespace {namespace:?} Dedicated owner references ApplicationGroup {application_group:?}, which does not consume that namespace"
            ))
        })
}

fn manage_namespace_in_release(workload: &mut PendingWorkload, namespace: &str) -> Result<()> {
    let existed = workload_renders_namespace(workload, namespace);
    ensure_managed_namespace(&mut workload.manifests, namespace, &workload.group.spec.namespace)?;
    if !existed && workload_renders_namespace(workload, namespace) {
        let manifest = workload
            .manifests
            .iter()
            .find(|manifest| {
                is_namespace(manifest) && manifest.pointer("/metadata/name").and_then(Value::as_str) == Some(namespace)
            })
            .expect("managed Namespace was added");
        let key = crate::kubernetes::ResourceKey::from_json_value(manifest)?;
        workload
            .manifest_provenance
            .insert(key, generated_namespace_provenance(workload, namespace));
    }
    Ok(())
}

fn generated_namespace_provenance(workload: &PendingWorkload, namespace: &str) -> crate::render::Provenance {
    workload
        .release_provenance
        .clone()
        .unwrap_or_default()
        .generated(format!(
            "Namespace {namespace:?} for Release {:?}",
            workload.release.metadata.name
        ))
}

fn reject_namespace_manifests_from_non_owner(
    workloads: &[PendingWorkload],
    namespace: &str,
    consumer_indexes: &[usize],
    owner_index: usize,
) -> Result<()> {
    for index in consumer_indexes.iter().copied().filter(|index| *index != owner_index) {
        if workload_renders_namespace(&workloads[index], namespace) {
            return Err(NylError::config(format!(
                "Release {:?} renders shared Namespace {namespace:?}, but ownership is delegated to another Release",
                application_name_hint(&workloads[index].group, &workloads[index].release)
            )));
        }
    }
    Ok(())
}

fn reject_all_workload_namespace_manifests(
    workloads: &[PendingWorkload],
    namespace: &str,
    consumer_indexes: &[usize],
    owner_kind: &str,
) -> Result<()> {
    if let Some(index) = consumer_indexes
        .iter()
        .copied()
        .find(|index| workload_renders_namespace(&workloads[*index], namespace))
    {
        return Err(NylError::config(format!(
            "Release {:?} renders Namespace {namespace:?}, but its configured owner kind is {owner_kind}",
            application_name_hint(&workloads[index].group, &workloads[index].release)
        )));
    }
    Ok(())
}

fn workload_renders_namespace(workload: &PendingWorkload, namespace: &str) -> bool {
    workload.manifests.iter().any(|manifest| {
        is_namespace(manifest) && manifest.pointer("/metadata/name").and_then(Value::as_str) == Some(namespace)
    })
}

pub(super) fn is_namespace(manifest: &Value) -> bool {
    manifest.get("apiVersion").and_then(Value::as_str) == Some("v1")
        && manifest.get("kind").and_then(Value::as_str) == Some("Namespace")
}

pub(super) fn validate_release_namespace_scope(
    manifests: &[Value],
    release: &crate::resources::Release,
    destination_namespace: &str,
) -> Vec<NamespaceScopeIssue> {
    let mut allowed_namespaces = BTreeSet::from([destination_namespace.to_owned()]);
    allowed_namespaces.extend(release.spec.additional_namespaces.iter().cloned());
    let mut errors = Vec::new();
    for manifest in manifests {
        let resource = manifest_identity_hint(manifest);
        if let Some(namespace) = manifest.pointer("/metadata/namespace") {
            match namespace {
                Value::Null => {}
                Value::String(namespace) if namespace.is_empty() => {}
                Value::String(namespace) if allowed_namespaces.contains(namespace) => {}
                Value::String(namespace) => {
                    errors.push(NamespaceScopeIssue {
                        release: release.metadata.name.clone(),
                        allowed_namespaces: allowed_namespaces.clone(),
                        resource: resource.clone(),
                        violation: NamespaceScopeViolation::UnexpectedNamespace(namespace.clone()),
                    });
                }
                _ => {
                    errors.push(NamespaceScopeIssue {
                        release: release.metadata.name.clone(),
                        allowed_namespaces: allowed_namespaces.clone(),
                        resource: resource.clone(),
                        violation: NamespaceScopeViolation::InvalidResourceNamespace,
                    });
                }
            }
        }
        if is_namespace(manifest) {
            match manifest.pointer("/metadata/name").and_then(Value::as_str) {
                Some(name) if allowed_namespaces.contains(name) => {}
                Some(name) => errors.push(NamespaceScopeIssue {
                    release: release.metadata.name.clone(),
                    allowed_namespaces: allowed_namespaces.clone(),
                    resource: resource.clone(),
                    violation: NamespaceScopeViolation::UnexpectedNamespace(name.to_owned()),
                }),
                None => errors.push(NamespaceScopeIssue {
                    release: release.metadata.name.clone(),
                    allowed_namespaces: allowed_namespaces.clone(),
                    resource: resource.clone(),
                    violation: NamespaceScopeViolation::InvalidNamespaceName,
                }),
            }
        }
    }
    errors
}

pub(super) fn format_namespace_scope_issues(issues: &[NamespaceScopeIssue]) -> String {
    let mut releases = BTreeMap::<(String, BTreeSet<String>), Vec<&NamespaceScopeIssue>>::new();
    for issue in issues {
        releases
            .entry((issue.release.clone(), issue.allowed_namespaces.clone()))
            .or_default()
            .push(issue);
    }

    let mut output = format!(
        "Rendered namespace scope validation found {} {} across {} {}:",
        issues.len(),
        if issues.len() == 1 { "issue" } else { "issues" },
        releases.len(),
        if releases.len() == 1 { "release" } else { "releases" }
    );
    for ((release, allowed_namespaces), release_issues) in releases {
        let allowed_display = allowed_namespaces
            .iter()
            .map(|namespace| format!("{namespace:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = write!(
            output,
            "\n\nRelease {release:?} ({} {})\n  Allowed namespaces: {allowed_display}",
            release_issues.len(),
            if release_issues.len() == 1 { "issue" } else { "issues" }
        );

        let mut violations = BTreeMap::<NamespaceScopeViolation, Vec<&str>>::new();
        for issue in release_issues {
            violations
                .entry(issue.violation.clone())
                .or_default()
                .push(issue.resource.as_str());
        }
        for (violation, mut resources) in violations {
            resources.sort_unstable();
            let heading = match violation {
                NamespaceScopeViolation::UnexpectedNamespace(namespace) => {
                    format!("Unexpected namespace {namespace:?}")
                }
                NamespaceScopeViolation::InvalidResourceNamespace => {
                    "Invalid metadata.namespace (expected a string)".to_owned()
                }
                NamespaceScopeViolation::InvalidNamespaceName => {
                    "Invalid Namespace metadata.name (expected a string)".to_owned()
                }
            };
            let _ = write!(
                output,
                "\n  {heading} ({} {}):",
                resources.len(),
                if resources.len() == 1 { "resource" } else { "resources" }
            );
            for resource in resources {
                let _ = write!(output, "\n    - {resource}");
            }
        }
    }
    output
}

fn manifest_identity_hint(manifest: &Value) -> String {
    let kind = manifest.get("kind").and_then(Value::as_str).unwrap_or("resource");
    match manifest.pointer("/metadata/name").and_then(Value::as_str) {
        Some(name) => format!("{kind} {name:?}"),
        None => kind.to_owned(),
    }
}

fn register_namespace_owner(
    namespace_owners: &mut BTreeMap<(String, String), ManagedNamespaceOwner>,
    cluster: &Cluster,
    group: &ApplicationGroup,
    argocd_project_name: &str,
    namespace: &str,
    manifest: Value,
    provenance: crate::render::Provenance,
) -> Result<()> {
    let key = (cluster.metadata.name.clone(), namespace.to_owned());
    let owner = ManagedNamespaceOwner {
        manifest,
        provenance,
        application_namespace: group.spec.application_namespace.clone(),
        project: argocd_project_name.to_owned(),
        destination: cluster.spec.destination.clone(),
        sync_policy: group.spec.sync_policy.clone(),
        deletion_policy: group.spec.application_deletion_policy,
        labels: group.spec.labels.clone(),
        annotations: group.spec.annotations.clone(),
    };
    if let Some(existing) = namespace_owners.get(&key) {
        if existing != &owner {
            return Err(NylError::config(format!(
                "Namespace {namespace:?} has conflicting ownership policy across ApplicationGroups"
            )));
        }
    } else {
        namespace_owners.insert(key, owner);
    }
    Ok(())
}
