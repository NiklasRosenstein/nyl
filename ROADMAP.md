# Nyl orchestration roadmap

## Purpose and use

This roadmap frames Nyl's expansion from Kubernetes manifest generation and
Kubernetes GitOps into GitOps orchestration across infrastructure tools: container
image builds, Terraform/OpenTofu configurations, and Kubernetes manifests
rendered from their outputs. It guides work across milestones; it is not a
complete specification, a release schedule, or a commitment to every proposed
interface.

Nyl implements the orchestration semantics natively, in Rust, as one tool with
one state model. Every orchestration capability is additive: existing commands,
resources, and Kubernetes GitOps behavior keep their meaning, and a project that
never declares an orchestration resource never needs to understand one.

Key architectural departures require a focused second check against evidence and
user goals, followed by an update to this document. Record the selected direction
and its rationale here; keep superseded plans and decision history in commits,
pull requests, or dedicated decision notes. [AGENTS.md](AGENTS.md) defines the
working instructions.

This file records direction. Progress, the next step, and each milestone's
items and exit criterion are tracked in the documentation, on the
[Orchestration roadmap](https://niklasrosenstein.github.io/nyl/orchestration/roadmap/) and the
[Domain modeling roadmap](https://niklasrosenstein.github.io/nyl/domain-modeling/roadmap/), generated from
[`docs/src/lib/roadmaps/`](docs/src/lib/roadmaps/).

## Progress and next step

The interfaces below describe the current direction, including planned
capabilities. Status, progress, and the next step are on the
[Orchestration roadmap](https://niklasrosenstein.github.io/nyl/orchestration/roadmap/). Milestone identifiers stay
stable for references from issues and pull requests:

| ID | Milestone |
| --- | --- |
| M1 | Unit, input, state, and promotion contract |
| M2 | Release inputs without orchestration |
| M3 | Orchestration core with a constrained command unit |
| M4 | Container image and Terraform units |
| M5 | Images and Terraform outputs into Kubernetes releases |
| M6 | Promotion paths |
| M7 | Continuous operation and scope decision |
| M8 | Provider-neutral CI execution and first GitLab adapter |
| M9 | Domain modeling for units and Releases |
| M10 | Direct reconciler for Kubernetes publications |
| M11 | Promotion for non-orchestrated targets and change gates |

## Product direction

> Authoring declares units and how their inputs are bound. Reconciliation runs
> ready units and records their evidence. Promotion moves proven source commits
> and selected, proven values from one environment to another through an
> explicit path.

An orchestration unit is a meaningful lifecycle boundary: an image build, a
Terraform configuration, a command, or one Kubernetes publication. A unit takes
declared inputs, performs its effect through a driver, and records declared
public outputs and artifact descriptors. Native tools retain responsibility for
the resources inside that boundary; Nyl does not reproduce Terraform's resource
graph or Kubernetes controllers.

The target workflow is: build an image, apply Terraform, and render Kubernetes
manifests that consume the image digest and Terraform outputs, then promote the
exact values proven in one environment to the next.

### Principles

- **Additive.** `render`, `diff`, `apply`, `render-tree`, `publish-tree`, and
  their resources keep their current behavior. New fields are optional and have
  no effect when omitted.
- **Gradual.** Release inputs work with static values or pinned external state
  and no orchestration. Orchestration is one more way to bind the same inputs.
- **Explicit links.** Dependencies and promotions are declared edges between
  named selectors. Nothing is inferred from matching names or shapes.
- **Pinned evidence.** Every value that reaches an effect is traceable to an
  exact source commit, state revision, or recorded unit result.

Native tool policy belongs to drivers. The engine coordinates generic ownership
claims, driver-declared defaults and source requirements, and reasoned retry
acknowledgements. Drivers canonicalize resource identities and validate their
own non-secret retry context; shared orchestration and state storage do not
interpret tool names, backend details, or diagnostic messages. The image and
infrastructure drivers (M4) and the publication driver (M5) use this boundary.

### Initial scope

- Declared, typed Release inputs bound to static values, project files, pinned
  external Git state, or state in the target's own publication branch.
- Units with declared inputs, public outputs, and artifact descriptors; a
  constrained command unit; container image and Terraform units; a Kubernetes
  publication unit over the existing Kubernetes GitOps path.
- Dependency-aware execution with typed references to recorded outputs.
- Unit identity, execution coordination, evidence freshness, and recovery.
- Explicit promotion paths between environments with recorded lineage.
- Consistent local and CI commands for planning, reconciliation, inspection,
  drift detection, attestation, promotion, and deletion intent.
- An opt-in CI adapter exposing named units as individual jobs from Nyl's
  dependency graph, with Nyl retaining readiness and lifecycle decisions.

### Outside the initial scope

- A general CI pipeline or workflow language: no conditionals, loops, matrix
  expansion, or ordering beyond the dependency graph. Exporting that graph to
  CI jobs does not add a second workflow language.
- A universal resource database replacing native state backends.
- Cross-system transactions or a guarantee of reversible external effects.
- Promotion of native tool state; each environment keeps its own Terraform
  backend and lock.
- A web dashboard, hosted service, or highly available controller fleet.
  A later candidate is a Git-speaking service in front of the state
  repository that gates writes to the `refs/nyl/` coordination refs, which
  forges cannot protect, and offers a forge-like view of orchestration state.
- Broad driver coverage or a plugin marketplace.

A command invoked locally or in CI is the initial execution model. Events such
as "a new dev receipt was published" trigger CI jobs that call Nyl; the core
stores no event triggers. Continuous observation is an M7 decision.

### CI execution and observability

The [CI execution design](design/ci-execution.md) defines provider-neutral
execution manifests, deployment admission, and adapter conformance for per-unit
logs, durations, reports, and retries. GitLab is the first adapter. M3 exposes a pure,
versioned dependency graph independently of complete native plans. M8 exports
one job per unit, all pinned to one source commit, invoking ordinary unit-scoped
operations. M8 depends on M3/M4 and need not wait for M5–M7; its identifier keeps
the existing milestone references stable.

The first backend uses separate invocations and therefore serializes effects
under the environment lease. It does not claim one run or an atomic observed
snapshot across jobs. Full ownership stays selected; current receipts skip work,
and units leaving ownership go to one lifecycle job that never tears down
without `--allow-teardown`. Read-only planning always reports removals,
including when no units remain. CI owns event mapping and runner configuration,
while Nyl rechecks evidence, approvals, and holds on every worker attempt.

Deployment admission is opt-in per environment. It records the current
generation, the source chosen by the environment's normal source rules, and
only moves forward: an older source needs an authorized rollback. Workers whose
generation was overtaken skip without effects; unit-level operator actions never
touch the admission. Security is a deployment choice, not a separate mode: on
one ref admission is a consistency fence, and on a dispatcher-only ref it also
keeps worker credentials from choosing what is deployed. Every CI action has a
CLI form, and `nyl exec`, a driver capability, gives held units a recorded
repair path through their own tool; changed settings, such as a relocated
OpenTofu backend, are edits to the unit definition used from the worktree. Parallel workers of one
Nyl run require a later coordinator/worker contract, including fencing and
recovery; they are not implied by graph export.

Opt-in **converged source refs** let CI systems such as GitLab evaluate
`rules:changes:compare_to` against the last successfully deployed commit rather
than a fixed branch. An Environment may declare `spec.source.convergedRef`,
which advances in the source repository only when the whole environment
converges on a committed source revision; a DeploymentTarget may declare
`spec.convergedRefs` (`target`, `groups`, and `releases`, keyed by
`<applicationGroup>` and `<applicationGroup>/<release>`), advancing each ref
only when its scope is published cleanly from committed source, including
selective `publish-tree` runs. Both are pushed through `nyl-git` with
compare-and-swap and gate CI triggers only; they never shrink an environment's
ownership set.

## Architectural frame

Each built-in unit kind lives in one module of the `nyl-units` crate: its declaration, validation, schema descriptor, and driver, so a kind's rules are not split across crates. Resources likewise live with the layer that owns them: `nyl-core` holds the `gitops.nyl/v1` resources orchestration reads, and `nyl-render` the Kubernetes rendering and Kubernetes GitOps resources. The CLI combines the descriptors of all three into one catalogue for discovery, rendering, schema, and editor workflows; drivers own native execution and orchestration remains generic.

### Layers

| Layer | Responsibility |
| --- | --- |
| Authoring | Components, templates, Release inputs, units, promotion paths, native source files |
| Resolution | Bind inputs to pinned values and produce immutable desired units |
| Orchestration core | Identity, dependencies, references, scheduling, leases, evidence, promotion |
| Drivers | Native planning, execution, output capture, verification, and supported teardown |
| Storage | Desired snapshots, receipts, artifact descriptors, promotion records, coordination |
| Interfaces | One CLI and machine interface over the same operations and observations |

### Driver scope (M7)

Keep the current built-in Rust drivers. Each advertises its capabilities
through the internal `Driver` trait, including planning, reconciliation,
drift detection, attestation, inspection and teardown. Use `Command` for
tools without a dedicated driver.

Make the [Command contract](design/orchestration-core.md#command-unit) the
extension point for scripts in any language. Provide a small reference SDK
in Python and a shared conformance suite. The `hooks` shorthand
lets a single program dispatch on `NYL_OPERATION` while the unit declares
exactly which operations Nyl may invoke.

The [platform](crates/nyl-cli/tests/scenarios/reference/platform/project/nyl/units.yaml)
and [preview](crates/nyl-cli/tests/scenarios/reference/preview/project/nyl/units.yaml)
scenarios use `Command` for project-specific seeding. The
[DNS walkthrough](crates/nyl-cli/tests/scenarios/walkthroughs/observed-value/project/scripts/dns.sh)
only records a load balancer address in a file. Keep both as commands.
The [health walkthrough](crates/nyl-cli/tests/scenarios/walkthroughs/attested-evidence/project/nyl/units.yaml)
uses the existing `attest` step to report a check against a receipt. Whether
that evidence qualifies for promotion remains a separate M7 question.

Add a typed driver when recurring use requires Nyl to enforce a tool-specific
rule that scripts cannot expose through `Command`. For example, Terraform
claims a backend and workspace so two units cannot manage the same state.
Revisit DNS if projects need Nyl to identify conflicting record owners or
verify ownership before deleting a record. Keep those rules in the driver.

Defer the [plugin protocol](design/orchestration-core.md#plugin-drivers),
registration and pinning. Revisit them when a concrete integration needs
both a typed driver and distribution independent of Nyl. The internal
`Driver` trait uses serializable data, leaving a process adapter possible.
A public protocol would also need compatibility guarantees and a way to
preserve Nyl's secret handling, cancellation and recovery across process
failures. None of the scenarios above requires that cost.

### Resource model and scope

| Concept | Meaning |
| --- | --- |
| Project | Authoring and configuration boundary |
| Environment | Orchestration namespace: its units, state refs, and promotion policy |
| EnvironmentGroup | Label-selected set of Environments reconciled together, with shared defaults |
| Unit | Independently identified lifecycle boundary within one environment |
| DeploymentTarget | Kubernetes rendering and publication configuration, unchanged |
| PromotionPath | Declared mapping of selected values from a source environment to a target environment |
| Execution destination | Driver-specific registry, backend/workspace, or cluster |

An environment may contain several image builds, Terraform configurations, and
Kubernetes publication units. It does not require a Kubernetes destination.
DeploymentTarget keeps its Kubernetes meaning; non-Kubernetes units never
supply cluster or Argo CD configuration.

Orchestration is still GitOps, so its resources join the existing groups.
Environment, EnvironmentGroup, EnvironmentTemplate, and PromotionPath use `gitops.nyl/v1`, next to the shared
GitRepository, which also names environment state repositories. Built-in unit
kinds (`Command`, `Terraform`, `OpenTofu`, `OciImage`, `KubernetesPublication`) use
`units.gitops.nyl/v1`, where every kind is a unit and the kind selects the
driver, as in `components.k8s.nyl/v1`. Kubernetes compiler resources keep
`k8s.gitops.nyl/v1`; HelmChart and RemoteManifest keep `k8s.nyl/v1`. Resource reference pages derive
from the Rust-generated JSON Schemas.

Separate authoring membership, unit identity, and native resource ownership.
Stable identities and incarnation fences protect against stale operations after
deletion and recreation. Different unit names do not imply disjoint native
ownership: validate backend/workspace, registry repository, and cluster/resource
scopes where the driver can establish them.

### Value sources

Every value that comes from somewhere other than the document itself is
written the same way: an object whose only key is a `$from…` source, at any
depth of a document, replaced by the value it names. The model is
[design/declarative-value-sources.md](design/declarative-value-sources.md); the
[value sources reference](https://niklasrosenstein.github.io/nyl/reference/value-sources/)
documents each source.

| Source | Reads | Resolves |
| --- | --- | --- |
| `$fromEnvironment` | The environment's effective values, in unit documents | Render time |
| `$fromInput` | A Release's declared, typed input, in every resource of its bundle | Render time |
| `$fromParameter` | An EnvironmentTemplate instance's typed parameter, in the template's values | When the instance's values are computed |
| `$fromFile`, `$fromGit`, `$fromPublication` | A file of the repository, a file at a locked commit, a state file in the target's publication branch, in Release-input bindings | Render time |
| `$fromUnit` | A unit's output, artifact, or observed value from its current receipt | Execution time |
| `$fromPromotion` | A value recorded through a PromotionPath | Execution time |
| `$literal` | Its content, verbatim and never read for sources | With the document |

- **One resolver.** One walker in `nyl_core::bindings` recognizes sources and
  asks a context table whether each resolves, is carried to the document it
  lands in, or is rejected with an error that names the fix. Unit documents,
  environment and template values, Release-input bindings, and Release
  bundles all use it, as do the dependency graph and promotion selectors.
- **Render time and execution time.** Render-time sources resolve the same way
  in every command that renders the document. Execution-time sources resolve
  only in a run, where a value that does not exist yet blocks its consumer;
  ordinary rendering rejects them.
- **Types and keys.** A resolved document is validated exactly as if its values
  were written inline, and execution keys hash the resolved spec, so a field
  filled by a source hashes like the same literal.
- **Data stays data.** Values read from outside the configuration (receipts,
  files, promotion records, parameters, rendering output) are never read for
  sources; a source in a `valuesFrom` file or in what a chart generates is an
  error. Typed fields reserve every `$` key, and common typos of a source's
  name are errors with a suggestion.
- **Jinja for strings.** Jinja stays for string interpolation; a value's
  shape or type comes from a source. `nyl validate` renders every environment
  and sample instances of every template, so a source in the wrong place
  fails before any run.

### Release inputs (M2)

A Release may declare named, typed inputs. Every resource of its bundle reads
them with `$fromInput`: plain manifests, a HelmChart's fields and chart
`values`, a Component's `spec`, a RemoteManifest, and `metadata.namespace`.
String interpolation reads them as `inputs.<name>`. A HelmChart's `valuesFrom`
merges values files and `object` inputs before its inline `values`. A Release
without declared inputs renders as it would without the feature. The contract is
[design/release-inputs.md](design/release-inputs.md).

Inputs use a small closed type set (`string`, `integer`, `number`, `boolean`,
`object`, `array`, with optional `default` and scalar `enum`). It needs no new
validator, keeps source/target compatibility checks for promotion decidable,
and is a JSON Schema subset, so a richer schema can be added later. Deeper
structure is left to downstream validators such as chart value schemas.

```yaml
apiVersion: k8s.nyl/v1
kind: Release
metadata: {name: web, namespace: web}
spec:
  inputs:
    image: {type: string, description: Immutable image reference}
    databaseHost: {type: string}
    replicas: {type: integer, default: 2}
```

A Release that declares inputs must have a literal `metadata.name` and a literal
`spec.inputs` block, like the existing static Release envelope. Declarations are
then known at discovery time, before the file is rendered, so Nyl can build the
`inputs` context from bindings and check required inputs and types without a
second rendering pass.

Bindings live on the DeploymentTarget, which is static and already carries
per-target values; Release defaults cover environment-independent values.
Group-level defaults can be added later if repetition across targets proves to
be a problem. Bindings are keyed by the Release's rendered
identity, `<applicationGroup>/<release>`, because one Release name can appear in
several groups on one target. Unknown keys, unknown input names, and duplicate
bindings are errors. Each binding is a literal or one value source, and
sources inside a literal resolve too:

| Binding | Resolves from | Needs orchestration |
| --- | --- | --- |
| literal | Inline static value | No |
| `$fromFile` | Project file plus JSON Pointer | No |
| `$fromGit` | GitRepository, human `revision`, locked `commit`, path, JSON Pointer | No |
| `$fromPublication` | State file in the target's own publication branch at the publication base commit | No |
| `$fromUnit` | Recorded public output, observed value, or published artifact field of a unit in the same environment | Yes (M5) |
| `$fromPromotion` | A value recorded by a PromotionPath into this environment | Yes (M6) |
| `$literal` | Its content verbatim, for data that looks like a source | No |

```yaml
apiVersion: k8s.gitops.nyl/v1
kind: DeploymentTarget
metadata: {name: dev}
spec:
  reconciler: {argocd: {}}
  # existing fields unchanged
  releaseInputs:
    platform/web:
      image: registry.example.com/web@sha256:…
      databaseHost:
        $fromGit:
          repositoryRef: {name: platform-state}
          revision: main
          commit: 3f1c…            # refreshed by a lock-update command
          path: database/outputs.json
          pointer: /host
```

- `$fromGit` follows the ApplicationGroup source-lock pattern: rendering reads
  only the locked commit, and `nyl update source-locks` refreshes these locks
  together with ApplicationGroup locks. Every lock follows the head of its
  revision; moving a lock to what another target runs belongs to promotion.
- `$fromPublication` supports write-back workflows where an external tool commits
  state to the deploy branch. `publish-tree` reads the file at the branch head it
  builds on and pushes with a compare-and-swap, so the published commit holds
  the state and the manifests rendered from it, and the index records the state
  digest. The path is relative to the target's publication prefix and must stay
  outside Argo CD-synced directories. With `carryFileFromWorktree`,
  the state file is instead produced uncommitted in the working tree and
  written by `publish-tree` itself, alongside the manifests derived from it.
- Rendering validates bound values against declared types and fails on an
  unbound input without a default. Inputs are opt-in by the Release author, so
  this never affects an existing Release.
- Direct `nyl render`, `diff`, and `apply` apply the selected target's bindings
  and take the Release from the compiled target, so they match `render-tree`,
  and accept `--input`/`--inputs` overrides that tree commands never accept.
  In a project without DeploymentTargets they render against the live
  capabilities of the kube context `--context` names, an explicit opt-in that
  tree and publication commands never accept, so plain-Argo CD and
  non-GitOps users can use them.
- Remote ApplicationGroups receive inputs exactly like local groups, as they
  already receive target `values`; the platform's binding key is the admission.
- Resolved inputs participate in the dependency recorder and render-cache key.
  The rendered ownership index records a digest and provenance per input in its
  existing `inputs` map, not raw values, within index format version 2.
- `$fromUnit` and `$fromPromotion` bindings are rejected by ordinary
  `render-tree`. Only orchestrated execution may resolve them, and it passes
  them to rendering as an explicit, pinned input snapshot. Ordinary rendering
  never reads receipts implicitly, and runtime dependencies never hide inside
  opaque template lookups.

### Units, references, and artifacts (M3–M5)

The [orchestration core contract](design/orchestration-core.md) specifies
environments, units, state, execution, recovery, deletion, drivers, and the
command unit. In summary, an Environment selects labelled unit templates of any
unit kind, mirroring how a DeploymentTarget selects ApplicationGroups, and the
units read its values with `$fromEnvironment`, so a unit is written once for
every environment. An EnvironmentTemplate instantiates environments such as
previews from typed parameters, which its values read with `$fromParameter`:

```yaml
apiVersion: gitops.nyl/v1
kind: Environment
metadata: {name: dev}
spec:
  unitSelector: {matchLabels: {tier: platform}}
  values: {stateKey: dev/database, target: dev}
---
apiVersion: units.gitops.nyl/v1
kind: Terraform
metadata: {name: database, labels: {tier: platform}}
spec:
  source: {path: infra/database}
  backend: {key: {$fromEnvironment: /stateKey}}
  variables:
    vpcId: {$fromUnit: {unit: network, output: vpcId}}
  outputs:
    host: {type: string}
    port: {type: integer}
---
apiVersion: units.gitops.nyl/v1
kind: KubernetesPublication
metadata: {name: kubernetes, labels: {tier: platform}}
spec:
  target: {$fromEnvironment: /target}   # DeploymentTarget whose Release inputs use $fromUnit
```

A Kubernetes publication unit places its target into the unit's environment,
and that target's `$fromUnit` and `$fromPromotion` bindings resolve there.
DeploymentTarget itself stays unchanged. A target that no publication unit
references rejects those bindings; a target referenced from two environments is
an error. Several targets, and therefore several environments, may share one
Cluster.

- A `$fromUnit` reference is a dependency edge. It resolves against the
  producer's current receipt: the receipt must match the producer's current
  desired unit. Missing or stale evidence blocks the consumer; invalid evidence
  fails validation. Freshness is decided by the execution key alone: a
  producer recreated with the same outputs leaves its consumers current, and a
  unit that must re-run when a producer is recreated says so in its inputs.
- Only outputs declared in `outputs` are persisted, typed with the Release
  input type set. Outputs declared `sensitive` are validated but never
  persisted or referenceable; undeclared outputs are ignored, and a declared
  output the native tool marks sensitive must be declared sensitive. Credentials and private keys never enter
  desired state, receipts, public artifacts, or diagnostic transcripts.
- Observed values are values a driver reads from the system a unit manages,
  such as a load balancer address in a published Service's status, declared
  under `observations` and referenced with `$fromUnit: {unit, observation}`.
  Executing the unit does not produce them and they can change while its
  execution key stays the same, so they are observations of the current
  receipt in observed state, not receipt outputs. `reconcile` and
  `nyl observe` re-observe them even when the unit is otherwise current, a run
  that executed the unit may wait for them up to `observationWait`, and a
  changed value changes the consumer's execution key: the consumer is `ready`
  and the next reconcile executes it, without the producer. `nyl observe`
  exists for jobs that hold the read credentials a reconcile may lack. Reading is a generic `observe` driver capability; the
  driver decides when a value belongs to the current receipt, and owns each
  value's `from` source. They are never sensitive, and promotion selectors do
  not select them yet.
- When upstream outputs are unavailable, retain the unresolved desired intent
  and resolve dependents as evidence arrives, without rereading unrelated
  mutable source. Each run is bounded to one source revision; the contract
  defines how desired revisions advance within that run.
- Artifacts are typed documents in `artifacts.gitops.nyl/v1`, such as
  `ContainerImage` and `PublishedTree`, checked against digests recorded in the
  receipt and referenced with `$fromUnit: {unit, artifact, pointer}`; large
  payloads stay outside Git.
- The Kubernetes publication unit wraps `render-tree` and `publish-tree` for one
  DeploymentTarget, because one target owns one publication tree and ownership
  index. Its desired unit contains the Release inputs only orchestration can
  resolve (`$fromUnit` and `$fromPromotion`) as the pinned input snapshot,
  keyed by `<applicationGroup>/<release>`, and the target's effective teardown
  settings, which the driver records when it resolves the unit; the other
  bindings resolve inside the render and enter its execution key. Its recorded
  result is the published commit and index digest. The unit may declare its
  target inline, which then compiles and publishes as any target does. The
  published index records the owning unit incarnation, and a publication
  refuses a prefix another existing incarnation owns; the shell answers
  whether an incarnation still exists through a generic directory, so the
  rule stays in the driver. The driver also judges its target's teardown
  readiness from the recorded settings, and shared code only displays the
  findings.
  Publication is a receipt; Argo CD acceptance and observed health are the
  unit's `accepted` and `healthy` attestations (see "Attestations" under
  health evidence), so a publication-only result cannot satisfy a dependency
  that requires a healthy deployment. A unit that declares `observe: {}` reads the
  reconciler of its target (Argo CD) through one driver-owned,
  reconciler-neutral reader whose neutral reading one set of shared rules
  judges, declared on the ArgoCDInstance (see "Health evidence"), and the
  same reading serves the `observe` `teardownWait`.
- With `observe: {}`, the publication unit's observed values read a field of a
  resource its target renders, from the target's Cluster, once the
  Application owning that resource runs the current publication. Reading
  needs workload-cluster credentials that publication alone does not: the
  workload Cluster's own declared context in the kubeconfig the unit admits,
  never ambient kube configuration.

**Command unit (M3).** A constrained escape hatch for tools without a driver:

```yaml
apiVersion: units.gitops.nyl/v1
kind: Command
metadata: {name: seed}
spec:
  files: ["scripts/seed/**"]
  values: {bucket: {$fromUnit: {unit: storage, output: bucket}}}
  command: ["./scripts/seed/run.sh"]
  env:
    passthrough: [AWS_REGION]
    secrets: {DB_PASSWORD: database-password}
  outputs:
    seedVersion: {type: string}
```

The command runs in a checkout at the pinned source revision and receives
resolved values in a JSON file whose path is passed in the environment. It writes
its outputs to a second JSON file; stdout and stderr are the transcript and are
never parsed. Only declared outputs are recorded, and outputs declared
`sensitive` are validated but never persisted. Nyl cannot check idempotency
for identical inputs, so `idempotent: true` is the author's claim, and an
interrupted run is uncertain completion. An optional
`detectDrift` command exits with a documented clean, drift, or error status and
records no receipt, and an optional `attest` command writes the unit's own
attestations for `nyl attest`. The process starts from an empty environment plus declared
runner variables and secrets from the project's secrets provider, which are
masked in transcripts; there is no further sandbox. An interrupted command is
re-run only when it declares `idempotent: true`, otherwise it waits for an
operator. Command units exist to learn which typed drivers are worth building.

**Pinned source trees.** Units that execute repository content (Terraform, image
contexts, commands) record the exact source commit and path in their desired
unit and execute from a worktree at that commit. Relative Terraform modules are
resolved inside that checkout, so pinning the root configuration pins its local
modules too; a module that needs independent versioning is a separate unit or a
versioned remote module. The input fingerprint covers the selected bytes,
including `.terraform.lock.hcl`, not the commit value, so re-pinning to
identical inputs plans no change. A pinned commit must remain fetchable, so it
must be reachable from a protected ref or its lock's own branch; run source
commits must be reachable too, unless an environment opts into unprotected
sources.

### Domain modeling (M9, proposed)

Teams declare typed resources, such as AWS accounts or GitHub teams, in
paths they own, and explicitly registered units consume them as a tool-neutral
bundle: a unit reads a collection with `$fromCollection`. This is the fourth
layer of Nyl, above orchestration. Its direction is
the [domain modeling design](design/domain-resources.md), and its slices and
progress are on the
[Domain modeling roadmap](https://niklasrosenstein.github.io/nyl/domain-modeling/roadmap/).

A domain resource is one more context of the
[value-source model](design/declarative-value-sources.md#contexts), read by
the same walker as every other document. Its `spec` may hold `$fromUnit` and
`$fromPromotion` at any depth, which resolve in the consuming unit's
environment when its run resolves the bundle; any other source is an error
that names the fix, and the envelope and `x-nyl-reference` fields stay
literal. The definition's schema describes resolved values: admission treats a
position that holds a source as not yet known, and resolution validates the
value against the field's subschema. No schema keyword marks which fields take
sources, so every definition follows the one context table. Kyverno policies
admit declarations offline and read other resources only through the
declaration's `x-nyl-reference` closure, which is part of the admission
input.

Domain modeling also stands on its own. Definition, discovery, admission,
collection, resolution, and bundling need no unit, driver, Release, or
cluster; only adapting a bundle to a native tool needs a driver. `nyl get
resources -o yaml|json` exports the admitted catalog, and `nyl bundle` exports
a `ResourceBundle` for a selection made like a collection (a kind, labels,
scalar fields of the admitted `spec`, paths, or a unit's named collection) with its referenced resources and
provenance. Without `-e` the bundle lists its sources as unresolved and
exits 0; with `-e` they resolve read-only against current receipts, as `nyl
get output` resolves them. Neither command writes state or loads a driver, and
both run the code `reconcile` runs, so an export and a unit's bundle are the
same bytes. The bundle is a versioned contract with published schemas, which
lets other tools consume team declarations without adopting orchestration.

An Environment represents state and configuration, and that configuration may
be domain resources alone. Its literal `resourceSelector`, by labels, kinds,
and paths, decides which admitted resources are active in it; without one,
all are. Collections and exports in an environment select within its active
set, so a resource that leaves one environment's selection leaves its
collections there only, under the removal approval of that environment.
Per-environment content stays out: a resource that differs between
environments is declared once per environment.

A definition may declare a status schema: facts per environment, such as a
service's URL, kept in the environment's state and never in Git. Each field
has one writer per environment. The owning unit projects it from its outputs
in an `access: own` collection, as a view of its current receipt validated
when the receipt is recorded; otherwise `nyl resources status set` writes it
from outside, for one resource or from a document through the same pointer
mapping, under the environment's lease with provenance, and an optional
maximum age makes a stale value block its readers. `$fromResource` reads a
resource's spec or status wherever `$fromUnit` is valid, with the owner's
dependency edge when the status is projected, and `nyl get resources -e` and
`nyl bundle -e` include status.

The slices ship in this order: R1, definitions and the catalog with the
value-source context; R12, the standalone export, on which every later
consumer builds; R13, environment scoping; R2, collections in units; R14,
resource status; then R3 onward. Slice identifiers stay stable, so new
slices take the next free number.

Kubernetes Releases consume collections too, without orchestration, as
described in the [Release catalog design](design/release-catalog.md). The
Release becomes an inventoried resource: it can point at its manifests with
`spec.manifests` instead of holding them, with its own file remaining the
default, and an ApplicationGroup can select Releases by literal labels as
well as by path. Both modes stay, because path membership lets CODEOWNERS
decide who may join a group. A generated AppProject admits its members'
namespaces and rendered kinds, so label membership requires an AppProject
that derives nothing from its members, or Kyverno policies that admit each
Release and its rendered manifests with their trusted source. A Release reads
collections, never owns them, and can be instantiated once per domain
resource with `forEach`. Outside orchestration, a source in a collected
resource reaches the templates as an unknown value, which fails the render
only when a template reads it; an orchestrated `KubernetesPublication`
resolves it. A bundle carries the resources its members
reference, so a Release that reads GitHub teams also sees their
organization. The rules units and Releases share live in a pure
`nyl-collections` crate that both `nyl-render` and `nyl-orchestration` use,
so the two consumers cannot diverge.

### Promotion paths (M6, M11)

A PromotionPath is the explicit link between source selectors and target
bindings. Source and target may differ in unit names, input names, and document
shape; the path states the mapping. The
[promotion contract](design/promotion.md) defines PromotionPath and
PromotionRecord field by field, how states are chosen, the supersede check,
hotfix paths, and promotion from non-orchestrated targets.

M6 promotes between environments and records every promotion directly. M11
adds the rest of the contract: DeploymentTargets that no environment
orchestrates as promotion sources and targets, `nyl attest --target`, and
`changeGate: pullRequest`. They belong to their own milestone because they
reach outside orchestration (the ownership index, the publication tree's
reserved files, tree and direct commands) or need a forge integration. Until
M11, validation rejects `changeGate: pullRequest` and a target in `from` or
`to`.

```yaml
apiVersion: gitops.nyl/v1
kind: PromotionPath
metadata: {name: dev-to-prod}
spec:
  from: {environment: dev}
  to: {environment: prod}
  evidence: attested           # published | attested
  changeGate: none             # pullRequest from M11
  values:
    webImage:
      select: {unit: web-image, artifact: image, pointer: /reference}
```

- Target consumers name the value and, optionally, the path, never the source
  unit: `image: {$fromPromotion: {value: webImage}}`.
- The unit of promotion is one recorded state of the source: a transition
  commit pair that ties together the source commit, the desired documents, and
  the receipts with their artifacts. Evidence covers the whole source, not
  only the selected values, and mixed revisions block. A publication's
  attestations say what runs now, so they count only for its current
  receipt; a path that promotes only values takes each value from what its
  consuming Application runs.
- Evidence levels are `published` (receipts or publication commits) and
  `attested` (every required attestation passes for that state). `nyl promote`
  reads only evidence recorded beforehand, so it needs no cluster credentials.
- An environment whose `source` is `$fromPromotion` runs only source commits its
  path's source proved; values then carry only results that must not be
  rebuilt, such as image digests. Rollback is promoting an older state.
- Several paths may feed one environment. A supersede check refuses a
  promotion that would drop a fix another path delivered, which gives hotfixes
  a path of their own.
- From M11, a DeploymentTarget can be a promotion source without being
  orchestrated, and a target outside every environment can receive
  promotions, recorded in its own source; it can also follow another target
  through locked `$fromGit` bindings, without promotion.
- Native state is never promoted; each environment keeps its own Terraform
  backend and lock.

### Health evidence

Evidence beyond a receipt is an **attestation**: a named pass or fail result
about one unit's current receipt or an environment's recorded state, written by
the unit's driver during `reconcile` or when `nyl attest` asks it, or by people
and external systems through `nyl attest --name … --result …`. A
KubernetesPublication that declares `observe: {}` attests `accepted` and `healthy` from
Argo CD, matching each Application's running revision to the publication
commit that introduced it and listing them in the attestations' details.
Argo CD is read one of two ways, declared once in Git on the ArgoCDInstance
(`spec.access`): the Kubernetes API of its control-plane Cluster, through the
Cluster's declared local context and the kubeconfig the unit admits, or the
Argo CD API server, at a declared address with a token the unit admits. The
credential is never read from anywhere but the unit's admitted environment,
and an observation that cannot establish a result records nothing rather than
a failure. A target that declares the direct reconciler is read the same way
through Nyl's own release state in its Cluster (M10). Attestations are recorded where the credentials exist, typically in
CI, and decisions read the recorded evidence. Attestations are evidence for promotion
and dependents: a `dependsOn` entry or `$fromUnit` requires them with
`evidence: attested` or named `attestations`, and its consumer stays blocked
until the producer's current receipt has them passing, with no age limit
(`maxAttestationAge` belongs to promotion paths); drift, which `nyl detect-drift` records, is separate: it is a
reason for the next reconcile to act, not evidence. Argo CD health means Kubernetes considers the resources
ready, not that the application works; application-level checks are further
attestations. The [promotion contract](design/promotion.md#health-evidence)
defines attestations, publication matching, and coverage.

### State, evidence, and recovery

| State | Authority |
| --- | --- |
| Authored intent | Source Git |
| Desired units (with deletion and hold lifecycle) and promotion records | Desired-state Git ref per environment |
| Latest receipt and condition per unit, artifacts, latest drift records and attestations | Observed-state Git ref per environment |
| Terraform resource state | Terraform/OpenTofu backend |
| Credentials and private keys | Secret store or execution environment |
| Render cache | Disposable local storage |
| Execution coordination | A per-environment lease ref and disposable per-run checkpoint and signal refs, outside the desired and observed refs: custom `refs/nyl/<env>/…` refs by default, or a branch prefix; desired and observed state are branches by default |

Each Environment names a state repository (the source repository by default)
and a desired and an observed ref. They may be the same ref; the layout uses
fixed `desired/` and `observed/` directories either way. Desired state is
derived from source and evidence, so the reconcile runner writes it; review
happens on source changes and on promotions, whose pull-request gate targets
the desired ref. Separate refs keep that review and branch protection apart
from the frequent observed commits. Each receipt identifies the execution key
of the desired unit it executed. To keep the state refs reviewable, each
operation writes at most one transition commit per ref: a whole reconcile is
one commit, whose message carries a machine-readable summary and trailers
(operation, run ID, source commit, the state commits read, runner, evaluation
time, Nyl version), so history can be audited and replayed by machines.
Per-unit progress and crash recovery use the disposable run refs. Preserve the
distinction between rendered-file ownership, published desired state,
successful execution evidence, and current external observations. A matching
receipt proves success for particular inputs; it does not prove the system is
still healthy or free of drift. Rollback publishes a new forward desired
revision; it never rewinds a ref or observed history.

Every state identity uses its own local Git repository: direct local paths
are opened in place, a matching source checkout can be reused, and remote
identities use a cache repository. Online operations fetch and publish under a
remote lease. Offline operations use the same local repository without network
access; their receipts and checkpoints remain there, and online operations
refuse unpublished local work until it is recovered or explicitly discarded.
This keeps the source checkout independent from state identity and preserves
execution evidence across interrupted runs.

The lifecycle contract must address:

- Effects that succeed before receipt publication fails: inspect or resume
  safely; missing evidence does not imply that nothing happened.
- Competing or stale runners: Git compare-and-swap protects publication, while
  execution leases and native locks protect effects. A run's final state
  commit is pushed atomically with a check of its lease, so a run that lost
  its lease writes no state; its checkpointed results are imported by the next
  run.
- Timeouts and disconnected processes: represent uncertain completion and
  recover before blindly repeating an operation.
- Partial input: omission requests deletion only within a declared authoritative
  ownership set; selecting a subset is not an instruction to destroy the rest.
- Deletion: retain sufficient desired inputs and evidence for retry-safe teardown
  and fence it against a new incarnation of the same name.
- Ordering: creation dependencies do not automatically define safe replacement
  or decommissioning order. Units are torn down before the units they depend
  on, and drops and retentions follow the same reverse-dependency rule; the
  units a Kubernetes publication depends on also wait until its workloads are
  gone, per the publication's `teardownWait` strategy (observed removal, a
  fixed delay, or operator confirmation).
- Deletion defaults: `deletionPolicy` defaults to `Teardown` where a kind
  supports it, gated by `--allow-teardown` for omissions, so an accidental
  omission destroys nothing and is undone by restoring the unit. A declared
  `Retain` keeps a tombstone, so restoring a retained unit never re-runs it
  while its execution key is unchanged.
- Holds: a hold freezes a unit at the desired document its receipt was
  produced for, kept next to the receipt in state, so no decision reads Git
  history; a hold reaches a running run through its signal ref.

### Kubernetes rendering path

Clusters can explicitly borrow CRD schemas or the complete Kubernetes API
contract from another declared Cluster. Effective capabilities drive both
rendering and validation; destinations, values, and live connection settings
remain local. `nyl capture cluster` refreshes committed capabilities, including
which kinds are cluster-scoped, and vendors whole CRDs by default, with
capabilities-only overrides. A vendored CRD is the single record of its API
versions, scope, and schemas: the Cluster omits what the snapshot supplies, and
rendering fails rather than guessing when the snapshot is missing or stale.
Effective resource scopes let generated Argo CD AppProjects default to the
kinds a group actually renders. Project-configured
validators check final artifacts. Complete tree validation uses desired CRDs for
rendered resources by default, with an invocation opt-out; compatibility outside
the rendered input and upgrade ordering require separate handling. Builtin schema
policy selects disposable caching, vendoring of used schemas, or complete pinned
Kubernetes version directories with offline inventory verification.
Rendering emits inspectable artifacts even when validation fails and returns a
failing exit status; `render-tree --check` writes no output. Validation gates diff
calculation, application, and publication. These operations remain independently
usable without orchestration state. Validation findings and text/JSON exports
share structured resource results, schema origins, and authoring provenance.
Reports retain completed results on operational failure and distinguish invalid
resources from unchecked inputs; rendering caches retain the provenance needed
for identical reports on cache hits.

Scoped tree publication keeps one target-wide ownership boundary and
compare-and-swap transaction. Selected groups or Releases replace only their
published ownership; retained manifests supply complete-tree validation context.
Versioned Release metadata preserves mixed source provenance. The shared render
API exposes selection and the pinned publication base for orchestration callers;
a scoped result cannot establish target-wide source freshness. See
[partial publication](design/partial-publication.md). The KubernetesPublication
driver publishes the full target. The version 3 index records environment and
unit ownership and stays readable without an owner; scoped receipts and
promotion coverage need an explicit caller contract before the driver adopts
selection.

`nyl.toml` may sit at the repository root or beside the configuration in
`nyl/`, where Nyl finds it from the root. Local paths, such as ApplicationGroup
sources, unit sources, and `$fromFile`, share one resolver: relative to the
`nyl.toml` directory or `/`-rooted at the Git worktree, so Releases can live
beside `nyl/` as well as beneath it.

A Release bundle resolves `$fromInput` in each resource right after its file
is parsed, before lookup detection, cache decisions, and namespace defaults
read it; the Release's inputs are part of the Release and target cache keys,
and the resolved chart values part of the Helm cache key.

Kubernetes normalization, namespace handling, deduplication, and policy
processing belong to this path. Every input affecting rendered bytes, including
resolved Release inputs, participates in dependency recording; cache entries are
disposable and never establish execution success.

Kubernetes delivery is chosen by the DeploymentTarget, never by the unit that
places it, and the choice is always written down (`reconciler` is required and
has no default): publication for an external reconciler
(`reconciler: {argocd: …}`), publication plus observation of it (`observe: {}`),
or the **direct reconciler** (`reconciler: {direct: {}}`, M10), where Nyl applies the target's
Releases to its Cluster itself. Observing Argo CD never authorizes Nyl to apply
or prune its workloads; a direct target has no Argo CD, so nothing else
applies them. The direct reconciler reuses `nyl apply`'s mechanics (server-side
apply, pruning by release state, the `Prune` and `Delete` sync options, the
Namespace policies) through one implementation in `nyl-render` that the command
and the publication driver both call, and keeps the invariants of the Argo CD
path:

- The tree is still published, without Applications, AppProjects, or a catalog,
  as the receipt, the provenance record, and the input of promotion. Git is
  published first and the cluster applied second, so the cluster never runs
  bytes no commit holds, and a release revision cites its publication commit.
- Credentials come only from the unit's admitted `KUBECONFIG` and the Cluster's
  declared `live.context`; the context's server must match the declared
  destination.
- The release state in the cluster records the owning unit incarnation and the
  publication it was applied for, and a Release is fenced like a published
  prefix: another existing owner, or a manual `nyl apply`, is refused. A
  target's reconciler is part of the publication's identity, so switching one
  is refused, never an edit.
- `observe: {waitHealthy: {timeout}}` makes a reconcile wait for health, for the
  direct reconciler and both Argo CD access methods alike: it polls the
  target's reader with backoff on the injected clock and records the same
  `accepted` and `healthy` attestations as `nyl attest`, or fails retryably on
  the timeout. Without it, reconcile does not wait.
- `observe: {}` reads Nyl's own release state and the rollout status of the
  workloads through a second `ReconcilerReader`; the shared evaluation, the
  attestations, and the teardown wait do not change, and teardown deletes in
  the cluster in two phases behind `teardownWait`, keeping the Namespaces that
  hold the release state until the wait ends.

Nothing in the engine, the state formats, or the CLI workflows knows the
direct reconciler: it belongs to the target's declaration, to `nyl-render`, and
to the publication driver. The
[contract](design/orchestration-core.md#direct-reconciler) has the details and
the open questions.

## User and machine interfaces

Preserve `nyl render`, `diff`, `apply`, `render-tree`, and `publish-tree` with their
Kubernetes meanings. Release inputs extend them without new required flags.

The pure Python `nyl` client invokes the installed CLI's single-file `render`
entry point and inspects its emitted manifests. Rust owns configuration,
validation, rendering, and caching; Python holds no orchestration state or
render cache. Full-tree inspection requires a documented manifest inventory,
because publication trees also contain ownership indexes and state files.

`nyl comment upsert` publishes supplied Markdown as a sticky PR/MR comment on
GitHub, GitLab, or Forgejo. Report generation remains separate from posting;
comment keys and authenticated account ownership require no orchestration state
or Nyl project configuration.

`nyl reconcile -e <environment> --worktree` runs uncommitted changes, including
Git-visible untracked files. Nyl captures the files once so discovery, planning,
and execution all use the same inputs. The snapshot preserves internal symlinks
without following them; declared input paths still cannot traverse symlinks.
The run saves its snapshot in the configured state repository before executing
units, so another clone can recover or tear down the exact deployment. `--local`
keeps that state in the local clone instead. Snapshot history remains available
as long as its state history is retained; automatic cleanup is not implemented.

Worktree reconciliation selects one environment. Units with explicit source pins
keep those revisions, and Kubernetes publication requires committed source.

Unit progress and labelled tool output stream on stderr. Public tool lines are
indented; explicit output options can hide them or append masked per-unit logs
to local files. Summaries follow dispatch
order, with dependency order for units that did not run and consumers first for
teardown. JSON reports retain a keyed units map and provide the summary order
separately.

Orchestration commands are top-level, because it is all GitOps. The
[orchestration core contract](design/orchestration-core.md#commands) specifies
their effects, options, and exit categories; a rename changes the contract:

```bash
nyl update source-locks --check
nyl plan -e dev
nyl reconcile -e dev [--unit …] [--approve …] [--allow-teardown]
nyl status -e dev
nyl detect-drift -e dev
nyl attest -e dev
nyl promote dev-to-staging
nyl teardown -e dev --unit web-image [--hold]
nyl hold -e dev --unit web-image --reason "incident 4711"
nyl resume -e dev --unit web-image
nyl recover -e dev --unit seed --retry
nyl state forget -e dev --unit worker   # drop a retained tombstone, resources untouched
nyl get units                        # declarations
nyl get units -e dev                 # state of an environment
nyl get output network/vpcId -e dev
nyl get artifact web-image/image -e dev --pointer /reference
nyl get promotions -e staging
nyl delete unit web-image            # removes the declaration from source
```

`nyl get` reads source without `-e` and an environment's state with it; `-o
yaml` returns exact persisted documents, and `get output` and `get artifact
--pointer` return single values that resolve exactly like `$fromUnit`
references, failing when those would.

`nyl release` (Kubernetes release history) and `nyl delete` (source editing)
keep their meanings. `nyl create` and `nyl delete` gain environments,
environment groups and templates, units, and promotion paths; `nyl get` covers those declarations and, with `-e`, an
environment's units, outputs, artifacts, and promotions. Deleting a unit
declaration is the GitOps way to remove it, handled by the next `reconcile` under its deletion
policy.

| Operation | Contract |
| --- | --- |
| plan | Preview effects and unresolved inputs without executing |
| reconcile | Resolve source into desired state and drive ready units through dependency waves |
| status | Inspect intent, evidence, progress, promotion lineage, and blockers |
| detect-drift | Check whether current receipts still hold and record drift without writing receipts; the next `reconcile` repairs drifted converging units by default (`driftRepair`), and `reconcile --detect-drift` checks and repairs in one run under one lease |
| promote | Move a proven source commit and selected values into the target environment, or open a change for review |
| teardown | Tear down a unit: complete a deletion, replace a selected unit, or with `--hold` keep it down |
| hold / resume | Freeze a unit so no changes to it are reconciled, without touching its resources; resume lifts the freeze |
| recover | Clear an uncertain condition or non-retryable failure for re-execution, with a recorded reason, or import the run of a broken lease without executing |
| attest | Ask drivers to attest current receipts, such as Argo CD acceptance and health, or record an external attestation for a unit's current receipt or an environment's state |
| state init / move / forget / delete | Create state, relocate it and retire the old location, drop a unit from state without touching its resources, or remove an environment's state after its units are torn down |
| state reset / restore | Guarded discard of local receipts to follow remote state, or restore historical content in forward commits |
| lease break | Declare a dead lease holder gone so the next run takes over at once |
| build | Run a unit's `build` capability from the current worktree without writing state |

Avoid a second meaning for `apply`. Specify command effects, selection defaults,
non-interactive behavior, deadlines, and exit categories before stabilizing the
CLI.

A plan with unavailable upstream outputs is incomplete and must say so. Preview
values cannot become execution inputs. `reconcile` runs newly unblocked
dependents in further waves of the same run; `--unit`/`--units` restricts
execution, and units with `approval: manual` run only when named with
`--approve`. Teardown caused by omission requires `--allow-teardown`. Exit
categories distinguish converged (0), error (1), waiting (2), failed (3), and
uncertain or lost lease (4). Do
not promise execution of an approved native plan unless the driver preserves and
validates that exact plan and its input/state preconditions.

Inspection explains desired revision, matching or stale evidence, the precise
dependency or promotion blocking progress, execution owner, and when external
state was last verified. Do not collapse recorded success and current health
into one status. Human tables and machine output derive from the same snapshot.
Keep machine output on stdout and human diagnostics on stderr, with versioned
structured results.

## Milestones and acceptance criteria

Each milestone's items and exit criterion are on the
[Orchestration roadmap](https://niklasrosenstein.github.io/nyl/orchestration/roadmap/#milestones), with M9's slices
on the [Domain modeling roadmap](https://niklasrosenstein.github.io/nyl/domain-modeling/roadmap/).

## Open decisions

Resolve these at the milestone where they affect implementation; they are not
reasons to delay independent work.

| Decision | Needed by |
| --- | --- |
| Command unit isolation beyond the declared environment | M7 |
| Built-in approver lookups beyond GitHub, starting with GitLab protected-environment approvals | After M3 |
| Additional image build backends and registry-specific image deletion | After M4 |
| Signed state and publication commits (GPG/SSH): Git's signing configuration or a project setting, CI keys beside `[git]` credentials, and a stable error when a required key is missing | After M3 |
| Continuous runner ownership and observation cadence | M7 |
| Provider capability/configuration schema and first GitLab adapter limits | M8 |
| Trusted dispatcher policy and normalized admission authorization evidence | M8 |
| Shared-run CI coordinator/worker protocol, fencing, liveness, and recovery | After M8, before distributed execution |

## Implementation reference points

- [Implementation architecture](design/implementation-architecture.md): crate
  boundaries, pure decisions, rule ownership, and scenario tests for M2–M7
- [CI execution adapters](design/ci-execution.md): dependency graph export,
  separate unit jobs, observability, and the distributed-execution boundary
- [Reference scenarios](design/reference-scenarios.md): end-to-end acceptance
  scenarios for M3–M5, runnable without hosted repositories, CI, or pull
  requests, and the scenario file format
- [Promotion and health evidence](design/promotion.md): PromotionPath,
  PromotionRecord, state selection, attestations, and observation for M5–M6
- [Walkthrough scenarios](crates/nyl-cli/tests/scenarios/walkthroughs/): the M1 exit
  criterion as executable scenarios
- [Value sources](design/declarative-value-sources.md): the `$from…` model,
  its contexts, and the shared resolver
- [Domain modeling](design/domain-resources.md): the M9 proposal
  for team-owned declarations as unit inputs
- [Release catalog](design/release-catalog.md): Releases as inventoried
  resources, label membership, and collections in rendering, part of M9

- [Nyl rendering session and bundle](crates/nyl-render/src/render/session.rs)
- [Nyl components](crates/nyl-render/src/components/mod.rs)
- [Kubernetes GitOps resource model](crates/nyl-render/src/resources/gitops.rs)
- [Source-lock updates](crates/nyl-cli/src/cli/commands/source.rs)
- [Rendered-file ownership reconciliation](crates/nyl-render/src/gitops/reconcile.rs)
- [Rendered-tree publication](crates/nyl-cli/src/cli/commands/publish_tree.rs)
- [Git worktrees](crates/nyl-render/src/git/worktree.rs)
- [Direct Kubernetes application](crates/nyl-cli/src/cli/commands/apply.rs)
- [Kubernetes release state](crates/nyl-render/src/kubernetes/state.rs)
- [Direct reconciler](design/orchestration-core.md#direct-reconciler): the M10
  contract for applying a target's Releases through the publication unit

These are navigation aids, not frozen API guarantees.

