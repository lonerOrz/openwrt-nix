//! Fixture paths for the integration suite.
//!
//! Compiler snapshots read their fixtures from `src/compile/testdata/` so the
//! crate is self-contained when packaged; integration tests that need the same
//! input resolve it through [`compiler_fixture`].

use std::path::PathBuf;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A fixture owned by the integration suite (`tests/samples/`).
pub fn sample(name: &str) -> PathBuf {
    manifest_dir().join("tests/samples").join(name)
}

/// A fixture shared with the compiler snapshot suite (`src/compile/testdata/`).
pub fn compiler_fixture(name: &str) -> PathBuf {
    manifest_dir().join("src/compile/testdata").join(name)
}
