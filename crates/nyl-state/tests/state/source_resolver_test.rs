//! The Git source resolver against a bare origin and its clone: revisions,
//! reachability, pinned worktrees, and the default branch.
//!
//! Contract: [Source](../../../../design/orchestration-core.md#source) and
//! [Pinned commits](../../../../design/orchestration-core.md#pinned-commits).

use std::path::PathBuf;

use git2::{Oid, Repository, Signature, Time};
use nyl_core::orchestration::ids::CommitId;
use nyl_core::orchestration::ports::{SourceRepository, SourceResolver};
use nyl_git::GitAuth;
use nyl_state::source::GitSourceResolver;
use tempfile::TempDir;

/// A bare origin with `main` (c1, c2), `feature` (c3 on c2), and tag `v1`
/// (c1), and a clone of it whose only local branch is `main`.
struct World {
    root: TempDir,
    c1: Oid,
    c2: Oid,
    c3: Oid,
}

fn signature() -> Signature<'static> {
    Signature::new("Test", "test@example.com", &Time::new(1_700_000_000, 0)).unwrap()
}

/// Commit `files` (path, content) on top of `parent` without touching refs.
fn commit(repository: &Repository, parent: Option<Oid>, files: &[(&str, &str)], message: &str) -> Oid {
    let mut index = git2::Index::new().unwrap();
    if let Some(parent) = parent {
        index
            .read_tree(&repository.find_commit(parent).unwrap().tree().unwrap())
            .unwrap();
    }
    for (path, content) in files {
        let blob = repository.blob(content.as_bytes()).unwrap();
        index
            .add(&git2::IndexEntry {
                ctime: git2::IndexTime::new(0, 0),
                mtime: git2::IndexTime::new(0, 0),
                dev: 0,
                ino: 0,
                mode: 0o100_644,
                uid: 0,
                gid: 0,
                file_size: 0,
                id: blob,
                flags: 0,
                flags_extended: 0,
                path: path.as_bytes().to_vec(),
            })
            .unwrap();
    }
    let tree = repository.find_tree(index.write_tree_to(repository).unwrap()).unwrap();
    let parents = parent
        .map(|parent| repository.find_commit(parent).unwrap())
        .into_iter()
        .collect::<Vec<_>>();
    let parents = parents.iter().collect::<Vec<_>>();
    repository
        .commit(None, &signature(), &signature(), message, &tree, &parents)
        .unwrap()
}

impl World {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let origin = Repository::init_bare(root.path().join("origin.git")).unwrap();
        let c1 = commit(&origin, None, &[("nyl/nyl.toml", ""), ("app.txt", "one")], "c1");
        let c2 = commit(&origin, Some(c1), &[("app.txt", "two")], "c2");
        let c3 = commit(&origin, Some(c2), &[("app.txt", "three")], "c3");
        origin.reference("refs/heads/main", c2, true, "main").unwrap();
        origin.reference("refs/heads/feature", c3, true, "feature").unwrap();
        origin.set_head("refs/heads/main").unwrap();
        let c1_object = origin.find_object(c1, None).unwrap();
        origin.tag("v1", &c1_object, &signature(), "v1", false).unwrap();

        git2::build::RepoBuilder::new()
            .clone(
                root.path().join("origin.git").to_str().unwrap(),
                &root.path().join("clone"),
            )
            .unwrap();
        Self { root, c1, c2, c3 }
    }

    fn clone_dir(&self) -> PathBuf {
        self.root.path().join("clone")
    }

    fn resolver(&self) -> GitSourceResolver {
        GitSourceResolver::new(self.clone_dir().join(".git"), GitAuth::none())
    }

    #[cfg(unix)]
    fn origin_url(&self) -> String {
        url(&self.root.path().join("origin.git"))
    }
}

#[cfg(unix)]
fn url(path: &std::path::Path) -> String {
    format!("file://{}", path.display())
}

fn id(oid: Oid) -> CommitId {
    CommitId::new(oid.to_string()).unwrap()
}

#[test]
fn test_resolve_revision_finds_branches_tags_and_commits() {
    let world = World::new();
    let resolver = world.resolver();
    let this = SourceRepository::This;
    assert_eq!(resolver.resolve_revision(&this, "main").unwrap(), id(world.c2));
    // Only origin/feature exists in the clone.
    assert_eq!(resolver.resolve_revision(&this, "feature").unwrap(), id(world.c3));
    assert_eq!(resolver.resolve_revision(&this, "v1").unwrap(), id(world.c1));
    assert_eq!(
        resolver.resolve_revision(&this, &world.c1.to_string()).unwrap(),
        id(world.c1)
    );
    let error = resolver.resolve_revision(&this, "release/prod").unwrap_err();
    assert!(error.to_string().contains("release/prod"), "{error}");
    let absent = "0123456789abcdef0123456789abcdef01234567";
    let error = resolver.resolve_revision(&this, absent).unwrap_err();
    assert!(error.to_string().contains(absent), "{error}");
}

#[cfg(unix)] // A `file://` URL of a temporary path.
#[test]
fn test_resolve_revision_of_a_url_repository_fetches_it() {
    let world = World::new();
    let resolver = world.resolver();
    let other = SourceRepository::Url(world.origin_url());
    assert_eq!(resolver.resolve_revision(&other, "feature").unwrap(), id(world.c3));
    assert_eq!(resolver.resolve_revision(&other, "refs/tags/v1").unwrap(), id(world.c1));
    assert_eq!(
        resolver
            .reachable_from(&other, &id(world.c1), &["main".to_owned()])
            .unwrap(),
        Some("main".to_owned())
    );
    assert_eq!(resolver.default_branch(&other).unwrap(), "main");
}

#[test]
fn test_reachable_from_main_but_not_from_a_feature_only_commit() {
    let world = World::new();
    let resolver = world.resolver();
    let this = SourceRepository::This;
    let main = vec!["main".to_owned()];
    assert_eq!(
        resolver.reachable_from(&this, &id(world.c1), &main).unwrap(),
        Some("main".to_owned())
    );
    assert_eq!(
        resolver.reachable_from(&this, &id(world.c2), &main).unwrap(),
        Some("main".to_owned())
    );
    assert_eq!(resolver.reachable_from(&this, &id(world.c3), &main).unwrap(), None);
    let with_glob = vec!["main".to_owned(), "feat*".to_owned()];
    assert_eq!(
        resolver.reachable_from(&this, &id(world.c3), &with_glob).unwrap(),
        Some("feat*".to_owned())
    );
    let absent = CommitId::new("0123456789abcdef0123456789abcdef01234567").unwrap();
    assert_eq!(resolver.reachable_from(&this, &absent, &with_glob).unwrap(), None);
}

#[test]
fn test_worktree_is_a_clean_detached_checkout_of_the_commit() {
    let world = World::new();
    let resolver = world.resolver();
    // Uncommitted changes in the entry clone never reach a pinned worktree.
    std::fs::write(world.clone_dir().join("app.txt"), "dirty").unwrap();
    std::fs::write(world.clone_dir().join("untracked.txt"), "x").unwrap();

    let first = world.root.path().join("workspace/first");
    let second = world.root.path().join("workspace/second");
    resolver
        .worktree(&SourceRepository::This, &id(world.c1), &first)
        .unwrap();
    resolver
        .worktree(&SourceRepository::This, &id(world.c3), &second)
        .unwrap();

    assert_eq!(std::fs::read_to_string(first.join("app.txt")).unwrap(), "one");
    assert!(first.join("nyl/nyl.toml").is_file());
    assert!(!first.join("untracked.txt").exists());
    assert_eq!(std::fs::read_to_string(second.join("app.txt")).unwrap(), "three");

    let checkout = Repository::open(&first).unwrap();
    assert!(checkout.head_detached().unwrap());
    assert_eq!(checkout.head().unwrap().target(), Some(world.c1));
    let mut options = git2::StatusOptions::new();
    options.include_untracked(true).include_ignored(false);
    assert!(checkout.statuses(Some(&mut options)).unwrap().is_empty());
    // Discovery from inside the checkout finds the checkout, not the clone.
    let discovered = Repository::discover(first.join("nyl")).unwrap();
    assert_eq!(
        discovered.workdir().unwrap().canonicalize().unwrap(),
        first.canonicalize().unwrap()
    );

    // Each call is independent.
    std::fs::write(second.join("app.txt"), "changed").unwrap();
    assert_eq!(std::fs::read_to_string(first.join("app.txt")).unwrap(), "one");

    GitSourceResolver::remove_worktree(&first).unwrap();
    GitSourceResolver::remove_worktree(&second).unwrap();
    assert!(!first.exists() && !second.exists());
    let clone = Repository::open(world.clone_dir()).unwrap();
    assert!(clone.worktrees().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(world.clone_dir().join("app.txt")).unwrap(),
        "dirty"
    );
}

/// A commit that only a pull request ref of the origin carries (no branch
/// does, as after a squash merge and a branch deletion) is fetched by its id
/// from the entry clone's origin when the run has network access, and is
/// missing without it. Catches a close job on a default-branch clone that
/// cannot find the commit its instance recorded, and a `--local` run that
/// reaches for the network.
#[test]
fn test_a_commit_only_a_pull_request_ref_carries_is_fetched_from_origin() {
    let world = World::new();
    let origin = Repository::open(world.root.path().join("origin.git")).unwrap();
    let c4 = commit(&origin, Some(world.c2), &[("app.txt", "pull request")], "c4");
    origin.reference("refs/pull/1/head", c4, true, "pull request").unwrap();
    let this = SourceRepository::This;
    let clone = Repository::open(world.clone_dir()).unwrap();
    assert!(clone.find_commit(c4).is_err(), "the clone starts without the commit");

    let offline = world.resolver();
    let refused = offline
        .worktree(&this, &id(c4), &world.root.path().join("workspace/offline"))
        .unwrap_err();
    assert!(refused.to_string().contains("does not exist"), "{refused}");
    assert!(clone.find_commit(c4).is_err(), "no network, so nothing was fetched");

    let online = world.resolver().with_origin_fetch();
    let checkout = world.root.path().join("workspace/online");
    online.worktree(&this, &id(c4), &checkout).unwrap();
    assert_eq!(
        std::fs::read_to_string(checkout.join("app.txt")).unwrap(),
        "pull request"
    );

    // Only the recorded id is asked for: a commit the origin does not have stays missing.
    let absent = "0123456789abcdef0123456789abcdef01234567";
    let missing = world
        .resolver()
        .with_origin_fetch()
        .worktree(
            &this,
            &CommitId::new(absent).unwrap(),
            &world.root.path().join("workspace/absent"),
        )
        .unwrap_err();
    assert!(missing.to_string().contains(absent), "{missing}");
}

/// The keep ref of an instance alone serves a commit the clone lacks, without
/// the origin fetch by id: the path of a run whose host keeps no pull request
/// refs. Catches a keep ref that stops working once the id fetch exists.
#[test]
fn test_a_commit_only_a_keep_ref_carries_is_fetched_through_it() {
    let world = World::new();
    let origin = Repository::open(world.root.path().join("origin.git")).unwrap();
    let kept = commit(&origin, Some(world.c2), &[("app.txt", "kept")], "kept");
    origin
        .reference(&format!("refs/nyl-keep/instance/{kept}"), kept, true, "keep")
        .unwrap();
    let this = SourceRepository::This;
    let without_prefix = world
        .resolver()
        .worktree(&this, &id(kept), &world.root.path().join("workspace/plain"))
        .unwrap_err();
    assert!(
        without_prefix.to_string().contains("does not exist"),
        "{without_prefix}"
    );

    let checkout = world.root.path().join("workspace/kept");
    world
        .resolver()
        .with_kept_source("refs/nyl-keep/instance")
        .worktree(&this, &id(kept), &checkout)
        .unwrap();
    assert_eq!(std::fs::read_to_string(checkout.join("app.txt")).unwrap(), "kept");
}

/// A host that will not serve a commit by its id but serves the ref that
/// carried it: the resolver has no by-id fetch (`with_origin_fetch` is not set,
/// as when the host refuses it) and the instance recorded `--source-ref`, so the
/// ref is fetched by name and the recorded commit is found. Catches the
/// fallback missing, a fetched ref being written into the clone, and a
/// resolver without the ref finding the commit anyway.
#[test]
fn test_a_commit_is_fetched_through_the_recorded_source_ref_when_it_cannot_be_fetched_by_id() {
    let world = World::new();
    let origin = Repository::open(world.root.path().join("origin.git")).unwrap();
    let head = commit(&origin, Some(world.c2), &[("app.txt", "pull request")], "head");
    origin
        .reference("refs/pull/1/head", head, true, "pull request")
        .unwrap();
    let this = SourceRepository::This;
    let clone = Repository::open(world.clone_dir()).unwrap();
    let refs = |clone: &Repository| {
        clone
            .references()
            .unwrap()
            .map(|reference| reference.unwrap().name().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let before = refs(&clone);

    let without = world
        .resolver()
        .worktree(&this, &id(head), &world.root.path().join("workspace/without"))
        .unwrap_err();
    assert!(without.to_string().contains("does not exist"), "{without}");

    let checkout = world.root.path().join("workspace/by-ref");
    world
        .resolver()
        .with_source_ref("refs/pull/1/head")
        .worktree(&this, &id(head), &checkout)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(checkout.join("app.txt")).unwrap(),
        "pull request"
    );
    assert_eq!(refs(&clone), before, "fetching the hint writes no ref");
}

/// The ref is a hint, never the commit: it moved on to an unrelated commit and
/// the recorded one is gone from the origin, so the recorded commit stays
/// missing (`does not exist`, which the caller reports as
/// `NYL-SOURCE-UNAVAILABLE`) and nothing is checked out from the ref's tip.
#[test]
fn test_a_moved_source_ref_never_stands_in_for_the_recorded_commit() {
    let world = World::new();
    let origin = Repository::open(world.root.path().join("origin.git")).unwrap();
    let unrelated = commit(&origin, Some(world.c2), &[("app.txt", "someone else")], "unrelated");
    origin.reference("refs/pull/1/head", unrelated, true, "moved").unwrap();
    let recorded = "0123456789abcdef0123456789abcdef01234567";
    let checkout = world.root.path().join("workspace/moved");
    let error = world
        .resolver()
        .with_source_ref("refs/pull/1/head")
        .worktree(&SourceRepository::This, &CommitId::new(recorded).unwrap(), &checkout)
        .unwrap_err();
    assert!(
        error.to_string().contains("does not exist") && error.to_string().contains(recorded),
        "{error}"
    );
    assert!(!checkout.join("app.txt").exists(), "the ref's tip was not used");
}

/// An explicit full commit id the entry clone lacks, such as `--source <sha>`,
/// is fetched from the clone's origin like a recorded commit, and only when the
/// run has network access.
#[test]
fn test_resolve_revision_of_a_full_id_fetches_it_from_origin() {
    let world = World::new();
    let origin = Repository::open(world.root.path().join("origin.git")).unwrap();
    let c4 = commit(&origin, Some(world.c2), &[("app.txt", "pull request")], "c4");
    origin.reference("refs/pull/1/head", c4, true, "pull request").unwrap();
    let this = SourceRepository::This;
    let missing = world.resolver().resolve_revision(&this, &c4.to_string()).unwrap_err();
    assert!(missing.to_string().contains(&c4.to_string()), "{missing}");
    assert_eq!(
        world
            .resolver()
            .with_origin_fetch()
            .resolve_revision(&this, &c4.to_string())
            .unwrap(),
        id(c4)
    );
}

#[test]
fn test_default_branch_follows_origin_head_then_local_head() {
    let world = World::new();
    assert_eq!(
        world.resolver().default_branch(&SourceRepository::This).unwrap(),
        "main"
    );

    let local = world.root.path().join("local");
    let repository = Repository::init(&local).unwrap();
    repository.set_head("refs/heads/trunk").unwrap();
    let resolver = GitSourceResolver::new(local.join(".git"), GitAuth::none());
    assert_eq!(resolver.default_branch(&SourceRepository::This).unwrap(), "trunk");
}

/// A commit with an escaping symbolic link on top of `parent`, in `repository`.
fn escaping_commit(repository: &Repository, parent: Oid) -> Oid {
    let parent = repository.find_commit(parent).unwrap();
    let mut builder = repository.treebuilder(Some(&parent.tree().unwrap())).unwrap();
    let target = repository.blob(b"../../outside").unwrap();
    builder.insert("escape", target, 0o120_000).unwrap();
    let tree = repository.find_tree(builder.write().unwrap()).unwrap();
    repository
        .commit(None, &signature(), &signature(), "escape", &tree, &[&parent])
        .unwrap()
}

/// A run's concurrency slot reuses one checkout across units: catches a
/// unit seeing files an earlier unit left behind, changed, or deleted, and
/// a reused checkout that no longer behaves as its own repository.
#[test]
fn test_reset_worktree_reuses_a_slot_as_an_exact_fresh_checkout() {
    let world = World::new();
    let clone = Repository::open(world.clone_dir()).unwrap();
    let first = commit(
        &clone,
        None,
        &[
            ("nyl/nyl.toml", ""),
            ("app.txt", "one"),
            ("gone.txt", "only in the first commit"),
            ("dir/keep.txt", "kept"),
            (".gitignore", "*.log\nbuild/\n"),
        ],
        "first",
    );
    let second = commit(
        &clone,
        None,
        &[
            ("nyl/nyl.toml", ""),
            ("app.txt", "three"),
            ("dir/keep.txt", "kept"),
            (".gitignore", "*.log\nbuild/\n"),
        ],
        "second",
    );
    let resolver = world.resolver();
    let slot = world.root.path().join("session/slots/slot-0");
    resolver
        .reset_worktree(&SourceRepository::This, &id(first), &slot)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(slot.join("gone.txt")).unwrap(),
        "only in the first commit"
    );

    // What a unit may leave behind.
    std::fs::write(slot.join("app.txt"), "tampered").unwrap();
    std::fs::remove_file(slot.join("dir/keep.txt")).unwrap();
    std::fs::write(slot.join("untracked.txt"), "x").unwrap();
    std::fs::write(slot.join("debug.log"), "ignored").unwrap();
    std::fs::create_dir_all(slot.join("build")).unwrap();
    std::fs::write(slot.join("build/out.bin"), "ignored").unwrap();
    std::fs::create_dir_all(slot.join("empty/nested")).unwrap();
    // A file only the reused objects directory has, to tell reuse from a
    // fresh checkout.
    std::fs::write(slot.join(".git/objects/reused"), "").unwrap();

    resolver
        .reset_worktree(&SourceRepository::This, &id(second), &slot)
        .unwrap();
    assert_eq!(std::fs::read_to_string(slot.join("app.txt")).unwrap(), "three");
    assert_eq!(std::fs::read_to_string(slot.join("dir/keep.txt")).unwrap(), "kept");
    for leftover in ["gone.txt", "untracked.txt", "debug.log", "build", "empty"] {
        assert!(!slot.join(leftover).exists(), "{leftover} survived the reset");
    }
    assert!(
        slot.join(".git/objects/reused").exists(),
        "the slot's checkout was not reused"
    );
    let checkout = Repository::open(&slot).unwrap();
    assert!(checkout.head_detached().unwrap());
    assert_eq!(checkout.head().unwrap().target(), Some(second));
    let discovered = Repository::discover(slot.join("nyl")).unwrap();
    assert_eq!(
        discovered.workdir().unwrap().canonicalize().unwrap(),
        slot.canonicalize().unwrap()
    );

    // A nested repository, which a checkout skips, forces a fresh checkout.
    Repository::init(slot.join("nested")).unwrap();
    std::fs::write(slot.join("nested/file.txt"), "x").unwrap();
    resolver
        .reset_worktree(&SourceRepository::This, &id(first), &slot)
        .unwrap();
    assert!(!slot.join("nested").exists());
    assert_eq!(std::fs::read_to_string(slot.join("app.txt")).unwrap(), "one");
    assert_eq!(Repository::open(&slot).unwrap().head().unwrap().target(), Some(first));
}

/// Two commits for slot tests: `first` with `dir/keep.txt` and a
/// multi-line `app.txt`, and `second` that adds `dir/new.txt`.
fn slot_commits(clone: &Repository) -> (Oid, Oid) {
    let first = commit(
        clone,
        None,
        &[
            ("nyl/nyl.toml", ""),
            ("app.txt", "one\ntwo\n"),
            ("dir/keep.txt", "kept"),
        ],
        "first",
    );
    let second = commit(clone, Some(first), &[("dir/new.txt", "new")], "second");
    (first, second)
}

/// A resolver and its slot holding a fresh checkout of the first of
/// [`slot_commits`], with both commits.
#[cfg(unix)]
fn first_slot(world: &World) -> (GitSourceResolver, PathBuf, Oid, Oid) {
    let clone = Repository::open(world.clone_dir()).unwrap();
    let (first, second) = slot_commits(&clone);
    let resolver = world.resolver();
    let slot = world.root.path().join("slot");
    resolver
        .reset_worktree(&SourceRepository::This, &id(first), &slot)
        .unwrap();
    (resolver, slot, first, second)
}

/// A unit may replace a tracked directory in its slot with a symbolic link
/// leaving the slot: catches the next reset writing through it, outside
/// the checkout, instead of restoring a real directory.
#[cfg(unix)]
#[test]
fn test_reset_worktree_does_not_write_through_a_link_a_unit_left() {
    let world = World::new();
    let (resolver, slot, _, second) = first_slot(&world);
    let outside = TempDir::new().unwrap();
    std::fs::remove_dir_all(slot.join("dir")).unwrap();
    std::os::unix::fs::symlink(outside.path(), slot.join("dir")).unwrap();

    resolver
        .reset_worktree(&SourceRepository::This, &id(second), &slot)
        .unwrap();
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    assert!(std::fs::symlink_metadata(slot.join("dir")).unwrap().is_dir());
    assert_eq!(std::fs::read_to_string(slot.join("dir/keep.txt")).unwrap(), "kept");
    assert_eq!(std::fs::read_to_string(slot.join("dir/new.txt")).unwrap(), "new");
}

/// Catches a reused slot keeping a file mode a unit changed.
#[cfg(unix)]
#[test]
fn test_reset_worktree_restores_a_changed_file_mode() {
    use std::os::unix::fs::PermissionsExt;
    let world = World::new();
    let (resolver, slot, _, second) = first_slot(&world);
    std::fs::set_permissions(slot.join("app.txt"), std::fs::Permissions::from_mode(0o755)).unwrap();

    resolver
        .reset_worktree(&SourceRepository::This, &id(second), &slot)
        .unwrap();
    let mode = std::fs::metadata(slot.join("app.txt")).unwrap().permissions().mode();
    assert_eq!(mode & 0o111, 0, "app.txt kept the executable bits: {mode:o}");
}

/// A unit may change the slot's Git metadata (tools in units often run
/// `git config`): catches the next reset applying it on the reuse path,
/// writing other bytes than the commit holds while the status check still
/// reports a clean tree, or writing outside the slot.
#[cfg(unix)]
#[test]
fn test_reset_worktree_ignores_git_metadata_a_unit_changed() {
    let world = World::new();
    let (resolver, slot, first, second) = first_slot(&world);
    let set_config = |configure: &dyn Fn(&mut git2::Config)| {
        let checkout = Repository::open(&slot).unwrap();
        let mut config = checkout.config().unwrap().open_level(git2::ConfigLevel::Local).unwrap();
        configure(&mut config);
    };

    set_config(&|config| {
        config.set_bool("core.autocrlf", true).unwrap();
        config.set_bool("core.filemode", false).unwrap();
    });
    std::fs::create_dir_all(slot.join(".git/info")).unwrap();
    std::fs::write(slot.join(".git/info/attributes"), "* text eol=crlf\n").unwrap();
    std::fs::write(slot.join(".git/info/sparse-checkout"), "/nyl/\n").unwrap();
    std::fs::write(slot.join("app.txt"), "tampered").unwrap();
    std::fs::write(slot.join(".git/objects/reused"), "").unwrap();
    resolver
        .reset_worktree(&SourceRepository::This, &id(second), &slot)
        .unwrap();
    assert!(
        slot.join(".git/objects/reused").exists(),
        "the slot's checkout was not reused"
    );
    assert_eq!(std::fs::read(slot.join("app.txt")).unwrap(), b"one\ntwo\n");
    assert_eq!(std::fs::read_to_string(slot.join("dir/new.txt")).unwrap(), "new");

    let outside = TempDir::new().unwrap();
    set_config(&|config| {
        config
            .set_str("core.worktree", outside.path().to_str().unwrap())
            .unwrap();
    });
    resolver
        .reset_worktree(&SourceRepository::This, &id(first), &slot)
        .unwrap();
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    assert!(!slot.join("dir/new.txt").exists());
    let checkout = Repository::open(&slot).unwrap();
    assert_eq!(
        checkout.workdir().unwrap().canonicalize().unwrap(),
        slot.canonicalize().unwrap()
    );
    assert_eq!(checkout.head().unwrap().target(), Some(first));
}

/// Catches the per-tree symbolic link cache admitting a rejected tree, or
/// a cached pass of one tree admitting another.
#[test]
fn test_reset_worktree_rejects_an_escaping_link_after_a_cached_pass() {
    let world = World::new();
    let clone = Repository::open(world.clone_dir()).unwrap();
    let escaping = escaping_commit(&clone, world.c2);
    let resolver = world.resolver();
    let slot = world.root.path().join("slot");
    resolver
        .reset_worktree(&SourceRepository::This, &id(world.c2), &slot)
        .unwrap();
    resolver
        .reset_worktree(&SourceRepository::This, &id(world.c2), &slot)
        .unwrap();
    for _ in 0..2 {
        let error = resolver
            .reset_worktree(&SourceRepository::This, &id(escaping), &slot)
            .unwrap_err();
        assert!(error.to_string().contains("escape"), "{error}");
    }
    let error = resolver
        .worktree(&SourceRepository::This, &id(escaping), &world.root.path().join("other"))
        .unwrap_err();
    assert!(error.to_string().contains("escape"), "{error}");
    // The slot still holds the last commit that passed.
    assert_eq!(std::fs::read_to_string(slot.join("app.txt")).unwrap(), "two");
}

/// Catches a slot reset deleting a directory Nyl did not create.
#[test]
fn test_reset_worktree_refuses_a_foreign_directory() {
    let world = World::new();
    let foreign = world.root.path().join("foreign");
    std::fs::create_dir_all(&foreign).unwrap();
    std::fs::write(foreign.join("precious.txt"), "keep").unwrap();
    let error = world
        .resolver()
        .reset_worktree(&SourceRepository::This, &id(world.c1), &foreign)
        .unwrap_err();
    assert!(error.to_string().contains("not empty"), "{error}");
    assert_eq!(std::fs::read_to_string(foreign.join("precious.txt")).unwrap(), "keep");
}

/// Sparse source checkouts contain declared source/config/module paths, not
/// unrelated repository files, and a reused slot cannot retain earlier inputs.
#[test]
fn test_sparse_worktree_keeps_declared_inputs_and_resets_the_path_set() {
    let world = World::new();
    let clone = Repository::open(world.clone_dir()).unwrap();
    let commit = commit(
        &clone,
        Some(world.c2),
        &[
            ("infra/network/main.tf", "module source"),
            ("infra/modules/shared/main.tf", "shared module"),
            ("unrelated/large.bin", "unread bytes"),
        ],
        "add source directories",
    );
    let resolver = world.resolver();
    let slot = world.root.path().join("sparse");
    let paths = vec![
        "/infra/network/**".to_owned(),
        "/infra/modules/shared/**".to_owned(),
        "/nyl".to_owned(),
    ];
    resolver
        .worktree_with_paths(&SourceRepository::This, &id(commit), &slot, Some(&paths))
        .unwrap();
    assert!(slot.join("infra/network/main.tf").is_file());
    assert!(slot.join("infra/modules/shared/main.tf").is_file());
    assert!(slot.join("nyl/nyl.toml").is_file());
    assert!(!slot.join("unrelated").exists());
    assert!(!slot.join("app.txt").exists());
    std::fs::write(slot.join("untracked"), "previous unit").unwrap();
    resolver
        .reset_worktree_with_paths(
            &SourceRepository::This,
            &id(commit),
            &slot,
            Some(&["/app.txt".to_owned()]),
        )
        .unwrap();
    assert_eq!(std::fs::read_to_string(slot.join("app.txt")).unwrap(), "two");
    assert!(!slot.join("infra").exists());
    assert!(!slot.join("untracked").exists());
    resolver
        .reset_worktree_with_paths(&SourceRepository::This, &id(commit), &slot, None)
        .unwrap();
    assert!(slot.join("infra/network/main.tf").is_file());
    assert!(slot.join("unrelated/large.bin").is_file());
}

#[test]
fn test_sparse_checkout_preserves_literal_metacharacters() {
    let world = World::new();
    let repository = Repository::open(world.clone_dir()).unwrap();
    let revision = commit(
        &repository,
        Some(world.c2),
        &[("infra/[live]/main.tf", "literal"), ("infra/l/main.tf", "glob match")],
        "literal directory",
    );
    let target = world.root.path().join("literal");
    world
        .resolver()
        .worktree_with_paths(
            &SourceRepository::This,
            &id(revision),
            &target,
            Some(&["/infra/[live]".to_owned()]),
        )
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(target.join("infra/[live]/main.tf")).unwrap(),
        "literal"
    );
    assert!(!target.join("infra/l").exists());
}

/// Git hooks export repository selectors. Exercise them in a child process so
/// this regression never changes the environment of concurrently running tests.
#[test]
fn test_sparse_checkout_ignores_repository_selectors() {
    if let Some(source) = std::env::var_os("NYL_SPARSE_SELECTOR_SOURCE") {
        let target = PathBuf::from(std::env::var_os("NYL_SPARSE_SELECTOR_TARGET").unwrap());
        let revision = CommitId::new(std::env::var("NYL_SPARSE_SELECTOR_COMMIT").unwrap()).unwrap();
        GitSourceResolver::new(PathBuf::from(source), GitAuth::none())
            .worktree_with_paths(
                &SourceRepository::This,
                &revision,
                &target,
                Some(&["/app.txt".to_owned()]),
            )
            .unwrap();
        return;
    }
    let world = World::new();
    let victim = TempDir::new().unwrap();
    let repository = Repository::init(victim.path()).unwrap();
    let revision = commit(&repository, None, &[("app.txt", "original")], "victim");
    repository.set_head_detached(revision).unwrap();
    repository
        .checkout_head(Some(git2::build::CheckoutBuilder::new().force()))
        .unwrap();
    std::fs::write(victim.path().join("app.txt"), "operator changes").unwrap();
    let index = std::fs::read(repository.path().join("index")).unwrap();
    let isolated = world.root.path().join("isolated");
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "source_resolver_test::test_sparse_checkout_ignores_repository_selectors",
            "--nocapture",
        ])
        .env("NYL_SPARSE_SELECTOR_SOURCE", world.clone_dir().join(".git"))
        .env("NYL_SPARSE_SELECTOR_TARGET", &isolated)
        .env("NYL_SPARSE_SELECTOR_COMMIT", world.c1.to_string())
        .env("GIT_DIR", repository.path())
        .env("GIT_WORK_TREE", victim.path())
        .env("GIT_INDEX_FILE", repository.path().join("index"))
        .env("GIT_OBJECT_DIRECTORY", repository.path().join("objects"))
        .env("GIT_COMMON_DIR", repository.path())
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    // A stale --exact filter exits successfully without running the child.
    assert_eq!(std::fs::read_to_string(isolated.join("app.txt")).unwrap(), "one");
    assert_eq!(
        std::fs::read_to_string(victim.path().join("app.txt")).unwrap(),
        "operator changes"
    );
    assert_eq!(std::fs::read(repository.path().join("index")).unwrap(), index);
}

/// A second repository, named by URL, beside the project: the supersede
/// check compares its commits in the entry clone, which fetches them. A
/// qualified entry's range of abbreviated IDs with `^` resolves there, as
/// a full ID does, and `git cherry` lists the commits one ID lacks of the
/// other in topological order. Catches `--supersede` entries that a URL
/// repository could never resolve, the form the refusal prints.
#[cfg(unix)] // A `file://` URL of a temporary path.
#[test]
fn test_history_questions_of_a_url_repository() {
    let world = World::new();
    let lib_dir = world.root.path().join("lib.git");
    let lib = Repository::init_bare(&lib_dir).unwrap();
    let l1 = commit(&lib, None, &[("lib.txt", "one")], "l1");
    let l2 = commit(&lib, Some(l1), &[("lib.txt", "two")], "Fix lib");
    let l3 = commit(&lib, Some(l2), &[("lib.txt", "three")], "Raise lib");
    lib.reference("refs/heads/main", l3, true, "main").unwrap();
    let resolver = world.resolver();
    let other = SourceRepository::Url(url(&lib_dir));
    let short = |oid: Oid| oid.to_string()[..10].to_owned();

    assert!(resolver.fetch_commit(&other, &id(l1)).unwrap());
    assert!(!resolver
        .fetch_commit(&other, &CommitId::new("0".repeat(40)).unwrap())
        .unwrap());
    assert!(resolver.is_ancestor(&other, &id(l1), &id(l3)).unwrap());
    assert!(!resolver.is_ancestor(&other, &id(l3), &id(l1)).unwrap());

    let missing = resolver.missing_commits(&other, &id(l1), &id(l3)).unwrap();
    assert_eq!(
        missing.iter().map(|commit| commit.subject.as_str()).collect::<Vec<_>>(),
        ["Fix lib", "Raise lib"]
    );
    assert!(!missing[0].root);
    let range = format!("{}^..{}", short(l2), short(l3));
    assert_eq!(resolver.commits_in(&other, &range).unwrap(), [id(l3), id(l2)]);
    assert_eq!(resolver.commits_in(&other, &l2.to_string()).unwrap(), [id(l2)]);
    assert_eq!(
        resolver.commits_in(&other, &format!("{}~1", short(l3))).unwrap(),
        [id(l2)]
    );
    assert!(resolver.commits_in(&other, "no-such-branch").is_err());
    // The project's own short IDs resolve too.
    assert_eq!(
        resolver
            .commits_in(&SourceRepository::This, &format!("{}..main", short(world.c1)))
            .unwrap(),
        [id(world.c2)]
    );
}
