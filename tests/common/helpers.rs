//! Small helpers shared by the integration test binaries.

use std::fs;
use std::path::PathBuf;

/// Writes `content` to a fresh temp file so `compile_config` can read it.
pub fn write_tmp_json(content: impl AsRef<str>) -> PathBuf {
    let dir = std::env::temp_dir().join("nuci_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("config_{}.json", uuid::Uuid::new_v4()));
    fs::write(&path, content.as_ref().as_bytes()).unwrap();
    path
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::default();
    hasher.update(data);
    hex::encode(hasher.finalize())
}
