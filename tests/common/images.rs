//! Test image catalog: image names, containerfiles, and the content probe.
//!
//! An image can exist while predating the Containerfile that seeds
//! `/etc/config/*`, so existence alone does not prove the image is usable.
//! [`ensure`] rebuilds whenever the probe fails.

use std::path::PathBuf;
use std::process::Command;

pub struct TestImage {
    pub name: &'static str,
    containerfile: &'static str,
    /// Shell test that fails when the image lacks content its Containerfile
    /// guarantees.
    probe: &'static str,
}

pub const OPKG: TestImage = TestImage {
    name: "openwrt-test-opkg-env",
    containerfile: "tests/integration/containerfiles/Containerfile.opkg",
    probe: "command -v opkg >/dev/null && command -v sshd >/dev/null && opkg list-installed | grep -q '^tcpdump '",
};

pub const APK: TestImage = TestImage {
    name: "openwrt-test-apk-env",
    containerfile: "tests/integration/containerfiles/Containerfile.apk",
    probe: "command -v apk >/dev/null && command -v dropbear >/dev/null && apk info -e tcpdump >/dev/null",
};

pub const AGENT: TestImage = TestImage {
    name: "openwrt-agent-test-env",
    containerfile: "tests/integration/containerfiles/Containerfile.agent-test",
    probe: "command -v dropbear >/dev/null && [ \"$(uci -q get dropbear.main.PasswordAuth)\" = on ]",
};

pub fn for_role(role: &str) -> Option<&'static TestImage> {
    match role {
        "opkg" => Some(&OPKG),
        "apk" => Some(&APK),
        "agent" => Some(&AGENT),
        _ => None,
    }
}

fn engine() -> String {
    std::env::var("CONTAINER_ENGINE").unwrap_or_else(|_| "podman".to_string())
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Runs `image.probe` in a throwaway container.
pub fn probe(image: &TestImage) -> bool {
    Command::new(engine())
        .args(["run", "--rm", image.name, "sh", "-c", image.probe])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn build(image: &TestImage) -> bool {
    let root = manifest_dir();
    Command::new(engine())
        .args([
            "build",
            "-q",
            "-t",
            image.name,
            "-f",
            root.join(image.containerfile).to_str().unwrap(),
            root.to_str().unwrap(),
        ])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Builds `image` when missing or stale, then verifies it with the probe.
pub fn ensure(image: &TestImage) -> bool {
    if probe(image) {
        return true;
    }
    build(image) && probe(image)
}
