//! Compile-time and CLI behaviour: generated commands and rejected inputs.
//!
//! Container-free: only the session sandbox (nix eval + sops) is required.

mod common;

use common::{apk_json_path, opkg_json_path, with_sops_env, write_tmp_json};
use nuci::compile::pipeline::compile_config;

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
