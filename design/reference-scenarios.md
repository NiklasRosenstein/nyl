# Reference scenarios

**Status:** acceptance scenarios for M3–M6. The first three run in both
tiers since M5; scenarios 4 and 5 (promotion and a hotfix) are written for
M6 and run once the harness reaches it. See [ROADMAP.md](../ROADMAP.md),
the [orchestration core contract](orchestration-core.md), the
[infrastructure units contract](infrastructure-units.md), and the
[implementation architecture](implementation-architecture.md).

Three scenarios describe the workflows orchestration exists for, end to end:

1. **Platform environment:** OpenTofu, an OCI image, and a Kubernetes
   publication consuming both, reconciled, changed, and decommissioned.
2. **Preview closed with its pull request:** an instance created for a pull
   request, updated, and removed when the pull request is squash-merged.
3. **Preview expiry:** instances that are abandoned are removed by scheduled
   maintenance, while active ones survive.

Each scenario is a sequence of Git operations, clock changes, and `nyl`
invocations with expected results. Pull requests, CI jobs, and hosted
repositories are stand-ins: a pull request is a branch, a CI job is one `nyl`
invocation in a fresh clone at a commit, and every repository is a local bare
repository. Orchestration only ever sees commits, refs, and commands, so the
scenarios prove the workflows without external services.

The scenarios are acceptance criteria, not tutorials: each step names the
user-visible result it proves. They also become the worked examples in the
documentation.

## Test world

Everything lives in one per-test temporary directory, as the existing
`render_tree_test.rs` tests do with local bare repositories:

| Real world | Stand-in |
| --- | --- |
| The project's repository | One bare `project.git` holding `main`, pull request branches, the deploy branches, and the state refs, plus a working clone |
| Pull request | Branch `pr-<n>`; an update is a commit on it |
| Merge | Squash commit on `main`, then deleting the branch |
| CI job | One `nyl` invocation in a fresh clone of `project.git` at the job's commit |
| Container registry | Tier 1: fake. Tier 2: a `registry:2` container on an ephemeral port |
| Terraform backend | OpenTofu's `local` backend with a path inside the temporary directory |
| Cloud resources | Only the built-in `terraform_data` resource and outputs, so no provider is downloaded |
| Argo CD and the workload Cluster | Tier 1: a scripted fake observer for `FakePublication`'s `observe` wait and its `attest` (`argocd` steps), and scripted observed values for it; the real driver reads its observed values through the same script in tier 1 (its readings of Argo CD and of the workload Cluster are tested against local fakes of the Kubernetes API and the Argo CD API server). A publication that does not declare `observe` needs none |
| Time | An injected clock (see [Clock](#clock)) |

### Tiers

The same scenario files run in two tiers. M3's executable platform slice is
`crates/nyl-cli/tests/scenarios/reference/platform/scenario.yaml`: dependency waves,
output inspection, no-op repetition, isolated source changes, selector mistakes
and restoration, and decommissioning through a manually confirmed publication
teardown that preserves an operator-owned file. M4 runs its image and
infrastructure units with the real tools in tier 2. M5 adds the preview
scenarios (`reference/preview-closed` and `reference/preview`) and runs them,
with the platform scenario, in both tiers with the real
`KubernetesPublication`. M6 adds scenario 4 (`reference/promotion`) and
scenario 5 (`reference/hotfix`), which promote between environments, and
scenario 6 (`reference/helm-preview`), which deploys a Helm chart through
value sources.

Run the harness from the repository root:

```sh
cargo test -p nyl-cli --test scenario_harness_test
cargo test -p nyl-cli --features tier2 --test scenario_harness_test
```

Tier 2 enables `test-clock` and registers no fake kinds: image, infrastructure,
and publication units use the real built-in drivers; tier 1 keeps its scripted
fakes. Tier 2 runs each command as a separate binary process in a fresh checkout with its own
home and explicit Git identity, passes time and admitted variables to that
child only, and checks the same reports, state commits, and publication trees
as tier 1. Scripted drivers, fault injection, pauses, and steps marked
`tier: 1` remain exclusive to tier 1. Tier 2 runs no `attest`, `observe`, or
observe-wait step, because there is no Argo CD or workload Cluster to read: the
scenarios that do are tier 1 only.

The tiers are:

- **Tier 1, always in CI.** The scenario harness runs orchestration in-process
  with the real Git `StateStore` on the local bare repositories and a scripted
  fake Argo CD observer that reports, per step, that Applications exist, are
  gone, or cannot be read, and what each one runs and its health. Drivers are the real ones where they exist and fakes
  otherwise, see [Fake kinds](#fake-kinds).
- **Tier 2, the real tools.** The same steps run the real `nyl` binary as
  separate processes. The real `tofu` and `docker buildx` run against each
  scenario's own `registry:2` container on an ephemeral loopback port. The
  publication driver is the built-in `KubernetesPublication`, pushing to the
  scenario's Git repository. Tier 2 scenarios compile only with
  the `tier2` Cargo feature; a missing `tofu`, `docker buildx`, or registry
  fails the test instead of skipping it, so a passing tier 2 always ran. A dedicated CI job with the
  tools installed (OpenTofu 1.13.2, Terraform 1.9.8, Helm, Docker with Buildx, and
  `registry:2` pulled before the tests) runs the native driver tests and
  `cargo test -p nyl-cli --features tier2 --test native_tools_test --test scenario_harness_test`, and is required
  for merging from M4 on. The two-tier scenarios need nothing else: Argo CD is
  never read in tier 2, because the scenarios that observe it script their
  observer and run in tier 1 only, and a publication in `publish` mode reads
  nothing from a cluster. The normal operating-system matrix runs
  `--features nyl-cli/test-clock,nyl-cli/test-kinds` without native tools, while lint
  still compiles all features. Tests never read environment variables to decide
  whether to run.

- **Tier 3, a real cluster.** The `nyl-e2e` suite (`crates/nyl-e2e`) runs one
  scenario against a kind cluster, a local registry, and a Git server that both
  the host and the cluster reach, with each reconciler: Argo CD read through the
  Kubernetes API (`argocd-kubernetes`), Argo CD read through its API server with
  a token (`argocd-api`), and Nyl's direct reconciler (`direct`). The real binary builds an image, applies OpenTofu, and publishes a
  Release that consumes both; the suite then makes the reconciler run it, checks
  `attest` and `observe`, changes an input, reconciles again, and tears down
  with the `observe` wait. Argo CD is therefore read for real here, which tiers 1
  and 2 never do. The `e2e` job of `ci.yaml` runs it per variant; it is not part
  of `cargo test --workspace`, which runs only the suite's own unit tests.
  Running it locally: [`crates/nyl-e2e/README.md`](../crates/nyl-e2e/README.md).

### Fake kinds

Test-only kinds in `units.test.nyl/v1` stand in for built-in kinds that do not
exist yet in a milestone, so each milestone runs the whole platform scenario.
Each implements exactly the driver trait and capabilities of the kind it stands
in for:

| Fake kind | Stands in for | Behaves like |
| --- | --- | --- |
| `FakeImage` | `OciImage` | Returns a digest derived from the execution key; publishes a `ContainerImage` artifact; declares `build` |
| `FakeInfra` | `OpenTofu` | Keeps resources and outputs in a JSON file per backend key; reports plan and destroy digests for `bind: plan`; tears down |
| `FakePublication` | `KubernetesPublication` | Publishes through the same code as the real driver, and adds scripted outcomes, `observe: {}`, and scenario-declared teardown settings; runs both teardown phases against the fake observer; with `observe: {}` it records the reconciler facts and declares `accepted` and `healthy` as the real driver does, and attests the fake observer's reading through the real driver's path from a reading to those attestations; its `nyl build` is the real driver's |

The scenario files name the real kinds; the harness maps them to fakes where a
scenario scripts them. Tier 1 keeps the fakes for images and OpenTofu even
after the real drivers exist, so it never needs the tools. `FakePublication`
stays because a scenario can script a publication's outcome and answer
`observe` with the fake Argo CD observer, which the real driver reads from Argo CD instead (its readings and attestations are tested against local fakes, not scripted per scenario); every
reached scenario also runs in tier 1 against the real
`KubernetesPublication` driver (fake images and infrastructure around it), so
the walkthroughs and the reference scenarios hold the real driver to the same
checks. The real driver's observed values are the one live read it cannot
make in tier 1: they go through the scenario's `observe` script, like the fake's. The reference project's target is
teardown-ready (its catalog prunes and its Namespaces are deleted with their
Application), because the real driver reads readiness from the rendered
target.

Observing a real Argo CD (`observe: {}`) needs a cluster and stays a manual check.
The real driver's two ways of reading it (the Kubernetes API and the Argo CD
API server) run against local HTTP fakes on an ephemeral port in the driver's
and the command's tests; tier 1's fake observer covers the wait's decisions.

### Clock

Expiry and `delay` waits depend on time, and tests must not sleep or read the
global clock.

- Tier 1 passes a fake `Clock` to orchestration. A `delay` wait advances the
  fake clock instead of sleeping.
- Tier 2 builds `nyl` with a `test-clock` Cargo feature. Only with that feature,
  `nyl-cli` reads the current time from `NYL_TEST_NOW` and turns waits into
  clock advances. Tests set the variable per child process, so they stay
  parallel-safe. Release builds have no clock override. A wait advances the
  clock of its own process only, so a scenario that asserts a time after a
  wait sets the clock first (`clock: {set: ...}`), which both tiers share.

### Scenario files

Scenarios live under `crates/nyl-cli/tests/scenarios/`, one directory each:
`reference/<name>/` for the whole workflows below, `walkthroughs/<name>/`
for the [orchestration core walkthroughs](orchestration-core.md#walkthroughs)
and the other contract walkthroughs, `recovery/<name>/` for the
[crash-injection scenarios](#crash-injection), and `examples/<name>/` for the
projects the documentation's guides present, such as the
[end-to-end example](../docs/src/content/docs/orchestration/end-to-end-example.md),
whose commands run here in both tiers so the guide cannot drift from the product.

```text
platform/
  project/                 # the source tree committed as the first commit of main
  scenario.yaml            # steps
  patches/                 # file changes applied by `commit` steps
```

```yaml
contract: design/orchestration-core.md#walkthroughs   # the rules the scenario proves
milestone: M3                                         # first milestone whose harness runs it
steps:
  - commit: {branch: main, message: "Change the web page", apply: patches/web-page}
  - nyl: [reconcile, -e, dev]
    exit: 0
    expect:
      executed: [web-image, kubernetes]
      current: [network, database]
      deploy: {branch: deploy, contains: ['dev/web/**'], unchanged: ['dev/_nyl/catalog/**']}
  - clock: {advance: 8d}
```

Top-level fields are `contract`, `milestone`, optional `tiers` (default
`[1, 2]`), optional `project` (default `project/`, a path relative to the
scenario directory, so scenarios can share one project), optional
`publication` (`real` to run in tier 1 with the built-in publication driver
only, for a scenario that depends on the settings that driver derives from its
render, which the test kind states in its declaration instead; `fake` to run
it with the test kind only, for a scenario that scripts the publication's
reconcile outcome, which the built-in driver, running for real, cannot be made
to give; default both),
and `steps`. Before
the first commit, the harness replaces `%SCENARIO_TMP%` in project and patch
files with a per-scenario temporary directory, `%PROJECT_URL%` with the URL
of `project.git`, and `%REGISTRY%` with the registry's host and port. Besides
`PATH` and the Docker selectors, the harness admits `KUBECONFIG`, naming a file
that does not exist: a unit that declares `observe: {}` admits it for `nyl attest`, and an
admitted variable must be set wherever the unit runs, while no scenario reads
Argo CD. The
harness knows every step kind and field this format documents, including those
of later milestones, and validates every scenario against them at every
milestone. It runs only the scenarios whose `milestone` it has reached and
fails on a field or step kind the format does not document, so the files cannot
drift from the format. A later milestone's step kinds are added to the format,
and to the harness's validation, together with the first scenario using them.

| Step | Effect |
| --- | --- |
| `commit: {branch, message, apply, delete}` | Copies the files under `apply` over the working clone, removes the paths in `delete`, commits, and pushes. From M6, `%COMMIT(<revision>)%` in an applied file is that revision's commit in `project.git` before the step, such as the lock of a `$fromGit` binding; the branch may be one a `nyl` step created, such as a publication branch a tool writes state back to |
| `branch: {name, from}` | Creates and pushes a branch |
| `squash-merge: {branch, into}` | Squash-merges and pushes, keeping the branch |
| `merge: {branch, into}` | From M6: merges with a merge commit (`--no-ff`) and pushes, keeping the branch, so every commit of `branch` becomes an ancestor of `into` |
| `delete-branch: <name>` | Deletes a branch in `project.git` and prunes what no ref names anymore, as a host does, so a commit only that branch carried can no longer be fetched |
| `clock: {advance: <duration>}` or `{set: <timestamp>}` | Moves the injected clock |
| `nyl: [args…]` | Runs one `nyl` invocation in a fresh clone at the tip of `main`, or of `at: <branch>`; `exit` and `expect` check its result. The orchestration commands run in-process in tier 1; any other command, such as `publish-tree`, runs as the binary in both tiers, and `expect` then reads its files and output, not a report |
| `driver: {unit, operation, outcome, category, retryable, outputs, times}` | Tier 1: scripts the fake kind standing in for `unit` for its next `times` (default 1) calls of `operation` (`plan`, `reconcile`, `detect-drift`, `teardown`, and from M5 `observe`), returning `outcome` (`succeeded`, `failed`, `uncertain`, and for `detect-drift` also `drifted`); `observe` returns `succeeded` with the observed values in `outputs`, `pending`, or `failed` without a category; from M6, `verify-artifact` answers `nyl promote`'s check that an artifact of the unit's receipt still exists: `succeeded`, or `failed` (gone) without a category |
| `argocd: {target, all: {runs, health}, releases: {<group>/<release>: {runs, health}}}` | Tier 1, from M6: what the fake Argo CD reports for the target's generated Applications from now on, until the next `argocd` step for it. `all` covers every Application, the catalog Application included, that `releases` does not name. `runs` is the `id` of an earlier `nyl` step whose run published what the Application runs (the publication commit that run's receipt for the target records), or `unmatched`, a revision no publication of the target matches; `health` is `Healthy` (default), `Progressing`, `Degraded`, or `Unknown`. The fake publication's `attest` turns the report into a reading and attests through the shared matching, so `accepted`, `healthy`, and their per-Application details are the real rules'. Every Application reports the source Nyl generated, and nothing is being deleted; a target no `argocd` step scripted cannot be read, so its attestations are unknown. The harness takes the publication commit from the `PublishedTree` artifact of the target's publication unit in the observed state the step with that `id` wrote, and makes `unmatched` real on the publication branch: a commit that edits the directory of each Application that runs it outside Nyl, which it reports, then a commit that restores the directories. The restore commit is no publication, so a later publication commits over it as usual, and an Application reported running it would match the publication before it, whose tree it restored. A `releases` key that names no Release of the target is an error. A scenario with `argocd` steps sets `publication: fake`, because the built-in driver reads a real Argo CD |
| `file: {path, content}` | Changes a file beneath the scenario's temporary directory, standing in for a change made outside Nyl, such as drift; Command units reach that directory through `env.passthrough: [SCENARIO_TMP]` |
| `fault: {point, unit}` | Tier 1: the next `nyl` step dies at `point`, as a forced kill would: `after-effect` or `before-checkpoint` of `unit` (required); `before-lease-update`, where `unit` is optional and names the phase that starts that unit's batch, and without it the first phase; or `before-push` (no `unit`). That step has `killed: true` instead of `exit`, and fails when its fault never fired |
| `nyl` with `id` and `pause: {point, unit}` | Starts the invocation and returns once it reaches `point` (`executing` a unit, `waiting-lease` before a `--wait-lease` poll, or a fault point), leaving it running; the commits other steps write meanwhile do not count toward its `commits` |
| `resume: <id>` | Lets a paused invocation continue and waits for it; `exit` and `expect` check its result |
| `ref: {delete: <ref>}` | Deletes a ref in the state repository, as someone with push access could |
| `ref: {set: <ref>, to: <branch>}` | Points a ref of `project.git` at the tip of a branch, such as the `refs/pull/<n>/head` a host keeps for a pull request after its branch is deleted |

`expect` holds only user-visible results:

| Key | Checks |
| --- | --- |
| `executed`, `current`, `ready`, `blocked`, `failed`, `uncertain`, `awaiting-approval`, `pending-teardown`, `tearing-down`, `retained`, `removed`, `released`, `held`, `drifted` | Exactly the units with that outcome in the operation's report, so `executed: []` asserts that nothing executed; a key that is not given is not checked. The outcome is each unit's `result` in a reconcile report and its `state` in a plan or status report (`UnitReport::outcome_name`). For a reconcile that wrote a transition commit, the commit summary's `units:` block must list the same sets |
| `recovered`, `imported`, `driftRepaired`, `reapplied`, `observationsChanged` | The summary's lists of the same name (for `reapplied` and `observationsChanged`, their units), and the report's |
| `drift-checks` | What `reconcile --detect-drift` found, per unit (`clean`, `drifted`, `unknown`, `unsupported`): exactly the units named carry a `driftCheck`, in the report and, when the step wrote a transition commit, in its summary; `{}` asserts that no unit was checked |
| `lease-broken` | Whether the transition commit records a lease break under `leaseBroken` |
| `outcome` | How a state operation such as `hold` or `resume` ended: `done`, `unchanged`, or `refused`; for `promote` (M6), `unchanged` when the path's record already names the chosen state and supplies every value, so nothing was written |
| `commits` | New commits per state ref, such as `{desired: 1, observed: 1}`; `{desired: 0, observed: 0}` for an operation that writes nothing |
| `units` | Per unit, from `nyl get unit <u> -e <env> -o json`: `lifecycle`, `condition`, `receipt` (`current`, `stale`, `none`), and `uid` (`same` or `new`, relative to the previous step that saw the unit, or `none` for a held marker or a unit held without an incarnation); from `nyl status`, `condition-state` (the condition shown next to the unit's state, or `null`) and `drift: {result}` (the latest drift record shown) |
| `codes` | Stable error and warning codes the invocation reported |
| `messages` | Text the invocation printed on stdout or stderr: each entry is a substring, such as a name a message must give |
| `get` | `{args, value}` or `{args, json: {<pointer>: <value>}}` for a `nyl get` invocation after the step |
| `deploy` | Files on a deploy branch after the step: `contains` (patterns that match a file), `unchanged` (the files that match are the ones the step started with), `absent` (patterns that match no file), and `mentions` (per file pattern, texts that appear in at least one matching file: a literal, or the arguments of a `nyl get` invocation, whose value must appear) |
| `keep-refs` | The keep refs of preview instances in `project.git` (`refs/nyl-keep/`): `count`, how many exist, and `kept`, revisions such as `pr-124` whose commit has one |
| `source` | The commit a reconcile ran its environment at, as a Git revision of `project.git` |
| `promotion` | The PromotionRecord a `promote` step wrote, read where its path keeps it (`record`: `state`, the default, reads the target environment's `desired/promotions/<path>.yaml`; `source` reads the Environment's `source.promotion.promoted` block at the tip of the branch the step ran at), or for `--dry-run` the record the report shows it would write, under its top-level `record`. Keys not given are not checked: `path`; `sequence`; `sourceCommit` as a Git revision of `project.git` such as `main~1`, or `null` for a path that promotes only values; `from.run` as the `id` of the `nyl` step whose run recorded the promoted state, `from.environment` (not given: the path's `from`), and `from.desiredCommit` and `from.observedCommit` (usually `%STATE(<id>)%` and `%OBSERVED(<id>)%`); `values`, exactly these names, each `equals` a literal or the value a `nyl get` invocation prints, and `state`, the `id` of the step whose run wrote the value's own state (not given: the record names none, so the value came from `from`); `evidence` with `level`, `override`, and exactly the `attestations` used as `<unit>/<name>` or `environment/<name>`; `superseded`, exactly these commits in commit order, each a revision of `project.git` with its `reason` and, when given, its `repository`; `artifactsVerified`; `requested.reason`; `ignoredAttestations`, exactly these entries, each `{attestation: <unit>/<name> or environment/<name>, reason}`; and `excludedDeployments`, exactly this map of unit to deployment names, the ones the path's `coverage` excluded |

A `promote` step's `commits` count the refs of the environment its path
promotes into, which the harness reads from the PromotionPath at the step's
checkout; every other step's count those of its `-e` environment, or dev's.
For a `promote` step that gives `commits`, the harness also checks that no
other state ref of `project.git` changed, the source environment's
included, since promotion only reads its source.

#### Argument placeholders

From M6, the runner replaces placeholders in a `nyl` step's arguments, in
the arguments of every `nyl get` invocation its `expect` names (`get`,
`deploy.mentions`, `promotion.values`), and in the string values `get.json`
compares, before the step runs. They name what a scenario cannot write down
in advance:

| Placeholder | Replaced by |
| --- | --- |
| `%STATE(<id>)%` | The desired-state commit the `nyl` step with that `id` wrote, or its observed-state commit when it wrote no desired one; `nyl get --state-revision` and `nyl promote --state-revision` accept either |
| `%OBSERVED(<id>)%` | The observed-state commit the `nyl` step with that `id` wrote |
| `%COMMIT(<revision>)%` | The full commit ID of a revision of `project.git`, such as `main~1` or `release/prod`, resolved when the step runs |
| `%PLAN-DIGEST(<environment>/<unit>)%` | The `changeDigest` that `nyl plan -e <environment> --unit <unit> -o json` reports for the unit at the step's checkout, for `--approve <unit>=<digest>` under `requireDigest`; in tier 2 that `plan` runs through the binary, like every step there |

A `commit` step replaces `%COMMIT(<revision>)%` in the files it applies, and
no other placeholder, because the rest name `nyl` steps.

The runner expands them as the step starts, so a `%PLAN-DIGEST%` or `%STATE%`
in an `expect` names the state before the step, not after it. The revisions a
`promotion` expectation names (`sourceCommit`, `superseded`) are not
placeholders and resolve after the step, when its commits exist, so
`main~1` is the commit before a promotion commit it made on `main`.
`%STATE(<id>)%` of a step that wrote only an observed commit is that
commit, which never equals a record's `desiredCommit`. `%PLAN-DIGEST%` runs
its `plan` with no fault armed, so a scenario does not script a `plan` driver
outcome directly before a step that uses it. A `promote` step that gives
`commits` also leaves every branch of `project.git`, every lease and every keep
ref unchanged, except the target environment's own state refs and, for
`record: source`, the branch the step ran at; a `--dry-run` leaves all of them
unchanged. The harness reads the default state layout only.

Validation rejects an unknown placeholder, a `%STATE(…)%` or
`%OBSERVED(…)%` that names no earlier `nyl` step, and placeholders in a
scenario whose milestone is before M6. The same applies to the string
values `get.value` and `get.json` compare and to `promotion.from`'s commits.

Tier 2 also checks the registry's manifests and `tofu output`. Both tiers read
the same file. `driver`, `fault`, `argocd`, and `pause` steps are tier 1 by kind, and a
step that depends on one, or on a scripted observer response, carries
`tier: 1`.

### Crash injection

The `recovery/` scenarios kill one `nyl reconcile` of the walkthroughs'
project at each killable fault point and check how the next run takes over,
as [Runs and leases](orchestration-core.md#runs-and-leases) describes. Each
runs `state init`, the fault, the killed reconcile, a reconcile one minute
before the dead run's deadline that exits 2 with `NYL-LEASE-HELD` and writes
nothing, and, past the deadline, a reconcile that exits 0 with one desired
and one observed commit and every unit current:

| Scenario | Fault | Deadline left behind | `imported` | `recovered` | `executed` |
| --- | --- | --- | --- | --- | --- |
| `after-effect` | `after-effect` of `network` | wave 1: 60m + 10m | none | `network`, `web-image` | `database`, `kubernetes` |
| `before-checkpoint` | `before-checkpoint` of `web-image` | wave 1: 60m + 10m | `network` | `web-image` | `database`, `kubernetes` |
| `before-lease-update` | `before-lease-update` of `database` | the resolution before it: 30m + 10m | `network`, `web-image` | none | `database`, `kubernetes` |
| `before-push` | `before-push` | the last resolution: 30m + 10m | all four units | none | none |

A run resolves again before each wave, and that resolution phase renews the
lease for `resolutionTimeout`, so a kill after a resolution leaves its
deadline rather than the previous wave's.

`observed-value-before-dependent` runs the `observed-value` walkthrough's
project instead: the run is killed before the lease update that starts `dns`,
after `kubernetes` executed and its address was read. The next run imports
`kubernetes` with that value (its own read fails) and executes `dns` on it,
exiting 0 with `NYL-OBSERVATION-FAILED` listed and the value still readable
with `nyl get observation`.

### M8 CI conformance steps

The [CI execution contract](ci-execution.md) adds these step kinds, exercised
against GitLab graph rendering and an in-memory adapter. The harness validates
them from M3 on and executes them from M8. Each invocation takes a fresh clone
and uses the real core/state implementation with fake authorization and drivers
in tier 1. Admission `id`s are harness aliases for captured generation IDs,
never caller-selected production IDs.

| Step | Effect |
| --- | --- |
| `ci-admit: {id, rollback?}` | Runs `nyl ci admit -e dev` through the trusted test dispatcher and saves the resulting generation as `id`. `rollback: true` adds `--rollback` with test authorization. |
| `ci-worker: {admission, unit}` or `{admission, leaving: true, allow-teardown?}` | Runs one worker attempt with the captured generation, checked out at that generation's admitted commit: `reconcile --unit <unit>`, or the lifecycle job's `reconcile --leaving`, adding `--allow-teardown` when requested |
| `ci-export: {operation, fail-on-leaving?}` | Read-only graph export for dev through each adapter; `fail-on-leaving` applies to the lifecycle plan node of a `plan` export |

Like `nyl`, `ci-admit` and `ci-export` accept `at: <branch>` (default `main`)
and read that checkout; `ci-worker` always uses its captured binding. All use
`exit` and the existing `expect` keys, plus `expect.ci`:

| Key | Checks |
| --- | --- |
| `ci.admission` | For `ci-admit`, the alias of the generation it returned, such as an earlier `id` when the same deployment is dispatched again |
| `ci.units` | For `ci-export`, exactly the units that received unit jobs |
| `ci.lifecycleLeaving` | For `ci-export`, exactly the units in the lifecycle node; the node exists, and is checked, even with an empty unit selection |
| `ci.superseded` | For `ci-worker`, the units it reported superseded |

A superseded or refused attempt asserts `commits: {desired: 0, observed: 0}`
and no driver execution; lease coordination refs may still change. Test
dispatcher policies authorize the requested rollback and nothing else. Both
adapters must retain identical semantic bindings and report outcomes.
Provider-specific scheduling behavior remains a separate integration check;
conformance needs no hosted CI account.

## Reference project

All three scenarios run against one project, which also lives at
`examples/platform/` as the documented starting point for a project with
dev, prod, and preview environments. Same files in both places, so the
example can never drift from what is tested.

The example uses a condensed layout: `nyl.toml` beside the Nyl resources in
`nyl/`, one file per environment, one for shared resources, and the native
source files and Releases next to `nyl/`. Nyl finds `nyl/nyl.toml` from the
repository root, so every command runs from there.

```text
examples/platform/
  nyl/
    nyl.toml
    platform.yaml            # GitRepository platform; ArgoCDInstances dev and prod; PromotionPath dev-to-prod; units
    web.yaml                 # ApplicationGroup web, source ../applications/web
    dev.yaml                 # Cluster dev, DeploymentTarget dev, Environment dev (follows its worktree)
    prod.yaml                # Cluster prod, DeploymentTarget prod, Environment prod (source $fromPromotion)
    preview.yaml             # EnvironmentTemplate preview: dev cluster, shared catalog, ttl 7d
    demo.yaml                # DeploymentTarget demo: static inputs, no orchestration
  infra/network/main.tf
  infra/database/main.tf     # uses ../modules/postgres
  infra/modules/postgres/
  services/web/Dockerfile    # FROM scratch, COPY index.html: builds without pulling
  services/web/index.html
  applications/web/release.yaml   # inputs: image (string), database (object)
  .github/workflows/
    plan.yaml                # pull request: nyl validate; nyl plan -e dev -e prod
    reconcile.yaml           # push to main: reconcile dev; promote dev-to-prod and reconcile prod behind an approval gate
    preview.yaml             # pull request opened/updated: reconcile -e pr-<n> --template preview --param pr=<n>; closed: state delete --teardown
    previews-maintenance.yaml   # nightly: nyl reconcile --template preview, then the shared catalog's writer: nyl build kubernetes -e <a live instance> -- --shared-catalog --push
```

| Unit | dev | prod | preview |
| --- | --- | --- | --- |
| `network` | ✓ | ✓ | reads dev's |
| `database` | ✓ | ✓ | ✓ (its own) |
| `web-image` | ✓ | reuses dev's through promotion | ✓ (the pull request's) |
| `seed` | ✓ | | |
| `kubernetes` | ✓ | ✓ | ✓ |

Directories and files carry no meaning beyond one boundary: discovery follows
Git visibility beneath the directory containing `nyl.toml`, and a file may hold
any number of resources. Paths to everything else, such as a unit's
`source.path` or the group's source, are relative to that directory
(`../infra/database`) or start with `/` from the repository root
(`/infra/database`). The two forms name the same directory here only because
`nyl.toml` sits one level below the root; relative paths move with `nyl.toml`,
rooted ones do not. The same project also works with `nyl.toml` at the
repository root and all resources beneath it, or with the Releases in
`nyl/applications/web`, where the group needs no `source`. The documentation suggests an expanded
layout for larger projects, with one resource per file:

```text
config/repository.yaml   config/clusters/<name>.yaml   config/targets/<name>.yaml
config/environments/<name>.yaml   config/promotion/<path>.yaml   units/<unit>.yaml
```

Key excerpts:

```yaml
# dev.yaml
apiVersion: gitops.nyl/v1
kind: Environment
metadata: {name: dev}
spec:
  unitSelector: {matchLabels: {dev: 'true'}}
  values:
    target: dev
    cidr: 10.0.0.0/16
    backendDir: <temporary directory>/tofu
    approval: auto                        # dev applies without gates; prod requires reviewed plans
---
# prod.yaml: prod runs definitions dev proved, and reuses dev's image
apiVersion: gitops.nyl/v1
kind: Environment
metadata: {name: prod}
spec:
  source: {promotion: {path: dev-to-prod}}
  unitSelector: {matchLabels: {prod: 'true'}}      # no web-image
  values:
    target: prod
    cidr: 10.1.0.0/16
    approval: {mode: manual, bind: plan, requireDigest: true}
---
apiVersion: k8s.gitops.nyl/v1
kind: DeploymentTarget
metadata: {name: prod}
spec:
  reconciler: {argocd: {instanceRef: {name: prod}}}
  releaseInputs:
    web/web:
      image: {$fromPromotion: {value: webImage}}   # from the record that supplied prod's source
      database: {$fromUnit: {unit: database, output: connection}}
---
# platform.yaml: one Argo CD instance per cluster with teardown-ready catalog
# defaults; every target, inline ones included, names its instance
apiVersion: k8s.gitops.nyl/v1
kind: ArgoCDInstance
metadata: {name: dev}
spec:
  clusterRef: {name: dev}
  catalogApplicationDefaults:
    syncPolicy: {automated: {prune: true}}
---
# platform.yaml (prod's ArgoCDInstance is the same for Cluster prod)
apiVersion: gitops.nyl/v1
kind: PromotionPath
metadata: {name: dev-to-prod}
spec:
  from: {environment: dev}
  to: {environment: prod}
  evidence: attested
  values:
    webImage: {select: {unit: web-image, artifact: image, pointer: /reference}}
---
# web.yaml: names and namespaces per target, so previews never collide
apiVersion: k8s.gitops.nyl/v1
kind: ApplicationGroup
metadata: {name: web, labels: {app: web}}
spec:
  applicationNamespace: argocd
  source: {path: ../applications/web}                 # leaves nyl/ on purpose; with nyl/nyl.toml, `/applications/web` is the same
  applicationNameTemplate: '${ target.metadata.name }-${ release.metadata.name }'   # a template value, expanded per Release
  destinationNamespace: '{{ values.namespace | default("web") }}'
  projectTemplate:
    name: '{{ target.metadata.name }}-web'
    destinations: [{server: '*', namespace: '{{ values.namespace | default("web") }}'}]
---
# platform.yaml: database (block-style envelope, because the document is
# not valid YAML before rendering)
apiVersion: units.gitops.nyl/v1
kind: OpenTofu
metadata:
  name: database
  labels:
    dev: 'true'
    prod: 'true'
    preview: 'true'
spec:
  source: {path: ../infra/database}
  backend: {path: '{{ values.backendDir }}/{{ environment.name }}-database.tfstate'}
  variables:
    vpc_id: {$fromUnit: {unit: network, output: vpcId}}   # previews: from environment dev, see below
  outputs:
    connection: {type: object}    # host, port, secretName; never the password
  approval: {{ values.approval | tojson }}
---
# platform.yaml: kubernetes, one unit for every environment
apiVersion: units.gitops.nyl/v1
kind: KubernetesPublication
metadata:
  name: kubernetes
  labels:
    dev: 'true'
    prod: 'true'
    preview: 'true'
spec:
  target: {{ values.target | tojson }}    # dev, prod, or the preview template's inline target
  # no `observe`, so teardownWait defaults to manual
  {% if values.teardownWait %}teardownWait: {{ values.teardownWait | tojson }}{% endif %}
---
# dev.yaml: DeploymentTarget dev (excerpt)
spec:
  releaseInputs:
    web/web:
      image: {$fromUnit: {unit: web-image, artifact: image, pointer: /reference}}
      database: {$fromUnit: {unit: database, output: connection}}
---
# preview.yaml
apiVersion: gitops.nyl/v1
kind: EnvironmentTemplate
metadata: {name: preview}
spec:
  parameters: {pr: {type: integer}}
  unitSelector: {matchLabels: {preview: 'true'}}
  values:
    backendDir: <temporary directory>/tofu
    approval: auto
    networkFrom: dev                      # database reads dev's vpcId
    teardownWait: {strategy: delay, duration: 2m}   # unattended removal
    target:
      inline:
        clusterRef: {name: dev}
        reconciler: {argocd: {instanceRef: {name: dev}}}
        catalogApplication:
          shared: {name: previews}   # one self-managing catalog for every instance
        applicationGroupSelector: {matchLabels: {app: web}}
        publication: {repositoryRef: {name: platform}, revision: previews, pathPrefix: '{{ environment.name }}'}
        values: {namespace: '{{ environment.name }}-web'}   # its own namespace; names come from the target name
        releaseInputs:
          web/web:
            image: {$fromUnit: {unit: web-image, artifact: image, pointer: /reference}}
            database: {$fromUnit: {unit: database, output: connection}}
  state: {path: '{{ environment.name }}', desiredRef: nyl/previews, observedRef: nyl/previews}
  allowUnprotectedSource: true
  deletionPolicy: Teardown
  allowTeardown: true
  ttl: 7d
  maxInstances: 2
```

- One repository holds everything: the source on `main`, the rendered
  manifests on the `deploy` and `previews` branches, and the state refs.
  The GitRepository in `nyl/platform.yaml` names the repository's own URL, which is also what
  Nyl uses without any GitRepository. Splitting the deploy branches or the
  state into other repositories changes only that resource; teams do it to give
  Argo CD or preview jobs narrower credentials, or to keep publication commits
  out of the source repository's history.
- Every preview gets its own database, because preview images commonly run
  migrations on startup, which must not touch dev's data. `database` carries
  both labels and keys its backend by environment name, so previews need no
  separate unit. Its `vpc_id` variable reads
  `{$fromUnit: {environment: '{{ values.networkFrom }}', unit: network, …}}`
  when `networkFrom` is set, so previews use dev's network without running
  `network` themselves.
- `network` and `database` store their inputs in `terraform_data` resources and
  derive their outputs from them, so a comment-only change leaves every output
  unchanged. `database` stores the password in a secret store and outputs only
  its name; the Release reads the secret by name.
- The Cluster, ApplicationGroup, and catalog settings are teardown-ready:
  catalog `syncPolicy.automated` with `prune: true`, `Foreground` deletion,
  and namespace `prunePolicy` and `deletePolicy` both `Automatic`. The ApplicationGroup derives
  Application and AppProject names from the target's name, and each preview
  sets its own namespace, so no preview can collide with dev or delete its
  namespace.
- Target `demo` binds the Release's inputs with plain literal bindings and
  belongs to no environment. `render-tree --target demo` renders the same
  Release without orchestration, while `render-tree --target dev` fails and
  names `nyl build kubernetes -e dev`, because dev's bindings resolve only in
  its environment.
- `seed` is a Command that loads fixture data into a store of its own. It is
  not `idempotent`, has no teardown step, and has no dependencies or
  dependents: it shows that a teardown wait never holds back unrelated units,
  and what dropping a unit's state costs.
- The harness writes the temporary directory's absolute paths into the fixture
  when it commits it: the repository URL and `values.backendDir`, so OpenTofu
  state outlives each execution's worktree.
- Tier 1's fake observer treats the shared preview catalog as applied, so
  instances' Applications appear on publish and disappear as teardown removes
  them.
- Before the first reconcile, a setup step commits an unowned file,
  `dev/state/notes.txt`, on the `deploy` branch under dev's prefix. Teardown
  must preserve it.

### Refs

Everything Nyl reads or writes in the reference project, and who else uses it:

| Ref | Written by | Read by |
| --- | --- | --- |
| `main` | People, through pull requests | Nyl: dev runs from its worktree; `protectedRefs` default |
| `pr-<n>` | People | Nyl: each preview instance runs from its pull request job's worktree, recorded in state (`allowUnprotectedSource`) |
| `refs/nyl-keep/<keepId>/<commit>` | Nyl, when an instance records a new source commit (the previous commit's ref is removed after the record lands); removed by `state delete` | Nyl: teardown after the branch is gone |
| `deploy` | Nyl: `kubernetes` publishes `dev/` and `prod/` | Argo CD: the `dev` and `prod` catalog Applications, applied once by an operator |
| `previews` | Nyl: each instance publishes `<instance>/`, catalog directory included; the first instance's publication creates the shared catalog under `_nyl/shared/previews/`, and the nightly job's `nyl build -- --shared-catalog --push` replaces it when it differs | Argo CD: the shared `previews` catalog Application, applied once by an operator and managing itself |
| `nyl/dev/desired`, `nyl/dev/observed`, same for `prod` | Nyl: one transition commit per operation | Nyl; people reviewing history; promotion pull requests target the desired ref (M6) |
| `nyl/previews` | Nyl: every instance's state under its `state.path` | Nyl |
| `refs/nyl/<env>/lease`, `refs/nyl/<env>/runs/<run-id>`, `refs/nyl/<env>/signals/<run-id>` | Nyl, for the duration of a run | Nyl: `status`, takeover, confirmations |
| Local branches `nyl/<env>/desired`, `nyl/<env>/observed` | Nyl: fast-forwarded to the remote on every fetch; `--local` runs commit to them, never pushed | Nyl `--local`, people inspecting state |

Branch protection: `main` requires review; `deploy`, `previews`, and the state
branches accept pushes from the CI identity and the operator group only, with
force pushes and deletion disabled. Preview credentials can push `previews`
and `nyl/previews` among the protected branches. The refs under `refs/nyl/`
are not branches, so the forge cannot protect them; they coordinate runs and
authorize nothing, because every state change reaches a protected branch
through the fenced push.

## Scenario 1: platform environment

| Step | Action | Proves |
| --- | --- | --- |
| 1 | `nyl validate` → 0 | The project is valid, including that the preview template's inline target generates different Argo CD names per instance |
| 2 | `nyl reconcile -e dev` → 1 | No state is created implicitly; the error names `state init` |
| 3 | `nyl state init -e dev` → 0 | `state.yaml` exists on dev's state refs in `project.git` |
| 4 | `nyl plan -e dev` → 2 | `network`, `web-image`, and `seed` are plannable; `database` and `kubernetes` are reported blocked on missing receipts, so the plan is incomplete |
| 5 | `nyl reconcile -e dev` → 0 | Wave 1 runs `network`, `web-image`, `seed`; wave 2 runs `database` with `network`'s `vpcId`; wave 3 runs `kubernetes`, which publishes `dev/` with the image's digest reference and the database connection. One desired and one observed commit |
| 6 | `nyl status -e dev` → 0 | Every unit is current; the status names the publication commit and the image reference |
| 7 | `nyl get output database/connection -e dev --pointer /host`, `nyl get artifact web-image/image -e dev --pointer /reference`; then `nyl publish-tree --target static` → 0 | Value forms resolve like `$fromUnit`, and the published `dev/web/` files carry those two values (step 5's `mentions`). The same Release renders with static inputs in the target `static`, which no environment uses, so without orchestration: its tree carries the written image and host |
| 8 | `nyl reconcile -e dev` → 0 | A repeated run executes nothing and writes no transition or publication commit; only its lease and run refs come and go |
| 9 | Commit a change to `services/web/index.html`; reconcile → 0 | Exactly `web-image` and `kubernetes` execute |
| 10 | Commit a comment-only change to `infra/network/main.tf`; reconcile → 0 | `network` executes; its outputs are unchanged, so `database` and `kubernetes` stay current |
| 11 | Commit a change to the Release template only; reconcile → 0 | Only `kubernetes` executes, because its key covers the render's inputs |
| 12 | Branch `typo`; commit a selector typo in dev's Environment; pull request job: `nyl plan -e dev` → 0, and with `--fail-on-leaving` → 1 | The plan's first section lists all five units as leaving, deselected because `dve: 'true'` matches nothing: `network`, `database`, `kubernetes` would need `--allow-teardown`; `web-image` and `seed` would be dropped, `web-image` only once `kubernetes` is gone, and re-created as new incarnations if they return |
| 13 | Merge it anyway; reconcile → 2 | `network`, `database`, and `kubernetes` are `pending-teardown`; nothing is destroyed and the `deploy` branch is unchanged, because `kubernetes` still owns target `dev` while it is deleting; `seed`, which nothing uses, is dropped from state at once, while `web-image` stays in state, `deleting`, until `kubernetes`, which uses its image, is gone: every drop waits for its deleting dependents |
| 14 | Revert the typo; reconcile → 0 | The pending units, `web-image` included, return with their uids and receipts and do not run; `seed` runs again as a new incarnation, the cost the plan warned about; `kubernetes` does not republish |
| 15 | `nyl plan -e dev --teardown --all` → 0 | Before anything is requested, the preview lists what decommissioning would remove, with each OpenTofu unit's destroy plan |
| 16 | `nyl state delete -e dev --teardown` → 2 | `seed`, which has no teardown step and no dependency path to `kubernetes`, is released and held at once; `kubernetes` publishes phase 1 (catalog without workload Applications) and waits (`manual`); `database`, `network`, and `web-image` wait for it |
| 17 | A CI push meanwhile: `nyl reconcile -e dev` → 2 | Nothing is recreated: every unit is held or tearing down, so the image is not rebuilt and `seed` does not run again |
| 18 | `nyl teardown -e dev --unit kubernetes --confirm-removed --reason "checked in Argo CD"` → 0 | Phase 2 removes only index-owned files; `dev/state/notes.txt` survives; the commit records the operator's confirmation |
| 19 | `nyl state delete -e dev --teardown` → 0 | The command resumes: `database` is destroyed, then `network`; `web-image`'s image is left in the registry; dev's state is removed |
| 20 | `nyl reconcile -e dev` → 1 | A pipeline still running dev fails visibly; the message names removing the Environment or `state init --fresh` |
| 21 | Commit removing dev's Environment; `nyl validate` → 1 | Validation names what still needs dev: PromotionPath `dev-to-prod` and the preview template's reference to dev's `network`. Decommissioning an environment others depend on means rewiring them first |

Tier 1 variants:

- **Observing the reconciler.** With `observe: {}`, step 16 waits on the fake observer.
  The observer first reports `observation-failed`: the teardown is uncertain
  with that reason, and `status` suggests fixing the observer or confirming.
  `--confirm-removed` then completes it as in step 18.
- **Confirmation from a workstation.** While scenario 2's close job
  (step 7) waits out `kubernetes`'s delay, a second invocation runs `nyl teardown
  -e pr-123 --unit kubernetes --confirm-removed`. It delivers a signal to the
  waiting run and exits 0; the run ends its wait early and records the
  confirmation. A signal naming another phase 1 commit is rejected.
- **Deleted lease ref.** While step 5 executes `database`, the test deletes
  `refs/nyl/dev/lease`. A second `nyl reconcile -e dev` exits 2, because the
  first run's run ref still has an unexpired deadline; the first run then
  exits 4 at its next lease update and its results are imported by the next
  run.
- **Late checkpoint.** The runner executing `seed` loses its lease; the next
  run marks `seed` `uncertain`; the first runner then checkpoints success.
  `nyl recover -e dev --unit seed --accept <run> --reason …` adopts that
  receipt without running `seed` again.
- **Manual approvals.** The realistic project gates only prod, which needs
  M6. To exercise approvals from M3 on, this variant sets dev's `approval`
  value to `{mode: manual, bind: plan}`: step 5 exits 2 with `database`
  awaiting approval and `kubernetes` blocked on it; `nyl plan -e dev --unit
  database --output json` prints the digest, and `--approve database=<digest>`
  applies it and runs `kubernetes` in a later wave; step 16 needs the destroy
  digest from `plan --teardown`; `--approve-all` approves without a digest and
  is recorded as unreviewed, and with `requireDigest: true` it skips
  `database` and exits 2.
- **Crash after an effect.** The run is killed after `network`'s effect and
  before its checkpoint. After the clock passes the lease deadline, the next
  run takes over the expired lease, marks
  `network` uncertain, converges, and lists it under `recovered`.
- **Cancellation.** A SIGTERM during `database`'s apply stops the tool,
  checkpoints finished units, marks `database` uncertain, and releases the
  lease within the grace the harness allows; the next run starts at once
  and converges `database`. A second signal ends the process at once, and a
  signal during `--wait-lease` refuses with `NYL-RUN-CANCELLED` having
  written nothing.
- **Broken lease.** After a forced kill, `nyl lease break -e dev --reason
  "runner lost"` lets the next run take over before the deadline. Until a
  run imports the dead one, `nyl detect-drift -e dev` exits 2 with
  `NYL-LEASE-BROKEN` and names `nyl recover -e dev`, which imports the dead
  run without executing and records the break once, in its own commit.
- **Busy instance.** While a pull request job holds `pr-124`'s lease, the
  fleet job skips it as `busy` and exits by the other instances' results.
- **Close job waiting.** `state delete -e pr-123 --teardown --wait-lease 10m`
  waits for a running reconcile of `pr-123` to finish instead of exiting 2.
- **Lost lease.** A run whose lease was taken over pushes nothing and exits 4;
  the new run imports its checkpoints.

## Scenario 2: preview closed with its pull request

Starts after scenario 1's step 6, so dev's `network` has a current receipt.

| Step | Action | Proves |
| --- | --- | --- |
| 1 | Branch `pr-123` from `main`; commit a change to `index.html` | A pull request is a branch |
| 2 | CI job: `nyl reconcile -e pr-123 --template preview --param pr=123` → 0 | The instance is created: its `state.yaml` exists under `pr-123/` in the shared ref `nyl/previews`, recording `pr-123`'s commit as its source and `expiresAt` now plus 7 days |
| 3 | The same run continues | `web-image` and `database` run (the latter reading dev's `vpcId`); `kubernetes` publishes to the `previews` branch: workload trees and its Applications and AppProject under `pr-123/`, without a catalog Application of its own, and creates the shared catalog manifest under `_nyl/shared/previews/` because it is the first instance; the template sets `keepSource: true`, so the keep ref of `pr-123`'s tip commit exists in the source repository |
| 4 | Branch `pr-124`; commit; CI job: `nyl reconcile -e pr-124 --template preview --param pr=124` → 0 | Two instances share one state ref and one deploy branch without conflicts; their Argo CD names differ |
| 5 | Commit another change to `pr-123`; CI job: the same command for `pr-123` → 0 | The expiry is extended; only the changed units execute |
| 6 | Squash-merge `pr-123` into `main` and delete the branch | The instance's recorded source commit is no longer on any branch |
| 7 | Close job at `main`: `nyl state delete -e pr-123 --teardown` → 0 | Source is fetched through the keep ref; `kubernetes` publishes phase 1, waits its 2 minutes on the clock, and removes its files beneath `pr-123/` (the shared catalog prunes its objects, and its manifest stays); then `database` is destroyed and `web-image` dropped; the `pr-123/` state directory and the keep refs are removed |
| 8 | From the `main` checkout: `nyl reconcile -e pr-124` → 0 | The run renders `pr-124` at its recorded commit, not at `main`, and reports that commit as its source; nothing executes |
| 9 | `nyl get environments` | Lists `dev`, `prod`, and `pr-124`; `pr-123` is gone. The scenario file asks for each name in turn (`get environments pr-124` exits 0, `get environments pr-123` exits 1), because its steps pass the checkout as the last argument, which `get environments` reads as a name when none is given |

Tier 1 variants:

- **No keep ref.** The template omits `keepSource`, as is the default, so
  nothing keeps the commit but its branch: step 3 pushes no keep ref. With the
  branch gone and no ref of the host naming the commit, step 7 fails and
  suggests `--source`; `nyl state delete -e pr-123 --teardown --source main`
  takes the units' files, an OpenTofu unit's pinned `source` included, from
  `main`, warns (`NYL-SOURCE-OVERRIDE`), records the substitution, and
  succeeds. Scenario `reference/preview-no-keep-ref` runs it.
- **Pull request ref.** The same template, on a host that keeps the pull
  request's head under `refs/pull/123/head` after the branch is deleted, as
  GitHub does: step 7 succeeds with no keep ref and no `--source`, because the
  close job at `main` fetches the recorded commit by its id from the origin.
  Scenario `reference/preview-pull-request-ref` runs it.
- **Name collision.** With an `applicationNameTemplate` that ignores the
  target's name, `nyl validate` rejects the template because two instances
  would generate the same Argo CD names. Scenario
  `reference/preview-name-collision` runs it.

## Scenario 3: preview expiry

Starts after scenario 2's step 4, with `pr-123` and `pr-124` live at time T.

| Step | Action | Proves |
| --- | --- | --- |
| 1 | Clock T+3d; CI job for a new `pr-123` commit: `nyl reconcile -e pr-123 --template preview --param pr=123` → 0 | Activity extends `pr-123` to T+10d; `pr-124` keeps T+7d |
| 2 | Clock T+8d; scheduled job: `nyl reconcile --template preview` → 0 | `pr-124` has expired and is removed, a `teardown --all` then `state delete` authorized by `allowTeardown`, with `kubernetes`'s delay wait; `pr-123` is reconciled as maintenance and its expiry stays T+10d |
| 3 | `nyl get environments` | `pr-124` is gone |
| 4 | Clock T+9d; `nyl state init -e pr-125 --template preview --param pr=125`, then `pr-126` → the second exits 2 | `maxInstances: 2` counts every instance until it is removed; nothing is expired, so the message names no instance to remove |
| 5 | Clock T+11d; `nyl state init -e pr-126 --template preview --param pr=126` → 2 | At the limit, `pr-126`'s job does not remove the expired `pr-123`; the message names it and suggests the scheduled job or `--make-room` |
| 6 | Same clock; `nyl state init -e pr-126 --template preview --param pr=126 --make-room` → 0 | With the opt-in, the expired `pr-123` is removed first, then `pr-126` is created |
| 7 | Clock T+19d; `nyl reconcile -e pr-125 --no-extend` → 0 | Any reconcile that finds an instance expired removes it, even one named explicitly |
| 8 | Clock T+19d; `nyl reconcile -e pr-126 --renew` → 0 | `--renew` keeps an expired instance: its expiry moves to T+26d and it reconciles at the commit `state init --template` recorded |

Tier 1 variants:

- **Not teardown-ready.** With the default namespace `prunePolicy` and `deletePolicy: Confirm`,
  step 2 reports `pr-124` as pending teardown with the reason
  (`NYL-TEARDOWN-INCOMPLETE`) and exits 2, until a run passes
  `--allow-incomplete`. `state init --template` warns about it at once when
  the publication states its settings in its declaration (the fake
  publication's `teardownSettings`); the real publication records them when
  its unit resolves, which waits for the outputs it reads, so its readiness
  warning (`NYL-TEARDOWN-BLOCKED`, detail `namespace-confirm`) comes with an explicit
  `reconcile` or `plan` of the instance, and the scenario asserts it there.
  Scenario `reference/preview-not-ready` runs it with the real driver.
- **Manual wait.** With `kubernetes` on the `manual` default, `state init
  --template` warns (`NYL-TEARDOWN-WAIT-MANUAL`, from the declaration, before
  anything ran) that instances cannot expire unattended, and step 2 stops
  after phase 1 with exit 2 until `--confirm-removed`. Scenario
  `reference/preview-manual-wait` runs it with both publication drivers.

Scenario 2 runs as `reference/preview-closed` and scenario 3 as
`reference/preview`, both in two tiers. The preview project of these scenarios
is `reference/preview`. It repeats the
platform project with the `preview` template, one explicit ArgoCDInstance, and
an ApplicationGroup whose Application and AppProject names come from the
target's name. Its group declares its labels in block style, a workaround for
[#228](https://github.com/NiklasRosenstein/nyl/pull/228) (a templated
`projectTemplate` drops a group whose labels are not block style), to remove
when that fix lands. A step asks whether
an instance is live with `nyl get environments <name>`, which exits 0 for an
environment that exists and 1 for one that does not.

## Scenario 4: promotion to prod

Scenario 4's step 12 records a failing external attestation, which exits 0
(decision D14 of the [M6 plan](m6-plan.md#open-decisions)); the promotion it
then blocks exits 2.

`reference/promotion` runs a project of its own: scenario 1's dev units
(`network`, `database`, `web-image`, `kubernetes`), and prod, whose source is
`promotion: {path: dev-to-prod}`, selecting `network`, `database`, and
`kubernetes` with its own backend and `approval: {mode: manual, bind: plan,
requireDigest: true}` for `database`. Prod's target binds the image with a
path-less `$fromPromotion: {value: webImage}`. dev declares the
environment-wide attestation `qa`; `dev-to-prod` is `evidence: attested` with
`maxAttestationAge: 1h`. S1, S2, S3 are the commits of `main` dev runs.

| Step | Action | Proves |
| --- | --- | --- |
| 1 | `nyl validate` → 0; `state init` dev and prod | The path validates against the declarations |
| 2 | `reconcile -e prod` → 2 (`NYL-PROMOTION-MISSING`, names `nyl promote dev-to-prod`); `promote dev-to-prod` → 2 (`NYL-PROMOTE-NO-EVIDENCE`) | Before the first promotion prod has no source commit; with no recorded dev state, evidence is missing; neither writes anything |
| 3 | `reconcile -e dev` (R1 at S1) → 0; `promote` → 2 naming `qa` | Receipts alone do not reach `attested` |
| 4 | `attest -e dev --name qa --result pass` → 0; `get states -e dev` | An external attestation of dev's current state: one observed commit; the state lists its desired, observed, and source commits and `qa` |
| 5 | `promote --dry-run` → 0; `get promotion-candidates dev-to-prod` | The dry run writes nothing and shows the record; the candidate is R1's state at `attested`, not yet promoted |
| 6 | `promote --reason …` → 0 | One desired commit on prod and no other state commit, with record 1: S1, R1's desired and observed commits, the image digest R1 recorded, `qa` as evidence, nothing superseded, artifacts verified, the reason; `get promotions -e prod` lists it |
| 7 | `reconcile -e prod` → 2, then `--approve-all` → 2, then `--approve database=<digest>` → 0 | prod runs S1 (`sourceChosenBy: promotion`); `network` applies, `database` waits for a reviewed plan, `--approve-all` cannot replace the digest; then prod publishes R1's image and its own database host, and `status` shows the lineage |
| 8 | Commit S2; `reconcile -e dev` (R2); `promote` → 0, unchanged | The newest state that reaches `attested` is the one prod runs: nothing is written |
| 9 | Attest R2's `qa`; clock +2h; `promote` → 2 naming `maxAttestationAge`; attest again | Aged attestations no longer count, for any state |
| 10 | `promote` → 0; `reconcile -e prod` → 0 | Record 2 (S2, R2's image); only `kubernetes` runs, without approval, because prod's infrastructure did not change |
| 11 | `promote --revision S1` → 2; with `--evidence published` → 0 (`NYL-PROMOTE-EVIDENCE-OVERRIDE`); `reconcile -e prod` → 0 | Rollback is promoting an older state: its `qa` is too old, so it takes the recorded override; no `--supersede` on the same path; prod runs S1 and R1's image again |
| 12 | Commit S3; R3; `attest --result fail` → 3; `promote --revision S3` → 2; with `--ignore-attestation environment/qa=<reason>` → 0 | A failing attestation blocks its state; the override is recorded with its reason |
| 13 | Commit S4; R4; attest; tier 1: the image is gone (`verify-artifact` fails); `promote` → 1 (`NYL-PROMOTE-ARTIFACT-MISSING`); `--no-verify-artifacts` → 0 | Artifact verification refuses a missing image; an explicit skip records `artifactsVerified: false` |
| 14 | Tier 1: remove dev's Environment; `nyl validate` → 1 naming `dev-to-prod` | Scenario 1's step 21 |

## Scenario 5: hotfix

`reference/hotfix` is scenario 4's project with the hotfix pattern of the
[promotion contract](promotion.md#hotfixes): prod's source is
`promotion: {paths: [dev-to-prod, hotfix-to-prod]}` with `release/*` in
`protectedRefs`; `prod-hotfix` follows `release/prod`, selects `web-image`
and `kubernetes` (label `hotfix`), publishes to a target `hotfix` of its own
on a Cluster or Argo CD instance of its own (here a Cluster, so its
Applications never share names with dev's),
and declares `qa`; `hotfix-to-prod` promotes it at `attested`. The branch `s1`
marks the commit prod first runs.

| Step | Action | Proves |
| --- | --- | --- |
| 1 | dev R1 at S1, attested; `promote dev-to-prod`; `reconcile -e prod` with the digest approval | prod runs S1 |
| 2 | Commit "Start release 2" on `main`; dev runs it | `main` moves on with work prod must not run yet |
| 3 | Branch `release/prod` from S1; commits "Fix pool size" and "Bump timeout"; `reconcile -e prod-hotfix` → 0; attest | The fix is built and deployed on the hotfix target from `release/prod` |
| 4 | `promote hotfix-to-prod` → 0; `reconcile -e prod` → 0 | Record 2 on the hotfix path, containing S1, supersedes nothing; prod runs the fix commit and image, with path-less bindings following the record that supplied the source |
| 5 | `promote dev-to-prod` → 2 (`NYL-PROMOTE-SUPERSEDES`), also with `--dry-run` | The refusal names `hotfix-to-prod`, both missing commits by subject, and `--supersede`; nothing is written |
| 6 | Commit "Bump timeout" on `main` with the same changes (a cherry-pick); dev runs it; `promote dev-to-prod` → 2 naming "Fix pool size" | A patch-equivalent commit counts as contained; the other fix is still missing |
| 7 | Cherry-pick "Fix pool size" too; `promote dev-to-prod` → 0, nothing superseded; `reconcile -e prod` → 0 | Both fixes contained by their changes, neither by ancestry |
| 8 | Delete `release/prod`; `reconcile -e prod` → 0, nothing runs; cut `release/prod` again from S3; `main` moves on ("Start release 3"); two fixes "Fix cache headers" and "Raise cache size"; promote them → 0 | Clean-up once prod runs a commit reachable from `main`; a branch cut from what prod runs passes the check |
| 9 | Squash-merge `release/prod` into `main`; dev runs it; `promote dev-to-prod` → 2 | A squash of two commits is patch-equivalent to neither |
| 10 | `--supersede <one commit>=…` → 2; `--supersede S3..fix` without a reason → 1 (`NYL-PROMOTE-SUPERSEDE-REASON`); with a reason → 0; `reconcile -e prod` → 0 | An entry that leaves a commit uncovered keeps the refusal; a range with a reason covers both, and the record lists each commit with the reason, never the range |
| 11 | `promote hotfix-to-prod` → 2 (`NYL-PROMOTE-SUPERSEDES`, naming "Start release 3") | The rule is symmetric: the hotfix state was cut before a later dev promotion |
| 12 | Delete and cut `release/prod` again; fix "Lower log level"; promote it; merge `release/prod` into `main` with a merge commit; dev runs it; `promote dev-to-prod` → 0 | An ancestor fix passes without `--supersede` |
| 13 | Delete `release/prod`; `reconcile -e prod` → 0, nothing runs | The merge keeps prod's source fetchable |

## Scenario 6: Helm chart previews

The case the [value sources](declarative-value-sources.md) exist for: a
self-hosted platform deploys its own Helm chart for a `develop` environment and
a preview per pull request, in one cluster. `reference/helm-preview` runs it in
both tiers; rendering the chart runs `helm` in both.

The project: a local chart `charts/platform` with a CRD in `crds/`, a
ClusterRole and a Deployment named by the fullname, an operator Deployment
behind `operator.install`, a ConfigMap that shows what reached the chart (among
it `kindOf` the operator flag), and a library chart vendored as
`charts/common-0.1.0.tgz`, a gzip tar with zeroed times and owners, so its bytes
are reproducible. One Release bundle serves every target: a HelmChart with
`includeCrds: {$fromInput: clusterWide}`, `valuesFrom` a values file and the
`chartValues` input, `$fromInput` in its inline `values` (the image's
repository and digest, `fullnameOverride`, `operator.install`, the sizing),
`metadata.namespace: {$fromInput: namespace}`, and a `$literal` holding the
platform's own settings, which use the `$fromEnvironment` syntax. An `OciImage`
unit feeds its artifact to the `object` input `image` through `$fromUnit`, and
the chart values read its repository and digest with `pointer`. develop's target binds
`clusterWide: true` and reads `channel` with `$fromPublication`; the
`preview` template declares `parameters: {pr: integer, crds: {type: boolean,
default: false}}`, binds `clusterWide: {$fromParameter: crds}`, per-instance
names and hosts, and reads the previews' sizing with `$fromGit` from
`config/capacity.yaml` at a locked commit of the project repository.

| Step | Action | Proves |
| --- | --- | --- |
| 1 | Commit the `$fromGit` lock on `main` (`%COMMIT(main)%`); `nyl validate` → 0 | The project validates, the chart rendered for develop and a sample preview; the image artifact's fields are read by `pointer` before any receipt exists |
| 2 | `reconcile -e develop` → 0 | develop's tree has the CRD, the operator, and the ClusterRole; the Deployment runs the image by the digest the unit built; Helm received `operator.install` as a boolean; the input overrides the values file, which overrides the chart's defaults; without publication state the `channel` default applies; the `$literal` content reaches the chart as data |
| 3 | Commit `develop/state/release.json` to the `deploy` branch | A tool writes state back beside the tree |
| 4 | Branch `pr-1`; `reconcile -e pr-1 --template preview --param pr=1` → 0 | `crds` defaults to `false`, so the preview's tree has neither the CRD nor the operator; its own image by digest; the locked sizing (one replica); its host and ingress class |
| 5 | Raise the capacity on `main`; branch `pr-2`; `--param crds=true` → 0 | The preview asked for them, so its tree has the CRD and the operator; the lock still names the reviewed commit, so it keeps one replica; `pr-1` is untouched |
| 6 | Change the values file on `pr-1`; reconcile it → 0 | The change flows through `valuesFrom`: only the publication runs, the image is current |
| 7 | Build on `main`; `reconcile -e develop` → 0 | The new digest reaches develop with the channel read from the publication branch |
| 8 | `state delete -e pr-2 --teardown` → 0 | The closed pull request's tree is removed and `pr-1`'s kept |
| 9 | On `pr-3`: `$fromUnit` in the chart values, then `$fromInputs`, then a source in the values file → each 1; then fixed → 0 | Each mistake blocks the publication (`NYL-UNIT-INVALID`) with an error that names the fix: declare a Release input and bind it with `$fromUnit`; did you mean `$fromInput`; move it to the inline values. The image unit runs regardless |
| 10 | A template binding `clusterWide: {$fromInput: crds}`: `nyl validate` → 1 | `NYL-TEMPLATE-INVALID` for a sample instance, before any instance exists, naming `{$fromParameter: crds}` as the fix |

The cluster E2E suite deploys the same chart to a kind cluster with each
reconciler: see [`crates/nyl-e2e/README.md`](../crates/nyl-e2e/README.md).

## Coverage by milestone

| Milestone | Runs |
| --- | --- |
| M3 | Scenario 1 in tier 1 with fake kinds for images, OpenTofu, and the publication: waves, `bind: plan` approvals and destroy digests, repeat no-op, selector typo, decommissioning with teardown order and `--confirm-removed`, a multi-environment run of dev and prod with repeated `-e`, crash, cancellation, and lease variants; the [crash-injection scenarios](#crash-injection) at every killable fault point |
| M4 | Scenario 1 in tier 2 with the real `OciImage` and `OpenTofu` drivers and `FakePublication`, plus `nyl build` for an image |
| M5 | All three scenarios in both tiers, with the real `KubernetesPublication`: `reference/platform` (scenario 1, with the exit criterion's published values and static render), `reference/preview-closed` (scenario 2), and `reference/preview` (scenario 3), plus the tier-1 variants `preview-manual-wait`, `preview-not-ready`, `preview-no-keep-ref`, and `preview-name-collision`; the `attested-evidence` and `observed-value` walkthroughs also run with the real driver |
| M6 | Scenario 6, `reference/helm-preview`, in both tiers: a HelmChart rendered from Release inputs for develop and pull request previews, with every value source a target or template binds, and the errors of misplaced sources; scenario 4, `reference/promotion`, in both tiers: dev's source commit and image digest promoted to prod, prod's reviewed-plan approvals with `requireDigest`, missing and aged evidence, a rollback, and artifact verification; scenario 5, `reference/hotfix`, in both tiers: `prod-hotfix` and `hotfix-to-prod`, a fix promoted from `release/prod`, the next dev promotion refused with `NYL-PROMOTE-SUPERSEDES` until the fix is merged into `main`, patch-equivalent cherry-picks passing, `--supersede` with a range, a merge commit, and the symmetric refusal; the `stale-promotion-evidence`, `value-only-promotion` (each value from what its consuming Application runs, and mixed revisions blocking a source path), and `promotion-record-source` walkthroughs |
| M10 | The `nyl-e2e` crate runs the platform scenario's Kubernetes publication three ways against Kind with a local registry, changing only the target's reconciler: direct apply, Argo CD read through the Kubernetes API, and Argo CD read through its API server ([direct reconciler](orchestration-core.md#end-to-end-harness)); tier 1 gains a `FakePublication` mode that mimics a direct target's attestation and teardown wait |

The reference project grows with the milestones. A milestone's fixture omits
resources whose kinds it does not have yet: M3 and M4 ran scenario 1 without
the preview template, the PromotionPath, and prod's promoted source. The
preview template joined in M5, in its own project (`reference/preview`), where
`reference/preview-name-collision` checks step 1's per-instance names; step 21
joins in M6 with the PromotionPath. The `test-kinds` Cargo feature alone
registers the fake kinds in the `nyl` binary, which is how M4 ran
`FakePublication` through it; with `tier2` the binary uses the real drivers.

A scenario's steps change together with the contract rules they prove, as the
implementation architecture requires for walkthroughs.

