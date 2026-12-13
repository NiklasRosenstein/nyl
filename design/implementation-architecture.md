# Implementation architecture

**Status:** agreed direction for implementing M2–M7. See [ROADMAP.md](../ROADMAP.md)
and the contracts for [Release inputs](release-inputs.md), the
[orchestration core](orchestration-core.md), and
[infrastructure units](infrastructure-units.md).

The contracts define many rules. This document defines how the code is shaped
so each rule has one home, one test, and no way to drift from the others.
[AGENTS.md](../AGENTS.md) carries the lasting rules for contributors.

## Crates

Nyl is a Cargo workspace whose crates' dependency direction the compiler
enforces. `nyl-core` and `nyl-render` live under `crates/`; the orchestration
crates join them from M3, and `nyl-collections` with domain resources (M9):

```text
nyl-cli ─┬─► nyl-orchestration ─┬► nyl-core (types + traits)
         │                      └► nyl-collections ─► nyl-core
         ├─► nyl-state ─────────┬► nyl-core
         │                      └► nyl-git
         ├─► nyl-units ───┬──────► nyl-core
         │                └──────► nyl-render ─┬► nyl-core
         │                                     ├► nyl-collections
         │                                     └► nyl-git
         └─► nyl-render
```

| Crate | Owns | Must not depend on |
| --- | --- | --- |
| `nyl-core` | The resources orchestration reads (GitRepository, Environment, EnvironmentGroup, the fields every unit shares), the resource catalogue machinery, state-file types, typed identifiers, schemas, canonical JSON and digests, JSON Pointer and reference resolution, and the traits orchestration uses (`StateStore`, `Driver`, `SourceResolver`, `SourceRenderer`, `Clock`, `IdGenerator`) | Git, processes, network, clock, environment |
| `nyl-collections` | Domain resource rules shared by rendering and orchestration: schema validation and defaulting, identity, membership, ownership claims, the reference closure, bundle assembly, transition rules ([domain resources](domain-resources.md#code-homes)) | Git, processes, network, clock, environment, and every Nyl crate except `nyl-core` |
| `nyl-git` | The remote Git transport: the hardened `git` command line, atomic pushes with per-ref leases, and the optional dedicated credentials of `[[git.credentials]]` | Every other Nyl crate |
| `nyl-render` | Kubernetes rendering and Kubernetes GitOps, including their resources (Release, HelmChart, Component, RemoteManifest, Cluster, DeploymentTarget, ArgoCDInstance, ApplicationGroup, AppProjectDefinition) and their catalogue descriptors, and the Kubernetes release lifecycle that `nyl apply` and the direct reconciler of the publication driver share (apply, prune, purge, release state) | Orchestration crates |
| `nyl-state` | The Git implementation of `StateStore`: snapshots, layout, transition commits, leases, run checkpoints, compare-and-swap, through `nyl-git` | Drivers, rendering, orchestration |
| `nyl-units` | The built-in unit kinds, one module each holding the kind's declaration, validation, schema descriptor, and `Driver` implementation; the driver registry and the process runner with masking; the Kubernetes adapter uses `nyl-render` | State layout, orchestration |
| `nyl-orchestration` | Resolution, selection, lifecycle, recovery, promotion, teardown waits and warnings, expiry | Everything except `nyl-core` and `nyl-collections` |
| `nyl-e2e` | The cluster end-to-end suite: kind, a registry, a Git server, and a reconciler, driving the real `nyl` binary as a subprocess ([reference scenarios](reference-scenarios.md#tiers)). Never a dependency of the product | Every other Nyl crate |
| `nyl-cli` | Argument parsing, output formats, exit categories, the assembled resource catalogue, and wiring the concrete implementations into orchestration | Business rules |

- The `nyl` package in `nyl/` plays the `nyl-cli` role. Keeping its name keeps
  the binary, `cargo install --path nyl`, and the release artifacts unchanged.
  Code, tests, and benches import items from the crate that owns them; no
  crate re-exports another's modules, so moving an item updates its importers
  in the same change.
- No crate is published to crates.io. Nyl ships as release binaries and
  container images, so crate boundaries can move without a public library
  API to keep stable.
- Crate boundaries are the only boundaries the compiler enforces; module
  boundaries inside one crate erode.
- `nyl-render` compiles without any orchestration crate, which keeps
  orchestration optional in the code as well as in behavior.
- The `KubernetesPublication` driver is a thin adapter over a narrow rendering
  API, such as `render_target(target, input_snapshot) -> Tree`. Rendering never
  learns about environments, receipts, or state refs.
- `nyl-orchestration` depends only on the pure crates `nyl-core` and
  `nyl-collections`, so the compiler rejects any direct Git, process, or
  cluster call from orchestration; `nyl-cli` passes in
  the implementations from `nyl-state` and `nyl-units`.
- [Deferred plugin drivers](../ROADMAP.md#driver-scope-m7) would implement the
  same driver trait through a process adapter in `nyl-units`.
- A unit kind's declaration and its driver live in one module of `nyl-units`,
  so the rules of a kind, such as which capabilities a spec enables, are not
  split across crates. `nyl-render` never depends on `nyl-units`: the CLI
  passes the assembled resource catalogue into discovery, rendering, editor
  annotations, and schema export. The catalogue has no default: every
  discovery entry point, project-configuration loader, render session, and
  pinned-source renderer takes it as an argument, so no entry point can
  validate against fewer resource APIs than another.
- Each crate owns the resources of its layer and contributes their
  descriptors to that catalogue: `nyl-core` the `gitops.nyl/v1` resources
  orchestration reads, `nyl-render` the Kubernetes rendering and Kubernetes
  GitOps resources, and `nyl-units` the unit kinds. `nyl-core` knows no
  Kubernetes resource model; it keeps only the API group constants and the
  deprecated API versions that validate every envelope.
- `nyl-git` exists so that state pushes and `publish-tree` share one
  transport and one credential configuration without `nyl-state` depending
  on rendering.

## Pure decisions, thin shell

Most contract rules are decisions: whether a receipt is current, whether a unit
is ready, what a hold freezes, which publication a promotion takes, which
settings block a teardown, whether an instance has expired. They are pure
functions over an immutable snapshot:

```rust
fn plan(snapshot: &EnvironmentSnapshot, source: &RenderedSource, now: Timestamp) -> Decisions
```

- The teardown planner returns both the forecast order for previews and the
  next executable wave. Releases, drops, retentions, and teardowns share the
  dependency barriers. The shell runs one batch and replans from its outcomes,
  applying hold signals between batches and before publication phase 2.
- The shell in `nyl-orchestration` executes decisions and records results
  through the `StateStore` and `Driver` traits. It is the only code that
  performs effects.
- Time, identifiers such as UUIDs, and the process environment are inputs,
  never read globally. This matches the AGENTS.md rule that tests must not
  depend on global state.
- `nyl-cli` constructs the `Clock`. Built with the `test-clock` Cargo feature,
  it reads the current time from `NYL_TEST_NOW` and turns waits, such as a
  `delay` teardown wait, into clock advances instead of sleeps, so end-to-end
  tests of the real binary control time per child process. Release builds do
  not contain the feature and always use the system clock.
- Replay is the same function applied to history: the machine-audit
  requirement ("replaying operations reproduces every decision") becomes an
  executable check, and a later `nyl audit` can verify a state ref's history.

## Types that rule out illegal states

- Typed identifiers instead of strings: `EnvironmentName`, `UnitAddress`,
  `Uid`, `ExecutionKey`, `CommitId`, `RunId`, `JsonPointer`, `ChangeDigest`.
- Lifecycle and conditions are enums that carry their data, such as
  `Lifecycle::Held { hold, deletion }`, `Lifecycle::Deleting { deletion }`,
  `Lifecycle::Retained { tombstone }`, and `Condition::Uncertain { run, since }`,
  so exhaustive matching forces every
  new state through every decision.
- Lifecycle transitions live in one table, `lifecycle::transition(current,
  event) -> Result<Next>`, with `transition_absent(event)` for a unit without
  a desired document, where only a hold applies (a held marker). Its events
  are `Left`, `Returned`, `TeardownRequested`, `TeardownStarted`,
  `TornDown { hold }`, `Retain`, `Released { hold }`,
  `LeftWithoutIncarnation`, `Hold`, and `Resume`, and its results say how the
  documents move: `Lifecycle`, `EndIncarnation`, `RestoreReceipt`, `Remove`,
  or `Unchanged`. Rules such as "a held unit never progresses" (no row for a
  held unit's teardown start, completion, or release, while a teardown request
  on a held unit is recorded), "tear down, then hold" (the hold rides on the
  last event), or "a kind change needs `--allow-teardown`" are one row and one
  test each.
- One implementation each for canonical JSON, digests, JSON Pointer resolution,
  reference resolution, and Git sources: one `GitSource` type
  (`repositoryRef`/`repository`, `revision`, `commit`, `path`) serves
  ApplicationGroup sources, `$fromGit` bindings, unit sources and build
  contexts, and Environment sources, with per-use validation, and one module resolves and locks it. Bindings, PromotionPath selectors, and
  `nyl get output`/`get artifact` call the same code, so they cannot disagree.

## Rules have owners and tests

- Each rule in the contracts has one owning module, such as `rules::freshness`,
  `rules::execution_key`, `rules::approval`, `rules::lifecycle`,
  `rules::teardown_wait`, or `rules::expiry`; a driver's own rules, such as the
  publication driver's teardown readiness, are owned by its module. Its doc comment links the
  contract section.
- Contract walkthroughs are executable scenarios against the Git
  `StateStore` on local bare repositories, fake drivers, and a fake clock, so
  they exercise the same leases, run refs, and fenced pushes as production;
  the in-memory `StateStore` serves unit tests of the shell. For example
  `nyl/tests/scenarios/walkthroughs/effects-without-receipt/scenario.yaml`. A contract change updates
  its scenario in the same change.
- The [reference scenarios](reference-scenarios.md) run whole workflows, from
  Git operations and clock changes to `nyl` invocations, against local bare
  repositories: in-process with fake kinds in every CI run, and through the
  real binary with the real tools in a required CI job under the `tier2`
  Cargo feature. A `test-kinds` Cargo feature registers the fake kinds in the
  binary, next to `test-clock`, so tier 2 can stand in for kinds a milestone
  has not built yet.
- Property tests (proptest) cover invariants: no unit executes with non-current
  provenance; a held unit's desired document never changes, except for the
  record of skipped source changes (`hold.pending`) and a recorded teardown
  request; replaying
  transition commits reproduces the state; a transition commit touches only its
  operation's paths; every receipt and condition change follows the
  transition table (`rules::transitions`); importing leftover run refs is
  idempotent and never regresses state (`rules::takeover`).
- Crash injection at defined fault points in the shell (`FaultPoint`) exercises
  recovery: four killable points, after an effect, before a checkpoint,
  before a lease update (once per phase, then once per unit the phase
  starts), and before the final push, plus two pause points, before a unit's
  driver call (`executing`) and before each `--wait-lease` poll
  (`waiting-lease`), where an injector blocks so a scenario can run another
  invocation meanwhile. The [crash-injection
  scenarios](reference-scenarios.md#crash-injection) cover every killable
  point.
- Cancellation is an injected, cloneable flag (`shell::run::Cancellation`)
  that the command line's signal handler sets and tests set directly; the
  process runner shares it and forwards the signal to running tools. Only
  `reconcile`, `detect-drift`, `attest`, and `recover` install the handler; the command line
  runs their orchestration on its own thread so the signal task stays free,
  and a second signal exits at once. Tier-1 tests cancel through the flag,
  and `orchestration_signal_test` sends SIGTERM to the real binary.
- Golden files cover every state-file kind and schema version, so format
  changes are deliberate.
- A driver conformance suite runs against every built-in driver and would
  also apply to any future plugin adapter: `Supported` handling, secret
  masking, deterministic execution-key inputs, and the declared recovery policy. Tests needing real Terraform,
  OpenTofu, or Docker compile only with the `tier2` Cargo feature and fail
  when a tool is missing; a required CI job runs them with the tools
  installed. Test-only fake kinds stand in for built-in kinds in scenarios.
- Git behavior is tested against local bare repositories in per-test temporary
  directories, parallel-safe as AGENTS.md requires.

## One result model for every output

- An operation produces one typed report: per unit its result, reason,
  approval, conditions, and warnings. Tables, `-o yaml`/`-o json`, the
  transition commit summary, `status`, and the exit category are all rendered
  from that report, so what people read, what CI parses, and what auditors
  replay agree by construction.
- Errors and warnings have stable codes with the fix attached, such as
  `NYL-TEARDOWN-BLOCKED` (`catalog-manual-sync`), so the same problem reads the same in
  every place it appears.
- Each crate has its own error type; `nyl-cli` alone maps them to exit
  categories.

## Formats and traits

- State-file structs are versioned explicitly with migration functions; readers
  reject unknown versions. Schemas are generated from the Rust types through the
  existing schemars pipeline.
- Traits stay small: `StateStore`, `Driver`, `SourceResolver`, `SourceRenderer`,
  `Clock`, `IdGenerator`. Reading Argo CD is a driver's: the publication driver
  owns it behind one reader trait (Argo CD's two access methods and the direct
  reconciler's release-state reader), so the shell and the core know no Argo CD
  or Kubernetes type. `SourceResolver` covers every Git
  operation on sources that decisions depend on: resolving revisions,
  reachability checks against protected refs, fetching commits, worktrees at a
  commit, and keep refs. Each has an in-memory or fake implementation used by
  the scenario tests.
- Concurrency lives in one place: the shell's wave executor runs each batch
  of at most `--concurrency` units on scoped threads (`std::thread::scope`),
  never inside a tokio runtime, because drivers block on processes and Git.
  State commits are written by the shell alone, after the wave.

## CI graph boundary

`nyl-core` owns provider-neutral, versioned execution-graph, execution-manifest,
and deployment-admission types with typed unit addresses and generation IDs.
Scheduler syntax, provider environment variables, and job IDs are absent from
these semantic types; opaque CI trace metadata may appear in diagnostics.
`nyl-orchestration` owns the pure extraction and validation of
dependency edges, shared with local scheduling, including unresolved data edges.
It also owns every CI rule: job-ID encoding and collision checks, the export
plan derived from a provider's declared capabilities (rejection or documented
fallback), the lifecycle node for leaving units, and the admission decisions.
Admission is two pure functions: minting compares the newly resolved source
with the current generation (same, newer, or rollback needing authorization),
and gating compares a worker's generation with the current record (current or
superseded). The orchestration shell evaluates both under the environment lease,
and `nyl-state` persists the record on the admission ref through the existing
fenced transition mechanism. A worker cannot perform the check in a CLI
preflight separated from the state mutation by another lease acquisition.

Provider adapters hold no business rules: each serializes an export plan into
its scheduler's syntax and maps runner profiles and job observations, behind a
trait in `nyl-core`. The GitLab adapter lives in `nyl-units` beside the other
effectful implementations; `nyl-cli` only wires it. GitLab and an in-memory test
adapter share graph, admission, and result conformance fixtures, so the rules
are proven once; future providers implement this boundary without changing
unit/resource schemas. Artifact aggregation is presentation, not receipt
admission. Lifecycle planning uses the existing read-only planner and never
requires deployment admission.

Operator `exec` is a driver capability like `plan` or `teardown`. The shell
chooses the spec (desired document, or a worktree rendering), requires the hold
and the lease, checks ownership scopes, admits credentials, and records the
transition; the driver only prepares and runs its tool from that spec and
returns how it ended. No CLI option is specific to a kind.

The [CI execution design](ci-execution.md) specifies the first, separate-run
backend. A later shared-run backend must extend the orchestration shell and
state protocol explicitly; it cannot be implemented by a CLI adapter taking
per-unit leases or writing receipts directly.

## Getting there

- **M2** stays in today's rendering code. `nyl-core` and `nyl-render` are
  extracted with no behavior change: `nyl-core` holds the resource types and
  their schemas, the shared settings they reference, the static local-path
  rule, canonical JSON and digests, and JSON Pointer helpers; `nyl-render`
  holds the rest of the former crate apart from the CLI. Binding
  declarations, their pure rules, and the generic resolver live in
  `nyl_core::bindings`; `nyl-render` provides the Release input sources.
- **M3** starts `nyl-state`, `nyl-orchestration`, and `nyl-drivers` as new
  crates, never inside `gitops/`, with the scenario harness and property tests
  from the first commit. It first moves the rules the `nyl` package still
  holds, such as ownership-index input hashing, into their owning crates, and
  replaces the two Git source types M2 leaves with the one `GitSource`.
- **M4–M6** add drivers, the Kubernetes adapter, and promotion inside those
  boundaries; each contract walkthrough they introduce lands as a scenario.

