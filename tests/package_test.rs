//! Package management: install/remove matrices and local `.apk` staging.

mod common;

use common::{
    apk_json_path, get_apk_target, get_opkg_target, get_session_artifacts, opkg_json_path,
};
use nuci::target::deploy::{DeployConfig, RealSsh};

#[tokio::test]
async fn test_package_matrix_opkg_all_scenarios() {
    let target = get_opkg_target().await;
    target.nuci_deploy(&opkg_json_path());

    assert!(
        !target.sh_ok("opkg status tcpdump 2>/dev/null | grep -q 'Status:.*installed'"),
        "opkg remote remove (-tcpdump) failed"
    );
    assert!(
        target.sh_ok("opkg status htop 2>/dev/null | grep -q 'Status:.*installed'"),
        "opkg install htop from official feed failed"
    );
}

#[tokio::test]
async fn test_package_matrix_apk_all_scenarios() {
    let target = get_apk_target().await;
    target.nuci_deploy(&apk_json_path());

    assert!(
        !target.sh_ok("apk info -e tcpdump >/dev/null 2>&1"),
        "apk remote remove (-tcpdump) failed"
    );
    assert!(
        target.sh_ok("apk info -e htop >/dev/null 2>&1"),
        "apk install htop from official feed failed"
    );
}

/// A local `.apk` must install and be cleaned up from the device.
#[tokio::test]
async fn test_apk_local_package_install_and_cleanup() {
    let target = get_apk_target().await;
    // Full config, not `reset_uci_state`: the local `.apk` is fetched from a repo
    // that only the full config writes.
    target.nuci_deploy(&apk_json_path());

    // Fetching inside the container needs no extra network egress; removing the
    // device copy afterwards is safe because `transfer_packages` re-uploads it.
    let pkg_name = "tar";
    let staged = format!("/tmp/{pkg_name}.apk");
    assert!(
        target.sh_ok(&format!(
            "apk fetch --stdout {pkg_name} > {staged} 2>/dev/null && test -s {staged}"
        )),
        "could not fetch a local .apk inside the container"
    );
    let sandbox_dir = get_session_artifacts().session_dir.clone();
    let local_apk = sandbox_dir.join(format!("{pkg_name}.apk"));
    let engine = std::env::var("CONTAINER_ENGINE").unwrap_or_else(|_| "podman".to_string());
    let status = std::process::Command::new(&engine)
        .args([
            "cp",
            &format!("{}:{}", target.name, staged),
            local_apk.to_str().unwrap(),
        ])
        .status()
        .expect("failed to copy package out of container");
    assert!(status.success(), "container cp of local .apk failed");
    target.sh(&format!("rm -f {staged}"));
    assert!(
        local_apk.exists() && local_apk.metadata().map(|m| m.len() > 0).unwrap_or(false),
        "local .apk not staged for deploy"
    );

    let json = sandbox_dir.join("local_pkg_apk.json");
    std::fs::write(
        &json,
        format!(
            r#"{{
  "packageManager": "apk",
  "settings": {{}},
  "packageSources": {{
    "localPackages": [ "{pkg_name}.apk" ]
  }}
}}"#
        ),
    )
    .unwrap();

    // The image may ship `tar` as a dependency; purge it so the deploy is what
    // installs it.
    target.sh(&format!(
        "apk del --purge {pkg_name} >/dev/null 2>&1 || true"
    ));
    assert!(
        !target.sh_ok(&format!("apk info -e {pkg_name} >/dev/null 2>&1")),
        "{pkg_name} must be absent before deploy"
    );

    let artifacts = get_session_artifacts();
    let cfg = DeployConfig {
        port: target.port,
        identity_file: Some(artifacts.ssh_key.to_string_lossy().into()),
        force: true,
        no_sops: true,
        show_secrets: false,
        require_resolved: false,
        watchdog_timeout: 10,
        verbose: false,
    };
    let res = nuci::target::deploy::run(
        &json,
        &format!("root@{}", target.host),
        &cfg,
        None,
        &RealSsh,
    );
    assert!(res.is_ok(), "local-package deploy failed: {res:?}");

    assert!(
        target.sh_ok(&format!("apk info -e {pkg_name} >/dev/null 2>&1")),
        "{pkg_name} should be installed after deploy"
    );
    assert!(
        !target.sh_ok(&format!("test -f /tmp/{pkg_name}.apk")),
        "staged /tmp/{pkg_name}.apk must be cleaned up after install"
    );
}
