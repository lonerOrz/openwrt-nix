//! UCI semantics verified by executing the compiled commands on a real
//! target.

mod common;

use common::{
    compiler_fixture, count_uci_sections, get_opkg_target, sample, with_sops_env, write_tmp_json,
};
use nuci::compile::pipeline::compile_config;
use nuci::compile::secrets::SecretPolicy;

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
    let compiled = compile_config(&path, None, SecretPolicy::RejectPlaceholders, None)
        .expect("config must compile");

    target.sh(&format!("set -e\n{}", compiled.plan.render()));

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

/// A string snapshot only proves the text is unchanged, not that the commands
/// are correct; executing them on a real `uci` is the authoritative gate.
#[tokio::test]
async fn test_compile_roundtrip_heterogeneous_anonymous_sections() {
    let target = get_opkg_target().await;
    target.reset_uci_state();

    let compiled = with_sops_env(|| {
        nuci::compile::pipeline::compile_config(
            &compiler_fixture("uci-heterogeneous.json"),
            None,
            SecretPolicy::RejectPlaceholders,
            Some(nuci::config::models::PkgBackend::Opkg),
        )
        .expect("sample must compile")
    });

    // `set -e` mirrors the deploy script: a malformed command aborts.
    target.guarded(|| {
        target.sh_inner(&format!("set -e\n{}", compiled.plan.render()));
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
            &sample("uci-mixed-named-anonymous.json"),
            None,
            SecretPolicy::RejectPlaceholders,
            Some(nuci::config::models::PkgBackend::Opkg),
        )
        .expect("sample must compile")
    });

    target.guarded(|| {
        target.sh_inner(&format!("set -e\n{}", compiled.plan.render()));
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

/// A named section of a declared list type stays, and `@thing[N]` counts it.
/// The list's options must go into the sections deploy adds, not into it.
#[tokio::test]
async fn test_deploy_keeps_named_section_of_a_list_type() {
    let target = get_opkg_target().await;
    target.reset_uci_state();

    target.sh("touch /etc/config/nuci_test; \
         uci set nuci_test.kept=thing; uci set nuci_test.kept.name='pkg'; \
         uci add nuci_test thing; uci set nuci_test.@thing[-1].name='old'; \
         uci commit nuci_test");
    target.nuci_deploy(&sample("uci-anon-kept-named.json"));

    assert_eq!(
        target.uci_get("nuci_test.kept.name").as_deref(),
        Some("pkg")
    );
    assert_eq!(
        target.uci_get("nuci_test.@thing[1].name").as_deref(),
        Some("a")
    );
    assert!(!target.uci_exists("nuci_test.@thing[2]"));
}

/// A declared list is rebuilt from scratch; anonymous sections of its type are
/// wiped even when a later config declares that type only as a named section.
#[tokio::test]
async fn test_deploy_wipes_anonymous_sections_no_longer_declared() {
    let target = get_opkg_target().await;
    target.reset_uci_state();

    target.nuci_deploy(&sample("uci-anon-scratch.json"));
    assert_eq!(
        target.uci_get("nuci_test.@thing[0].name").as_deref(),
        Some("a")
    );
    assert_eq!(
        target.uci_get("nuci_test.@thing[1].name").as_deref(),
        Some("b")
    );

    // A named section is not a declaration of the anonymous list, so the old
    // anonymous sections are outside this deploy's scope and survive.
    target.nuci_deploy(&sample("uci-named-scratch.json"));
    let remaining = target.sh("uci show nuci_test");
    assert_eq!(
        count_uci_sections(&remaining),
        3,
        "unrelated sections were touched: {remaining}"
    );
    assert_eq!(
        target.uci_get("nuci_test.marker.name").as_deref(),
        Some("only")
    );

    target.sh("uci -q delete nuci_test; uci commit nuci_test");
    target.reset_uci_state();
}

#[tokio::test]
async fn test_compile_roundtrip_basic_scalar_config() {
    let target = get_opkg_target().await;
    target.reset_uci_state();

    let compiled = with_sops_env(|| {
        nuci::compile::pipeline::compile_config(
            &compiler_fixture("uci-basic.json"),
            None,
            SecretPolicy::RejectPlaceholders,
            Some(nuci::config::models::PkgBackend::Opkg),
        )
        .expect("sample must compile")
    });

    target.guarded(|| {
        target.sh_inner(&format!("set -e\n{}", compiled.plan.render()));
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
