//! Full deploy lifecycles against a live container target.

mod common;

use common::{
    apk_json_path, count_uci_sections, get_apk_target, get_opkg_target, get_session_artifacts,
    opkg_json_path, with_sops_env,
};
use nuci::compile::pipeline::compile_config;
use nuci::compile::secrets::SecretPolicy;
use nuci::target::deploy::{DeployConfig, RealSsh};
use nuci::target::diff;
use std::fs;

#[tokio::test]
async fn test_opkg_full_lifecycle() {
    let target = get_opkg_target().await;
    // Full config: this asserts package state, which `reset_uci_state` (UCI-only,
    // offline) never installs.
    target.nuci_deploy(&opkg_json_path());

    assert_eq!(
        target.uci_get("system.@system[0].hostname").as_deref(),
        Some("rauter")
    );
    assert_eq!(
        target.uci_get("wireless.default_radio0.ssid").as_deref(),
        Some("gchq-2.4")
    );
    assert_eq!(
        target.uci_get("wireless.default_radio0.key").as_deref(),
        Some("my-test-password")
    );
    assert_eq!(
        target.uci_get("network.lan.proto").as_deref(),
        Some("static")
    );

    assert!(
        !target.sh_ok("opkg status tcpdump 2>/dev/null | grep -q 'Status:.*installed'"),
        "tcpdump should be removed"
    );
    assert!(
        target.sh_ok("opkg status htop 2>/dev/null | grep -q 'Status:.*installed'"),
        "htop should be installed from official feed"
    );
    assert!(
        target
            .sh("cat /etc/opkg/customfeeds.conf")
            .contains("downloads.openwrt.org"),
        "opkg customfeeds.conf should use the configured OpenWrt feed"
    );

    let file_content = target.sh("cat /etc/nuci-managed.txt");
    assert_eq!(file_content.trim(), "nuci-managed-file-ok");
    assert!(
        target.sh_ok("test -x /etc/nuci-managed.txt"),
        "file should be executable"
    );
    assert_eq!(
        target.uci_get("nuci_test.marker").as_deref(),
        Some("escaped")
    );

    let shadow = target.sh("grep '^root:' /etc/shadow");
    assert!(
        shadow.contains("$1$") || shadow.contains("$5$") || shadow.contains("$6$"),
        "expected sha hash in shadow, got: {shadow}"
    );

    with_sops_env(|| {
        let artifacts = get_session_artifacts();
        let diff_cfg = DeployConfig {
            port: target.port,
            identity_file: Some(artifacts.ssh_key.to_string_lossy().into()),
            force: false,
            no_sops: false,
            show_secrets: false,
            require_resolved: false,
            watchdog_timeout: 10,
            verbose: false,
        };
        assert!(
            diff::run(
                &opkg_json_path(),
                &format!("root@{}", target.host),
                &diff_cfg,
                None,
                &RealSsh
            )
            .is_ok()
        );
    });

    target.sh("uci set network.guest=interface; uci set network.guest.proto='dhcp'; uci add system system; uci set system.@system[-1].hostname='ghost'; uci commit");
    target.reset_uci_state();
    assert!(
        target.uci_exists("network.guest"),
        "an undeclared section survives a declarative deploy"
    );
    target.sh("uci delete network.guest; uci commit network");
    assert!(!target.uci_exists("network.guest"), "cleanup failed");
    let remaining = target.sh("uci show system");
    let count = count_uci_sections(&remaining);
    assert_eq!(
        count, 1,
        "expected exactly 1 system section, got {count}: {remaining}"
    );
    assert_eq!(
        target.uci_get("system.@system[0].hostname").as_deref(),
        Some("rauter")
    );
}

#[tokio::test]
async fn test_apk_full_lifecycle() {
    let target = get_apk_target().await;
    target.nuci_deploy(&apk_json_path());

    assert_eq!(
        target.uci_get("system.@system[0].hostname").as_deref(),
        Some("rauter-apk")
    );
    assert_eq!(
        target.uci_get("wireless.default_radio0.ssid").as_deref(),
        Some("gchq-2.4")
    );
    assert_eq!(
        target.uci_get("network.lan.proto").as_deref(),
        Some("static")
    );

    assert!(
        !target.sh_ok("apk info -e tcpdump >/dev/null 2>&1"),
        "tcpdump should be removed"
    );
    assert!(
        target.sh_ok("apk info -e htop >/dev/null 2>&1"),
        "htop should be installed from official feed"
    );
    assert!(
        target
            .sh("cat /etc/apk/repositories.d/customfeeds.list")
            .contains("downloads.openwrt.org"),
        "apk customfeeds.list should use the configured OpenWrt feed"
    );

    let file_content = target.sh("cat /etc/nuci-managed.txt");
    assert_eq!(file_content.trim(), "nuci-managed-file-apk-ok");
    assert_eq!(
        target.uci_get("nuci_test.marker").as_deref(),
        Some("escaped")
    );

    with_sops_env(|| {
        let artifacts = get_session_artifacts();
        let diff_cfg = DeployConfig {
            port: target.port,
            identity_file: Some(artifacts.ssh_key.to_string_lossy().into()),
            force: false,
            no_sops: false,
            show_secrets: false,
            require_resolved: false,
            watchdog_timeout: 10,
            verbose: false,
        };
        assert!(
            diff::run(
                &apk_json_path(),
                &format!("root@{}", target.host),
                &diff_cfg,
                None,
                &RealSsh
            )
            .is_ok()
        );
    });

    target.sh("uci set network.guest=interface; uci set network.guest.proto='dhcp'; uci add system system; uci set system.@system[-1].hostname='ghost'; uci commit");
    target.reset_uci_state();
    assert!(
        target.uci_exists("network.guest"),
        "an undeclared section survives a declarative deploy"
    );
    target.sh("uci delete network.guest; uci commit network");
    assert!(!target.uci_exists("network.guest"), "cleanup failed");
    let remaining = target.sh("uci show system");
    let count = count_uci_sections(&remaining);
    assert_eq!(
        count, 1,
        "expected exactly 1 system section, got {count}: {remaining}"
    );
    assert_eq!(
        target.uci_get("system.@system[0].hostname").as_deref(),
        Some("rauter-apk")
    );
}

#[tokio::test]
async fn test_unified_lifecycle() {
    let target = get_opkg_target().await;
    let boot_json = r#"{"packageManager":"opkg","settings":{"wireless":{"default_radio0":{"_type":"wifi-iface","device":"radio0","network":"lan","mode":"ap","ssid":"gchq-2.4","encryption":"sae-mixed","key":"CHANGE_ME_ON_DEPLOY"}}}}"#;
    let dir = std::env::temp_dir().join("nuci_test");
    fs::create_dir_all(&dir).unwrap();
    let boot_path = dir.join("bootstrap.json");
    fs::write(&boot_path, boot_json).unwrap();
    let compiled =
        compile_config(&boot_path, None, SecretPolicy::RejectPlaceholders, None).unwrap();
    target.sh(&format!("set -e\n{}", compiled.plan.render()));
    assert_eq!(
        target.uci_get("wireless.default_radio0.key").as_deref(),
        Some("CHANGE_ME_ON_DEPLOY")
    );
    target.reset_uci_state();
    assert_eq!(
        target.uci_get("wireless.default_radio0.key").as_deref(),
        Some("my-test-password")
    );
}
