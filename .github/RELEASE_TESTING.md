# Release Workflow Testing Guide

Local checks leave the repository unpublished. Pushing a release tag also
publishes the Python package to PyPI, including prereleases. Use a new version
and Python 3.11+ with the release script. Supported prereleases end in
`-alpha.N`, `-beta.N` or `-rc.N`. Deleting a GitHub release does not undo a
PyPI publication.

Nyl ships as release binaries and container images. Its Rust crates
are not published to crates.io.

## Quick Reference

| Tag Pattern | Result |
|-------------|--------|
| `v0.1.0-rc.1` | Prerelease: build artifacts, create GitHub release |
| `v0.1.0-beta.1` | Prerelease: build artifacts, create GitHub release |
| `v0.1.0-alpha.1` | Prerelease: build artifacts, create GitHub release |
| `v0.1.0` | Full release: build artifacts, create GitHub release |

## Testing Methods

### Method 1: Publish a prerelease

Create a prerelease tag to test the entire workflow:

```bash
# Test the workflow with a prerelease tag
scripts/release.sh 0.1.0-rc.1

# What happens:
# ✅ Workflow runs end-to-end
# ✅ Binaries are built for all platforms
# ✅ GitHub release is created (marked as prerelease)
```

### Method 2: Local Validation

Test components locally before pushing tags:

```bash
# 1. Verify binary builds
cargo build --release -p nyl-cli

# 2. Check dist plan
cargo install cargo-dist
dist plan

# 3. Test dist build locally
dist build
```

### Method 3: Check GitHub Actions Locally

Use [act](https://github.com/nektos/act) to test workflows locally:

```bash
# Install act
# brew install act  # macOS
# See: https://github.com/nektos/act#installation

# Test the release workflow (requires Docker)
act -W .github/workflows/release.yml -j build-local-artifacts

# Note: act has limitations and may not perfectly replicate GitHub Actions
```

## Testing Checklist

Before creating a real release, verify:

- [ ] All tests pass: `mise run pre-commit`
- [ ] Clippy is clean: `cargo clippy --workspace --all-targets --all-features`
- [ ] Formatting is correct: `cargo fmt --all --check`
- [ ] Workspace version updated in the root `Cargo.toml` (`scripts/release.sh` does this)
- [ ] `.changelog/_unreleased.toml` lists the release's changes (`scripts/release.sh` renames it to `.changelog/<version>.toml`)
- [ ] Documentation builds: `mise run docs-build`
- [ ] `dist plan` lists the `nyl` binary for the `nyl-cli` package
- [ ] Test with prerelease tag (e.g., `v0.1.0-rc.1`)
- [ ] Verify that the GitHub release includes the `nyl-cli-*` archives and installer
      and their `nyl-*` aliases. Check both sets of archives with `sha256sum -c sha256.sum`.
- [ ] Verify binary sizes are acceptable (<20MB)

## Workflow Behavior

1. **plan** job: Determines whether this is a prerelease
2. **build-local-artifacts** job: Builds binaries for all platforms
3. **build-global-artifacts** job: Creates checksums and archives
4. **host** job: Uploads artifacts to the GitHub release (marked as prerelease for prerelease tags)
5. **announce** job: Finalizes release

## Common Issues

### "package appears to have no version"

**Cause**: The workspace version in the root `Cargo.toml` doesn't match the tag.

**Fix**:
```bash
# Bumps the shared workspace version, commits, tags, and pushes
scripts/release.sh 0.1.0
```

### `dist plan` does not list `nyl`

**Cause**: The workspace packages set `publish = false`, which cargo-dist
treats as "do not distribute" unless the package opts in.

**Fix**: Keep `[package.metadata.dist] dist = true` in `crates/nyl-cli/Cargo.toml`.

## Recommended Release Process

The release script allows Cargo to access the registry when refreshing the
workspace versions in `Cargo.lock`. The local registry cache does not need to
contain every locked dependency before starting a release.

1. **Prepare release**:
   ```bash
   # Complete the entries in .changelog/_unreleased.toml
   git commit -am "chore: prepare v0.1.0 release"
   git push
   ```

2. **Test with prerelease**:
   ```bash
   scripts/release.sh 0.1.0-rc.1
   # Wait for workflow, verify everything works
   ```

3. **Create stable release**:
   ```bash
   scripts/release.sh 0.1.0
   # Workflow creates the GitHub release
   ```

4. **Verify**:
   - Check GitHub release: https://github.com/NiklasRosenstein/nyl/releases
   - Test installation with the shell installer or container image

## Emergency Rollback

If a release goes wrong:

```bash
# Delete release from GitHub
gh release delete v0.1.0 --yes

# Delete tag
git tag -d v0.1.0
git push origin :refs/tags/v0.1.0
```

Then publish a new patch version (e.g., v0.1.1) with fixes.
