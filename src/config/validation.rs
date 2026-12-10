use crate::config::models::{FileContent, Root, Section};
use crate::config::package::{PackageAction, RemotePath};
use crate::utils::error::ConfigError;
use serde_json::Value;
use std::path::Path;

fn is_valid_uci_identifier(s: &str) -> bool {
    !s.is_empty()
        && !s.as_bytes()[0].is_ascii_digit()
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
pub(crate) fn is_valid_config_name(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
}

pub(crate) fn is_valid_uci_type(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Reject values UCI cannot represent or our transport would corrupt: NUL is
/// dropped by the shell (exit 0), C0 controls are rejected by `uci`, and a
/// newline splits the one-option-per-line buffer; `uci` 23.05.5/25.12.02 agree.
fn validate_uci_value_chars(value: &str, where_: &str) -> Result<(), ConfigError> {
    let bad = value.chars().find(|c| {
        let c = *c as u32;
        // C0 controls, minus tab (0x09), which UCI stores and round-trips.
        (c < 0x20 && c != 0x09) || c == 0x00
    });
    if let Some(bad) = bad {
        return Err(super::super::utils::error::ConfigError::Validation(
            format!(
                "{where_} contains a character that cannot be stored reliably (U+{:04X}); \
             NUL bytes are silently dropped by the shell, other control characters \
             are rejected by uci, and a newline would split the command",
                bad as u32
            ),
        ));
    }
    Ok(())
}

fn validate_section_options(
    options: &indexmap::IndexMap<String, Value>,
    config_name: &str,
    section_path: &str,
) -> Result<(), super::super::utils::error::ConfigError> {
    for (opt_name, opt_val) in options {
        if !is_valid_uci_identifier(opt_name) {
            return Err(super::super::utils::error::ConfigError::Validation(
                format!(
                    "Invalid option '{opt_name}' in {config_name}.{section_path}: only [a-zA-Z0-9_] allowed"
                ),
            ));
        }
        if matches!(opt_val, Value::Null) {
            return Err(super::super::utils::error::ConfigError::Validation(
                format!("{config_name}.{section_path}.{opt_name} has null value"),
            ));
        }
        if matches!(opt_val, Value::Object(_)) {
            return Err(super::super::utils::error::ConfigError::Validation(
                format!(
                    "{config_name}.{section_path}.{opt_name} is an object; UCI option values must be a scalar or a list of scalars"
                ),
            ));
        }
        // UCI has no float type; the renderer would fail after validation passed.
        if let Value::Number(n) = opt_val
            && n.as_i64().is_none()
        {
            return Err(super::super::utils::error::ConfigError::Validation(
                format!(
                    "{config_name}.{section_path}.{opt_name} is {n}; UCI option values must be a string, an integer, or a boolean"
                ),
            ));
        }
        if let Value::String(s) = opt_val {
            if s.is_empty() {
                eprintln!(
                    "Warning: {config_name}.{section_path}.{opt_name} is empty string — UCI treats '' as unset. Consider omitting it."
                );
            }
            validate_uci_value_chars(s, &format!("{config_name}.{section_path}.{opt_name}"))?;
        }
        if let Value::Array(items) = opt_val {
            for (i, item) in items.iter().enumerate() {
                match item {
                    Value::String(s) => validate_uci_value_chars(
                        s,
                        &format!("{config_name}.{section_path}.{opt_name}[{i}]"),
                    )?,
                    Value::Number(n) if n.as_i64().is_some() => {}
                    Value::Bool(_) => {}
                    Value::Number(n) => {
                        return Err(super::super::utils::error::ConfigError::Validation(
                            format!(
                                "{config_name}.{section_path}.{opt_name}[{i}] is {n}; UCI list values must be a string, an integer, or a boolean"
                            ),
                        ));
                    }
                    Value::Null => {
                        return Err(super::super::utils::error::ConfigError::Validation(
                            format!(
                                "{config_name}.{section_path}.{opt_name} contains a null element; UCI list values must be scalars"
                            ),
                        ));
                    }
                    Value::Object(_) | Value::Array(_) => {
                        return Err(super::super::utils::error::ConfigError::Validation(
                            format!(
                                "{config_name}.{section_path}.{opt_name} contains a nested value; UCI list values must be scalars"
                            ),
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Validate the `rawUci` escape hatch: lines are emitted verbatim into the deploy
/// script, so they must be a metacharacter-free `uci` command. Called again after
/// secret interpolation, since an interpolated secret can introduce metacharacters.
pub(crate) fn validate_raw_uci(raw: Option<&[String]>) -> Result<(), ConfigError> {
    let Some(raw) = raw else {
        return Ok(());
    };
    for (i, line) in raw.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Err(ConfigError::Validation(format!("rawUci[{i}] is empty")));
        }
        if !trimmed.starts_with("uci ") {
            return Err(ConfigError::Validation(format!(
                "rawUci[{i}] must be a 'uci' command, got: {trimmed}"
            )));
        }
        if has_shell_metacharacter(trimmed) {
            return Err(ConfigError::Validation(format!(
                "rawUci[{i}] contains a shell metacharacter: {trimmed}"
            )));
        }
    }
    Ok(())
}

pub(crate) fn validate_root(root: &Root) -> Result<(), super::super::utils::error::ConfigError> {
    for (config_name, sections) in &root.settings {
        if !is_valid_config_name(config_name) {
            return Err(super::super::utils::error::ConfigError::Validation(
                format!(
                    "Invalid config name '{config_name}': must start with a letter and contain only [a-zA-Z0-9_-]"
                ),
            ));
        }

        for (section_name, section) in sections {
            match section {
                Section::List(arr) => {
                    if arr.is_empty() {
                        return Err(super::super::utils::error::ConfigError::Validation(
                            format!(
                                "Empty list section '{section_name}' in config '{config_name}' is not supported: its UCI type cannot be determined. To delete a section, list it in `uci.remove`."
                            ),
                        ));
                    }
                    if !is_valid_uci_type(section_name) {
                        return Err(super::super::utils::error::ConfigError::Validation(
                            format!(
                                "Invalid list identifier '{section_name}' in config '{config_name}': only [a-zA-Z0-9_-] allowed"
                            ),
                        ));
                    }

                    for (idx, item) in arr.iter().enumerate() {
                        if !is_valid_uci_type(&item.section_type) {
                            return Err(super::super::utils::error::ConfigError::Validation(
                                format!(
                                    "Invalid type '{}' in {config_name}.@{section_name}[{idx}]",
                                    item.section_type
                                ),
                            ));
                        }
                        let path = format!("@{section_name}[{idx}]");
                        validate_section_options(&item.options, config_name, &path)?;
                    }
                }
                Section::Named(section) => {
                    if !is_valid_uci_identifier(section_name) {
                        return Err(super::super::utils::error::ConfigError::Validation(
                            format!(
                                "Invalid section '{section_name}' in config '{config_name}': only [a-zA-Z0-9_] allowed (no digits at start)"
                            ),
                        ));
                    }
                    if !is_valid_uci_type(&section.section_type) {
                        return Err(super::super::utils::error::ConfigError::Validation(
                            format!(
                                "Invalid type '{}' in {config_name}.{section_name}",
                                section.section_type
                            ),
                        ));
                    }
                    validate_section_options(&section.options, config_name, section_name)?;
                }
            }
        }
    }

    validate_raw_uci(root.raw_uci.as_deref())?;

    if let Some(files) = &root.files {
        for (i, file) in files.iter().enumerate() {
            let path = &file.path;
            if !path.starts_with('/') {
                return Err(super::super::utils::error::ConfigError::Validation(
                    format!("files[{i}].path must be absolute, got: {path}"),
                ));
            }
            if std::path::Path::new(path)
                .components()
                .any(|c| c == std::path::Component::ParentDir)
            {
                return Err(super::super::utils::error::ConfigError::Validation(
                    format!("files[{i}].path must not contain '..': {path}"),
                ));
            }
            // Empty content allowed: writes a zero-byte file.
        }
    }

    if let Some(packages) = &root.packages {
        for spec in packages {
            PackageAction::parse(spec)?;
        }
    }

    if let Some(sources) = &root.package_sources
        && let Some(local) = &sources.local_packages
    {
        for (i, p) in local.iter().enumerate() {
            let file_name = Path::new(p)
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| {
                    super::super::utils::error::ConfigError::Validation(format!(
                        "package_sources.local_packages[{i}] must be a file path: {p}"
                    ))
                })?;
            RemotePath::tmp(file_name)?;
        }
    }

    for key in &root.ssh_keys {
        if !is_valid_authorized_key(key) {
            return Err(super::super::utils::error::ConfigError::Validation(
                format!(
                    "sshKeys entry is not a valid authorized_keys line (must be a single line, no shell metacharacters): {key}"
                ),
            ));
        }
    }

    if let Some(files) = &root.files {
        for (i, file) in files.iter().enumerate() {
            if let Some(sum) = &file.checksum
                && !is_valid_sha256(sum)
            {
                return Err(super::super::utils::error::ConfigError::Validation(
                    format!(
                        "files[{i}].checksum must be a 64-character hex SHA-256 digest, got: {sum}"
                    ),
                ));
            }
            if let Some(mode) = &file.mode
                && !is_valid_file_mode(mode)
            {
                return Err(super::super::utils::error::ConfigError::Validation(
                    format!("files[{i}].mode must be octal in 0-7777, e.g. \"0600\", got: {mode}"),
                ));
            }
            if let FileContent::Base64(payload) = &file.content
                && !is_valid_base64(payload)
            {
                return Err(super::super::utils::error::ConfigError::Validation(
                    format!(
                        "files[{i}].base64 is not valid base64; `base64 -d` on the target would fail"
                    ),
                ));
            }
        }
    }

    if let Some(services) = &root.restart_services {
        for (i, name) in services.iter().enumerate() {
            if !is_valid_config_name(name) {
                return Err(super::super::utils::error::ConfigError::Validation(
                    format!(
                        "restartServices[{i}] must be an init script name ([a-zA-Z0-9_-]), got: {name}"
                    ),
                ));
            }
        }
    }

    if let Some(key) = &root.root_password_secret
        && (key.is_empty() || key.chars().any(char::is_whitespace))
    {
        return Err(super::super::utils::error::ConfigError::Validation(
            format!(
                "rootPasswordSecret must be a non-empty secret key without whitespace, got: {key:?}"
            ),
        ));
    }

    validate_remove(root)?;
    Ok(())
}

/// Only named sections qualify: an anonymous one has no stable identity to delete by.
fn validate_remove(root: &Root) -> Result<(), super::super::utils::error::ConfigError> {
    for (i, entry) in root.remove.iter().flatten().enumerate() {
        let Some((config, section)) = entry.split_once('.') else {
            return Err(super::super::utils::error::ConfigError::Validation(
                format!("remove[{i}] must be 'config.section', got: {entry}"),
            ));
        };
        if !is_valid_config_name(config) || !is_valid_uci_identifier(section) {
            return Err(super::super::utils::error::ConfigError::Validation(
                format!(
                    "remove[{i}] must name a named section as 'config.section' \
                 (config [a-zA-Z0-9_-], section [a-zA-Z0-9_]), got: {entry}"
                ),
            ));
        }
        if root
            .settings
            .get(config)
            .is_some_and(|sections| sections.contains_key(section))
        {
            return Err(super::super::utils::error::ConfigError::Validation(
                format!("remove[{i}] deletes '{entry}', which settings also declares"),
            ));
        }
    }
    Ok(())
}

/// A rawUci line is written verbatim, so Shell syntax must not appear in it.
fn has_shell_metacharacter(s: &str) -> bool {
    s.contains(['\n', '\r', ';', '&', '|', '`', '$', '(', ')', '<', '>'])
}

/// A valid `authorized_keys` line: one line, two tokens, no shell metacharacters.
/// Key types are not whitelisted — the set evolves across OpenSSH/Dropbear.
fn is_valid_authorized_key(line: &str) -> bool {
    if line.is_empty() || line.contains(['\n', '\r']) {
        return false;
    }
    if has_shell_metacharacter(line) {
        return false;
    }
    line.split_whitespace().count() >= 2
}

/// Octal permission bits, e.g. `"0600"`.
fn is_valid_file_mode(mode: &str) -> bool {
    !mode.is_empty()
        && mode.len() <= 4
        && mode.bytes().all(|b| (b'0'..=b'7').contains(&b))
        && u32::from_str_radix(mode, 8).is_ok_and(|bits| bits <= 0o7777)
}

/// Standard base64 with padding; whitespace is ignored the way `base64 -d` does.
fn is_valid_base64(payload: &str) -> bool {
    let compact: Vec<u8> = payload
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if compact.is_empty() {
        return true;
    }
    if !compact.len().is_multiple_of(4) {
        return false;
    }
    let pad = compact.iter().rev().take_while(|b| **b == b'=').count();
    if pad > 2 {
        return false;
    }
    compact[..compact.len() - pad]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/')
}

/// SHA-256 digest: exactly 64 hex digits (case-insensitive), per NIST FIPS 180-4.
fn is_valid_sha256(sum: &str) -> bool {
    sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::models::{Section, SectionData};
    use indexmap::IndexMap;

    fn empty_root() -> Root {
        Root {
            package_manager: "opkg".into(),
            settings: IndexMap::new(),
            packages: None,
            package_sources: None,
            ssh_keys: vec![],
            secrets: None,
            raw_uci: None,
            remove: None,
            restart_services: None,
            root_password_secret: None,
            files: None,
        }
    }
    fn named_cfg(
        config: &str,
        section: &str,
        section_type: &str,
        options: IndexMap<String, Value>,
    ) -> Root {
        Root {
            settings: IndexMap::from([(
                config.into(),
                IndexMap::from([(
                    section.into(),
                    Section::Named(SectionData {
                        section_type: section_type.into(),
                        options,
                    }),
                )]),
            )]),
            ..empty_root()
        }
    }

    fn anon_cfg(
        config: &str,
        section: &str,
        section_type: &str,
        options: IndexMap<String, Value>,
    ) -> Root {
        Root {
            settings: IndexMap::from([(
                config.into(),
                IndexMap::from([(
                    section.into(),
                    Section::List(vec![SectionData {
                        section_type: section_type.into(),
                        options,
                    }]),
                )]),
            )]),
            ..empty_root()
        }
    }

    fn opts(items: &[(&str, Value)]) -> IndexMap<String, Value> {
        items
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    fn assert_rejects(root: &Root, expected: &str) {
        let err = validate_root(root).unwrap_err();
        assert!(
            format!("{err}").contains(expected),
            "expected '{expected}' in '{err}'"
        );
    }

    #[test]
    fn file_mode_must_be_octal_permission_bits() {
        for mode in ["0", "0600", "0644", "0755", "7777"] {
            let mut root = empty_root();
            root.files = Some(vec![crate::config::models::File {
                path: "/etc/x".into(),
                mode: Some(mode.into()),
                ..Default::default()
            }]);
            assert!(validate_root(&root).is_ok(), "{mode:?} must be accepted");
        }
        for mode in ["", "800", "0999", "abc", "12345", "-644"] {
            let mut root = empty_root();
            root.files = Some(vec![crate::config::models::File {
                path: "/etc/x".into(),
                mode: Some(mode.into()),
                ..Default::default()
            }]);
            assert_rejects(&root, "mode must be octal");
        }
    }

    #[test]
    fn file_base64_is_validated_before_deploy() {
        for payload in ["", "aGVsbG8=", "AAAA", "AA==", "aGVs bG8="] {
            let mut root = empty_root();
            root.files = Some(vec![crate::config::models::File {
                path: "/etc/x".into(),
                content: crate::config::models::FileContent::Base64(payload.into()),
                ..Default::default()
            }]);
            assert!(validate_root(&root).is_ok(), "{payload:?} must be accepted");
        }
        for payload in ["aGVsbG8", "!!!!", "A===", "A=A=", "AA===="] {
            let mut root = empty_root();
            root.files = Some(vec![crate::config::models::File {
                path: "/etc/x".into(),
                content: crate::config::models::FileContent::Base64(payload.into()),
                ..Default::default()
            }]);
            assert_rejects(&root, "not valid base64");
        }
    }

    #[test]
    fn restart_services_must_be_init_script_names() {
        let mut root = empty_root();
        root.restart_services = Some(vec!["network".into(), "custom-svc".into()]);
        assert!(validate_root(&root).is_ok());

        root.restart_services = Some(vec!["bad name".into()]);
        assert_rejects(&root, "restartServices[0]");
    }

    #[test]
    fn root_password_secret_must_be_a_key() {
        let mut root = empty_root();
        root.root_password_secret = Some("pw".into());
        assert!(validate_root(&root).is_ok());

        root.root_password_secret = Some(String::new());
        assert_rejects(&root, "rootPasswordSecret");
        root.root_password_secret = Some("a b".into());
        assert_rejects(&root, "rootPasswordSecret");
    }

    #[test]
    fn remove_accepts_a_named_section() {
        let mut root = empty_root();
        root.remove = Some(vec!["network.old".into()]);
        assert!(validate_root(&root).is_ok());
    }

    #[test]
    fn remove_rejects_anything_but_config_dot_section() {
        for entry in [
            "network",
            "network.@interface[0]",
            "network.old.extra",
            "3network.old",
            "network.3old",
            "network.old-name",
        ] {
            let mut root = empty_root();
            root.remove = Some(vec![entry.into()]);
            assert!(validate_root(&root).is_err(), "{entry:?} must be rejected");
        }
    }

    #[test]
    fn remove_rejects_a_section_settings_also_declares() {
        let mut root = named_cfg("network", "lan", "interface", IndexMap::new());
        root.remove = Some(vec!["network.lan".into()]);
        assert_rejects(&root, "which settings also declares");
    }

    #[test]
    fn rejects_invalid_named_identifiers() {
        for (config, section, ty, options, expected) in [
            (
                "3network",
                "lan",
                "interface",
                IndexMap::new(),
                "Invalid config name",
            ),
            (
                "network",
                "my-section",
                "interface",
                IndexMap::new(),
                "Invalid section",
            ),
            (
                "network",
                "lan",
                "bad type!",
                IndexMap::new(),
                "Invalid type",
            ),
            (
                "network",
                "lan",
                "interface",
                opts(&[("ip-address", "1.1.1.1".into())]),
                "Invalid option",
            ),
            (
                "network",
                "lan",
                "interface",
                opts(&[("0proto", "static".into())]),
                "Invalid option",
            ),
        ] {
            assert_rejects(&named_cfg(config, section, ty, options), expected);
        }
    }
    #[test]
    fn accepts_hyphenated_config_names() {
        // Real OpenWrt config names (e.g. prometheus-node-exporter-lua) may contain hyphens.
        let root = named_cfg(
            "prometheus-node-exporter-lua",
            "main",
            "prometheus-node-exporter-lua",
            IndexMap::new(),
        );
        assert!(validate_root(&root).is_ok());
    }

    #[test]
    fn rejects_invalid_list_identifiers() {
        for (config, section, ty, options, expected) in [
            (
                "dropbear",
                "dropbear",
                "bad type!",
                IndexMap::new(),
                "Invalid type",
            ),
            (
                "dropbear",
                "dropbear",
                "dropbear",
                opts(&[("listen-port", "22".into())]),
                "Invalid option",
            ),
        ] {
            assert_rejects(&anon_cfg(config, section, ty, options), expected);
        }
    }

    #[test]
    fn rejects_empty_section_type() {
        assert_rejects(
            &named_cfg("firewall", "lan", "", IndexMap::new()),
            "Invalid type",
        );
        assert_rejects(
            &anon_cfg("firewall", "zone", "", IndexMap::new()),
            "Invalid type",
        );
    }

    #[test]
    fn rejects_non_integer_numbers() {
        assert_rejects(
            &named_cfg(
                "network",
                "lan",
                "interface",
                opts(&[("mtu", Value::from(1.5))]),
            ),
            "network.lan.mtu is 1.5",
        );
        assert_rejects(
            &named_cfg(
                "network",
                "lan",
                "interface",
                opts(&[("mtu", serde_json::json!([1, 2.5]))]),
            ),
            "network.lan.mtu[1] is 2.5",
        );
        assert!(
            validate_root(&named_cfg(
                "network",
                "lan",
                "interface",
                opts(&[("mtu", Value::from(1500)), ("auto", Value::from(true))]),
            ))
            .is_ok()
        );
    }

    /// The renderer would panic on a nested element.
    #[test]
    fn rejects_nested_list_element() {
        assert_rejects(
            &named_cfg(
                "network",
                "lan",
                "interface",
                opts(&[("dns", serde_json::json!(["1.1.1.1", [2, 3]]))]),
            ),
            "network.lan.dns contains a nested value",
        );
    }

    #[test]
    fn rejects_null_value_and_empty_list() {
        assert_rejects(
            &named_cfg(
                "network",
                "lan",
                "interface",
                opts(&[("proto", Value::Null)]),
            ),
            "null value",
        );
        let root = Root {
            settings: IndexMap::from([(
                "wireless".into(),
                IndexMap::from([("wifi-iface".into(), Section::List(vec![]))]),
            )]),
            ..empty_root()
        };
        assert_rejects(&root, "Empty list section");
    }

    #[test]
    fn allows_valid_configs() {
        assert!(validate_root(&empty_root()).is_ok());
        assert!(
            validate_root(&named_cfg(
                "wireless",
                "radio0",
                "wifi-iface",
                IndexMap::new()
            ))
            .is_ok()
        );
    }

    fn with_packages(mut root: Root, packages: Vec<String>) -> Root {
        root.packages = Some(packages);
        root
    }

    fn with_local_packages(mut root: Root, paths: Vec<String>) -> Root {
        root.package_sources = Some(crate::config::models::PackageSources {
            opkg_feeds: None,
            apk_repositories: None,
            local_packages: Some(paths),
        });
        root
    }

    #[test]
    fn accepts_valid_package_specs() {
        for specs in [
            vec!["luci".to_string(), "-tcpdump".to_string()],
            vec!["kmod-nf-conntrack".to_string(), "gtk+".to_string()],
            vec!["prometheus-node-exporter-lua".to_string()],
        ] {
            assert!(
                validate_root(&with_packages(empty_root(), specs)).is_ok(),
                "valid specs accepted"
            );
        }
    }

    #[test]
    fn rejects_invalid_package_specs() {
        for bad in [
            "",            // empty spec
            "-",           // lone dash
            "a b",         // space
            "$(touch /x)", // command substitution
            "pkg;rm",      // shell metacharacter
            "../pkg",      // path traversal
            "a'b",         // quote
        ] {
            let root = with_packages(empty_root(), vec![bad.to_string()]);
            let err = validate_root(&root).unwrap_err();
            assert!(
                format!("{err}").contains("Invalid package name"),
                "'{bad}' must be rejected: {err}"
            );
        }
    }

    #[test]
    fn rejects_invalid_local_package_filenames() {
        for bad in [
            "a b.ipk",  // space
            "$(x).ipk", // payload
            "a'b",      // quote
            "a;b.ipk",  // shell metacharacter
            "",         // not a file path
        ] {
            let root = with_local_packages(empty_root(), vec![bad.to_string()]);
            let err = validate_root(&root).unwrap_err();
            assert!(
                format!("{err}").contains("Invalid local package file name")
                    || format!("{err}").contains("must be a file path"),
                "'{bad}' must be rejected: {err}"
            );
        }
    }

    #[test]
    fn accepts_valid_local_package_filenames() {
        for ok in [
            "./packages/luci-app-nlbwmon_0.3-1_all.ipk",
            "build/test_1.0_all.apk",
        ] {
            assert!(
                validate_root(&with_local_packages(empty_root(), vec![ok.to_string()])).is_ok(),
                "'{ok}' should be accepted"
            );
        }
    }

    fn with_ssh_keys(mut root: Root, keys: Vec<String>) -> Root {
        root.ssh_keys = keys;
        root
    }

    fn with_checksum_file(mut root: Root, path: &str, checksum: Option<&str>) -> Root {
        root.files = Some(vec![crate::config::models::File {
            path: path.into(),
            content: crate::config::models::FileContent::Text(String::new()),
            executable: false,
            checksum: checksum.map(|s| s.to_string()),
            source: None,
            mode: None,
            secret_bearing: false,
            replace_dir: false,
        }]);
        root
    }

    #[test]
    fn accepts_valid_ssh_keys() {
        for ok in [
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample user@host",
            "ssh-rsa AAAAB3NzaC1yc2E... user@host",
            "restrict,command=\"true\" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample",
            "ecdsa-sha2-nistp256 AAAA...",
        ] {
            assert!(
                validate_root(&with_ssh_keys(empty_root(), vec![ok.to_string()])).is_ok(),
                "'{ok}' should be accepted"
            );
        }
    }

    #[test]
    fn rejects_invalid_ssh_keys() {
        for bad in [
            "",
            "ssh-ed25519",
            "ssh-ed25519 AAAA; rm -rf /",
            "ssh-ed25519 AAAA$(id)",
            "ssh-ed25519 AAAA`id`",
            "ssh-ed25519 AAAA\nsecond",
        ] {
            let root = with_ssh_keys(empty_root(), vec![bad.to_string()]);
            let err = validate_root(&root).unwrap_err();
            assert!(
                format!("{err}").contains("authorized_keys"),
                "'{bad}' must be rejected: {err}"
            );
        }
    }

    #[test]
    fn accepts_valid_checksum() {
        let sum = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        assert!(validate_root(&with_checksum_file(empty_root(), "/etc/x", Some(sum))).is_ok());
    }

    #[test]
    fn rejects_invalid_checksum() {
        for bad in [
            "abc",
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824Z",
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b98240",
        ] {
            let root = with_checksum_file(empty_root(), "/etc/x", Some(bad));
            let err = validate_root(&root).unwrap_err();
            assert!(
                format!("{err}").contains("checksum"),
                "'{bad}' must be rejected: {err}"
            );
        }
    }

    #[test]
    fn allows_empty_file_content() {
        use crate::config::models::FileContent;

        let ok = Root {
            files: Some(vec![crate::config::models::File {
                path: "/etc/flag".into(),
                content: FileContent::Text(String::new()),
                executable: false,
                checksum: None,
                source: None,
                mode: None,
                secret_bearing: false,
                replace_dir: false,
            }]),
            ..empty_root()
        };
        assert!(validate_root(&ok).is_ok(), "empty file content is allowed");

        let rel = Root {
            files: Some(vec![crate::config::models::File {
                path: "etc/flag".into(),
                content: FileContent::Text("x".into()),
                executable: false,
                checksum: None,
                source: None,
                mode: None,
                secret_bearing: false,
                replace_dir: false,
            }]),
            ..empty_root()
        };
        assert_rejects(&rel, "must be absolute");

        let dotdot = Root {
            files: Some(vec![crate::config::models::File {
                path: "/etc/../flag".into(),
                content: FileContent::Text("x".into()),
                executable: false,
                checksum: None,
                source: None,
                mode: None,
                secret_bearing: false,
                replace_dir: false,
            }]),
            ..empty_root()
        };
        assert_rejects(&dotdot, "must not contain '..'");
    }

    #[test]
    fn validates_raw_uci() {
        // Not a `uci` command at all.
        let root = Root {
            raw_uci: Some(vec!["rm -rf /".into()]),
            ..empty_root()
        };
        assert_rejects(&root, "must be a 'uci' command");

        // Legitimate single uci command.
        let root = Root {
            raw_uci: Some(vec!["uci rename network.lan=lan2".into()]),
            ..empty_root()
        };
        assert!(validate_root(&root).is_ok());
    }

    #[test]
    fn rejects_raw_uci_shell_injection() {
        for bad in [
            "uci show system; rm -rf /",    // command chaining
            "uci set x=y $(id)",            // command substitution
            "uci set x=`id`",               // backtick substitution
            "uci show system\nuci set x=y", // newline / multi-line
            "uci set x=y &",                // background
            "uci set x=y | cat",            // pipe
            "uci set x=y > /etc/passwd",    // redirection
        ] {
            let root = Root {
                raw_uci: Some(vec![bad.to_string()]),
                ..empty_root()
            };
            assert_rejects(&root, "shell metacharacter");
        }

        let root = Root {
            raw_uci: Some(vec!["uci set network.lan.proto='static'".into()]),
            ..empty_root()
        };
        assert!(validate_root(&root).is_ok());
    }
}
