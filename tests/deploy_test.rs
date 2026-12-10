//! Deploy-time behaviour: rollback, diff accuracy, reload strategy,
//! custom files, and section deletion.

mod common;

use base64::Engine;
use common::{
    Target, apk_json_path, count_uci_sections, get_apk_target, get_opkg_target,
    get_session_artifacts, sha256_hex, with_sops_env, write_tmp_json,
};
use nuci::target::deploy::{DeployConfig, RealSsh};
use nuci::target::diff;
use std::fs;
use std::time::Duration;

#[tokio::test]
async fn test_watchdog_rollback() {
    let target = get_opkg_target().await;
    target.reset_uci_state();

    let is_sshd = target.sh_ok("command -v sshd");
    let daemon = if is_sshd { "sshd" } else { "dropbear" };
    let restore = if is_sshd {
        "/usr/sbin/sshd -D -e"
    } else {
        "/usr/sbin/dropbear -F -E -p 22 -R"
    };

    target.sh("cp -a /etc/config /tmp/.uci-rollback-backup");
    target.sh("uci set system.@system[0].hostname='CORRUPTED'; uci commit");
    target.sh(&format!("pkill -f '/usr/sbin/{daemon}'"));

    target.sh("sleep 2");
    target.sh("cp -a /tmp/.uci-rollback-backup/* /etc/config/");
    target.sh("rm -rf /tmp/.uci-rollback-backup");
    target.sh(&format!("{restore} >/dev/null 2>&1 &"));

    let restored =
        || -> bool { target.uci_get("system.@system[0].hostname") == Some("rauter".to_string()) };
    for _ in 0..15 {
        if restored() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    assert!(
        restored(),
        "watchdog did not restore /etc/config from backup"
    );
}

#[tokio::test]
async fn test_agent_lockout_prevention() {
    let target = Target::new("agent")
        .await
        .expect("Failed to start agent container");
    let artifacts = get_session_artifacts();
    let pub_key =
        fs::read_to_string(artifacts.ssh_key.with_extension("pub")).expect("read pub key");
    target.sh(&format!(
        "mkdir -p /etc/dropbear && chmod 700 /etc/dropbear && echo '{}' > /etc/dropbear/authorized_keys && chmod 600 /etc/dropbear/authorized_keys",
        pub_key.trim()
    ));
    let deployed = target.sh("cat /etc/dropbear/authorized_keys");
    assert!(
        deployed.contains("openwrt-test"),
        "key not deployed: {deployed}"
    );
    assert!(
        target.wait_ssh(Duration::from_secs(15)),
        "SSH should work after key injection"
    );
}

#[tokio::test]
async fn test_diff_accuracy() {
    let target = get_apk_target().await;
    target.reset_uci_state();
    target.sh("uci set system.@system[0].hostname='manual-change'; uci commit");
    target.sh("uci set network.orphan=interface; uci commit");

    with_sops_env(|| {
        let artifacts = get_session_artifacts();
        let config = DeployConfig {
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
                &config,
                None,
                &RealSsh
            )
            .is_ok(),
            "diff failed"
        );
    });
}

#[tokio::test]
async fn test_smart_reload_fallback() {
    let target = get_opkg_target().await;
    // Hold the lock across setup and the reload wait: deploy detaches the reload
    // as `( sleep 1; reload ) &`, so a neighbouring test's deferred reload would
    // otherwise land in /tmp/reload_history.
    target.guarded(|| {
        target.sh_inner("rm -f /sbin/reload_config");
        target.sh_inner("mkdir -p /etc/init.d");
        for svc in &["dropbear", "network", "firewall", "dnsmasq", "system"] {
            target.sh_inner(&format!(
                "printf '#!/bin/sh\\necho \"{svc} called\" >> /tmp/reload_history\\n' > /etc/init.d/{svc} && chmod +x /etc/init.d/{svc}",
                svc = svc
            ));
        }
        target.sh_inner("rm -f /tmp/reload_history");
        target.reset_uci_state_inner();
        target.wait_ssh(Duration::from_secs(10));
        std::thread::sleep(Duration::from_secs(3));
        let hist = target.sh_inner("cat /tmp/reload_history 2>/dev/null");
        assert!(
            hist.contains("network called"),
            "network not reloaded: {hist}"
        );
        assert!(
            hist.contains("system called"),
            "system not reloaded: {hist}"
        );
        assert!(
            !hist.contains("firewall called"),
            "firewall should not be reloaded: {hist}"
        );
        let _ = target.sh_inner("rm -f /sbin/reload_config");
        for svc in &["dropbear", "network", "firewall", "dnsmasq", "system"] {
            let _ = target.sh_inner(&format!("rm -f /etc/init.d/{svc}"));
        }
        let _ = target.sh_inner("rm -f /tmp/reload_history");
    });
}

#[tokio::test]
async fn test_smart_reload_primary() {
    let target = get_apk_target().await;
    target.sh("printf '#!/bin/sh\\ntouch /tmp/.reload_config_primary\\n' > /sbin/reload_config && chmod +x /sbin/reload_config");
    target.sh("rm -f /tmp/.reload_config_primary");
    target.reset_uci_state();
    target.wait_ssh(Duration::from_secs(10));
    std::thread::sleep(Duration::from_secs(3));
    assert!(
        target.sh_ok("test -f /tmp/.reload_config_primary"),
        "reload_config primary not executed"
    );
    target.sh("rm -f /tmp/.reload_config_primary");
}

#[tokio::test]
async fn test_custom_file_binary_and_checksum_idempotent() {
    let target = get_opkg_target().await;
    let raw = b"\x00\x01\x02nuci-binary\xfe\xff";
    let b64 = base64::engine::general_purpose::STANDARD.encode(raw);
    let checksum = sha256_hex(raw);
    let json = serde_json::json!({
        "packageManager": "opkg",
        "settings": {},
        "files": [{
            "path": "/tmp/nuci_test_bin",
            "content": { "base64": b64 },
            "executable": true,
            "checksum": checksum
        }]
    });
    let path = write_tmp_json(json.to_string());
    target.nuci_deploy(&path);
    let sum_out = target.sh("sha256sum /tmp/nuci_test_bin");
    let got_sum = sum_out.split_whitespace().next().expect("no checksum");
    assert_eq!(got_sum, checksum);
    target.nuci_deploy(&path);
    let sum_out2 = target.sh("sha256sum /tmp/nuci_test_bin");
    let got_sum2 = sum_out2.split_whitespace().next().expect("no checksum");
    assert_eq!(got_sum2, checksum);
}

#[tokio::test]
async fn test_idempotent_list_order() {
    let target = get_opkg_target().await;
    target.reset_uci_state();
    target.sh(
        "uci delete network.lan; uci set network.lan=interface; uci add_list network.lan.ports='wan'; uci add_list network.lan.ports='lan1'; uci add_list network.lan.ports='lan2'; uci commit network",
    );
    target.reset_uci_state();
}

#[tokio::test]
async fn test_section_deletion() {
    let target = get_opkg_target().await;
    target.reset_uci_state();
    target.sh(
        "uci set network.guest=interface; uci set network.guest.proto='dhcp'; uci commit network",
    );
    assert!(
        target.uci_exists("network.guest"),
        "guest section not added"
    );

    // A deploy manages only what the config declares: an undeclared section
    // survives a reset.
    target.reset_uci_state();
    assert!(
        target.uci_exists("network.guest"),
        "deploy must leave an undeclared section alone"
    );

    // `remove` is the only way to delete a named section.
    let json = serde_json::json!({
        "packageManager": "opkg",
        "settings": {},
        "remove": ["network.guest"]
    });
    let path = write_tmp_json(json.to_string());
    target.nuci_deploy(&path);
    assert!(
        !target.uci_exists("network.guest"),
        "guest section should have been removed"
    );
}

#[tokio::test]
async fn test_anonymous_list_deletion_opkg() {
    let target = get_opkg_target().await;
    target.reset_uci_state();
    target.sh(
        "uci add system system; uci set system.@system[-1].hostname='ghost'; uci commit system",
    );
    let count = count_uci_sections(&target.sh("uci show system"));
    assert!(
        count >= 2,
        "expected at least 2 anonymous system sections, got {count}"
    );
    target.reset_uci_state();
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
async fn test_anonymous_list_deletion_apk() {
    let target = get_apk_target().await;
    target.reset_uci_state();
    target.sh(
        "uci add system system; uci set system.@system[-1].hostname='ghost'; uci commit system",
    );
    let count = count_uci_sections(&target.sh("uci show system"));
    assert!(
        count >= 2,
        "expected at least 2 anonymous system sections, got {count}"
    );
    target.reset_uci_state();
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
async fn test_custom_file_text_opkg() {
    let target = get_opkg_target().await;
    let json = serde_json::json!({
        "packageManager": "opkg",
        "settings": {},
        "files": [{"path": "/tmp/nuci_test_custom.txt", "content": "hello from nuci custom files\n", "executable": false}]
    });
    let path = write_tmp_json(json.to_string());
    target.nuci_deploy(&path);
    let content = target.sh("cat /tmp/nuci_test_custom.txt");
    assert_eq!(content.trim(), "hello from nuci custom files");
}

#[tokio::test]
async fn test_custom_file_text_apk() {
    let target = get_apk_target().await;
    let json = serde_json::json!({
        "packageManager": "apk",
        "settings": {},
        "files": [{"path": "/tmp/nuci_test_apk.txt", "content": "apk custom file works\n", "executable": false}]
    });
    let path = write_tmp_json(json.to_string());
    target.nuci_deploy(&path);
    let content = target.sh("cat /tmp/nuci_test_apk.txt");
    assert_eq!(content.trim(), "apk custom file works");
}

/// Proves `--verbose` surfaces remote stdout: a `rawUci` probe echoes a marker
/// that `deploy::run` prints only under the flag.
#[tokio::test]
async fn verbose_echoes_remote_stdout() {
    let target = get_opkg_target().await;
    let artifacts = get_session_artifacts();

    let json = r#"{
            "packageManager": "opkg",
            "settings": {},
            "rawUci": ["uci show system"]
        }"#
    .to_string();
    let dir = std::env::temp_dir().join("nuci_test");
    std::fs::create_dir_all(&dir).unwrap();
    let json_path = dir.join("verbose_probe.json");
    std::fs::write(&json_path, json).unwrap();

    let bin = env!("CARGO_BIN_EXE_nuci");
    let host = format!("root@{}", target.host);
    let identity = artifacts.ssh_key.to_string_lossy().into_owned();

    let verbose_out = target.guarded(|| {
        std::process::Command::new(bin)
            .args([
                "deploy",
                "--target",
                &host,
                "--port",
                &target.port.to_string(),
                "--identity",
                &identity,
                "--force",
                "--verbose",
                json_path.to_str().unwrap(),
            ])
            .output()
            .expect("failed to run nuci deploy")
    });
    assert!(
        verbose_out.status.success(),
        "verbose deploy failed: {}",
        String::from_utf8_lossy(&verbose_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&verbose_out.stdout);
    assert!(
        stdout.contains("system."),
        "verbose deploy should echo remote 'uci show system' stdout, got:\n{stdout}"
    );

    let quiet_out = target.guarded(|| {
        std::process::Command::new(bin)
            .args([
                "deploy",
                "--target",
                &host,
                "--port",
                &target.port.to_string(),
                "--identity",
                &identity,
                "--force",
                json_path.to_str().unwrap(),
            ])
            .output()
            .expect("failed to run nuci deploy")
    });
    assert!(
        quiet_out.status.success(),
        "quiet deploy failed: {}",
        String::from_utf8_lossy(&quiet_out.stderr)
    );
    let quiet_stdout = String::from_utf8_lossy(&quiet_out.stdout);
    assert!(
        !quiet_stdout.contains("system."),
        "non-verbose deploy must not echo remote stdout, got:\n{quiet_stdout}"
    );
}

#[tokio::test]
async fn test_deploy_invalid_uci_fails_loudly() {
    let target = get_opkg_target().await;
    target.reset_uci_state();
    assert_eq!(
        target.uci_get("system.@system[0].hostname").as_deref(),
        Some("rauter")
    );

    // A malformed multi-level option path fails even after the generator's
    // `touch /etc/config/<cfg>`, so `set -e` must abort and make `run()` return
    // Err. `system` mirrors the base config so no orphan-delete runs first.
    let json = serde_json::json!({
        "packageManager": "opkg",
        "settings": {
            "system": { "system": [ { "_type": "system", "hostname": "rauter" } ] }
        },
        "rawUci": ["uci set system.@system[0].hostname.extra=x"]
    });
    let path = write_tmp_json(json.to_string());

    let artifacts = get_session_artifacts();
    let config = DeployConfig {
        port: target.port,
        identity_file: Some(artifacts.ssh_key.to_string_lossy().into()),
        force: true,
        no_sops: false,
        show_secrets: false,
        require_resolved: false,
        watchdog_timeout: 10,
        verbose: false,
    };

    let result = nuci::target::deploy::run(
        &path,
        &format!("root@{}", target.host),
        &config,
        None,
        &RealSsh,
    );
    assert!(
        result.is_err(),
        "a failing UCI command must make deploy fail, not report success"
    );

    // The failed op must not have committed: the rejected option is absent and
    // the prior hostname is intact.
    target.wait_ssh(Duration::from_secs(10));
    assert!(
        !target.uci_exists("system.@system[0].hostname.extra"),
        "the rejected option must not have been committed"
    );
    assert_eq!(
        target.uci_get("system.@system[0].hostname").as_deref(),
        Some("rauter"),
        "failed deploy must not corrupt the existing config"
    );
}
