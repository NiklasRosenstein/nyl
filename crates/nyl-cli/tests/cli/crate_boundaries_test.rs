//! The dependency direction of the Nyl crates, from
//! `design/implementation-architecture.md#crates`. Cargo enforces whatever
//! the manifests declare; this test keeps the manifests to the direction the
//! architecture allows, so orchestration can never reach Git, processes, or
//! rendering except through the traits `nyl-core` owns.

use std::collections::BTreeSet;
use std::path::Path;

/// Each crate and the Nyl crates it may depend on.
const ALLOWED: [(&str, &[&str]); 8] = [
    ("nyl-core", &[]),
    ("nyl-git", &[]),
    ("nyl-render", &["nyl-core", "nyl-git"]),
    ("nyl-state", &["nyl-core", "nyl-git"]),
    ("nyl-orchestration", &["nyl-core"]),
    ("nyl-units", &["nyl-core", "nyl-render"]),
    // The cluster E2E suite drives the `nyl` binary as a subprocess, so it
    // depends on no Nyl crate.
    ("nyl-e2e", &[]),
    (
        "nyl-cli",
        &[
            "nyl-core",
            "nyl-units",
            "nyl-git",
            "nyl-render",
            "nyl-state",
            "nyl-orchestration",
        ],
    ),
];

#[test]
fn test_crates_depend_only_in_the_architecture_direction() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for (directory, allowed) in ALLOWED {
        let manifest: toml::Table = std::fs::read_to_string(crates.join(directory).join("Cargo.toml"))
            .unwrap()
            .parse()
            .unwrap();
        let nyl_dependencies = ["dependencies", "dev-dependencies", "build-dependencies"]
            .iter()
            .filter_map(|section| manifest.get(*section).and_then(toml::Value::as_table))
            .flat_map(|table| table.keys())
            .filter(|name| name.starts_with("nyl"))
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let allowed = allowed.iter().copied().collect::<BTreeSet<_>>();
        let forbidden = nyl_dependencies.difference(&allowed).collect::<Vec<_>>();
        assert!(forbidden.is_empty(), "{directory} must not depend on {forbidden:?}");
    }
}

/// A crate added under `crates/` must say which Nyl crates it may depend on.
#[test]
fn test_every_crate_directory_is_listed() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let listed = ALLOWED.iter().map(|(directory, _)| *directory).collect::<BTreeSet<_>>();
    for entry in std::fs::read_dir(crates).unwrap() {
        let path = entry.unwrap().path();
        if path.join("Cargo.toml").is_file() {
            let directory = path.file_name().unwrap().to_string_lossy();
            assert!(
                listed.contains(directory.as_ref()),
                "{directory} is missing from ALLOWED"
            );
        }
    }
}
