//! `nyl state` and `nyl lease`: create, move, forget, and delete
//! environment state, and declare a lease holder gone.

use std::collections::BTreeSet;
use std::path::PathBuf;

use std::fmt::Write as _;

use clap::{Args, Subcommand, ValueEnum};
use nyl_core::orchestration::codes::{Code, Finding};
use nyl_core::orchestration::ids::{CommitId, EnvironmentName, UnitName};
use nyl_core::orchestration::ports::{SourceResolver, StateStore as _};
use nyl_core::orchestration::state::{Operation, StateLocation};
use nyl_core::orchestration::time::Duration;
use nyl_orchestration::report::{Outcome, StateOperationReport};
use nyl_orchestration::rules::local::Discard;
use nyl_orchestration::shell::run::{LifecycleOptions, RunMode, TeardownTarget};
use nyl_orchestration::shell::state::{self, Requested};
use nyl_orchestration::shell::Context;
use nyl_state::git::{CommitAuthor, Endpoint};

use crate::orchestration::instances::Removal;
use crate::orchestration::project::{parse_params, parse_source_ref, InstanceRequest};
use crate::orchestration::run::{CommandOutcome, Wiring};
use crate::orchestration::session::{placeholder_environment, pretty_json, write_finding, RunOptions, Session, Stop};
use nyl_render::gitops::discover_gitops_inventory;
use nyl_render::{NylError, Result};

/// Output format of state commands.
#[derive(Debug, Clone, Copy, Default, ValueEnum)]
pub enum Output {
    /// Human-readable lines.
    #[default]
    Text,
    /// The operation's versioned report.
    Json,
}

/// Options every state-writing command shares.
#[derive(Args, Debug)]
pub struct Common {
    /// Environment whose state to change.
    #[arg(short = 'e', long = "environment")]
    pub environment: String,

    /// Why, recorded as the transition commit's Nyl-Reason.
    #[arg(long)]
    pub reason: Option<String>,

    /// Wait up to this long for another run's lease, such as 10m.
    #[arg(long)]
    pub wait_lease: Option<Duration>,

    /// Author of state commits, as "Name <email>"; defaults to Git's user.name and user.email.
    #[arg(long)]
    pub author: Option<String>,

    /// Output format.
    #[arg(short = 'o', long = "output", value_enum, default_value_t)]
    pub output: Output,

    /// Project directory or a path beneath it.
    #[arg(default_value = ".")]
    pub path: PathBuf,
}

/// The options of `nyl state move`: [`Common`], where `-e` names the
/// environment unless `--template` moves every instance of a template.
#[derive(Args, Debug)]
pub struct MoveCommon {
    /// Environment whose state to move.
    #[arg(
        short = 'e',
        long = "environment",
        required_unless_present = "template",
        conflicts_with = "template"
    )]
    pub environment: Option<String>,

    /// Why, recorded as the transition commit's Nyl-Reason.
    #[arg(long)]
    pub reason: Option<String>,

    /// Wait up to this long for another run's lease, such as 10m.
    #[arg(long)]
    pub wait_lease: Option<Duration>,

    /// Author of state commits, as "Name <email>"; defaults to Git's user.name and user.email.
    #[arg(long)]
    pub author: Option<String>,

    /// Output format.
    #[arg(short = 'o', long = "output", value_enum, default_value_t)]
    pub output: Output,

    /// Project directory or a path beneath it.
    #[arg(default_value = ".")]
    pub path: PathBuf,
}

impl MoveCommon {
    /// The shared options, naming `fallback` when `-e` is not given.
    fn to_common(&self, fallback: &str) -> Common {
        Common {
            environment: self.environment.clone().unwrap_or_else(|| fallback.to_owned()),
            reason: self.reason.clone(),
            wait_lease: self.wait_lease,
            author: self.author.clone(),
            output: self.output,
            path: self.path.clone(),
        }
    }
}

/// Manage an environment's orchestration state.
#[derive(Args, Debug)]
pub struct StateArgs {
    #[command(subcommand)]
    pub command: StateCommand,
}

#[derive(Subcommand, Debug)]
pub enum StateCommand {
    /// Create state at the configured location, initializing a missing local repository as bare.
    Init {
        #[command(flatten)]
        common: Common,
        /// Start over deliberately: every unit becomes a new incarnation and executes again.
        #[arg(long)]
        fresh: bool,
        /// Create or update the environment as an instance of this EnvironmentTemplate.
        #[arg(long)]
        template: Option<String>,
        /// A parameter of the instance, `name=value` with the value parsed as
        /// YAML (repeatable); needs --template.
        #[arg(long = "param")]
        params: Vec<String>,
        /// With --template, record this full ref name of `origin`
        /// (`refs/pull/123/head`) next to the instance's source commit, for a
        /// host that will not serve a commit by its id: a later run that lacks
        /// the commit fetches the ref by name and looks for the recorded commit
        /// in it. Only a hint, checked by syntax; a run without it keeps the
        /// recorded one.
        #[arg(long, requires = "template")]
        source_ref: Option<String>,
        /// With --template, when the template is at maxInstances, remove
        /// expired instances first (oldest expiry first, only as many as
        /// needed), then create the instance.
        #[arg(long, requires = "template")]
        make_room: bool,
        /// With --make-room, authorize the teardown of expired instances
        /// without the template's allowTeardown.
        #[arg(long, requires = "make_room")]
        allow_teardown: bool,
        /// With --make-room, proceed with teardowns whose readiness
        /// requirements are unmet, recording what may remain.
        #[arg(long, requires = "make_room")]
        allow_incomplete: bool,
    },
    /// Move state from its old location to the configured one. The options
    /// name the old location; each defaults to the configured value.
    Move {
        #[command(flatten)]
        common: MoveCommon,
        /// Move the state of every instance of this EnvironmentTemplate, found
        /// by listing the old location, instead of one environment; with
        /// --from-template, record them as instances of this template.
        #[arg(long)]
        template: Option<String>,
        /// With --template, the name the instances' template had; defaults to --template.
        #[arg(long, requires = "template")]
        from_template: Option<String>,
        /// Repository the state is in: a URL, a GitRepository name, or `local` for this clone's branches.
        #[arg(long)]
        from: Option<String>,
        /// Desired ref the state is on.
        #[arg(long)]
        desired_ref: Option<String>,
        /// Observed ref the state is on.
        #[arg(long)]
        observed_ref: Option<String>,
        /// Directory of the state within its refs.
        #[arg(long = "state-path")]
        state_path: Option<String>,
        /// Coordination ref prefix the leases and runs are under.
        #[arg(long)]
        coordination_refs: Option<String>,
    },
    /// Drop a retained tombstone or a pending-teardown unit without touching its resources.
    Forget {
        #[command(flatten)]
        common: Common,
        /// The unit to forget.
        #[arg(long)]
        unit: String,
    },
    /// Discard accepted local receipts and follow the configured remote state.
    Reset {
        #[command(flatten)]
        common: Common,
        /// Reset local state (required: reset never changes remote state).
        #[arg(long, required = true)]
        local: bool,
        /// Forget the local receipts of these units, which the remote does not reflect (repeatable, or comma-separated).
        #[arg(long, value_delimiter = ',', conflicts_with = "discard_all")]
        discard: Vec<String>,
        /// Forget every local receipt the remote does not reflect.
        #[arg(long)]
        discard_all: bool,
    },
    /// Remove the environment's state once no unit has an incarnation left;
    /// with --teardown, tear every unit down first.
    Delete {
        #[command(flatten)]
        approval: crate::orchestration::approval::ApprovalArgs,
        #[command(flatten)]
        common: Common,
        /// Run `nyl teardown --all` first and continue to the deletion in the same command.
        #[arg(long)]
        teardown: bool,
        /// With --teardown, tear down units that retained tombstones still cite.
        #[arg(long, requires = "teardown")]
        allow_dependents: bool,
        /// With --teardown, proceed despite unmet readiness requirements or
        /// unconfirmed removals, recording what may remain.
        #[arg(long, requires = "teardown")]
        allow_incomplete: bool,
        /// With --teardown, take the units' source files from this revision
        /// when the recorded source commit cannot be fetched.
        #[arg(long, requires = "teardown")]
        source: Option<String>,
    },
    /// Restore historical state content with forward commits.
    Restore {
        #[command(flatten)]
        common: Common,
        /// The state commit whose content to restore.
        #[arg(long)]
        to: String,
    },
}

/// Manage an environment's run lease.
#[derive(Args, Debug)]
pub struct LeaseArgs {
    #[command(subcommand)]
    pub command: LeaseCommand,
}

#[derive(Subcommand, Debug)]
pub enum LeaseCommand {
    /// Declare the lease holder gone, so the next run takes over at once.
    Break {
        #[command(flatten)]
        common: Common,
        /// Break the lease in the local state repository without contacting the remote.
        #[arg(long)]
        local: bool,
    },
}

/// Run a `nyl state` command in-process with `wiring`.
pub fn run_state(args: &StateArgs, wiring: &Wiring<'_>) -> Result<CommandOutcome> {
    match &args.command {
        StateCommand::Init {
            common,
            fresh,
            template,
            params,
            source_ref,
            make_room,
            allow_teardown,
            allow_incomplete,
        } => run_init(
            common,
            wiring,
            *fresh,
            template.as_ref(),
            (params, source_ref.as_deref()),
            (*make_room, *allow_teardown, *allow_incomplete),
        ),
        StateCommand::Forget { common, unit } => {
            let unit = UnitName::new(unit).map_err(|error| NylError::config(error.to_string()))?;
            let requested = requested(common, wiring);
            run(common, wiring, Operation::StateForget.as_str(), None, false, |ctx| {
                state::forget(ctx.context, &ctx.environment, ctx.location, &unit, &requested)
            })
        }
        StateCommand::Reset {
            common,
            local: _,
            discard,
            discard_all,
        } => {
            let discard = discard_option(discard, *discard_all)?;
            run(common, wiring, "state-reset", None, false, |ctx| {
                state::reset(ctx.context, &ctx.environment, ctx.location, discard.as_ref())
            })
        }
        StateCommand::Delete {
            approval,
            common,
            teardown,
            allow_dependents,
            allow_incomplete,
            source,
        } => run_delete(
            common,
            wiring,
            *teardown,
            (*allow_dependents, *allow_incomplete),
            source.as_deref(),
            approval,
        ),
        StateCommand::Restore { common, to } => {
            let to = CommitId::new(to.trim().to_ascii_lowercase()).map_err(|error| {
                NylError::config(format!(
                    "--to {to:?} is not a full commit ID, as `git log` of the state ref prints it: {error}"
                ))
            })?;
            let requested = requested(common, wiring);
            run(common, wiring, Operation::StateRestore.as_str(), None, false, |ctx| {
                state::restore(ctx.context, &ctx.environment, ctx.location, &to, &requested)
            })
        }
        StateCommand::Move {
            common,
            template,
            from_template,
            from,
            desired_ref,
            observed_ref,
            state_path,
            coordination_refs,
        } => {
            let old = [
                desired_ref.as_ref(),
                observed_ref.as_ref(),
                state_path.as_ref(),
                coordination_refs.as_ref(),
            ];
            match template {
                Some(template) => run_move_template(
                    &common.to_common(template),
                    wiring,
                    template,
                    from_template.as_deref().unwrap_or(template),
                    from.as_ref(),
                    old,
                ),
                None => run_move(&common.to_common(""), wiring, from.as_ref(), old),
            }
        }
    }
}

/// `nyl state init`, for a declared environment or, with `--template`, an instance.
#[allow(clippy::too_many_lines)] // The instance path: admission, keep ref, record, then the readiness preview.
fn run_init(
    common: &Common,
    wiring: &Wiring<'_>,
    fresh: bool,
    template: Option<&String>,
    (params, source_ref): (&[String], Option<&str>),
    (make_room, allow_teardown, allow_incomplete): (bool, bool, bool),
) -> Result<CommandOutcome> {
    let requested = requested(common, wiring);
    let request = InstanceRequest {
        template: template.cloned(),
        params: match parse_params(params) {
            Ok(params) => params,
            Err(finding) => {
                return Ok(render(
                    &StateOperationReport::new(placeholder_environment(&common.environment), "state-init")
                        .refused(finding),
                    common.output,
                ))
            }
        },
        source_ref: match parse_source_ref(source_ref) {
            Ok(source_ref) => source_ref,
            Err(finding) => {
                return Ok(render(
                    &StateOperationReport::new(placeholder_environment(&common.environment), "state-init")
                        .refused(finding),
                    common.output,
                ))
            }
        },
        offline: false,
    };
    let removal = Removal {
        path: &common.path,
        offline: false,
        allow_teardown,
        allow_dependents: false,
        allow_incomplete,
        fail_fast: false,
        approval: None,
        reason: common.reason.as_deref(),
        wait: common.wait_lease,
        author: common.author.as_deref(),
        source: None,
    };
    run_with_instance(
        common,
        wiring,
        Operation::StateInit.as_str(),
        None,
        false,
        &request,
        |ctx| match (&ctx.session.resolved.instance, template) {
            (Some(instance), Some(_)) => {
                let refused = |finding: Finding| {
                    StateOperationReport::new(ctx.environment.clone(), "state-init").refused(finding)
                };
                let source_commit = match ctx.session.entry_commit() {
                    Ok(commit) => commit,
                    Err(finding) => return refused(finding),
                };
                let write = InstanceWrite {
                    reason: common.reason.as_deref(),
                    wait: common.wait_lease,
                    local: false,
                    restart: if fresh {
                        state::Restart::Always
                    } else {
                        state::Restart::Never
                    },
                    make_room,
                    removal: &removal,
                };
                let evicted = match prepare_instance_write(ctx.session, wiring, &write) {
                    Ok(evicted) => evicted,
                    Err(Stop::Finding(finding)) => return refused(finding),
                    Err(Stop::Error(error)) => {
                        return refused(Finding::new(
                            Code::StateUnavailable,
                            error.to_string(),
                            "check the project and access to its state",
                        ))
                    }
                };
                let sources = match ctx.session.sources() {
                    Ok(sources) => sources,
                    Err(error) => {
                        return refused(Finding::new(
                            Code::SourceUnavailable,
                            error.to_string(),
                            "check the project's Git configuration",
                        ))
                    }
                };
                let mut report = state::init_instance(
                    ctx.context,
                    &ctx.environment,
                    ctx.location,
                    &state::InstanceInit {
                        template: &instance.template,
                        params: &instance.params,
                        source_commit: &source_commit,
                        source_ref: instance.source_ref.as_deref(),
                        ttl: instance.terms.ttl,
                        keep: ctx.session.keeps_source().then_some(&sources as &dyn SourceResolver),
                    },
                    if fresh {
                        state::Restart::Always
                    } else {
                        state::Restart::Never
                    },
                    &requested,
                );
                if !evicted.is_empty() {
                    report.details.insert(
                        "evicted".to_owned(),
                        serde_json::json!(evicted.iter().map(ToString::to_string).collect::<Vec<_>>()),
                    );
                }
                if report.outcome != Outcome::Refused {
                    // Every instance is torn down some day: say now what its units
                    // would leave behind or wait for.
                    report.warnings.extend(readiness_preview(ctx, wiring));
                }
                report
            }
            _ => state::init(ctx.context, &ctx.environment, ctx.location, fresh, &requested),
        },
    )
}

/// The teardown requirements the new instance's units do not meet, as
/// warnings of `state init --template`; what could not be checked is a
/// warning too.
fn readiness_preview(ctx: &OperationContext<'_>, wiring: &Wiring<'_>) -> Vec<Finding> {
    let request = ctx.session.request(&RunOptions {
        units: &[],
        concurrency: nyl_orchestration::shell::run::DEFAULT_CONCURRENCY,
        source: None,
        wait: None,
        local: None,
        cancellation: wiring.cancellation.clone(),
        mode: RunMode::Reconcile,
        lifecycle: LifecycleOptions::default(),
        reapply: false,
        detect_drift: false,
        fail_fast: false,
        reason: None,
    });
    let request = match request {
        Ok(request) => request,
        Err(finding) => return vec![finding],
    };
    match ctx.session.run_with(
        wiring,
        ctx.context.store,
        None,
        &request,
        nyl_orchestration::shell::run::teardown_readiness_preview,
    ) {
        Ok(Ok(findings) | Err(findings)) => findings,
        Err(Stop::Finding(finding)) => vec![finding],
        Err(Stop::Error(error)) => vec![Finding::new(
            Code::SourceUnavailable,
            format!("the teardown readiness of the instance's units could not be checked: {error}"),
            "check the project, then run `nyl plan` for the instance",
        )],
    }
}

/// The old repository of a move named by `--from` and, unless it is this
/// clone's branches, how to reach it.
fn resolve_from(
    inventory: &nyl_render::gitops::GitOpsInventory,
    from: Option<&String>,
) -> Result<Option<(String, Option<Endpoint>)>> {
    from.map(|from| -> Result<_> {
        Ok(match from.as_str() {
            StateLocation::LOCAL_REPOSITORY => (from.clone(), None),
            name if !name.contains(':') && !name.contains('/') => {
                let (repository, _) = inventory.resolve_git_repository(
                    Some(&nyl_core::resources::LocalReference { name: name.to_owned() }),
                    None,
                )?;
                (
                    repository.repo_url.clone(),
                    Some(Endpoint {
                        read: repository.repo_url,
                        write: repository.publish_url,
                    }),
                )
            }
            url => (
                nyl_render::util::credential_free_url(url),
                Some(Endpoint {
                    read: url.to_owned(),
                    write: None,
                }),
            ),
        })
    })
    .transpose()
}

/// `nyl state move`: `old` holds `--desired-ref`, `--observed-ref`,
/// `--state-path`, and `--coordination-refs`.
fn run_move(
    common: &Common,
    wiring: &Wiring<'_>,
    from: Option<&String>,
    [desired_ref, observed_ref, state_path, coordination_refs]: [Option<&String>; 4],
) -> Result<CommandOutcome> {
    let inventory = discover_gitops_inventory(&common.path, None, crate::resource_catalogue())?;
    let from = resolve_from(&inventory, from)?;
    let extra = from
        .as_ref()
        .and_then(|(identity, endpoint)| endpoint.clone().map(|endpoint| (identity.clone(), endpoint)));
    let requested = requested(common, wiring);
    run(common, wiring, Operation::StateMove.as_str(), extra, false, |ctx| {
        let location = ctx.location;
        let mut old = location.clone();
        if let Some((repository, _)) = &from {
            old.repository.clone_from(repository);
        }
        if let Some(desired) = desired_ref {
            old.desired_ref.clone_from(desired);
        }
        if let Some(observed) = observed_ref {
            old.observed_ref.clone_from(observed);
        }
        if let Some(path) = state_path {
            path.trim_matches('/').clone_into(&mut old.path);
        }
        if let Some(prefix) = coordination_refs {
            old.coordination_ref_prefix.clone_from(prefix);
        }
        state::relocate(ctx.context, &ctx.environment, location, &old, &requested)
    })
}

/// How an instance's state path ends when one directory of a ref holds each
/// instance: the old location of `state move --template` names it the same way.
const NAME_PLACEHOLDER: &str = "{{ environment.name }}";

/// `nyl state move --template <template> [--from-template <old>] [old location options]`:
/// move the state of every instance of a template, found by listing the old
/// location, to the template's configured location, one `state move` each,
/// and record them as instances of `template` when its name changed. The old
/// `--state-path` ends in `{{ environment.name }}` like the template's.
///
/// Contract: [Instances](../../../../../design/orchestration-core.md#instances).
#[allow(clippy::too_many_lines)] // One move of many: resolve, list the old location, move each, rename each.
fn run_move_template(
    common: &Common,
    wiring: &Wiring<'_>,
    template: &str,
    from_template: &str,
    from: Option<&String>,
    [desired_ref, observed_ref, state_path, coordination_refs]: [Option<&String>; 4],
) -> Result<CommandOutcome> {
    let operation = Operation::StateMove.as_str();
    let refused = |finding: Finding| {
        let report = StateOperationReport::new(placeholder_environment(template), operation).refused(finding);
        render(&report, common.output)
    };
    let inventory = discover_gitops_inventory(&common.path, None, crate::resource_catalogue())?;
    let Some(declaration) = nyl_render::gitops::instances::find_template(&inventory, template) else {
        return Ok(refused(Finding::new(
            Code::InstanceTemplateUnknown,
            format!("the project declares no EnvironmentTemplate {template:?}"),
            "list the templates with `nyl get environment-templates`",
        )));
    };
    let listed = match crate::orchestration::project::listing_location(&inventory, declaration) {
        Ok(listed) => listed,
        Err(finding) => return Ok(refused(finding)),
    };
    let Some((located, new_parent)) = listed else {
        return Ok(refused(Finding::new(
            Code::InstanceNotListable,
            format!(
                "the instances of EnvironmentTemplate {template} cannot be moved together: its state location depends on the instance name"
            ),
            "end spec.state.path with `{{ environment.name }}` and keep the repository and refs independent of the name, or move each instance with `nyl state move -e <instance>`",
        )));
    };
    let relocating = from.is_some()
        || [desired_ref, observed_ref, state_path, coordination_refs]
            .iter()
            .any(Option::is_some);
    if !relocating && template == from_template {
        return Ok(refused(Finding::new(
            Code::StateLocationMismatch,
            format!("the instances of EnvironmentTemplate {template} are already at its configured location"),
            "pass the old location's options (--from, --desired-ref, --observed-ref, --state-path, --coordination-refs), or --from-template for a renamed template",
        )));
    }
    let identity = match wiring.commit_identity(&located.git_dir, common.author.as_deref()) {
        Ok(identity) => identity,
        Err(finding) => return Ok(refused(finding)),
    };
    let author = Some(CommitAuthor {
        identity: identity.clone(),
        clock: wiring.clock.clone(),
    });
    let mut store = crate::orchestration::project::open_store(&inventory, &located, author)?;
    let from = resolve_from(&inventory, from)?;
    if let Some((repository, Some(endpoint))) = &from {
        if *repository != located.location.repository {
            store = crate::orchestration::project::configure_repository(
                &inventory,
                &located.git_dir,
                store,
                repository,
                endpoint.clone(),
            )?;
        }
    }
    let context = Context {
        store: &store,
        clock: wiring.clock.as_ref(),
        ids: wiring.ids,
        faults: wiring.faults,
        runner: wiring.runner.clone(),
        requested_by: crate::orchestration::project::requested_by(&located.git_dir, &wiring.runner),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        settings: nyl_orchestration::shell::Settings::default(),
    };
    let requested = requested(common, wiring);
    let mut reports = Vec::new();
    if relocating {
        // The old directory of the instances: the configured one with the old options laid over it.
        let mut old = new_parent.clone();
        if let Some((repository, _)) = &from {
            old.repository.clone_from(repository);
        }
        if let Some(desired) = desired_ref {
            old.desired_ref.clone_from(desired);
        }
        if let Some(observed) = observed_ref {
            old.observed_ref.clone_from(observed);
        }
        if let Some(prefix) = coordination_refs {
            old.coordination_ref_prefix.clone_from(prefix);
        }
        if let Some(path) = state_path {
            let Some(parent) = path.trim().strip_suffix(NAME_PLACEHOLDER) else {
                return Ok(refused(Finding::new(
                    Code::StateLocationMismatch,
                    format!("--state-path {path:?} does not end in {NAME_PLACEHOLDER}, so it names no directory per instance"),
                    "name the old directory of the instances like the template's spec.state.path, such as `previews/{{ environment.name }}`",
                )));
            };
            parent.trim_matches('/').clone_into(&mut old.path);
        }
        let listed = match store.list_records(&old) {
            Ok(records) => records,
            Err(error) => {
                return Ok(refused(Finding::new(
                    Code::StateUnavailable,
                    format!(
                        "cannot list the instances at {}: {error}",
                        nyl_orchestration::rules::state_location::describe(&old)
                    ),
                    "check access to the old state repository",
                )))
            }
        };
        for record in listed
            .into_iter()
            .filter(|record| record.template.as_deref() == Some(from_template) && record.deleted().is_none())
        {
            let name = record.environment.clone();
            let to = match crate::orchestration::project::instance_location(&inventory, &name, template) {
                Ok(to) => to,
                Err(finding) => {
                    reports.push(StateOperationReport::new(name, operation).refused(finding));
                    continue;
                }
            };
            let mut from_location = old.clone();
            from_location.path = if old.path.is_empty() {
                name.to_string()
            } else {
                format!("{}/{name}", old.path)
            };
            reports.push(state::relocate(&context, &name, &to, &from_location, &requested));
        }
        if reports.is_empty() {
            return Ok(refused(Finding::new(
                Code::StateMissing,
                format!(
                    "no instance of EnvironmentTemplate {from_template} has state at {}",
                    nyl_orchestration::rules::state_location::describe(&old)
                ),
                "name the location the instances' state is at with --from and the ref options",
            )));
        }
    }
    if from_template != template {
        // The instances now at the configured location are the template's.
        let listed = match store.list_records(&new_parent) {
            Ok(records) => records,
            Err(error) => {
                return Ok(refused(Finding::new(
                    Code::StateUnavailable,
                    format!("cannot list the instances at the configured location: {error}"),
                    "check access to the state repository",
                )))
            }
        };
        let mut renamed = false;
        for record in listed
            .into_iter()
            .filter(|record| record.template.as_deref() == Some(from_template) && record.deleted().is_none())
        {
            let name = record.environment.clone();
            match crate::orchestration::project::instance_location(&inventory, &name, template) {
                Ok(location) => {
                    renamed = true;
                    reports.push(state::retemplate(&context, &name, &location, template, &requested));
                }
                Err(finding) => reports.push(StateOperationReport::new(name, operation).refused(finding)),
            }
        }
        if !renamed && reports.is_empty() {
            return Ok(refused(Finding::new(
                Code::StateMissing,
                format!("no instance of EnvironmentTemplate {from_template} has state at the configured location of {template}"),
                "name the location the instances' state is at with --from and the ref options",
            )));
        }
    }
    Ok(combine(template, &reports, common.output))
}

/// The outcome of a command that did one state operation per instance:
/// each report in the text form, or all of them under `instances` in JSON.
/// The exit is the highest of theirs.
fn combine(template: &str, reports: &[StateOperationReport], output: Output) -> CommandOutcome {
    let rendered = reports.iter().map(|report| render(report, output)).collect::<Vec<_>>();
    let exit = rendered.iter().map(|outcome| outcome.exit).max().unwrap_or(0);
    let report = serde_json::json!({
        "apiVersion": "gitops.nyl/v1",
        "kind": "StateMoveReport",
        "template": template,
        "instances": rendered.iter().map(|outcome| outcome.report.clone()).collect::<Vec<_>>(),
    });
    let stdout = match output {
        Output::Json => pretty_json(&report),
        Output::Text => rendered.iter().map(|outcome| outcome.stdout.as_str()).collect(),
    };
    CommandOutcome {
        exit,
        report,
        stdout,
        stderr: rendered.iter().map(|outcome| outcome.stderr.as_str()).collect(),
    }
}

/// Run a `nyl lease` command in-process with `wiring`.
pub fn run_lease(args: &LeaseArgs, wiring: &Wiring<'_>) -> Result<CommandOutcome> {
    match &args.command {
        LeaseCommand::Break { common, local } => run(common, wiring, "lease-break", None, *local, |ctx| {
            state::break_lease(ctx.context, &ctx.environment, ctx.location, common.reason.clone())
        }),
    }
}

/// `--discard <unit>…` or `--discard-all` of `state reset`; `None` for neither.
fn discard_option(units: &[String], all: bool) -> Result<Option<Discard>> {
    if all {
        return Ok(Some(Discard::All));
    }
    if units.is_empty() {
        return Ok(None);
    }
    let units = units
        .iter()
        .map(|unit| UnitName::new(unit).map_err(|error| NylError::config(error.to_string())))
        .collect::<Result<BTreeSet<_>>>()?;
    Ok(Some(Discard::Units(units)))
}

/// The request of a state operation: SIGINT or SIGTERM stops its
/// `--wait-lease` ("Runs and leases" item 7); once it holds the lease it
/// finishes its single commit.
pub(crate) fn requested(common: &Common, wiring: &Wiring<'_>) -> Requested {
    Requested {
        reason: common.reason.clone(),
        wait: common.wait_lease,
        cancellation: wiring.cancellation.clone(),
    }
}

/// What one state operation runs against.
pub(crate) struct OperationContext<'a> {
    pub(crate) session: &'a Session,
    pub(crate) context: &'a Context<'a>,
    pub(crate) environment: EnvironmentName,
    pub(crate) location: &'a StateLocation,
}

/// Resolve the environment and the commit identity, run one state
/// operation, and render its report. Findings before the operation, such as
/// an unknown environment or a missing identity, are refusals in the same
/// report. `nyl recover` shares it.
pub(crate) fn run(
    common: &Common,
    wiring: &Wiring<'_>,
    operation_name: &'static str,
    extra_endpoint: Option<(String, Endpoint)>,
    offline: bool,
    operation: impl FnOnce(&OperationContext<'_>) -> StateOperationReport,
) -> Result<CommandOutcome> {
    run_with_instance(
        common,
        wiring,
        operation_name,
        extra_endpoint,
        offline,
        &InstanceRequest::default(),
        operation,
    )
}

/// [`run`] for a command that may create or update an instance of an EnvironmentTemplate.
#[allow(clippy::too_many_arguments)] // The shared state command wiring, with the instance request.
pub(crate) fn run_with_instance(
    common: &Common,
    wiring: &Wiring<'_>,
    operation_name: &'static str,
    extra_endpoint: Option<(String, Endpoint)>,
    offline: bool,
    instance: &InstanceRequest,
    operation: impl FnOnce(&OperationContext<'_>) -> StateOperationReport,
) -> Result<CommandOutcome> {
    let refused = |finding: Finding| {
        let environment = placeholder_environment(&common.environment);
        render(
            &StateOperationReport::new(environment, operation_name).refused(finding),
            common.output,
        )
    };
    let session = match Session::open_with(
        &common.path,
        &common.environment,
        &InstanceRequest {
            offline,
            ..instance.clone()
        },
    ) {
        Ok(session) => session,
        Err(Stop::Finding(finding)) => return Ok(refused(finding)),
        Err(Stop::Error(error)) => return Err(error),
    };
    let resolved = &session.resolved;
    let identity = match wiring.commit_identity(&resolved.git_dir, common.author.as_deref()) {
        Ok(identity) => identity,
        Err(finding) => return Ok(refused(finding)),
    };
    let author = Some(CommitAuthor {
        identity: identity.clone(),
        clock: wiring.clock.clone(),
    });
    let mut store = if offline {
        session.offline_store(author)?
    } else {
        session.store(author)?
    };
    if operation_name == "state-reset" {
        let path = store.repository_path(&resolved.location);
        store = store.with_local_view(path).allow_pending();
    }
    if operation_name == "state-init" {
        let path = store.repository_path(&resolved.location);
        let direct = resolved.endpoint.as_ref().is_some_and(|endpoint| {
            endpoint.read.starts_with("file://")
                || std::path::Path::new(&endpoint.read).is_absolute()
                || std::path::Path::new(&endpoint.read).starts_with(".")
        });
        if direct && !path.exists() {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            git2::Repository::init_bare(&path).map_err(|error| {
                NylError::config(format!(
                    "cannot initialize state repository {}: {error}",
                    path.display()
                ))
            })?;
        }
    }
    if let Some((repository, endpoint)) = extra_endpoint {
        // The configured location keeps the endpoint the project resolved for it.
        if repository != resolved.location.repository {
            store = crate::orchestration::project::configure_repository(
                &session.inventory,
                &resolved.git_dir,
                store,
                &repository,
                endpoint,
            )?;
        }
    }
    let context = session.context(&store, wiring, Some(identity.to_string()));
    let mut report = operation(&OperationContext {
        session: &session,
        context: &context,
        environment: resolved.name.clone(),
        location: &resolved.location,
    });
    if operation_name == "state-init" {
        report.details.insert(
            "stateRepository".to_owned(),
            serde_json::json!(resolved.location.repository),
        );
        report.details.insert(
            "stateLocalPath".to_owned(),
            serde_json::json!(store.repository_path(&resolved.location).display().to_string()),
        );
    }
    let mut warnings = resolved.warnings.clone();
    warnings.append(&mut report.warnings);
    report.warnings = warnings;
    Ok(render(&report, common.output))
}

/// How a command that creates or updates an instance writes its record.
pub(crate) struct InstanceWrite<'a> {
    pub(crate) reason: Option<&'a str>,
    pub(crate) wait: Option<Duration>,
    /// `--local`: write to the clone's state branches without the remote.
    pub(crate) local: bool,
    /// Whether a deleted instance starts over, decided under the lease.
    pub(crate) restart: state::Restart,
    /// `--make-room`: at `maxInstances`, remove expired instances first.
    pub(crate) make_room: bool,
    /// How the removal of an expired instance, for `--make-room`, is authorized.
    pub(crate) removal: &'a Removal<'a>,
}

/// What precedes the write of a new or updated instance's record: its
/// admission under `maxInstances` (a new instance only, with the removal of
/// expired ones for `--make-room`). Returns the instances removed to make
/// room. The keep ref of the source commit is moved by the write itself
/// ([`state::InstanceInit::keep`]), past every refusal and before the commit.
///
/// Contract: [Expiry](../../../../../design/orchestration-core.md#expiry) and
/// [Instances](../../../../../design/orchestration-core.md#instances).
pub(crate) fn prepare_instance_write(
    session: &Session,
    wiring: &Wiring<'_>,
    write: &InstanceWrite<'_>,
) -> std::result::Result<Vec<EnvironmentName>, Stop> {
    let instance = session
        .resolved
        .instance
        .as_ref()
        .expect("--template resolved an instance");
    // A deleted instance starts over, with `--fresh` or as the pull request job
    // does, and is then a new one.
    let new = instance
        .record
        .as_ref()
        .is_none_or(|record| write.restart != state::Restart::Never && record.deleted().is_some());
    if new {
        crate::orchestration::instances::admit(session, wiring, write.make_room, write.removal)
    } else {
        Ok(Vec::new())
    }
}

/// Create or update the instance a session resolved from `--template`, the
/// way `nyl state init --template` does: the first step of
/// `nyl reconcile --template`. A refusal stops the command with its finding.
/// Returns the report of the write and the instances removed to make room.
pub(crate) fn create_or_update_instance(
    session: &Session,
    wiring: &Wiring<'_>,
    identity: &nyl_core::orchestration::ports::CommitIdentity,
    write: &InstanceWrite<'_>,
) -> std::result::Result<(StateOperationReport, Vec<EnvironmentName>), Stop> {
    let instance = session
        .resolved
        .instance
        .as_ref()
        .expect("--template resolved an instance");
    let evicted = prepare_instance_write(session, wiring, write)?;
    let author = Some(CommitAuthor {
        identity: identity.clone(),
        clock: wiring.clock.clone(),
    });
    let store = if write.local {
        session.offline_store(author)?
    } else {
        session.store(author)?
    };
    let context = session.context(&store, wiring, Some(identity.to_string()));
    let source_commit = session.entry_commit()?;
    let requested = Requested {
        reason: write.reason.map(str::to_owned),
        wait: write.wait,
        cancellation: wiring.cancellation.clone(),
    };
    let sources = session.sources()?;
    let report = state::init_instance(
        &context,
        &session.resolved.name,
        &session.resolved.location,
        &state::InstanceInit {
            template: &instance.template,
            params: &instance.params,
            source_commit: &source_commit,
            source_ref: instance.source_ref.as_deref(),
            ttl: instance.terms.ttl,
            keep: session.keeps_source().then_some(&sources as &dyn SourceResolver),
        },
        write.restart,
        &requested,
    );
    if let Some(finding) = report.errors.first() {
        return Err(Stop::Finding(finding.clone()));
    }
    Ok((report, evicted))
}

/// `nyl state delete [--teardown]`: on the run path, through
/// [`Session::run_with`], since `--teardown` runs `teardown --all` first.
fn run_delete(
    common: &Common,
    wiring: &Wiring<'_>,
    teardown: bool,
    (allow_dependents, allow_incomplete): (bool, bool),
    source: Option<&str>,
    approval: &crate::orchestration::approval::ApprovalArgs,
) -> Result<CommandOutcome> {
    // `teardown --all` holds what stays in the ownership set.
    let lifecycle = LifecycleOptions {
        allow_dependents,
        allow_incomplete,
        ..LifecycleOptions::default()
    };
    run_lifecycle(
        common,
        wiring,
        Operation::StateDelete.as_str(),
        RunMode::Teardown {
            target: TeardownTarget::All,
        },
        lifecycle,
        false,
        source,
        Some(approval),
        |context, request| nyl_orchestration::shell::teardown::state_delete(context, request, teardown),
    )
}

/// Run a state operation that needs source access and the shared run context.
#[allow(clippy::too_many_arguments)] // Shared state command wiring, with optional invocation approvals.
pub(crate) fn run_lifecycle(
    common: &Common,
    wiring: &Wiring<'_>,
    operation_name: &'static str,
    mode: RunMode,
    lifecycle: LifecycleOptions,
    offline: bool,
    source: Option<&str>,
    approval: Option<&crate::orchestration::approval::ApprovalArgs>,
    operation: impl FnOnce(
        &nyl_orchestration::shell::run::RunContext<'_>,
        &nyl_orchestration::shell::run::RunRequest,
    ) -> StateOperationReport,
) -> Result<CommandOutcome> {
    let refused = |finding: Finding| {
        let environment = placeholder_environment(&common.environment);
        render(
            &StateOperationReport::new(environment, operation_name).refused(finding),
            common.output,
        )
    };
    let session = match Session::open_offline(&common.path, &common.environment, offline) {
        Ok(session) => session,
        Err(Stop::Finding(finding)) => return Ok(refused(finding)),
        Err(Stop::Error(error)) => return Err(error),
    };
    let identity = match wiring.commit_identity(&session.resolved.git_dir, common.author.as_deref()) {
        Ok(identity) => identity,
        Err(finding) => return Ok(refused(finding)),
    };
    let mut request = match session.request(&RunOptions {
        units: &[],
        concurrency: nyl_orchestration::shell::run::DEFAULT_CONCURRENCY,
        source,
        wait: common.wait_lease,
        local: None,
        cancellation: wiring.cancellation.clone(),
        mode,
        lifecycle,
        reapply: false,
        detect_drift: false,
        fail_fast: false,
        reason: common.reason.as_deref(),
    }) {
        Ok(request) => request,
        Err(finding) => return Ok(refused(finding)),
    };
    if let Some(approval) = approval {
        request.approvals = match approval.resolve(&session, wiring, &identity, None) {
            Ok(approvals) => approvals,
            Err(finding) => return Ok(refused(finding)),
        };
    }
    let author = Some(CommitAuthor {
        identity: identity.clone(),
        clock: wiring.clock.clone(),
    });
    let store = if offline {
        session.offline_store(author)?
    } else {
        session.store(author)?
    };
    let mut report = match session.run_with(wiring, &store, Some(&identity), &request, operation) {
        Ok(report) => report,
        Err(Stop::Finding(finding)) => return Ok(refused(finding)),
        Err(Stop::Error(error)) => return Err(error),
    };
    let mut warnings = session.resolved.warnings.clone();
    warnings.append(&mut report.warnings);
    report.warnings = warnings;
    Ok(render(&report, common.output))
}

/// Render a state operation's report as the command's outcome.
pub(crate) fn render(report: &StateOperationReport, output: Output) -> CommandOutcome {
    let json = serde_json::to_value(report).expect("reports serialize");
    let mut stdout = String::new();
    let mut stderr = String::new();
    match output {
        Output::Json => {
            stdout = pretty_json(&json);
        }
        Output::Text => {
            let status = match report.outcome {
                Outcome::Done => "done",
                Outcome::Unchanged => "unchanged",
                Outcome::Refused => "refused",
            };
            let status = match report.outcome {
                Outcome::Done => crate::cli::presentation::styled(status, crate::cli::presentation::Style::Success),
                Outcome::Refused => crate::cli::presentation::styled(status, crate::cli::presentation::Style::Failure),
                Outcome::Unchanged => status.to_owned(),
            };
            let _ = writeln!(stdout, "{} {}: {status}", report.operation, report.environment);
            for (side, commit) in &report.commits {
                let _ = writeln!(
                    stdout,
                    "  {} {}",
                    crate::cli::presentation::styled(&format!("{side}:"), crate::cli::presentation::Style::Dim),
                    crate::cli::presentation::styled(commit.as_ref(), crate::cli::presentation::Style::Dim)
                );
            }
            for (key, value) in &report.details {
                if key == "teardown" {
                    // The teardown's own report: its exit and headline, in full with -o json.
                    let exit = &value["environments"][0]["exit"];
                    let _ = writeln!(stdout, "  teardown: exit {exit}");
                    continue;
                }
                let value = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
                let _ = writeln!(
                    stdout,
                    "  {} {value}",
                    crate::cli::presentation::styled(&format!("{key}:"), crate::cli::presentation::Style::Dim)
                );
            }
        }
    }
    // Diagnostics go to stderr in both formats.
    for finding in &report.warnings {
        write_finding(&mut stderr, "warning", None, finding);
    }
    for finding in &report.errors {
        write_finding(&mut stderr, "error", None, finding);
    }
    CommandOutcome {
        exit: report.exit,
        report: json,
        stdout,
        stderr,
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;
    use nyl_core::orchestration::codes::{Code, Finding};
    use nyl_core::orchestration::ids::EnvironmentName;
    use nyl_orchestration::report::StateOperationReport;

    use super::{render, Output};
    use crate::cli::Cli;

    #[test]
    fn test_render_diagnostics_are_separate_blocks() {
        let mut report = StateOperationReport::new(EnvironmentName::new("local").unwrap(), "state-init")
            .refused(Finding::new(Code::StateDeleted, "state was deleted", "use --fresh"));
        report.details.insert("location".into(), "repository".into());
        let text = render(&report, Output::Text);
        assert_eq!(text.stdout, "state-init local: refused\n  location: repository\n");
        assert_eq!(
            text.stderr,
            "\nerror  state was deleted\n\n  Action  use --fresh\n\n  NYL-STATE-DELETED\n"
        );

        report
            .warnings
            .push(Finding::new(Code::DriverError, "warning one", "fix one"));
        report
            .warnings
            .push(Finding::new(Code::DriverError, "warning two", "fix two"));
        report
            .errors
            .push(Finding::new(Code::DriverError, "error two", "fix three"));
        let json = render(&report, Output::Json);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json.stdout).unwrap(),
            json.report
        );
        assert_eq!(json.stderr, "\nwarning  warning one\n\n  Action  fix one\n\n  NYL-DRIVER-ERROR\n\nwarning  warning two\n\n  Action  fix two\n\n  NYL-DRIVER-ERROR\n\nerror  state was deleted\n\n  Action  use --fresh\n\n  NYL-STATE-DELETED\n\nerror  error two\n\n  Action  fix three\n\n  NYL-DRIVER-ERROR\n");

        report.warnings.clear();
        report.errors.clear();
        assert!(render(&report, Output::Text).stderr.is_empty());
    }

    fn parses(args: &[&str]) -> bool {
        Cli::try_parse_from(std::iter::once("nyl").chain(args.iter().copied())).is_ok()
    }

    /// Catches `state delete` options that only mean something for the
    /// teardown being accepted without it.
    #[test]
    fn test_state_delete_teardown_options_require_teardown() {
        assert!(parses(&["state", "delete", "-e", "dev"]));
        assert!(!parses(&["state", "delete", "-e", "dev", "--allow-dependents"]));
        assert!(parses(&[
            "state",
            "delete",
            "-e",
            "dev",
            "--teardown",
            "--allow-dependents",
            "--allow-incomplete"
        ]));
    }
}
