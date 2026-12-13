---
title: 'Using Environment'
---

See the [Environment resource reference](/nyl/reference/resources/gitops.nyl/v1/environment/) for the API, example, and field definitions.

## Selecting units

An [environment](/nyl/orchestration/environments-and-state/) groups [units](/nyl/orchestration/runs/#units) that Nyl runs together. Its
`unitSelector` matches literal unit `metadata.labels`; an empty selector
selects every unit. Templates of the selected units see `spec.values` as
`values`.

```yaml
apiVersion: gitops.nyl/v1
kind: Environment
metadata:
  name: production
spec:
  unitSelector:
    matchLabels:
      stage: production
  values:
    target: production
  state:
    repositoryRef:
      name: deploy
```

## Where state lives

`spec.state` names the Git repository and refs the environment's state lives
on. Without a repository, the environment uses its EnvironmentGroup's state
repository, then the project's `origin` remote. A project without a remote
keeps state on this clone's own branches. The refs default to
`nyl/<environment>/desired` and `nyl/<environment>/observed`.

Create the state once with `nyl state init`. After changing `spec.state`, move
existing state to the new location with `nyl state move`. See
[`nyl state`](/nyl/reference/cli/state/).

## Source and protected refs

`spec.source` decides the commit each run renders units at: omitted, the
commit of the worktree you run from; with `revision`, that ref's tip; with
`revision` and `commit`, the pinned commit. Revisions and commits come from the
entry repository; remote Environment source repositories are not supported.
Runs check that commit against
`spec.protectedRefs`, by default the repository's default branch, and
`allowUnprotectedSource: true` lets an environment such as dev run from any
commit. An EnvironmentGroup supplies these fields when the Environment omits
them. See [Runs](/nyl/orchestration/runs/#source-commit).

## A promoted source

With `source.promotion`, the environment runs the source commit a
[PromotionPath](/nyl/orchestration/resource-guides/promotion-path/) recorded
into it (see [Promotion](/nyl/orchestration/promotion/)). `record: source`
keeps that record in the Environment's own `promoted` block, which `nyl
promote` writes. A run that first applies a new block checks it against the
source environment's state, so the run needs read access to that state. To
trust the block by who committed it instead, name a Git `allowed_signers`
file, a local path of the project:

```yaml
spec:
  source:
    promotion:
      path: dev-to-prod
      record: source
      verify:
        allowedSigners: .nyl/allowed_signers
```

The commit that last changed the block must then carry an SSH signature by
a key the file lists, and the run reads nothing of the source's state; see
[Trusting the block by its signature](/nyl/orchestration/promotion/#trusting-the-block-by-its-signature).
`verify` is accepted only with `record: source`, and needs Git 2.34 or newer,
OpenSSH 8.2 or newer (`ssh-keygen`), and a full (not shallow) clone on every
runner that runs the environment or promotes into it. The setting and the
allowed signers file are read from the commit being run, so `verify` is only
as strong as the branch protection on both files.

## Drift repair

[`nyl detect-drift`](/nyl/reference/cli/detect-drift/) records whether each unit's
resources still match its receipt. A unit whose latest drift record found
drift is `drifted` in `nyl status` (exit 2) and is work for the next
`nyl reconcile`, like a unit whose inputs changed. `spec.driftRepair` decides
what that reconcile does with it:

| `driftRepair` | The next `nyl reconcile` |
| --- | --- |
| `converge` (default) | Executes drifted units whose recovery policy is `converge`, such as OpenTofu and idempotent Command units, and lists them under `driftRepaired` in its transition commit. A drifted unit that is not safe to re-run is reported `awaiting-approval` (exit 2) while the rest of the run continues. |
| `manual` | Executes no drifted unit by itself. The units stay `drifted` until `nyl reconcile -e <env> --unit <unit> --reapply --reason <text>` forces them. |

```yaml
spec:
  driftRepair: manual
```

A pipeline that wants one command for both steps runs
[`nyl reconcile --detect-drift`](/nyl/reference/cli/reconcile/#drift), which checks
first and repairs by these rules in the same run.

The new receipt of a repaired unit replaces the one the drift was detected
on, so the drift record is dropped in the same commit and the unit is
current again. An EnvironmentGroup supplies `driftRepair` when the
Environment omits it.

## See also

- [EnvironmentGroup](/nyl/reference/resources/gitops.nyl/v1/environment-group/)
- [GitRepository](/nyl/reference/resources/gitops.nyl/v1/git-repository/)
