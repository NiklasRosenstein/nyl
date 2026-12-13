//! Command unit declaration and validation.
use nyl_core::resources::units::{CommonUnitFields, KindSupport};
use nyl_core::resources::DenyUnknownFields;
use nyl_core::{CoreError, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Kind name of the built-in command unit.
pub const KIND_COMMAND: &str = "Command";

/// Optional operations that can reuse the reconcile argument vector.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum CommandHook {
    DetectDrift,
    Attest,
    Teardown,
    Fingerprint,
}

impl CommandHook {
    const ALL: [Self; 4] = [Self::DetectDrift, Self::Attest, Self::Teardown, Self::Fingerprint];

    pub(super) fn field(self) -> &'static str {
        match self {
            Self::DetectDrift => "detectDrift",
            Self::Attest => "attest",
            Self::Teardown => "teardown",
            Self::Fingerprint => "fingerprint",
        }
    }

    pub(super) fn check_list(hooks: &[Self], explicit: impl Fn(Self) -> bool) -> std::result::Result<(), String> {
        for (i, &hook) in hooks.iter().enumerate() {
            let field = hook.field();
            if hooks[..i].contains(&hook) {
                return Err(format!("spec.hooks[{i}]: duplicate hook {field}"));
            }
            if explicit(hook) {
                return Err(format!("spec.hooks[{i}]: {field} also has an explicit spec.{field}"));
            }
        }
        Ok(())
    }
}

// A derived enum decoder also accepts {"teardown": null}. A stray YAML
// colon must never enable a lifecycle operation.
impl<'de> Deserialize<'de> for CommandHook {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Self::ALL
            .into_iter()
            .find(|hook| hook.field() == name)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown command hook {name:?}")))
    }
}

/// Runs commands from the environment's source commit.
///
/// The command starts from an empty environment plus `PATH`, a fresh `HOME`,
/// `NYL_INPUTS` with the resolved `values`, `NYL_OUTPUTS` for its outputs,
/// `NYL_UNIT`, `NYL_ENVIRONMENT`, `NYL_OPERATION`, and what `env` admits.
/// There is no sandbox beyond the working directory and that environment.
///
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(transform = nyl_core::resources::strict::deny_additional_properties)]
pub struct CommandSpec {
    /// Files, as local-path globs, whose content enters the execution key. Other files may be read but never trigger re-execution.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Values the command reads from `NYL_INPUTS`; references such as `$fromUnit` may appear at any depth.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub values: serde_json::Value,
    /// Argument vector of the reconcile step, executed without a shell. A relative first element is resolved against `workingDir`.
    pub command: Vec<String>,
    /// Operations that reuse `command` and dispatch on `NYL_OPERATION`. List each once and omit its separate argument vector.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<CommandHook>,
    /// Argument vector `nyl detect-drift` runs: exit 0 for clean, 2 for drift, anything else for an error.
    #[serde(rename = "detectDrift", default, skip_serializing_if = "Option::is_none")]
    pub detect_drift: Option<Vec<String>>,
    /// Argument vector `nyl attest` runs: it writes the results of the unit's own `attestations` to `NYL_ATTESTATIONS`. Requires an attestation without `from: external`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attest: Option<Vec<String>>,
    /// Argument vector removing the command's effects. Without it the kind cannot tear down and defaults to `deletionPolicy: Retain`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub teardown: Option<Vec<String>>,
    /// Argument vector whose stdout enters the execution key, such as tool versions. Runs during resolution without secrets; must be fast and deterministic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<Vec<String>>,
    /// Working directory under the local path rule, where `/` alone names the worktree root. Default the directory containing `nyl.toml`.
    #[serde(rename = "workingDir", default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// The author's claim that re-running with identical inputs is safe: failures become retryable and uncertain executions re-run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub idempotent: bool,
    #[serde(flatten)]
    pub common: CommonUnitFields,
    #[serde(flatten)]
    #[schemars(skip)]
    pub unknown_fields: DenyUnknownFields,
}

impl CommandSpec {
    fn explicit(&self, hook: CommandHook) -> Option<&[String]> {
        match hook {
            CommandHook::DetectDrift => self.detect_drift.as_deref(),
            CommandHook::Attest => self.attest.as_deref(),
            CommandHook::Teardown => self.teardown.as_deref(),
            CommandHook::Fingerprint => self.fingerprint.as_deref(),
        }
    }

    fn has_hook(&self, hook: CommandHook) -> bool {
        self.explicit(hook).is_some() || self.hooks.contains(&hook)
    }

    /// What the kind supports for this spec: declared outputs always,
    /// teardown only with a `teardown` step.
    pub fn support(&self) -> KindSupport {
        KindSupport {
            declared_outputs: true,
            teardown: self.has_hook(CommandHook::Teardown),
        }
    }

    pub fn validate(&self) -> Result<()> {
        validate_argv("spec.command", &self.command)?;
        CommandHook::check_list(&self.hooks, |hook| self.explicit(hook).is_some()).map_err(CoreError::config)?;
        for hook in CommandHook::ALL {
            if let Some(argv) = self.explicit(hook) {
                validate_argv(&format!("spec.{}", hook.field()), argv)?;
            }
        }
        for (index, pattern) in self.files.iter().enumerate() {
            let field = format!("spec.files[{index}]");
            nyl_core::local_path::validate_local_path(&field, pattern)?;
            glob::Pattern::new(pattern)
                .map_err(|error| CoreError::config(format!("Invalid {field} glob {pattern:?}: {error}")))?;
        }
        if let Some(directory) = &self.working_dir {
            if directory != "/" {
                nyl_core::local_path::validate_local_path("spec.workingDir", directory)?;
            }
        }
        if !(self.values.is_null() || self.values.is_object()) {
            return Err(CoreError::config("spec.values must be an object"));
        }
        if self.has_hook(CommandHook::Attest)
            && self
                .common
                .attestations
                .iter()
                .all(|attestation| attestation.from.is_some())
        {
            return Err(CoreError::config(
                "spec.attest needs an attestation it produces: declare one in spec.attestations without `from: external`",
            ));
        }
        self.common.validate(self.support())
    }
}

fn validate_argv(field: &str, argv: &[String]) -> Result<()> {
    match argv.first() {
        Some(program) if !program.is_empty() => Ok(()),
        _ => Err(CoreError::config(format!(
            "{field} must be a non-empty argument vector whose first element names the program"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nyl_core::orchestration::time::Duration;
    use nyl_core::resources::units::DeletionPolicy;
    use serde_json::json;
    fn command(spec: serde_json::Value) -> Result<CommandSpec> {
        let spec: CommandSpec = serde_json::from_value(spec)?;
        spec.validate()?;
        Ok(spec)
    }

    #[test]
    fn hooks_require_strings_even_for_unit_variants() {
        for hook in CommandHook::ALL {
            let name = serde_json::to_value(hook).unwrap();
            assert_eq!(serde_json::from_value::<CommandHook>(name).unwrap(), hook);
            assert!(serde_json::from_value::<CommandHook>(json!({(hook.field()): null})).is_err());
        }
    }

    #[test]
    fn typed_specs_validate_shared_hooks_before_driver_expansion() {
        let spec = command(json!({"command":["run"], "hooks":["teardown"]})).unwrap();
        assert_eq!(
            spec.common.effective_deletion_policy(spec.support()),
            DeletionPolicy::Teardown
        );
        command(json!({"command":["run"], "hooks":["teardown"], "deletionPolicy":"Teardown"})).unwrap();
        command(json!({"command":["run"], "hooks":["attest"], "attestations":[{"name":"ready"}]})).unwrap();
        for invalid in [
            json!({"command":["run"], "hooks":[{"teardown":null}]}),
            json!({"command":["run"], "hooks":["attest"]}),
            json!({"command":["run"], "hooks":["teardown","teardown"]}),
            json!({"command":["run"], "hooks":["fingerprint"], "fingerprint":["other"]}),
        ] {
            assert!(command(invalid.clone()).is_err(), "{invalid}");
        }
    }

    #[test]
    fn test_command_accepts_the_contract_example() {
        let spec = command(json!({
            "files": ["../scripts/seed/**"],
            "values": {"bucket": {"$fromUnit": {"unit": "storage", "output": "bucket"}}},
            "command": ["./run.sh"],
            "detectDrift": ["./drift.sh"],
            "attest": ["./smoke.sh"],
            "attestations": [{"name": "smoke"}],
            "teardown": ["./remove.sh"],
            "fingerprint": ["./tool-versions.sh"],
            "workingDir": "../scripts/seed",
            "env": {"passthrough": ["AWS_REGION", "AWS_PROFILE"], "secrets": {"DB_PASSWORD": "database-password"}},
            "idempotent": true,
            "outputs": {"seedVersion": {"type": "string"}},
            "timeout": "10m"
        }))
        .unwrap();
        assert_eq!(spec.common.timeout, Some(Duration::from_mins(10)));
        assert_eq!(
            spec.common.effective_deletion_policy(spec.support()),
            DeletionPolicy::Teardown
        );
    }

    #[test]
    fn test_command_without_teardown_retains_and_rejects_teardown_policy() {
        let spec = command(json!({"command": ["./run.sh"]})).unwrap();
        assert_eq!(
            spec.common.effective_deletion_policy(spec.support()),
            DeletionPolicy::Retain
        );
        let error = command(json!({"command": ["./run.sh"], "deletionPolicy": "Teardown"}))
            .unwrap_err()
            .to_string();
        assert!(error.contains("cannot tear down"), "{error}");
    }

    /// Catches an `attest` step that could never record anything: every
    /// attestation it may write must be declared, and external ones are
    /// supplied by others.
    #[test]
    fn test_command_attest_needs_an_attestation_it_produces() {
        let with = |attestations: serde_json::Value| {
            command(json!({"command": ["./run.sh"], "attest": ["./smoke.sh"], "attestations": attestations}))
        };
        assert!(with(json!([{"name": "smoke"}])).is_ok());
        for attestations in [json!([]), json!([{"name": "qa", "from": "external"}])] {
            let error = with(attestations).unwrap_err().to_string();
            assert!(
                error.contains("spec.attest needs an attestation it produces"),
                "{error}"
            );
        }
    }

    /// Catches a timeout so large that deadline arithmetic overflows.
    #[test]
    fn test_command_rejects_a_timeout_above_seven_days() {
        assert!(command(json!({"command": ["./run.sh"], "timeout": "7d"})).is_ok());
        let error = command(json!({"command": ["./run.sh"], "timeout": "100000000d"}))
            .unwrap_err()
            .to_string();
        assert!(error.contains("spec.timeout may be at most 7d"), "{error}");
    }

    #[test]
    fn test_command_rejects_unknown_fields_next_to_flattened_common_fields() {
        let error = command(json!({"command": ["./run.sh"], "dependOn": ["network"]}))
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown field `dependOn`"), "{error}");
    }
}
