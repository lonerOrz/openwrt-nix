//! Compile-time and CLI behaviour: generated commands and rejected inputs.
//!
//! Container-free: only the session sandbox (nix eval + sops) is required.

mod common;

use std::path::PathBuf;

use common::{apk_json_path, opkg_json_path, with_sops_env, write_tmp_json};
use nuci::compile::pipeline::compile_config;
use nuci::compile::secrets::SecretPolicy;

#[test]
fn test_command_generation_opkg() {
    with_sops_env(|| {
        let compiled =
            compile_config(&opkg_json_path(), None, SecretPolicy::Decrypt, None).unwrap();
        let out = compiled.plan.render();
        assert!(
            out.contains("add system system"),
            "missing add system system"
        );
        assert!(
            out.contains("set system.${_nuci_section}.hostname='rauter'"),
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
        let compiled = compile_config(&apk_json_path(), None, SecretPolicy::Decrypt, None).unwrap();
        let out = compiled.plan.render();
        assert!(
            out.contains("add system system"),
            "missing add system system"
        );
        assert!(
            out.contains("set system.${_nuci_section}.hostname='rauter-apk'"),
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

#[test]
fn test_nested_and_null_values() {
    let cases: &[(&str, &str)] = &[
        (
            "nested value",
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
        let result = compile_config(&path, None, SecretPolicy::RejectPlaceholders, None);
        assert!(result.is_err(), "{name} should be rejected");
    }
}

#[test]
fn test_hyphen_in_config_name_accepted() {
    let json = serde_json::json!({"packageManager": "opkg", "settings": {"my-config": {}}});
    let path = write_tmp_json(json.to_string());
    let result = compile_config(&path, None, SecretPolicy::RejectPlaceholders, None);
    assert!(
        result.is_ok(),
        "hyphenated config name should compile: {result:?}"
    );
}

#[test]
fn test_hyphen_in_option_name_rejected() {
    let json = serde_json::json!({"packageManager": "opkg", "settings": {"network": {"lan": {"_type": "interface", "ip-address": "10.0.0.1"}}}});
    let path = write_tmp_json(json.to_string());
    let result = compile_config(&path, None, SecretPolicy::RejectPlaceholders, None);
    assert!(result.is_err(), "expected error for hyphenated option name");
    assert!(result.unwrap_err().to_string().contains("Invalid option"));
}

/// No `secrets.sops`: decryption is a no-op, so the tests need no SOPS key.
fn secret_config() -> (PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap().keep();
    let secrets = dir.join("secrets");
    std::fs::create_dir_all(&secrets).unwrap();
    std::fs::write(
        secrets.join("wifi.json"),
        r#"{"wifi_key":"hunter2-plaintext"}"#,
    )
    .unwrap();
    let config = dir.join("config.json");
    std::fs::write(
        &config,
        r#"{"packageManager":"opkg","settings":{"wireless":{"default_radio0":{"_type":"wifi-iface","key":"@wifi_key@"}}}}"#,
    )
    .unwrap();
    (config, secrets)
}

fn nuci(args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_nuci"))
        .args(args)
        .output()
        .expect("failed to run the nuci binary")
}

#[test]
fn render_uci_plan_matches_compiled_batch() {
    let (config, secrets) = secret_config();
    let compiled = compile_config(&config, Some(&secrets), SecretPolicy::Decrypt, None).unwrap();

    assert_eq!(
        nuci::compile::plan::Plan::build(&compiled.resolved_root)
            .unwrap()
            .render(),
        compiled.plan.render(),
        "the stored plan must be exactly the render of the resolved root"
    );
    assert!(
        compiled.plan.render().contains("hunter2-plaintext"),
        "the plaintext plan carries the secret"
    );
    assert!(
        compiled.masked_plan.render().contains("<secret:wifi_key>"),
        "the masked twin renders the token instead of the plaintext"
    );
}

#[test]
fn compile_masks_secrets_by_default() {
    let (config, secrets) = secret_config();
    let out = nuci(&[
        "compile",
        config.to_str().unwrap(),
        "--secrets-dir",
        secrets.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "compile failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("key='<secret:wifi_key>'"),
        "default output must mask the secret, got:\n{stdout}"
    );
    assert!(
        !stdout.contains("hunter2-plaintext"),
        "default output must never print the plaintext, got:\n{stdout}"
    );
}

#[test]
fn compile_show_secrets_prints_plaintext() {
    let (config, secrets) = secret_config();
    let out = nuci(&[
        "compile",
        config.to_str().unwrap(),
        "--secrets-dir",
        secrets.to_str().unwrap(),
        "--show-secrets",
    ]);
    assert!(
        out.status.success(),
        "compile failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("key='hunter2-plaintext'"),
        "--show-secrets must print the plaintext, got:\n{stdout}"
    );
    assert!(
        !stdout.contains("<secret:wifi_key>"),
        "--show-secrets must not print the token, got:\n{stdout}"
    );
}

#[test]
fn compile_no_sops_keeps_placeholder() {
    let (config, _) = secret_config();
    let out = nuci(&["compile", config.to_str().unwrap(), "--no-sops"]);
    assert!(
        out.status.success(),
        "--no-sops must compile a config with a placeholder: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("key='@wifi_key@'"),
        "the placeholder must pass through verbatim, got:\n{stdout}"
    );
}

#[test]
fn compile_no_sops_require_resolved_errors() {
    let (config, _) = secret_config();
    let out = nuci(&[
        "compile",
        config.to_str().unwrap(),
        "--no-sops",
        "--require-resolved",
    ]);
    assert!(
        !out.status.success(),
        "--require-resolved must fail on an unresolved placeholder"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("No secret named 'wifi_key'"),
        "expected the unresolved-secret error, got:\n{stderr}"
    );
}
