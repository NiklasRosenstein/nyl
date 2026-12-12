---
title: 'Environments and state'
---

An [Environment](/nyl/reference/resources/gitops.nyl/v1/environment/) selects
the [units](/nyl/orchestration/runs/#units) to run together. Its
[state](/nyl/start/core-concepts/#state) lives in Git on a desired
ref and an observed ref, by default the branches `nyl/<environment>/desired`
and `nyl/<environment>/observed`. Each operation writes at most one commit per
state ref, so the history of those branches is the reviewable record of what
Nyl decided and observed. [`nyl state`](/nyl/reference/cli/state/) creates,
moves, forgets, resets, and restores that state. [Git storage](/nyl/reference/git-storage/)
lists every ref involved and when to use which repository.

## Where state lives

The repository is the Environment's `state.repositoryRef` or
`state.repository`, else that of the EnvironmentGroup with shared fields that
selects it, else the checkout's `origin`, else the clone itself. Without a
remote, the clone's own branches are the state. A GitRepository's
`publishURL` is used for pushes.

For state stored outside the source checkout on the same machine, declare an
absolute local repository URL and initialize the environment:

```yaml
spec:
  state:
    repository:
      repoURL: file:///absolute/path/to/state.git
```

```bash
nyl state init -e dev
```

`state init` creates a missing local bare repository, so no separate `git init`
is needed. See [`nyl state init`](/nyl/reference/cli/state/#nyl-state-init)
for repository requirements.

Runs take the environment's lease, `refs/nyl/<environment>/lease` under the
default `coordinationRefPrefix`, so only one run changes an environment at a
time. Every state change reaches the state refs in one atomic push together
with a compare-and-swap of that lease, so a run whose lease was taken over can
never overwrite state. Nyl never force-pushes a state ref. Protect the state
branches against force pushes and deletion, and give push access to the CI
identity and the operators who run `nyl` commands.

When a run dies without releasing the lease, it holds the environment until
its deadline passes, or until
[`nyl lease break`](/nyl/reference/cli/state/#nyl-lease-break) declares it
gone. A broken lease is taken over only by an operation that imports the
dead run, `nyl reconcile`, `nyl teardown`, or `nyl recover -e <env>`, which
records the break in its transition commit. Every other command that writes
state exits 2 with `NYL-LEASE-BROKEN` and names `nyl recover -e <env>`, so
the dead run's effects are recorded before anything else changes the
environment. See [Breaking a lease](/nyl/orchestration/recovery/#breaking-a-lease).

## State format versions

Every state document carries the format version of its kind in `apiVersion`.
A Nyl release reads the versions it knows and rejects a newer one with an
instruction to upgrade, so an environment's state is never misread.

A release changes a format in one of two ways: it adds a version and a
migration, or it changes the version in place. The change that stores what a
blocked unit waits for as data changed `gitops.nyl/v1` in place. The desired
document of a unit (and the copy of it that the observed document embeds) now
records each blocked reason as a typed `blocker` (the producer, with its
environment, and the attestation, observed value, or planned change it waits
for) instead of as text under `reason`.

- This Nyl still reads state written by Nyl 0.6, text reasons included, and
  writes the typed form with the next run that changes a document. Nothing
  rewrites state in bulk.
- Nyl 0.6 cannot read a document written in the typed form. Once a run of this
  release has written a blocked unit, `nyl` 0.6 fails on that environment's
  state. Every user of a state repository, in CI and on workstations alike, has
  to upgrade together.
- The `gitops.nyl/v1/state/` JSON Schemas of the desired and observed
  documents describe the typed form.

### Promotion records

`desired/promotions/<path>.yaml`, one `PromotionRecord` per
[PromotionPath](/nyl/orchestration/resource-guides/promotion-path/) that
promoted into the environment, is a file the state layout always listed. It
joins format `v1` without a version change, so an older Nyl neither refuses nor
migrates it.

- A Nyl older than this release keeps the file through its transitions, `hold`,
  `resume`, and `state forget`, but cannot act on it: it refuses an environment
  whose `source` is `$fromPromotion`, and it must not run `reconcile` in an
  environment whose bindings read promotions, because it cannot resolve them.
  Upgrade every Nyl that shares the state before an environment uses promotion.
- This release's snapshots, `state move`, and `state restore` include the
  records. An older Nyl's `state move`, when it copies documents instead of
  history, does not carry them, and its `state restore` leaves them as they are,
  so the current record would sit next to a restored
  `appliedPromotionSequence`.
- The `gitops.nyl/v1/state/promotion-record` JSON Schema describes the record.

### Environment-wide attestations

`observed/attestations.yaml` holds the attestations of the environment's
current state that `nyl attest --name` records without `--unit`, each naming
the state's desired commit, the newest commit that changed the environment's
`desired/` documents, that it attests (see [external
attestations](/nyl/reference/cli/detect-drift/#external-attestations)). The
observed layout always listed it; it joins format `v1` without a version
change.

- A Nyl older than this release keeps the file through its transitions, `hold`,
  `resume`, and `state forget`, but cannot read or write it, so it must not be
  used to run promotion that gates on environment-wide attestations.
- This release's snapshots, `state move`, and `state restore` include the file.
  An older Nyl's `state move`, when it copies documents instead of history,
  does not carry it, and its `state restore` leaves it as it is.

## Preview environments

An [EnvironmentTemplate](/nyl/orchestration/resource-guides/environment-template/)
declares what a preview looks like; each instance is created from it with
`nyl state init --template` or `nyl reconcile --template`, lives only in state,
and shares one state ref with the other instances through `state.path`. Every
command names an instance with `-e` like a declared environment, and a plain
run renders it at the source commit its record names.

## Local runs

Every command that reads an environment's remote state keeps the clone's own
branches of the state refs, `nyl/<environment>/desired` and
`nyl/<environment>/observed` by default, as the local known version of the
state. It fast-forwards them, creating them when needed, never rewrites one
that diverged, and sets no upstream, so a bare `git push` does not publish
them. `git log nyl/dev/desired` works in any clone that ran Nyl.

**Without a remote**, when nothing names a state repository and the checkout
has no `origin`, those branches are the state. Runs are ordinary runs with the
clone's own lease, and `nyl state init -e <env>` creates the state there.

**Adding a remote.** Once the state repository resolves to a remote, a run
finds no state there and exits 1 with `NYL-STATE-MISSING`, naming the move
from the local branches. Move the state with
[`nyl state move -e <env> --from local`](/nyl/reference/cli/state/#nyl-state-move):
it pushes the branches' history to the remote, records the move there, and
leaves the local branches following the remote.

**`nyl reconcile -e <env> --local`** runs against the configured state
repository without fetching, pushing, or acquiring a remote lease. Local
receipts and checkpoints remain in that repository. Another operator may run
concurrently against remote state, so coordinate external effects separately.

A configured local path or `file://` URL opens that repository directly. When
the configured state identity matches the source checkout, Nyl uses the
checkout. Other remote identities use a dedicated bare repository in the
project cache. `nyl status` and `nyl state init` report the identity and local
path. If a cached repository is missing, run an online state command first.

Online commands refuse when local state contains unpublished work; they never
overwrite or merge those receipts and checkpoints silently. Inspect and
recover the local work before continuing online.

## Git host compatibility

The state repository's host must accept two things:

- refs under the coordination prefix, by default the custom namespace
  `refs/nyl/`, created and deleted on every run and listed by pattern;
- atomic pushes that move a state branch and a lease ref together, each under
  its own lease, where one stale lease rejects the whole push.

These hosts were verified with both the default prefix and the branch prefix
`refs/heads/nyl-run/`:

| Host | Version | `refs/nyl/` | `refs/heads/nyl-run/` |
|---|---|---|---|
| GitHub (github.com) | hosted, October 2026 | ✓ | ✓ |
| GitLab (gitlab.com) | hosted, October 2026 | ✓ | ✓ |
| Forgejo | 11.0.6 | ✓ | ✓ |
| Plain Git (`file://`) | 2.43 | ✓ | ✓ |

On a host that rejects refs outside `refs/heads/`, set
`state.coordinationRefPrefix: refs/heads/nyl-run/` on the Environment. A host
without atomic pushes cannot hold orchestration state.

<details>
<summary>Checking another host</summary>

Run these pushes against a scratch repository on the host. `B` is a branch
such as `refs/heads/nyl-check/desired`, `L` a lease ref such as
`refs/nyl/nyl-check/lease`, and `s1`, `l1`, `s2`, `l2` are commits where `s2`
and `l2` descend from `s1` and `l1`.

1. Create both refs: `git push --atomic --force-with-lease=B: --force-with-lease=L: <url> s1:B l1:L`.
2. A stale lease must reject the whole push, leaving both refs unchanged:
   `git push --atomic --force-with-lease=B:s1 --force-with-lease=L:s1 <url> s2:B l2:L`.
3. Matching leases move both refs: `git push --atomic --force-with-lease=B:s1 --force-with-lease=L:l1 <url> s2:B l2:L`.
4. The lease ref is listed by pattern: `git ls-remote <url> 'refs/nyl/nyl-check/*'`.
5. Both refs are deleted together: `git push --atomic --force-with-lease=L:l2 --force-with-lease=B:s2 <url> :L :B`.

Repeat with `L` under `refs/heads/nyl-run/` to check the branch prefix.

</details>
