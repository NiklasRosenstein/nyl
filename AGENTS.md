# Development Instructions for Nyl

This file provides guidelines for AI assistants (Claude, GitHub Copilot) working on the Nyl project.

## Project Overview

Nyl is a fast Kubernetes manifest generator written in Rust. It supports:
- Jinja2-compatible templating with MiniJinja
- Helm chart integration
- Cluster- and target-aware Kubernetes GitOps configuration
- Git repository support with authentication
- Kubernetes client integration (kubectl diff/apply)
- Target-aware Kubernetes GitOps trees, diffs, and publication

**Primary Language:** Rust 1.93.0+  
**Build System:** Cargo  
**Task Runner:** mise  
**Documentation:** Astro/Starlight

## Core principle

Everything Nyl does is driven by configuration declared in Git, and every
invocation takes the same path over it: a local or bootstrapping run, a CI
render, a publication, and an orchestration run. Implement shared behavior in
the layer every entry point calls, never in one command. A command must not
read inputs outside the declaration, such as the process environment, the
kube context, or unrecorded local files, unless an explicit flag opts in and
publication rejects the result. Treat a divergence between entry points as a
bug, and document a deliberate one where users choose it.

## Roadmap and Architectural Decisions

- Read [ROADMAP.md](ROADMAP.md) before work that affects Nyl's scope,
  orchestration architecture, state model, driver contracts, or public workflow.
  It is a shared frame of reference, not a fully authoritative specification or
  authorization to implement unrelated milestones. Explicit user instructions
  and verified implementation constraints take precedence.
- Before committing to a key architectural decision that diverges from the
  roadmap, double-check the decision against the relevant code, contracts,
  user goals, and operational failure modes. Use the advisor skill for an
  independent, focused review when available; otherwise perform a separate
  deliberate review. Routine implementation details do not need this process.
- After that check, update ROADMAP.md in the same body of work to describe the
  current direction, its rationale and constraints, affected milestones, and
  any remaining open decisions. Do not leave a known architectural divergence
  documented as the intended plan. Ask the user only when a material product
  choice or authorization remains unresolved; divergence alone does not require
  permission.
- Progress is tracked in the documentation, not in ROADMAP.md: the data
  modules in `nyl/book/src/lib/roadmaps/` render the Orchestration and Domain
  modeling roadmap pages. Tick an item in the change that ships it, keep the
  next step accurate, and set a stage's `done` only when its exit criterion is
  met; a test rejects `done` while an item is unticked. Distinguish proposals
  from implemented capabilities, and preserve milestone identifiers for
  references from issues and pull requests. ROADMAP.md keeps the direction and
  the list of milestone identifiers.
- A roadmap or stage lists the GitHub issues it delivers in `issues`. The
  change that sets its `done` closes them: its pull request says
  `Closes #<number>` for each, or they are closed with a comment linking the
  roadmap page once it merges. A pull request that only advances a stage says
  `Refs #<number>` instead, so the issue stays open until the stage is done.
- Describe the current direction directly. Do not add "previously planned",
  superseded alternatives, or a chronological decision log to ROADMAP.md.
  Historical reasoning belongs in commit messages, pull requests, or dedicated
  decision notes; the roadmap records the selected direction and why it fits.

## Orchestration Architecture

Orchestration follows [design/implementation-architecture.md](design/implementation-architecture.md).
These rules keep it maintainable:

- Respect the crate dependency direction: `nyl-core` depends on nothing Nyl
  and owns the orchestration traits; `nyl-render` never depends on
  orchestration crates; `nyl-orchestration` depends only on `nyl-core` and,
  from M9, the equally pure `nyl-collections`, which both it and
  `nyl-render` use for domain resource rules;
  `nyl-state` and `nyl-units` (the built-in unit kinds: declarations
  and drivers) implement the traits; `nyl-cli` wires them
  together and holds no business rules.
- Decisions are pure functions over snapshots. Only the orchestration shell
  performs effects, and nothing outside it reads the clock, the process
  environment, or generates identifiers; those are passed in.
- Every rule in the design contracts has one owning module whose doc comment
  links the contract section, and at least one test. Bindings, promotion
  selectors, and `nyl get` value forms share one reference resolver.
- Contract walkthroughs are executable scenarios. Changing a contract rule
  updates its scenario, and changing a scenario updates the contract, in the
  same change.
- Use typed identifiers and data-carrying enums for lifecycle and conditions;
  add lifecycle transitions only to the transition table.
- Render every output (tables, JSON/YAML, transition commit summaries, status,
  exit categories) from the operation's single typed report; give errors and
  warnings stable codes with the fix attached. A unit driver's codes are
  generic core codes (see [Driver boundary](#driver-boundary)).
- State-file formats are versioned with golden files. Before changing one,
  ask the user whether to bump or break, and do neither on your own: a bump
  adds a version and a migration, and a break changes the format in place.
  Say what the change is, whether a release has shipped the format, and what
  each choice costs: a bump means a migration and readers that refuse the new
  version, a break means every Nyl sharing the state must upgrade together.
  Agents and reviewers working on a change ask; they do not assume either
  answer from an earlier change.

### Driver boundary

The orchestration engine is generic over registered unit drivers. Native tool
semantics belong to the driver implementing the unit kind. This boundary applies
to behavior and persisted data, not just crate dependencies.

- Keep tool-specific validation, defaults, execution, ownership semantics,
  and recovery requirements in the driver. Shared code owns
  dependency resolution, coordination, lifecycle, and evidence through generic
  driver contracts.
- Shared core protocols, orchestration, state storage, and CLI workflows must
  not select behavior by concrete unit kind, tool name, vendor error code, or
  human diagnostic text. Driver diagnostics may be recorded and displayed
  unchanged; they are not a control protocol.
- Shared protocol and state types describe cross-driver orchestration facts.
  Do not add tool-specific variants or fields, such as a Terraform backend
  variant or an accepted-empty-backend flag. A generic name does not make a
  tool-specific rule generic.
- Drivers raise only generic core codes (`nyl_core::orchestration::codes::Code`),
  named for what happened to a unit, its deployments, or its teardown, never
  for a kind, tool, or reconciler (no `NYL-KUBERNETES-*`, no
  `NYL-TEARDOWN-APPLICATIONS-ORPHANED`). The driver supplies the kind-specific
  message, fix, and an optional `detail` slug for scripts. The engine decides
  from the code alone and never reads `detail`. A driver that needs an outcome
  no code covers adds a generic code that another driver could raise too.
  Codes from Nyl's shared rendering and resource validation (such as
  `NYL-TARGET-*`, `NYL-HELM-*`, and the Kubernetes render checks) describe the
  rendered resources, not the driver, and fall outside this rule, including
  when a driver surfaces them: the same input gives the same code with or
  without orchestration. Codes that only a unit driver raises, or that describe
  what a driver did, are unit codes, even when they live in a shared crate.
- Drivers expose their requirements and validate tool-specific decisions through
  the driver contract. The engine coordinates and records the result without
  interpreting driver-private data. A driver using existing capabilities must
  not require edits to shared scheduling, lifecycle, recovery, or state commands.
- Concrete kind names belong in registration, declarative resource schemas,
  driver implementations, and their documentation and tests. Those locations
  do not authorize kind-specific policy in the engine. Test generic rules with
  test drivers; use real drivers for integration and driver conformance tests.

Reviewers must check the boundary explicitly:

- Trace each tool-specific requirement from declaration through execution,
  recovery, and persistence. Does any shared layer interpret its meaning?
- Inspect shared branches, enums, state fields, and defaults for concrete kind
  names, backend concepts, vendor codes, and message matching. Check semantics
  even when names appear generic.
- Could another driver use the same orchestration path without an engine edit?
  Reject special cases; require a driver-owned decision or a genuinely generic
  contract, with tests at the layer that owns the rule.
- Does a new or changed code name a kind, tool, or reconciler, or exist for
  one driver only? Does any shared code branch on a driver's `detail`?

## Repository Structure

```
/
├── Cargo.toml         # Workspace: shared version, dependencies, and profiles
├── crates/
│   ├── nyl-core/      # Shared gitops.nyl resources, unit fields, schema catalogue, state types, digests, orchestration traits (no effects)
│   ├── nyl-render/    # Kubernetes rendering and Kubernetes GitOps
│   ├── nyl-state/     # State store implementations (Git; in-memory for tests)
│   ├── nyl-orchestration/ # Orchestration decisions and shell; depends only on nyl-core
│   ├── nyl-units/     # Built-in unit kinds (declaration + driver each), registry, process runner
│   └── nyl-e2e/       # Cluster E2E suite (`nyl-e2e` binary); drives the real `nyl`, depends on no Nyl crate
├── nyl/               # The `nyl` command line (plays the nyl-cli role)
│   ├── src/cli/      # Argument parsing, output formats, command wiring
│   ├── tests/        # Integration tests
│   ├── benches/      # Benchmarks
│   ├── book/         # Astro/Starlight documentation
│   └── examples/     # Example projects
├── docker/           # CI rendering image with Nyl and supporting tools
├── examples/         # Top-level examples
└── .github/          # CI/CD workflows
```

Code, tests, and benches import items from the crate that owns them
(`nyl_render::…`, `nyl_core::…`, `nyl_units::…`); no crate re-exports another's
modules. None of the crates is published to crates.io; Nyl ships as release
binaries and container images.

## Development Workflow

### Prerequisites
- Rust 1.93.0 or newer
- kubectl (for diff/apply commands)
- Helm (for Helm chart rendering)
- mise (recommended for task management)
- Node.js 22.23.4 or newer (for the documentation site; Astro rejects older 22.x releases)

### Essential Commands

```bash
# Format code (REQUIRED before commit)
mise run fmt              # or: cargo fmt --all && cargo clippy --workspace --all-targets --fix --allow-dirty

# Lint code
mise run lint             # or: cargo clippy --workspace --all-targets --all-features -- -D warnings

# Run tests
mise run test             # or: cargo test --workspace --all-features

# Pre-commit checks (REQUIRED)
mise run pre-commit       # Runs: fmt-check, lint, test

# Build release binary
mise run build            # or: cargo build --release -p nyl

# Run benchmarks
mise run bench            # or: cargo bench -p nyl

# Cluster E2E suite (docker, kind, kubectl, OpenTofu); see crates/nyl-e2e/README.md
mise run e2e              # or: cargo build -p nyl -p nyl-e2e && target/debug/nyl-e2e run --variant all

# Documentation
mise run docs-serve       # Serve the documentation site
mise run docs-rustdoc     # Generate API docs
```

### Commit Guidelines

1. **Formatting and linting MUST pass before committing or creating PRs.** Run `cargo fmt --all` and `cargo clippy --workspace --all-targets -- -D warnings` (or `mise run fmt` and `mise run lint`) and fix all issues before committing. CI will reject PRs that fail these checks.
2. **Always run `mise pre-commit` before committing** (runs fmt-check, lint, and tests)
3. Commit at regular intervals with descriptive messages
4. Ensure all tests pass
5. Update the user documentation in the same change as any user-visible behavior
   (see [Keeping the docs current](#keeping-the-docs-current))

## Testing Guidelines

### Parallel Test Execution

**CRITICAL:** All tests MUST run in parallel. This is enforced by CI and `mise pre-commit`.

**Requirements:**
- Tests MUST NOT rely on global state (environment variables, global statics)
- Tests MUST NOT modify global state (env::set_var, static mut)
- Use dependency injection for external dependencies (cache dirs, config paths)
- Each test should use isolated temporary directories via `tempfile::TempDir`
- Tests MUST NOT hardcode fixed temp paths like `/tmp/...`; always create per-test paths from `TempDir`

**Example - DON'T:**
```rust
#[test]
fn test_something() {
    env::set_var("NYL_CACHE_DIR", "/tmp/test");  // ❌ Global state!
    // ... test code
}
```

**Example - DO:**
```rust
#[test]
fn test_something() {
    let cache_dir = TempDir::new().unwrap();
    let manager = GitManager::with_cache_dir(cache_dir.path());  // ✓ Injected!
    // ... test code
}
```

### Integration Tests

When testing components that use `GitManager`:
- Use `HelmChartResolver::with_cache_dir()` instead of `new()`
- Pass `Some(cache_dir.path().to_path_buf())` as the cache directory
- Never use `env::set_var("NYL_CACHE_DIR", ...)` in tests

### Test Coverage

Current status:
- 221+ unit tests
- 34 integration tests  
- 90%+ code coverage

### High-value assertions

- Every test and assertion must protect a user-visible behavior, a durable
  invariant, or an integration boundary. Be able to name the failure it would
  catch and why that failure matters.
- Test shared behavior once at the layer that owns it. Command integration
  tests should cover command-specific composition instead of repeating generic
  error-formatting assertions already covered by the error type.
- Prefer positive assertions that define the current contract. Do not assert
  that obsolete wording or an implementation detail is absent merely because
  it appeared in a previous version. A negative assertion is appropriate when
  absence is itself a durable safety, security, or compatibility invariant.
- Regression tests should describe a reachable failure mode and its lasting
  expected behavior. Do not accumulate assertions whose only purpose is to
  memorialize the individual symptom of a completed change.

Run tests with coverage:
```bash
mise run coverage  # Generates HTML report in nyl/coverage/
```

### Test Organization and Patterns

**Test structure:**
- Unit tests: In the same file as the code using `#[cfg(test)] mod tests`
- Integration tests: In `tests/` directory
- Test fixtures: Place in `tests/fixtures/` or create in `TempDir`

**Common patterns:**
```rust
// Arrange-Act-Assert pattern
#[test]
fn test_parse_config_with_valid_yaml() {
    // Arrange
    let yaml = "key: value";
    
    // Act
    let result = parse_config(yaml);
    
    // Assert
    assert!(result.is_ok());
    assert_eq!(result.unwrap().key, "value");
}

// Using Result<()> for cleaner error handling in tests
#[test]
fn test_operation() -> Result<()> {
    let value = may_fail()?;
    assert_eq!(value, expected);
    Ok(())
}
```

**Mock and stub guidelines:**
- Use dependency injection to allow test doubles
- Create test-specific implementations of traits
- Prefer real implementations over mocks when practical
- Use `TempDir` for filesystem operations instead of mocking


## Code Style and Architecture

### Style Guidelines
- Follow Rust standard formatting (enforced by `cargo fmt`)
- Use `clippy` warnings as guidance (zero warnings policy)
- Prefer explicit error handling with `Result<T, E>` and `?` operator
- Use descriptive variable and function names
- Add documentation comments (`///`) for public APIs

### Naming Conventions
- **Functions and methods:** `snake_case` (e.g., `render_manifest`, `get_config`)
- **Types and structs:** `PascalCase` (e.g., `HelmChart`, `GitManager`)
- **Constants:** `SCREAMING_SNAKE_CASE` (e.g., `DEFAULT_CACHE_DIR`, `MAX_RETRIES`)
- **Test functions:** `test_<function>_<scenario>` (e.g., `test_render_with_target`, `test_git_clone_fails`)
- **Modules:** `snake_case` (e.g., `helm_resolver`, `template_engine`)
- **Trait names:** Descriptive nouns or adjectives in `PascalCase` (e.g., `Resolver`, `Renderable`)

### Clippy Policy
- Zero warnings enforced with `-D warnings` flag
- All clippy warnings treated as errors in CI
- Use `#[allow(...)]` sparingly and always with a comment explaining why
- Common acceptable suppressions (with justification):
  - `#[allow(clippy::too_many_arguments)]` - when builder pattern is impractical
  - `#[allow(clippy::module_inception)]` - for module re-exports

### Error Handling
- Use custom error types in `src/error.rs`
- Provide context with `.context()` or `.with_context()`
- Return `Result<T, NylError>` from functions that can fail
- Use `anyhow::Result` sparingly, prefer typed errors

### API Design Guidelines
- **Return types:**
  - Use `Result<T, E>` for operations that can fail
  - Use `Option<T>` for values that may be absent (not errors)
  - Return references (`&T`) when ownership transfer is not needed
  - Return owned types (`T`) when the caller needs ownership
- **Function parameters:**
  - Take references (`&T`, `&str`) for read-only access
  - Use `impl Trait` for parameters to accept any type implementing a trait
  - Prefer `&str` over `&String` and `&[T]` over `&Vec<T>`
- **Public API stability:**
  - Mark unstable APIs with `#[doc(hidden)]` or feature flags
  - Use semantic versioning: breaking changes require major version bump
  - Add deprecation warnings before removing public APIs: `#[deprecated(since = "x.y.z", note = "use X instead")]`
- **Trait design:**
  - Keep traits focused and composable (single responsibility)
  - Provide default implementations where sensible
  - Use associated types for type relationships
  - Consider `Send + Sync` bounds for concurrent usage

### Architecture Patterns
- **Dependency Injection:** Pass dependencies (cache dirs, config paths) explicitly
- **Builder Pattern:** Use for complex object construction (e.g., `HelmChartResolver`)
- **Trait Composition:** Define traits for testability and extensibility
- **Immutability:** Prefer immutable data structures where possible

### Kubernetes GitOps invariants

- `DeploymentTarget.spec.applicationGroupSelector` matches literal
  `ApplicationGroup.metadata.labels` before target rendering. Effective
  `ApplicationGroup.spec.enabled` is evaluated after selection.
- `DeploymentTarget.spec.reconciler` is required and names exactly one of
  `argocd` and `direct`; no reconciler is implied. An explicit `ArgoCDInstance`
  makes `reconciler.argocd.instanceRef` mandatory for every Argo CD target.
  With no explicit instances, `reconciler: {argocd: {}}` selects an implicit
  target-local instance using the target's workload Cluster and the `argocd`
  namespace, and `instanceRef` is refused. The former top-level `argocdRef` is
  rejected with its fix.
- Every enabled catalog Application recursively sources `_nyl/catalog`. Its
  defaults require manual sync with apply-only-out-of-sync and server-side
  apply options, cascade deletion in the foreground, and require confirmation
  before self-pruning.
- An ApplicationGroup has at most one of `projectRef` and `projectTemplate`.
  Declaring neither implies an AppProject named after the group that admits only
  what its Applications deploy: the target publication repository, the target
  Cluster with the group's Release namespaces, and the rendered resource kinds by
  scope. `projectTemplate` mirrors the AppProject spec fields; declared fields are
  kept as written and omitted fields take those derived values. Deriving a
  whitelist fails when a rendered kind's scope is unknown, never guessing.
  Releases may narrow their resource content but never expand a generated project's namespace or cluster-resource policy.
- Kubernetes bootstrap namespaces are externally owned unless an explicit
  `sharedNamespaces` policy delegates ownership. Authorization to render into
  one does not imply ownership of its Namespace object.
- Names generated into one ArgoCDInstance namespace must be unambiguous across
  targets. Require explicit target-qualified templates instead of silently
  rewriting user-facing Application or AppProject names.

### Module Organization

`crates/nyl-core/src/` holds `resources/`, `orchestration/` (identifiers, state
documents, the driver interface, and ports), `bindings`, `constants`, `digest`,
`json_pointer`, `local_path`, and `settings`. `crates/nyl-render/src/` holds the rest, and
`nyl/src/cli/` the command line:

```
src/
├── cli/          # Command-line interface (clap)
├── config/       # Configuration loading and validation
├── template/     # Template engine (MiniJinja wrapper)
├── generator/    # Manifest generation pipeline
├── kubernetes/   # Kubernetes client (kube-rs)
├── resources/    # Kubernetes rendering and GitOps resources and their catalogue
├── git/          # Git repository management
├── gitops/       # Kubernetes GitOps discovery, compilation, layout, and ownership
├── helm/         # Helm chart processing
├── components/   # Component discovery and registry
├── secrets/      # Secrets provider framework
└── util/         # Shared utilities
```

### Kubernetes GitOps invariants

- Cluster and Release use `k8s.nyl/v1`; Argo CD control resources
  (DeploymentTarget, ArgoCDInstance, ApplicationGroup, AppProjectDefinition) use
  `k8s.gitops.nyl/v1`; shared GitRepository resources use `gitops.nyl/v1`. They have a static `apiVersion`, `kind`, and `metadata.name` envelope.
- Nyl's labels, annotations, and Secret types use the `.nyl` API group of the
  layer that owns them (`k8s.nyl/`, `k8s.gitops.nyl/`), never another domain;
  the reserved `.nyl` suffix is deliberate. Keys are defined in
  `nyl_core::constants`; identifiers from before the `.nyl` groups live only in
  `constants::legacy`, for reading and migration diagnostics.
- A Cluster describes one concrete Argo CD destination, its deterministic
  Kubernetes capabilities, cluster-fact values, and an optional local context.
  A DeploymentTarget binds exactly one Cluster to one publication destination.
- Cluster values are merged recursively with target values; target values win.
  ApplicationGroups inherit the target Cluster destination.
- ApplicationGroup and AppProjectDefinition specs are rendered after target
  selection, so structural templating is valid beneath the static envelope.
- Discovery follows Git visibility across the whole project, the directory
  containing `nyl.toml` and beneath it. The `config/` and `applications/`
  paths are scaffold conventions, not lookup restrictions. `nyl.toml` is the
  nearest one above the working directory, or `nyl/nyl.toml` at a worktree
  root without its own.
- Local paths in this repository follow one rule, owned by
  `nyl_core::local_path` for the authored string and nyl-render's
  `util::project_path` for resolution: relative to the `nyl.toml` directory with leading `..`
  allowed, or `/`-rooted at the Git worktree, never leaving it or traversing a
  symlink. Recorded paths are project-relative beneath the `nyl.toml`
  directory and `/`-prefixed elsewhere, so projects with `nyl.toml` at the root
  keep byte-identical output.
- Commands that render another revision locate its project with
  `locate_checkout_project`: the current location first, then invocation
  candidates and `[project] previous_paths`, never an unnamed location, so
  another project in the repository cannot stand in for it. Missing
  candidates are skipped, never required, so a recorded move stays valid
  before and after it merges.
- One target owns one publication repository/revision/path-prefix tuple. Targets sharing a
  repository revision must have disjoint prefixes.
- `publish-tree` attributes reproducible output to a committed revision. A
  dirty worktree is verified against a clean render of `HEAD` unless the user
  explicitly requires a wholly clean worktree or permits dirty provenance.
- Rendered reconciliation removes only files recorded in `_nyl/index.json` and
  fails when owned files were modified outside Nyl. It accepts bytes from an
  interrupted intended generation so the next run can converge, and rejects
  symlink traversal inside the output tree.
- Destination and additional Namespaces belong to their owning workload
  Application by default. Shared namespace policy may instead select one
  workload Release, a dedicated generated Application, or external ownership.
  Workload resources may have only one Application owner per destination
  cluster.
- Remote source sessions expose neither secrets nor process environment and
  reject checkout symlinks and search paths outside the remote project root.
- Tree and direct commands exclude project secrets and process environment
  unless the invocation explicitly allows secret inputs. Remote source sessions
  remain restricted when that option is enabled.
- Direct commands (`render`, `diff`, `apply`) take a target's Release from the
  compiled target (`gitops::direct`), so they work on what its Application
  deploys; `--release-only` and standalone renders share the per-Release rules
  of `settle_standalone_release`. A declared DeploymentTarget always supplies
  the cluster, and `render` with a target never connects to Kubernetes.
  Without GitOps configuration, `--context` is the explicit opt-in to a kube
  context whose live capabilities replace the Cluster's; one decision,
  `select_cluster_source`, chooses for every direct command, and tree and
  publication commands accept no such mode. No command takes a namespace from
  the kube context. Pruning and purging follow each live resource's Argo CD
  `Prune`/`Delete` sync option.
- Generated Argo CD Applications use ordinary recursive directory sources.

## Common Tasks

### Adding a New CLI Command
1. Create command module in `nyl/src/cli/commands/`
2. Define command struct with `clap` derives
3. Implement command logic in the module
4. Register command in `nyl/src/cli/mod.rs`
5. Add integration test in `tests/`
6. Document it in `nyl/book/src/content/docs/reference/cli/` and list the page in the
   Reference topic of `nyl/book/astro.config.mjs`; topic sidebars are explicit lists

### Adding a Template Filter
1. Add filter function in `crates/nyl-render/src/template/mod.rs`
2. Register in `TemplateEngine::new()`
3. Add unit test
4. Document it in the Kubernetes Rendering section, `nyl/book/src/content/docs/kubernetes-rendering/`

### Adding a New Resource Type
1. Define the resource struct in the crate that owns it: Kubernetes rendering and
   Kubernetes GitOps resources in `crates/nyl-render/src/resources/` (with its
   descriptor and example in `catalog.rs`), resources orchestration also reads
   in `crates/nyl-core/src/resources/`, and unit kinds in `crates/nyl-units/`
2. Implement `Serialize`, `Deserialize` traits
3. Add parsing logic in `crates/nyl-render/src/config/`
4. Add validation in the resource type's `validate` method
5. Add tests
6. Regenerate the schemas, which generate the reference page, and add a usage guide
   under the owning section's `resource-guides/` directory

### Updating Dependencies
1. Run `cargo update` to update within semver bounds
2. For major updates, edit `Cargo.toml` manually
3. Run `cargo check` and `cargo test` to verify
4. Check for deprecation warnings with `cargo clippy`
5. Update `Cargo.lock` (committed to repo)

### Adding New Dependencies
- **Evaluation criteria:**
  - Active maintenance and community support
  - Minimal transitive dependencies
  - Compatible license (MIT, Apache-2.0)
  - Good test coverage and documentation
- **Process:**
  1. Check if functionality can be implemented without external dependency
  2. Review crate on crates.io for download count, recent updates, and open issues
  3. Add dependency with minimal features: `dependency = { version = "x.y", default-features = false, features = ["needed-feature"] }`
  4. Document why the dependency is needed in commit message or code comments
  5. Run `cargo tree` to check for dependency bloat
- **Avoid:** Dependencies with long build times, large binary size impact, or many transitive deps

## Performance Considerations

- **Minimize allocations:** Use `&str` instead of `String` where possible
- **Lazy initialization:** Use `OnceCell` or `LazyLock` for expensive initialization
- **Parallel processing:** Use `rayon` for data-parallel operations
- **Caching:** Cache expensive operations (Git clones, Helm downloads)
- **Profile before optimizing:** Use `cargo bench` to measure performance

### Kubernetes GitOps cache invariants

- Every value that can affect rendered bytes must enter the shared dependency
  recorder at the layer that consumes it. This includes file content and
  directory membership, effective target context, admitted environment and
  secrets, resolved source identities, Kubernetes capabilities, and external
  tool fingerprints.
- Treat an input as non-cacheable when it cannot be observed or revalidated
  completely. A cache hit must never depend on an assumed input.
- Sensitive context uses the cache-local keyed fingerprint and never appears
  raw or as a directly guessable digest in dependency records. Cache artifacts
  can contain rendered secrets and must retain private filesystem permissions.
- Helm `lookup` is off unless enabled: `spec.lookup: true` on a HelmChart,
  or for a Component the `k8s.nyl/helm-lookup` annotation, which wins over
  `lookup: true` in `nyl-component.yaml`. A chart that calls it undeclared
  warns (`NYL-HELM-LOOKUP-UNDECLARED`); `false` states the opt-out. It reads
  only a declared source: the target's last publication, restricted to the
  objects of the Release being rendered. Every lookup, with its result digest
  (a keyed fingerprint for Secret data), enters the dependency
  recorder at each cache layer, and a cached render is reused only while each
  recorded lookup still returns the same result, under the scope it was made
  for (a Helm cache key includes it). An unreadable source is an error, never
  an absent object, and so is an object held at another version than it was
  looked up at. What the lookup API lists as `.Capabilities` never depends on
  what the source holds or on what the chart renders. Live lookups
  (`--lookup=live`, `render`, `diff`, and `apply` only) are never cached, read
  only the Release's own objects one by one (never a cluster-wide list), fail
  on an object the cluster holds that no recorded revision or publication of
  the Release lists instead of reading it as absent, and are refused by tree
  and publication commands like `--context`.
- The rendered ownership index describes published ownership and provenance;
  it is not a complete render-cache key.
- Corrupt, incomplete, or unavailable cache state is a cache miss. It must not
  change output semantics or turn a valid uncached render into a failure.

See `BENCHMARKS.md` for detailed performance analysis.

## Documentation

### Types of Documentation
1. **Code comments:** For implementation details
2. **Doc comments (`///`):** For public APIs (generates rustdoc)
3. **Documentation site (`nyl/book/`):** User-facing documentation (Astro/Starlight)
4. **README.md:** Quick start and overview
5. **IMPLEMENTATION.md:** Development status and technical details

### Writing Documentation
- Resource reference pages and catalog summaries are generated from Rust-derived
  JSON Schemas. Put purpose and field descriptions in Rust doc comments and
  examples in schema annotations. Every non-unit resource's doc comment includes
  `## When needed` and `## If omitted` sections; the catalog reads these sections
  from the schema description. Keep workflow narratives in the Astro guides.
  Regenerate schemas with `nyl schema all --output-dir nyl/book/public/reference/schemas`.
- Document all public functions and types
- Include examples in doc comments
- Use markdown formatting
- Link to related items with `[Item]` or `[crate::path::to::Item]`
- Test examples with `cargo test --doc`

### Keeping the docs current

The documentation site is part of the product. A change to user-visible
behavior updates the docs in the same commit: commands, flags, defaults,
output, error codes, resources and fields, configuration, and the steps a
workflow takes. A pull request whose behavior the docs no longer describe is
not done. Describe what Nyl does today; mark work in progress as such, as the
Orchestration section does.

The site is split into sections, each with its own sidebar
(`nyl/book/astro.config.mjs`). Put content where readers look for it:

| Content | Location under `nyl/book/src/content/docs/` |
| --- | --- |
| First steps and the core principle | `start/`, `index.mdx` |
| Rendering and applying manifests directly | `kubernetes-rendering/` |
| The rendered manifest pattern | `kubernetes-gitops/` |
| Environments, state, orchestration, and its roadmap | `orchestration/` |
| Domain modeling and its roadmap | `domain-modeling/` |
| One page per command or closely related pair | `reference/cli/` |
| `nyl.toml` and editor schemas | `reference/` |
| Usage guide for a resource | the owning section's `resource-guides/` |

Write guides for readers arriving from search or another section. State any
prerequisites in a short introductory sentence and link to the setup. Carry
the same filenames and resource names through connected examples. Explain
unfamiliar terms briefly on first use, linking concepts to their guide or
`start/core-concepts`, resources to usage guides, commands to the CLI reference
and individual fields to schema anchors. Link unfamiliar flags to the section
that explains the choice. Keep the full explanation in one place.

Command pages document usage, options, and exit codes. Commands that share
options document them on one page and link to it from the others.

Mechanics that are easy to miss:

- Sidebars are explicit lists. Add every new page to its section in
  `astro.config.mjs`, and list a new command in `reference/cli/index.md` under
  its purpose group.
- Moving or renaming a page updates every link to it, including links in Rust
  sources. The docs keep no redirects from old routes.
- A new resource joins a section in `resourceSections` (`src/lib/resources.mjs`),
  needs a usage guide (the build fails without one), and appears in its
  section's diagram (`src/components/ResourceDiagram.astro`) when it references
  or is referenced by other resources there. A changed reference field updates
  that diagram.
- The four layers (Kubernetes Rendering, Kubernetes GitOps, Orchestration, Domain
  modeling) are listed once, in `src/lib/layers.mjs`. The sidebar topics and
  the landing page read that list, so renaming or
  reordering a layer updates it, `astro.config.mjs`, and the landing page's copy
  (`src/components/Landing.astro`) together.
- Regenerate schemas after changing a resource's Rust doc comments or fields.
- A deprecation keeps the old form working, warns when the CLI reads it, and
  adds a row to `reference/deprecations.md`. Deprecated API versions live in
  `DEPRECATED_API_VERSIONS` (`nyl_core::resources::schema`); removing support
  deletes the entry and its row together.
- Write links as `/nyl/...`; the build rewrites them for preview deployments
  and fails on links to missing pages.
- Show example output in a `console` block: commands start with `$ `, and every
  other line renders dimmed as output and is left out of the copy button. Take
  the output from a real run, not from memory.

### Building Documentation
```bash
# User documentation
mise run docs-serve        # Serve with live reload
mise run docs-build        # Build and check every internal link
(cd nyl/book && npm test)  # Check schemas, examples, and navigation

# API documentation (rustdoc)
mise run docs-rustdoc      # Opens in browser
```

## CI/CD Pipelines

### Workflows
- **ci.yaml:** Unified CI for quality checks, cross-platform tests, image/chart packaging, and develop integration tests
- **docs.yaml:** Deploy documentation to GitHub Pages
- **release.yml:** Binary releases with cargo-dist

### Release Process
1. Make sure `.changelog/_unreleased.toml` describes every user-visible change
   since the last release. Changes add their entry there as they land.
2. Run `scripts/release.sh X.Y.Z`: it bumps the shared workspace version in the
   root `Cargo.toml` and `Cargo.lock`, renames `.changelog/_unreleased.toml` to
   `.changelog/X.Y.Z.toml` with the release date, commits both in one commit,
   tags `vX.Y.Z`, and pushes. A prerelease such as `X.Y.Z-rc.1` keeps the
   unreleased file
3. GitHub Actions builds and publishes binaries and images; nothing is published
   to crates.io

See `.github/RELEASE_TESTING.md` for release testing checklist.

## Troubleshooting

### Common Issues

**Tests fail with "Address already in use":**
- Ensure tests don't use hardcoded ports
- Use `port: 0` for dynamic port allocation

**Git authentication fails in tests:**
- Mock Git operations or use local test repositories
- Don't rely on external Git services in unit tests

**Cargo build is slow:**
- Use `cargo build` (debug) for development
- Use `sccache` for caching (optional)
- Incremental compilation is enabled by default

**Binary size is large:**
- Use `cargo build --release` for optimized builds
- Profile includes `strip = true` to remove debug info
- LTO (Link Time Optimization) is enabled in release profile

## Security

- Never commit secrets or credentials
- Use `SOPS` for encrypting sensitive data
- Validate all user input in CLI commands
- Use `cargo audit` to check for vulnerabilities:
  ```bash
  mise run security-audit
  ```

## Additional Resources

- [Rust Book](https://doc.rust-lang.org/book/)
- [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/)
- [MiniJinja Documentation](https://docs.rs/minijinja/)
- [kube-rs Documentation](https://docs.rs/kube/)
- [clap Documentation](https://docs.rs/clap/)

## Getting Help

- Check existing issues: https://github.com/NiklasRosenstein/nyl/issues
- Review documentation: https://niklasrosenstein.github.io/nyl/
- Read implementation notes: `nyl/IMPLEMENTATION.md`
- Check benchmarks: `nyl/BENCHMARKS.md`

---

**Remember:** Always run `mise pre-commit` before pushing code!
