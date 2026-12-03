//! `KubernetesPublication` unit-rendering hook, inline target synthesis, and
//! DeploymentTarget placement queries.
//!
//! Isolated from the generic unit renderer in [`super`] behind
//! [`UnitRenderHook`].

use std::collections::BTreeMap;
use std::path::PathBuf;

use nyl_core::bindings::{Context, InputBinding, InputDeclaration, InputType};
use nyl_core::orchestration::codes::Code;
use nyl_core::orchestration::ids::{EnvironmentName, UnitName};
use nyl_core::resources::units::is_builtin_unit_api_version;
use serde_json::{Map, Value};

use super::{discover_units, render_environment_units, slash_path, unit_invalid, DiscoveredUnit, UnitRenderHook};
use crate::gitops::discovery::GitOpsInventory;
use crate::gitops::inputs;
use crate::gitops::instances::{environment_names, resolve_environment, EffectiveEnvironment};
use crate::resources::{GitOpsResource, GitOpsResourceKind};
use crate::{NylError, Result};

/// Kind name of the built-in publication unit, whose rendered spec gains `releases`.
pub const KIND_KUBERNETES_PUBLICATION: &str = "KubernetesPublication";

/// The parts of a publication unit's spec that are a DeploymentTarget's
/// Release-input bindings: an inline target's.
const PUBLICATION_TARGET_INPUTS: &[(&str, Context)] = &[("/target/inline/releaseInputs", Context::UnitTargetInputs)];

/// Built-in [`UnitRenderHook`] for `KubernetesPublication` units.
pub struct PublicationRenderHook;

impl UnitRenderHook for PublicationRenderHook {
    fn matches(&self, unit: &DiscoveredUnit) -> bool {
        unit.is_publication()
    }

    fn sub_contexts(&self) -> &'static [(&'static str, Context)] {
        PUBLICATION_TARGET_INPUTS
    }

    fn prepare_direct(
        &self,
        inventory: &GitOpsInventory,
        unit: &DiscoveredUnit,
        environment: Option<&EffectiveEnvironment>,
        spec: &mut Value,
    ) -> Result<()> {
        prepare_direct_publication(inventory, unit, environment, spec)
    }

    fn prepare_for_environment(
        &self,
        inventory: &GitOpsInventory,
        unit: &DiscoveredUnit,
        environment: &str,
        spec: &mut Value,
    ) -> Result<()> {
        if spec_enabled(spec) {
            expand_publication_releases(inventory, unit, environment, spec)
        } else {
            check_disabled_publication(unit, environment, spec)
        }
    }
}

impl DiscoveredUnit {
    /// Whether this document may declare its publication target inline, which
    /// only rendering shows for a templated document: a publication unit whose
    /// document is not statically parseable, or whose `spec.target` is not a
    /// plain, untemplated name.
    pub fn may_declare_inline_target(&self) -> bool {
        if !self.is_publication() {
            return false;
        }
        match serde_saphyr::from_str::<Value>(&self.raw_document) {
            Ok(document) => match document.pointer("/spec/target") {
                Some(Value::String(name)) => name.contains("{{") || name.contains("{%"),
                _ => true,
            },
            Err(_) => true,
        }
    }

    pub(super) fn is_publication(&self) -> bool {
        is_builtin_unit_api_version(&self.envelope.api_version) && self.envelope.kind == KIND_KUBERNETES_PUBLICATION
    }
}

/// The stable code of the refusal to build a publication unit that declares
/// its DeploymentTarget inline without an environment.
pub const INLINE_TARGET_NEEDS_ENVIRONMENT: nyl_core::orchestration::codes::Code =
    nyl_core::orchestration::codes::Code::BuildEnvironmentRequired;

/// What a direct build of a publication unit renders beyond the other
/// kinds: the unit as `environment` would render it, so its target is named
/// and its Release input bindings expand into `releases`, which resolve
/// against that environment's receipts like an orchestrated run's.
///
/// An inline target is named `<environment>-<unit>` and its templates read
/// the environment, so there is nothing to build without one; a static
/// target needs none, and its bindings that only orchestration resolves then
/// fail the build with the reference and `-e`.
fn prepare_direct_publication(
    inventory: &GitOpsInventory,
    unit: &DiscoveredUnit,
    environment: Option<&EffectiveEnvironment>,
    spec: &mut Value,
) -> Result<()> {
    let declares_inline = spec
        .get("target")
        .and_then(Value::as_object)
        .is_some_and(|target| target.contains_key("inline"));
    if declares_inline && environment.is_none() {
        let name = unit
            .envelope
            .name()
            .map_err(|error| unit_invalid(&unit.location(), &error.to_string()))?;
        return Err(NylError::config(format!(
            "{INLINE_TARGET_NEEDS_ENVIRONMENT}: unit {name} declares its DeploymentTarget inline, which is named \
             `<environment>-<unit>` and rendered with an environment's values; pass -e <environment> to build it"
        )));
    }
    let environment = environment.map_or("", |environment| environment.environment.metadata.name.as_str());
    expand_publication_releases(inventory, unit, environment, spec)
}

fn expand_publication_releases(
    inventory: &GitOpsInventory,
    unit: &DiscoveredUnit,
    environment: &str,
    spec: &mut Value,
) -> Result<()> {
    let location = unit.location();
    if spec.get("releases").is_some() {
        return Err(unit_invalid(
            &location,
            "spec.releases is filled from the target's releaseInputs and must not be written by hand",
        ));
    }
    let target = publication_target(unit, environment, spec)?;
    let release_inputs = match &target {
        PublicationTarget::Static(name) => static_target(inventory, name)
            .map_err(|reason| {
                unit_invalid(
                    &location,
                    &format!("spec.target names DeploymentTarget {name:?}, which {reason}"),
                )
            })?
            .spec
            .release_inputs
            .clone(),
        PublicationTarget::Inline(inline) => inline_release_inputs(&inline.spec)
            .map_err(|message| unit_invalid(&location, &format!("spec.target.inline.releaseInputs: {message}")))?,
    };
    let spec = spec.as_object_mut().expect("rendered specs are mappings");
    let deployment_target_release_inputs = &release_inputs;
    let mut releases = Map::new();
    for (release, bindings) in deployment_target_release_inputs {
        let mut inputs = Map::new();
        for (input, binding) in bindings {
            if binding_requires_orchestration(binding) {
                inputs.insert(input.clone(), binding.value().clone());
            }
        }
        if !inputs.is_empty() {
            releases.insert(release.clone(), Value::Object(inputs));
        }
    }
    spec.insert("releases".to_owned(), Value::Object(releases));
    Ok(())
}

/// A disabled publication unit is torn down from its stored desired
/// document, never resolved, so its target need not exist any more (it may
/// be removed in the same change) and it gains no `releases`. Its spec is
/// still checked for an authored `releases` and a valid target.
fn check_disabled_publication(unit: &DiscoveredUnit, environment: &str, spec: &mut Value) -> Result<()> {
    publication_target(unit, environment, spec)?;
    if spec.get("releases").is_some() {
        return Err(unit_invalid(
            &unit.location(),
            "spec.releases is filled from the target's releaseInputs and must not be written by hand",
        ));
    }
    Ok(())
}

/// The DeploymentTarget a rendered publication spec names or declares.
#[derive(Debug, Clone, PartialEq)]
pub enum PublicationTarget {
    /// A static DeploymentTarget, by name.
    Static(String),
    /// A DeploymentTarget declared inline by the unit.
    Inline(InlineTarget),
}

impl PublicationTarget {
    /// The target's name, which the unit places into its environment.
    pub fn name(&self) -> &str {
        match self {
            Self::Static(name) => name,
            Self::Inline(inline) => &inline.name,
        }
    }

    /// Read the target of a rendered or stored publication spec: a name, or
    /// `{name, inline, sourceFile}` as rendering fills it.
    pub fn from_spec(spec: &Value) -> std::result::Result<Self, String> {
        match spec.get("target") {
            Some(Value::String(name)) if !name.is_empty() => Ok(Self::Static(name.clone())),
            Some(Value::Object(target)) => {
                if let Some(field) = target
                    .keys()
                    .find(|field| !matches!(field.as_str(), "name" | "inline" | "sourceFile"))
                {
                    return Err(format!(
                        "spec.target has unknown field {field:?}; an inline target has inline and optionally name"
                    ));
                }
                let Some(inline) = target.get("inline").filter(|inline| inline.is_object()) else {
                    return Err(
                        "spec.target must name a static DeploymentTarget or declare one in spec.target.inline"
                            .to_owned(),
                    );
                };
                let text = |field: &str| match target.get(field) {
                    None => Ok(None),
                    Some(Value::String(text)) if !text.is_empty() => Ok(Some(text.clone())),
                    Some(_) => Err(format!("spec.target.{field} must be a non-empty string")),
                };
                Ok(Self::Inline(InlineTarget {
                    name: text("name")?.ok_or(
                        "spec.target.name is filled from the environment and unit when the unit is rendered; \
                         render the unit instead of writing a resolved spec by hand",
                    )?,
                    source_file: PathBuf::from(
                        text("sourceFile")?.ok_or("spec.target.sourceFile is filled when the unit is rendered")?,
                    ),
                    spec: inline.clone(),
                }))
            }
            _ => Err("spec.target must name a static DeploymentTarget or declare one in spec.target.inline".to_owned()),
        }
    }
}

/// A DeploymentTarget a publication unit declares inline.
#[derive(Debug, Clone, PartialEq)]
pub struct InlineTarget {
    /// `<environment>-<unit>`, or `spec.target.name`.
    pub name: String,
    /// The project-relative file that declares the unit.
    pub source_file: PathBuf,
    /// The rendered DeploymentTarget spec.
    pub spec: Value,
}

impl InlineTarget {
    /// Whether the rendered spec is a valid DeploymentTarget spec, parsed as
    /// strictly as a discovered target.
    pub fn validate(&self) -> Result<()> {
        let document = serde_json::json!({
            "apiVersion": nyl_core::constants::API_VERSION_K8S_GITOPS,
            "kind": GitOpsResourceKind::DeploymentTarget.as_str(),
            "metadata": {"name": self.name},
            "spec": self.spec,
        });
        crate::resources::parse_gitops_resource(&document)
            .map(drop)
            .map_err(|error| NylError::from_core_at(error, format!("inline target {:?}", self.name)))
    }
}

/// Check a publication unit's rendered target and fill what rendering owns:
/// an inline target's `name` (default `<environment>-<unit>`) and
/// `sourceFile`. A static target must be named by a non-empty string.
fn publication_target(unit: &DiscoveredUnit, environment: &str, spec: &mut Value) -> Result<PublicationTarget> {
    let location = unit.location();
    if let Some(target) = spec.get_mut("target").and_then(Value::as_object_mut) {
        if target.contains_key("sourceFile") {
            return Err(unit_invalid(
                &location,
                "spec.target.sourceFile is filled when the unit is rendered and must not be written by hand",
            ));
        }
        if target.get("inline").is_some_and(Value::is_object) {
            let name = unit
                .envelope
                .name()
                .map_err(|error| unit_invalid(&location, &error.to_string()))?;
            target
                .entry("name")
                .or_insert_with(|| Value::String(format!("{environment}-{name}")));
            target.insert("sourceFile".to_owned(), Value::String(slash_path(&unit.source_path)));
        }
    }
    PublicationTarget::from_spec(spec).map_err(|message| unit_invalid(&location, &message))
}

/// The static DeploymentTarget `name`, or why there is none.
fn static_target<'a>(
    inventory: &'a GitOpsInventory,
    name: &str,
) -> std::result::Result<&'a crate::resources::DeploymentTarget, &'static str> {
    let discovered = inventory
        .get(GitOpsResourceKind::DeploymentTarget, name)
        .ok_or("does not exist")?;
    match &discovered.resource {
        Some(GitOpsResource::DeploymentTarget(target)) => Ok(target),
        _ => Err("is not static"),
    }
}

/// The Release input bindings of an inline target's spec.
fn inline_release_inputs(
    spec: &Value,
) -> std::result::Result<crate::resources::release_inputs::ReleaseInputBindings, String> {
    match spec.get("releaseInputs") {
        None => Ok(BTreeMap::default()),
        Some(inputs) => serde_json::from_value(inputs.clone()).map_err(|error| error.to_string()),
    }
}

fn binding_requires_orchestration(binding: &InputBinding) -> bool {
    binding.requires_orchestration()
}

fn spec_enabled(spec: &Value) -> bool {
    spec.get("enabled") != Some(&Value::Bool(false))
}

/// Which environment places each DeploymentTarget, by rendering every
/// Environment's selected `KubernetesPublication` units' `spec.target`.
/// Targets no publication unit names are absent.
///
/// A publication unit places its target whenever it renders to a spec, even
/// with `enabled: false`, because a unit being deleted still owns its target
/// until its teardown completes.
pub fn target_placements(inventory: &GitOpsInventory) -> Result<BTreeMap<String, EnvironmentName>> {
    let names = environment_names(inventory)?;
    if names.is_empty() {
        return Ok(BTreeMap::new());
    }
    let units = discover_units(inventory)?;
    let mut placements: BTreeMap<String, (EnvironmentName, String)> = BTreeMap::new();
    for name in names {
        let effective = resolve_environment(inventory, &name)?;
        let rendered = render_environment_units(inventory, &units, &effective)?;
        for (unit_name, spec) in &rendered {
            let unit = &units[unit_name];
            let Some(spec) = spec else { continue };
            if !unit.is_publication() {
                continue;
            }
            let target = PublicationTarget::from_spec(spec)
                .map_err(|message| unit_invalid(&unit.location(), &message))?
                .name()
                .to_owned();
            let placed_by = format!("unit {unit_name} of Environment {name}");
            if let Some((other, other_by)) = placements.get(&target) {
                if *other != name {
                    return Err(NylError::config(format!(
                        "{}: DeploymentTarget {target} is placed by {other_by} and by {placed_by}; a target belongs \
                         to at most one environment, so select its publication unit in only one of them",
                        Code::TargetEnvironmentConflict
                    )));
                }
                continue;
            }
            placements.insert(target, (name.clone(), placed_by));
        }
    }
    Ok(placements
        .into_iter()
        .map(|(target, (environment, _))| (target, environment))
        .collect())
}

/// The inventory with every inline target the declared environments'
/// enabled publication units declare, so that every compile checks them
/// against every other target (publication prefixes that overlap, generated
/// Argo CD names that collide), whether it runs in `nyl validate` or when a
/// publication unit renders its own target. A disabled unit is torn down from
/// its stored document and contributes none.
pub fn with_inline_targets(inventory: &GitOpsInventory) -> Result<GitOpsInventory> {
    with_inline_targets_except(inventory, None)
}

/// [`with_inline_targets`] without the inline target named `except`: the
/// caller adds that one from the document it renders (a unit's stored spec),
/// which may differ from what source declares now.
pub fn with_inline_targets_except(inventory: &GitOpsInventory, except: Option<&str>) -> Result<GitOpsInventory> {
    let names = environment_names(inventory)?;
    if names.is_empty() {
        return Ok(inventory.clone());
    }
    let units = discover_units(inventory)?;
    let mut extended = inventory.clone();
    for environment in names {
        let effective = resolve_environment(inventory, &environment)?;
        for (unit_name, spec) in render_environment_units(inventory, &units, &effective)? {
            let unit = &units[&unit_name];
            let Some(spec) = spec.filter(|spec| unit.is_publication() && spec_enabled(spec)) else {
                continue;
            };
            let target =
                PublicationTarget::from_spec(&spec).map_err(|message| unit_invalid(&unit.location(), &message))?;
            if let PublicationTarget::Inline(inline) = target {
                if except == Some(inline.name.as_str()) {
                    continue;
                }
                extended = extended
                    .with_inline_target(&inline.name, &inline.source_file, &inline.spec)
                    .map_err(|error| {
                        NylError::config(format!("unit {unit_name} of Environment {environment}: {error}"))
                    })?;
            }
        }
    }
    Ok(extended)
}

/// Check the `$fromUnit` bindings of a target placed into `environment`: each
/// names a selected, enabled unit of that environment and, for `output`, an
/// output it declares and does not mark sensitive. Problems are listed
/// together, each naming the binding.
///
/// An `artifact` reference is checked only for the unit's existence; the
/// artifacts a kind publishes are checked when the kind's driver resolves it.
///
/// A target whose publication units in `environment` are all disabled has no
/// issues: it still belongs to the environment while its teardown runs, but
/// its bindings are never resolved again, so deselecting or disabling their
/// producers with it is valid.
pub fn check_unit_bindings(
    inventory: &GitOpsInventory,
    target: &str,
    environment: &EnvironmentName,
) -> Result<Vec<String>> {
    let deployment_target = static_target(inventory, target)
        .map_err(|reason| NylError::config(format!("DeploymentTarget {target:?} {reason}")))?;
    let effective = resolve_environment(inventory, environment)?;
    let units = discover_units(inventory)?;
    let rendered = render_environment_units(inventory, &units, &effective)?;
    let placed_by_enabled_unit = rendered.iter().any(|(name, spec)| {
        let Some(spec) = spec else { return false };
        units[name].is_publication()
            && spec_enabled(spec)
            && PublicationTarget::from_spec(spec).is_ok_and(|placed| placed.name() == target)
    });
    if !placed_by_enabled_unit {
        return Ok(Vec::new());
    }

    let mut issues = Vec::new();
    for (release, bindings) in &deployment_target.spec.release_inputs {
        for (input, binding) in bindings {
            for source in binding.units() {
                let source = &source;
                let field = format!("spec.releaseInputs.{release:?}.{input}.$fromUnit");
                let producer_environment = source.environment.as_deref().unwrap_or(environment.as_str());
                let external;
                let producer_units = if producer_environment == environment.as_str() {
                    &rendered
                } else {
                    let name = EnvironmentName::new(producer_environment)
                        .map_err(|error| NylError::config(error.to_string()))?;
                    let producer = resolve_environment(inventory, &name)?;
                    external = render_environment_units(inventory, &units, &producer)?;
                    &external
                };
                let unit = &source.unit;
                let declared = UnitName::new(unit).ok().filter(|name| units.contains_key(name));
                let Some(name) = declared else {
                    issues.push(format!("{field} names unit {unit}, which is not declared"));
                    continue;
                };
                let Some(spec) = producer_units.get(&name) else {
                    issues.push(format!(
                        "{field} names unit {unit}, which Environment {producer_environment} does not select"
                    ));
                    continue;
                };
                let Some(spec) = spec.as_ref().filter(|spec| spec_enabled(spec)) else {
                    issues.push(format!(
                        "{field} names unit {unit}, which is not enabled in Environment {producer_environment}"
                    ));
                    continue;
                };
                if let Some(output) = &source.output {
                    match spec.get("outputs").and_then(|outputs| outputs.get(output)) {
                        None => issues.push(format!(
                            "{field} names output {output} of unit {unit}, which the unit does not declare"
                        )),
                        Some(declaration) if declaration.get("sensitive") == Some(&Value::Bool(true)) => {
                            issues.push(format!(
                            "{field} names output {output} of unit {unit}, which is sensitive and cannot be referenced"
                        ));
                        }
                        Some(_) => {}
                    }
                }
            }
        }
    }
    Ok(issues)
}

/// Placeholder overrides for [`super::inputs::OrchestratedInputs::Placeholders`]:
/// a value of each declared type for every binding orchestration resolves.
/// A declaration with `enum` takes its first allowed value.
pub(crate) fn placeholder_overrides(
    declarations: &BTreeMap<String, InputDeclaration>,
    bindings: Option<&BTreeMap<String, InputBinding>>,
) -> BTreeMap<String, Value> {
    let Some(bindings) = bindings else {
        return BTreeMap::new();
    };
    bindings
        .iter()
        .filter(|(_, binding)| binding_requires_orchestration(binding))
        .filter_map(|(input, _)| {
            let declaration = declarations.get(input)?;
            let value = declaration
                .allowed
                .as_ref()
                .and_then(|allowed| allowed.first().cloned())
                .unwrap_or_else(|| placeholder(declaration.input_type));
            Some((input.clone(), value))
        })
        .collect()
}

fn placeholder(input_type: InputType) -> Value {
    match input_type {
        InputType::String => Value::String(inputs::ORCHESTRATED_PLACEHOLDER.to_owned()),
        InputType::Integer | InputType::Number => Value::from(0),
        InputType::Boolean => Value::Bool(false),
        InputType::Object => Value::Object(Map::new()),
        InputType::Array => Value::Array(Vec::new()),
    }
}
