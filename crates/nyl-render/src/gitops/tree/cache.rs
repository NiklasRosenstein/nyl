//! Target-level render cache probing, dependency recording, and serialization.

use super::{
    BTreeMap, BTreeSet, CacheLayer, CacheOutcome, CachedTargetTree, CachedTargetTreeRef, Cluster, CompiledTargetTree,
    DeploymentTarget, EffectiveArgoCDInstance, GitOpsCache, GitOpsInventory, GitOpsResource, GitOpsResourceKind,
    InlineGitRepository, Path, PreparedGroup, RenderSession, Result, TreeRenderOptions, TARGET_CACHE_ACTION,
};

pub(super) struct TargetCacheProbe {
    pub(super) key: String,
    pub(super) recorder: crate::render::cache::DependencyRecorder,
    pub(super) cacheable: bool,
    /// For a recording compile, the recorder before the previous record's
    /// filesystem entries were replayed into it.
    pub(super) base: Option<crate::render::cache::DependencyRecorder>,
}

pub(super) struct TargetCacheInputs<'a> {
    pub(super) options: TreeRenderOptions,
    pub(super) target: &'a DeploymentTarget,
    pub(super) target_source_path: &'a Path,
    pub(super) cluster: &'a Cluster,
    pub(super) cluster_source_path: &'a Path,
    pub(super) argocd: &'a EffectiveArgoCDInstance,
    pub(super) repository_name: Option<&'a str>,
    pub(super) repository: &'a InlineGitRepository,
    pub(super) repository_source_path: Option<&'a Path>,
    /// Whether the compile returns its dependency record, which keeps a
    /// probe even without a cache.
    pub(super) record: bool,
    /// How the Releases' Helm `lookup` is answered, to revalidate what a cached
    /// target recorded.
    pub(super) lookup: &'a crate::helm::lookup::LookupConfig,
}

// One record of every input of the target; splitting it would hide which inputs are recorded.
#[allow(clippy::too_many_lines)]
pub(super) fn prepare_target_cache(
    inventory: &GitOpsInventory,
    inputs: &TargetCacheInputs<'_>,
    session: &RenderSession,
    cache: Option<&GitOpsCache>,
    groups: &[PreparedGroup],
    release_inputs: &super::super::inputs::ResolvedTargetInputs,
    input_digests: &BTreeMap<String, String>,
) -> Result<Option<TargetCacheProbe>> {
    let record = inputs.record;
    let Some(cache) = cache else {
        return Ok(None);
    };
    if cache.mode() == crate::gitops::CacheMode::Disabled && !record {
        return Ok(None);
    }
    let key = format!("{}\0{}", inventory.project_root.display(), inputs.target.metadata.name);
    let previous = cache.load_record("target", &key)?;
    let mut recorder = cache.recorder();
    recorder.record_value(
        "resource-catalogue",
        &inventory
            .project_config
            .resource_catalogue
            .0
            .iter()
            .map(|d| (d.name, d.api_version, d.dynamic_kind))
            .collect::<Vec<_>>(),
    )?;
    if let Some(config_file) = &inventory.project_config.file {
        recorder.record_path_file(config_file)?;
    }
    if let Some(lock) = inventory.project_config.vendor_lock_path() {
        recorder.record_bytes(
            format!("vendor-lock:{}", lock.display()),
            "vendor-lock",
            &std::fs::read(lock).unwrap_or_else(|_| b"missing".to_vec()),
        );
    }
    for name in [
        inputs.cluster.metadata.name.as_str(),
        inputs.argocd.cluster.metadata.name.as_str(),
    ] {
        let contract = super::super::resolve_cluster_contract(inventory, name)?;
        recorder.record_value(format!("cluster-contract-inputs:{name}"), &contract.inputs)?;
        // Effective capabilities include entries supplied by vendored CRD snapshots.
        recorder.record_value(
            format!("cluster-contract-capabilities:{name}"),
            &contract.cluster.spec.kubernetes,
        )?;
        for discovered in inventory
            .resources
            .values()
            .filter(|resource| contract.inputs.contains(&resource.source_path))
        {
            for path in &discovered.values_inputs {
                recorder.record_path_file(&inventory.paths().path_for_key(path))?;
            }
            if let Some(GitOpsResource::Cluster(declared)) = &discovered.resource {
                let mut declared = declared.clone();
                declared.spec.live = None;
                recorder.record_value(
                    format!("cluster-contract-declaration:{}", declared.metadata.name),
                    &declared,
                )?;
            }
        }
    }
    record_target_control_dependencies(&mut recorder, inventory, inputs, groups)?;
    for prepared in groups {
        let members = prepared
            .source
            .candidate_files
            .iter()
            .map(|path| {
                path.strip_prefix(&prepared.source.root)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect::<Vec<_>>();
        recorder.record_value(format!("source:{}:members", prepared.group.metadata.name), &members)?;
        for path in &prepared.source.candidate_files {
            recorder.record_path_file(path)?;
        }
    }
    recorder.record_template_context(&session.template_context().to_json())?;
    for (key, release) in &release_inputs.releases {
        for (name, input) in &release.inputs {
            recorder.record_value(format!("input:{key}/{name}"), &input.value)?;
        }
    }
    for path in release_inputs.files() {
        recorder.record_path_file(&path)?;
    }
    if !input_digests.is_empty() {
        recorder.record_value("input-provenance", input_digests)?;
    }
    cache.record_renderer_tools(&mut recorder)?;
    let base = record.then(|| recorder.clone());
    if let Some(previous) = previous.as_ref().filter(|record| record.action == TARGET_CACHE_ACTION) {
        recorder.replay_filesystem_dependencies(previous)?;
        // What the Releases looked up is an input of the target: it is reused
        // only while every lookup still returns what it did.
        recorder.replay_lookup_dependencies(previous, inputs.lookup);
    }
    let cacheable = recorder.is_cacheable();
    Ok(Some(TargetCacheProbe {
        key,
        recorder,
        cacheable,
        base,
    }))
}

fn record_target_control_dependencies(
    recorder: &mut crate::render::cache::DependencyRecorder,
    inventory: &GitOpsInventory,
    inputs: &TargetCacheInputs<'_>,
    groups: &[PreparedGroup],
) -> Result<()> {
    if let Some(target) = inventory.get(GitOpsResourceKind::DeploymentTarget, &inputs.target.metadata.name) {
        for path in &target.values_inputs {
            recorder.record_path_file(&inventory.paths().path_for_key(path))?;
        }
    }
    recorder.record_value("tree-render-options", &inputs.options)?;
    let mut effective_target = inputs.target.clone();
    effective_target.apply_defaults();
    recorder.record_value(
        format!("resource:DeploymentTarget/{}", effective_target.metadata.name),
        &effective_target,
    )?;
    recorder.record_value(
        format!("location:DeploymentTarget/{}", effective_target.metadata.name),
        &inputs.target_source_path,
    )?;
    record_cluster_cache_input(recorder, inputs.cluster)?;
    recorder.record_value(
        format!("location:Cluster/{}", inputs.cluster.metadata.name),
        &inputs.cluster_source_path,
    )?;
    record_cluster_cache_input(recorder, &inputs.argocd.cluster)?;
    recorder.record_value(
        format!("location:ArgoCDInstance/{}/cluster", inputs.argocd.identity),
        &inputs.argocd.cluster_path,
    )?;
    recorder.record_value(
        format!("resource:ArgoCDInstance/{}", inputs.argocd.identity),
        &inputs.argocd.resource,
    )?;
    recorder.record_value(
        format!("location:ArgoCDInstance/{}", inputs.argocd.identity),
        &inputs.argocd.source_path,
    )?;
    recorder.record_value(
        inputs.repository_name.map_or_else(
            || "publication:repository".to_owned(),
            |name| format!("resource:GitRepository/{name}"),
        ),
        inputs.repository,
    )?;
    recorder.record_value(
        inputs.repository_name.map_or_else(
            || "location:publication:repository".to_owned(),
            |name| format!("location:GitRepository/{name}"),
        ),
        &inputs.repository_source_path,
    )?;
    for prepared in groups {
        recorder.record_value(
            format!("resource:ApplicationGroup/{}", prepared.group.metadata.name),
            &prepared.group,
        )?;
        recorder.record_value(
            format!("location:ApplicationGroup/{}", prepared.group.metadata.name),
            &prepared.group_resource_path,
        )?;
        recorder.record_value(
            format!("project:{}", prepared.project.catalog_id),
            &prepared.project.cache_input(),
        )?;
        recorder.record_value(
            format!("location:project:{}", prepared.project.catalog_id),
            &prepared.project.source_paths,
        )?;
        if let Some(repository) = &prepared.source.repository {
            recorder.record_value(
                format!("source:{}:repository", prepared.group.metadata.name),
                repository,
            )?;
        }
        recorder.record_value(
            format!("location:source:{}:controls", prepared.group.metadata.name),
            &prepared.source.provenance_inputs,
        )?;
    }
    Ok(())
}

fn record_cluster_cache_input(
    recorder: &mut crate::render::cache::DependencyRecorder,
    cluster: &Cluster,
) -> Result<()> {
    let mut cluster = cluster.clone();
    cluster.spec.live = None;
    recorder.record_value(format!("resource:Cluster/{}", cluster.metadata.name), &cluster)
}

pub(super) fn load_cached_target(
    cache: Option<&GitOpsCache>,
    probe: Option<&TargetCacheProbe>,
) -> Result<Option<CompiledTargetTree>> {
    let (Some(cache), Some(probe)) = (cache, probe) else {
        return Ok(None);
    };
    if !probe.cacheable {
        cache.observe(
            CacheLayer::Target,
            CacheOutcome::Bypassed,
            &["unobservable project input".to_string()],
        );
        return Ok(None);
    }
    if cache.bypasses_render_artifacts() {
        cache.observe(CacheLayer::Target, CacheOutcome::Refreshed, &[]);
        return Ok(None);
    }
    let Some(record) = cache.load_record("target", &probe.key)? else {
        cache.observe(CacheLayer::Target, CacheOutcome::Miss, &[]);
        return Ok(None);
    };
    let current = probe.recorder.clone().finish(TARGET_CACHE_ACTION, String::new());
    if !record.same_inputs(&current) {
        let changed_inputs = record.changed_inputs(&current);
        tracing::debug!(
            target = %probe.key.rsplit('\0').next().unwrap_or(&probe.key),
            changed_inputs = ?changed_inputs,
            "Invalidating cached deployment target tree"
        );
        cache.observe(CacheLayer::Target, CacheOutcome::Invalidated, &[]);
        return Ok(None);
    }
    let cached: Option<CachedTargetTree> = cache.load_artifact("target", &record.artifact_digest)?;
    if let Some(cached) = cached {
        cache.observe_target_hit(cached.releases, cached.helm_renders);
        tracing::debug!(target = %probe.key.rsplit('\0').next().unwrap_or(&probe.key), "Reusing cached deployment target tree");
        Ok(Some(cached.compiled))
    } else {
        cache.observe(CacheLayer::Target, CacheOutcome::Miss, &[]);
        Ok(None)
    }
}

pub(super) fn store_cached_target(
    cache: Option<&GitOpsCache>,
    probe: Option<TargetCacheProbe>,
    cacheable: bool,
    bypass_reasons: &BTreeSet<String>,
    compiled: &CompiledTargetTree,
    releases: usize,
    helm_renders: usize,
) -> Result<()> {
    let (Some(cache), Some(probe)) = (cache, probe) else {
        return Ok(());
    };
    if !cacheable {
        cache.observe(
            CacheLayer::Target,
            CacheOutcome::Bypassed,
            &bypass_reasons.iter().cloned().collect::<Vec<_>>(),
        );
        return Ok(());
    }
    let cached = CachedTargetTreeRef {
        compiled,
        releases,
        helm_renders,
    };
    let Some(digest) = cache.store_artifact("target", &cached)? else {
        return Ok(());
    };
    let record = probe.recorder.finish(TARGET_CACHE_ACTION, digest);
    cache.store_record("target", &probe.key, &record)?;
    cache.observe(CacheLayer::Target, CacheOutcome::Stored, &[]);
    Ok(())
}
