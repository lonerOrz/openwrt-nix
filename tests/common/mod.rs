//! Shared harness for the integration test binaries.
//!
//! Every test binary compiles this module in full but uses only part of it, so
//! per-binary dead-code and unused-import warnings are expected here.
#![allow(dead_code, unused_imports)]

pub mod fixtures;
pub mod helpers;
pub mod images;
pub mod session;
pub mod target;

pub use fixtures::{compiler_fixture, sample};
pub use helpers::{sha256_hex, write_tmp_json};
pub use images::{AGENT, APK, OPKG};
pub use session::{
    apk_json_path, count_uci_sections, get_apk_target, get_opkg_target, get_session_artifacts,
    opkg_json_path, with_sops_env,
};
pub use target::Target;
