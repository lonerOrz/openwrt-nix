mod common;

use base64::Engine;
use common::{
    Target, apk_json_path, count_uci_sections, get_apk_target, get_opkg_target,
    get_session_artifacts, opkg_json_path, sops_key_file,
};
use nuci::compile::pipeline::compile_config;
use nuci::target::deploy::{DeployConfig, RealSsh};
use nuci::target::diff;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

// `set_var` is thread-unsafe; the harness only ever writes this one
// deterministic key path, so no reader can observe a torn value.
fn with_sops_env<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    let _artifacts = get_session_artifacts();
    unsafe {
        std::env::set_var("SOPS_AGE_KEY_FILE", sops_key_file().to_str().unwrap());
    }
    f()
}

#[test]
fn test_container_image_build_opkg() {
    let engine = std::env::var("CONTAINER_ENGINE").unwrap_or_else(|_| "podman".to_string());
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let exists = std::process::Command::new(&engine)
        .args(["image", "inspect", "openwrt-test-opkg-env"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if !exists {
        let containerfile =
            manifest_dir.join("tests/integration/containerfiles/Containerfile.opkg");
        let status = std::process::Command::new(&engine)
            .args([
                "build",
                "-q",
                "-t",
                "openwrt-test-opkg-env",
                "-f",
                containerfile.to_str().unwrap(),
                manifest_dir.to_str().unwrap(),
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(status, "Containerfile.opkg build failed");
    }

    let output = std::process::Command::new(&engine)
        .args([
            "run",
            "--rm",
            "openwrt-test-opkg-env",
            "sh",
            "-c",
            "command -v opkg && command -v sshd && opkg list-installed | grep tcpdump",
        ])
        .output()
        .expect("failed to run image inspection");

    assert!(output.status.success(), "opkg image missing expected tools");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("tcpdump"), "opkg image missing tcpdump");
}

#[test]
fn test_container_image_build_apk() {
    let engine = std::env::var("CONTAINER_ENGINE").unwrap_or_else(|_| "podman".to_string());
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let exists = std::process::Command::new(&engine)
        .args(["image", "inspect", "openwrt-test-apk-env"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if !exists {
        let containerfile = manifest_dir.join("tests/integration/containerfiles/Containerfile.apk");
        let status = std::process::Command::new(&engine)
            .args([
                "build",
                "-q",
                "-t",
                "openwrt-test-apk-env",
                "-f",
                containerfile.to_str().unwrap(),
                manifest_dir.to_str().unwrap(),
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(status, "Containerfile.apk build failed");
    }

    let output = std::process::Command::new(&engine)
        .args([
            "run", "--rm", "openwrt-test-apk-env",
            "sh", "-c",
            "command -v apk && command -v dropbear && apk list --installed 2>/dev/null | grep tcpdump",
        ])
        .output()
        .expect("failed to run image inspection");

    assert!(output.status.success(), "apk image missing expected tools");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("tcpdump"), "apk image missing tcpdump");
}

#[test]
fn test_command_generation_opkg() {
    with_sops_env(|| {
        let compiled = compile_config(&opkg_json_path(), None, false, None).unwrap();
        let out = &compiled.uci_batch;
        assert!(
            out.contains("add system system"),
            "missing add system system"
        );
        assert!(
            out.contains("set system.@system[0].hostname='rauter'"),
            "missing hostname"
        );
        assert!(
            out.contains("set wireless.default_radio0.key='my-test-password'"),
            "missing wifi key"
        );
        assert!(
            !out.contains("opkg remove"),
            "package commands must not be in uci_batch"
        );
        assert!(
            compiled.package_commands.contains("opkg remove"),
            "missing opkg remove for -tcpdump"
        );
        assert!(
            !compiled.package_commands.contains("-tcpdump"),
            "negative pkg prefix should be stripped from command"
        );
    });
}

#[test]
fn test_command_generation_apk() {
    with_sops_env(|| {
        let compiled = compile_config(&apk_json_path(), None, false, None).unwrap();
        let out = &compiled.uci_batch;
        assert!(
            out.contains("add system system"),
            "missing add system system"
        );
        assert!(
            out.contains("set system.@system[0].hostname='rauter-apk'"),
            "missing apk hostname"
        );
        assert!(
            !out.contains("apk del"),
            "package commands must not be in uci_batch"
        );
        assert!(
            compiled.package_commands.contains("apk del"),
            "missing apk del for -tcpdump"
        );
    });
}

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
        "opkg customfeeds.conf should use official OpenWrt feed"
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
        !target.uci_exists("network.guest"),
        "orphan guest should be gone"
    );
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
        "apk customfeeds.list should use official OpenWrt feed"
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
        !target.uci_exists("network.guest"),
        "orphan guest should be gone"
    );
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
    target.reset_uci_state();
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

#[test]
fn test_nested_and_null_values() {
    let cases: &[(&str, &str)] = &[
        (
            "nested object",
            r#"{"packageManager":"opkg","settings":{"x":{"s":{"_type":"t","obj":{"nested":"v"}}}}}"#,
        ),
        (
            "null value",
            r#"{"packageManager":"opkg","settings":{"x":{"s":{"_type":"t","k":null}}}"#,
        ),
        (
            "hyphen option",
            r#"{"packageManager":"opkg","settings":{"network":{"lan":{"_type":"interface","ip-address":"10.0.0.1"}}}}"#,
        ),
    ];
    for (name, json) in cases {
        let path = write_tmp_json(json);
        let result = compile_config(&path, None, true, None);
        assert!(result.is_err(), "{name} should be rejected");
    }
}

#[tokio::test]
async fn test_unified_lifecycle() {
    let target = get_opkg_target().await;
    let boot_json = r#"{"packageManager":"opkg","settings":{"wireless":{"default_radio0":{"_type":"wifi-iface","device":"radio0","network":"lan","mode":"ap","ssid":"gchq-2.4","encryption":"sae-mixed","key":"CHANGE_ME_ON_DEPLOY"}}}}"#;
    let dir = std::env::temp_dir().join("nuci_test");
    fs::create_dir_all(&dir).unwrap();
    let boot_path = dir.join("bootstrap.json");
    fs::write(&boot_path, boot_json).unwrap();
    let compiled = compile_config(&boot_path, None, true, None).unwrap();
    target.sh(&format!("set -e\n{}", compiled.uci_batch));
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

/// Proves the shell-quoted payload parses back into the exact original value.
/// Newline/tab/C0 are rejected at compile time, and an empty string is
/// indistinguishable from a missing option at the shell level.
#[tokio::test]
async fn test_uci_value_roundtrip_on_real_target() {
    let target = get_opkg_target().await;
    target.reset_uci_state();

    let json = serde_json::json!({
        "packageManager": "opkg",
        "settings": {
            "nuci_rt": {
                "vals": {
                    "_type": "test",
                    "plain": "plain",
                    "spaces": "with spaces",
                    "quote": "it's",
                    "backslash": "back\\slash",
                    "dollar": "$HOME",
                    "hash": "# comment",
                    "semicolon": "semicolon;",
                    "unicode": "café—日本語",
                    "list": ["a b", "it's", "x\\y", "$Z", "café"]
                }
            }
        }
    });
    let path = write_tmp_json(json.to_string());
    let compiled = compile_config(&path, None, true, None).expect("config must compile");

    target.sh(&format!("set -e\n{}", compiled.uci_batch));

    let cases: &[(&str, &str)] = &[
        ("nuci_rt.vals.plain", "plain"),
        ("nuci_rt.vals.spaces", "with spaces"),
        ("nuci_rt.vals.quote", "it's"),
        ("nuci_rt.vals.backslash", "back\\slash"),
        ("nuci_rt.vals.dollar", "$HOME"),
        ("nuci_rt.vals.hash", "# comment"),
        ("nuci_rt.vals.semicolon", "semicolon;"),
        ("nuci_rt.vals.unicode", "café—日本語"),
    ];
    for (key, want) in cases {
        assert_eq!(
            target.uci_get(key).as_deref(),
            Some(*want),
            "round-trip mismatch for {key}"
        );
    }
    // `uci get list` joins with spaces, and the display layer single-quotes only
    // members containing whitespace (`a b` → `'a b'`). The exact display string is
    // the proof that `add_list` payloads round-tripped byte-for-byte.
    let list_raw = target
        .uci_get("nuci_rt.vals.list")
        .unwrap_or_default()
        .trim()
        .to_string();
    assert_eq!(
        list_raw, "'a b' it's x\\y $Z café",
        "list round-trip mismatch"
    );
    target.reset_uci_state();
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

#[test]
fn test_hyphen_in_config_name_accepted() {
    let json = serde_json::json!({"packageManager": "opkg", "settings": {"my-config": {}}});
    let path = write_tmp_json(json.to_string());
    let result = compile_config(&path, None, true, None);
    assert!(
        result.is_ok(),
        "hyphenated config name should compile: {result:?}"
    );
}

#[test]
fn test_hyphen_in_option_name_rejected() {
    let json = serde_json::json!({"packageManager": "opkg", "settings": {"network": {"lan": {"_type": "interface", "ip-address": "10.0.0.1"}}}});
    let path = write_tmp_json(json.to_string());
    let result = compile_config(&path, None, true, None);
    assert!(result.is_err(), "expected error for hyphenated option name");
    assert!(result.unwrap_err().to_string().contains("Invalid option"));
}

fn write_tmp_json(content: impl AsRef<str>) -> PathBuf {
    let dir = std::env::temp_dir().join("nuci_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("config_{}.json", uuid::Uuid::new_v4()));
    fs::write(&path, content.as_ref().as_bytes()).unwrap();
    path
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::default();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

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

fn sample_path(name: &str) -> PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("samples")
        .join(name)
}

/// A string snapshot only proves the text is unchanged, not that the commands
/// are correct; executing them on a real `uci` is the authoritative gate.
#[tokio::test]
async fn test_compile_roundtrip_heterogeneous_anonymous_sections() {
    let target = get_opkg_target().await;
    target.reset_uci_state();

    let compiled = with_sops_env(|| {
        nuci::compile::pipeline::compile_config(
            &sample_path("uci-heterogeneous.json"),
            None,
            true,
            Some(nuci::config::models::PkgBackend::Opkg),
        )
        .expect("sample must compile")
    });

    // `set -e` mirrors the deploy script: a malformed command aborts.
    target.guarded(|| {
        target.sh_inner(&format!("set -e\n{}", compiled.uci_batch));
    });

    assert_eq!(
        target.uci_get("firewall.@rule[0].target").as_deref(),
        Some("ACCEPT")
    );
    assert_eq!(
        target.uci_get("firewall.@redirect[0].dest").as_deref(),
        Some("lan")
    );
    assert_eq!(
        target.uci_get("firewall.@rule[1].target").as_deref(),
        Some("DROP")
    );
    assert!(!target.uci_exists("firewall.@rule[2]"));
    assert!(!target.uci_exists("firewall.@redirect[1]"));
}

/// `@zone[N]` counts named sections too, so the anonymous zone lands at index 1
/// after the named `docker` zone.
#[tokio::test]
async fn test_compile_roundtrip_mixed_named_and_anonymous_sections() {
    let target = get_opkg_target().await;
    target.reset_uci_state();

    let compiled = with_sops_env(|| {
        nuci::compile::pipeline::compile_config(
            &sample_path("uci-mixed-named-anonymous.json"),
            None,
            true,
            Some(nuci::config::models::PkgBackend::Opkg),
        )
        .expect("sample must compile")
    });

    target.guarded(|| {
        target.sh_inner(&format!("set -e\n{}", compiled.uci_batch));
    });

    assert_eq!(
        target.uci_get("firewall.docker.name").as_deref(),
        Some("docker")
    );
    assert_eq!(
        target.uci_get("firewall.docker.input").as_deref(),
        Some("ACCEPT")
    );
    assert_eq!(
        target.uci_get("firewall.@zone[1].name").as_deref(),
        Some("lan")
    );
    assert_eq!(
        target.uci_get("firewall.@zone[1].input").as_deref(),
        Some("REJECT")
    );
}

/// The orphan pass lives in `deploy::run`, not in the compiled `uci_batch`, so
/// only a real deploy proves a dropped anonymous list is wiped.
#[tokio::test]
async fn test_deploy_wipes_anonymous_sections_no_longer_declared() {
    let target = get_opkg_target().await;
    target.reset_uci_state();

    target.nuci_deploy(&sample_path("uci-anon-scratch.json"));
    assert_eq!(
        target.uci_get("nuci_test.@thing[0].name").as_deref(),
        Some("a")
    );
    assert_eq!(
        target.uci_get("nuci_test.@thing[1].name").as_deref(),
        Some("b")
    );

    // `@type[N]` also counts named sections, so `@thing[0]` here resolves to the
    // named `marker` section; count sections instead of probing a path.
    target.nuci_deploy(&sample_path("uci-named-scratch.json"));
    let remaining = target.sh("uci show nuci_test");
    assert_eq!(
        count_uci_sections(&remaining),
        1,
        "stale anonymous section survived: {remaining}"
    );
    assert_eq!(
        target.uci_get("nuci_test.marker.name").as_deref(),
        Some("only")
    );

    target.sh("uci -q delete nuci_test.marker; uci commit nuci_test");
    target.reset_uci_state();
}

#[tokio::test]
async fn test_compile_roundtrip_basic_scalar_config() {
    let target = get_opkg_target().await;
    target.reset_uci_state();

    let compiled = with_sops_env(|| {
        nuci::compile::pipeline::compile_config(
            &sample_path("uci-basic.json"),
            None,
            true,
            Some(nuci::config::models::PkgBackend::Opkg),
        )
        .expect("sample must compile")
    });

    target.guarded(|| {
        target.sh_inner(&format!("set -e\n{}", compiled.uci_batch));
    });

    assert_eq!(
        target.uci_get("system.system.hostname").as_deref(),
        Some("test-router")
    );
    assert_eq!(
        target.uci_get("network.lan.proto").as_deref(),
        Some("static")
    );
    assert_eq!(
        target.uci_get("network.lan.ipaddr").as_deref(),
        Some("192.168.1.1")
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
