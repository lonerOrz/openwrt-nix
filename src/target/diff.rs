use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::compile::pipeline::compile_config;
use crate::config::models::{PkgBackend, Section};
use crate::config::package::PackageAction;
use crate::config::uci_key::{
    anonymous_option_key, anonymous_section_key, named_option_key, named_section_key,
};
use crate::target::capabilities::{discover_package_manager, resolve_backend};
use crate::target::deploy::SshExec;
use crate::utils::error::ConfigError;

pub(crate) const SERVICE_SEPARATOR: &str = "===NUCI_SERVICES===";
pub(crate) const STATE_SEPARATOR: &str = "===NUCI_STATE===";

// OpenWrt/procd has no inverse mapping from config to owning service, so the
// `config_load` grep heuristic is the only available fallback.
pub(crate) fn build_discovery_command(managed: &[&str]) -> String {
    format!(
        "for c in {configs}; do uci -q show \"$c\" 2>/dev/null; done; \
         echo '{sep}'; \
         for c in {configs}; do \
             if [ -x /etc/init.d/\"$c\" ]; then \
                 echo \"$c:/etc/init.d/$c reload\"; \
             elif [ \"$c\" = wireless ]; then \
                 if [ -x /sbin/wifi ]; then echo \"wireless:/sbin/wifi reload\"; \
                 elif [ -x /etc/init.d/network ]; then echo \"wireless:/etc/init.d/network restart\"; \
                 else echo \"wireless:none\"; fi; \
             else \
                 m=$(grep -lE \"config_load .?$c.?\" /etc/init.d/* 2>/dev/null | head -n 1); \
                 if [ -n \"$m\" ]; then echo \"$c:$m reload\"; \
                 else echo \"$c:none\"; fi; \
             fi; \
         done",
        configs = managed.join(" "),
        sep = SERVICE_SEPARATOR,
    )
}

pub(crate) fn build_state_command(
    packages: &[String],
    backend: PkgBackend,
) -> Result<String, ConfigError> {
    let quoted_probed: Vec<String> = packages
        .iter()
        .map(|p| PackageAction::parse(p).map(|a| a.quoted_name()))
        .collect::<Result<_, _>>()?;

    let mut cmd = String::new();
    if !quoted_probed.is_empty() {
        match backend {
            PkgBackend::Opkg => {
                cmd.push_str("for p in ");
                cmd.push_str(&quoted_probed.join(" "));
                cmd.push_str("; do opkg status \"$p\" 2>/dev/null | grep -q 'Status:.*installed' && echo \"$p:yes\" || echo \"$p:no\"; done; ");
            }
            PkgBackend::Apk => {
                cmd.push_str("for p in ");
                cmd.push_str(&quoted_probed.join(" "));
                cmd.push_str("; do apk info -e \"$p\" >/dev/null 2>&1 && echo \"$p:yes\" || echo \"$p:no\"; done; ");
            }
        }
    }
    cmd.push_str(&format!(
        "echo '{sep}'; cat /etc/dropbear/authorized_keys 2>/dev/null; \
         echo '{sep}'; grep '^root:' /etc/shadow 2>/dev/null | cut -d: -f2",
        sep = STATE_SEPARATOR
    ));
    Ok(cmd)
}

pub(crate) fn parse_package_state(output: &str) -> BTreeMap<String, bool> {
    let mut map = BTreeMap::new();
    for line in output.lines() {
        if let Some((pkg, st)) = line.trim().split_once(':')
            && (st == "yes" || st == "no")
        {
            map.insert(pkg.to_string(), st == "yes");
        }
    }
    map
}

pub(crate) fn parse_services(output: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in output.lines() {
        let line = line.trim();
        if let Some((config, cmd)) = line.split_once(':')
            && cmd != "none"
            && !config.is_empty()
        {
            map.insert(config.to_string(), cmd.to_string());
        }
    }
    map
}

pub(crate) fn extract_desired_map(
    configs: &indexmap::IndexMap<String, indexmap::IndexMap<String, Section>>,
) -> BTreeMap<String, String> {
    use crate::config::uci_layout::SectionIndex;

    let mut map = BTreeMap::new();

    for (config_name, sections) in configs {
        // Same shared index as the generator, so remote keys stay aligned.
        let mut index = SectionIndex::new();
        for (section_name, section) in sections {
            match section {
                Section::Named(section) => {
                    map.insert(
                        named_section_key(config_name, section_name),
                        section.section_type.clone(),
                    );
                    index.place_named(&section.section_type);
                    for (opt, val) in &section.options {
                        if let Some(s) = val_str(val) {
                            map.insert(named_option_key(config_name, section_name, opt), s);
                        }
                    }
                }
                Section::List(arr) => {
                    for item in arr.iter() {
                        let ty = item.section_type.as_str();
                        let idx = index.place_anonymous(ty);
                        map.insert(anonymous_section_key(config_name, ty, idx), ty.to_string());
                        for (opt, val) in &item.options {
                            if let Some(s) = val_str(val) {
                                map.insert(anonymous_option_key(config_name, ty, idx, opt), s);
                            }
                        }
                    }
                }
            }
        }
    }
    map
}

// \u{1f} (Unit Separator) cannot occur in a UCI value, so it delimits list
// elements without escaping.
const LIST_SEP: &str = "\u{1f}";

fn val_str(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(if *b { "1" } else { "0" }.to_string()),
        serde_json::Value::Array(arr) => {
            let items: Vec<String> = arr.iter().filter_map(val_str).collect();
            if items.is_empty() {
                None
            } else {
                Some(items.join(LIST_SEP))
            }
        }
        _ => None,
    }
}

fn split_uci_quoted(v: &str) -> Option<Vec<String>> {
    let trimmed = v.trim();
    if !trimmed.starts_with('\'') || trimmed.len() < 2 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut items = Vec::new();
    let mut i = 1;
    loop {
        let mut cur = String::new();
        while i < bytes.len() {
            if bytes[i..].starts_with(b"'\\''") {
                cur.push('\'');
                i += 4;
                continue;
            }
            if bytes[i] == b'\'' {
                i += 1;
                break;
            }
            cur.push(bytes[i] as char);
            i += 1;
        }
        items.push(cur);
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'\'' {
            i += 1;
            continue;
        }
        break;
    }
    Some(items)
}

fn show_val(s: &str) -> String {
    s.replace(LIST_SEP, ", ")
}

fn sanitize_uci_value(v: &str) -> String {
    let trimmed = v.trim();
    match split_uci_quoted(trimmed) {
        Some(items) => items.join(LIST_SEP),
        None => trimmed.to_string(),
    }
}

pub(crate) fn parse_uci_show(output: &str) -> BTreeMap<String, String> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (k, v) = line.split_once('=')?;
            Some((k.trim().to_string(), sanitize_uci_value(v)))
        })
        .collect()
}

pub fn run(
    json_path: &Path,
    target: &str,
    config: &crate::target::deploy::DeployConfig,
    secrets_dir: Option<&Path>,
    ssh: &dyn SshExec,
) -> Result<(), ConfigError> {
    let compiled = compile_config(json_path, secrets_dir, config.no_sops, None)?;
    let desired = extract_desired_map(&compiled.resolved_root.settings);

    let managed: Vec<&str> = compiled
        .resolved_root
        .settings
        .keys()
        .map(|k| k.as_str())
        .collect();

    if managed.is_empty() {
        println!("No settings defined in config.");
        return Ok(());
    }

    let uci_cmd = build_discovery_command(&managed);
    eprintln!("Fetching current configuration & services from {target} (read-only)...");
    let remote_output = ssh.exec(target, &uci_cmd, None, config)?;
    if config.verbose {
        eprintln!("-- remote uci output --");
        eprintln!("{remote_output}");
    }

    let mut parts = remote_output.splitn(2, SERVICE_SEPARATOR);
    let uci_output = parts.next().unwrap_or("");
    let services_output = parts.next().unwrap_or("");

    let remote = parse_uci_show(uci_output);
    let service_map = parse_services(services_output);

    // The target's package manager wins; probe only when packages are declared,
    // since the declared field suffices otherwise.
    let declared_pm = &compiled.resolved_root.package_manager;
    let has_packages = compiled.resolved_root.packages.is_some()
        || compiled.resolved_root.package_sources.is_some();
    let backend = if has_packages {
        let discovered = discover_package_manager(ssh, target, config)?;
        match resolve_backend(declared_pm, discovered) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("Warning: {e}");
                discovered
            }
        }
    } else {
        PkgBackend::try_from(declared_pm.as_str())?
    };
    let packages = compiled.resolved_root.packages.clone().unwrap_or_default();
    let state_cmd = build_state_command(&packages, backend)?;
    let state_output = ssh.exec(target, &state_cmd, None, config)?;
    if config.verbose {
        eprintln!("-- remote state output --");
        eprintln!("{state_output}");
    }
    let state_blocks: Vec<&str> = state_output.split(STATE_SEPARATOR).collect();
    let pkg_state = parse_package_state(state_blocks.first().copied().unwrap_or(""));
    let remote_keys = state_blocks
        .get(1)
        .map(|s| {
            s.lines()
                .filter(|l| !l.trim().is_empty())
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    let remote_shadow = state_blocks
        .get(2)
        .and_then(|s| s.lines().next())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    let all_keys: BTreeSet<&String> = remote.keys().chain(desired.keys()).collect();

    let (mut adds, mut dels, mut mods, mut same) = (0u32, 0u32, 0u32, 0u32);
    let mut affected = BTreeSet::new();

    println!("\n\x1b[1;36m=== Configuration Diff ({target}) ===\x1b[0m\n");

    for key in all_keys {
        match (remote.get(key), desired.get(key)) {
            (None, Some(d)) => {
                println!("\x1b[32m+ {key}={}\x1b[0m", show_val(d));
                adds += 1;
                if let Some(cfg) = key.split('.').next() {
                    affected.insert(cfg.to_string());
                }
            }
            (Some(r), None) => {
                println!("\x1b[31m- {key}={}\x1b[0m", show_val(r));
                dels += 1;
                if let Some(cfg) = key.split('.').next() {
                    affected.insert(cfg.to_string());
                }
            }
            (Some(r), Some(d)) if r != d => {
                println!("\x1b[31m- {key}={}\x1b[0m", show_val(r));
                println!("\x1b[32m+ {key}={}\x1b[0m", show_val(d));
                mods += 1;
                if let Some(cfg) = key.split('.').next() {
                    affected.insert(cfg.to_string());
                }
            }
            _ => same += 1,
        }
    }

    println!(
        "\n\x1b[1mSummary:\x1b[0m \x1b[32m{adds} to add\x1b[0m, \x1b[31m{dels} to remove\x1b[0m, \x1b[33m{mods} to change\x1b[0m, {same} unchanged."
    );

    if !affected.is_empty() {
        println!("\n\x1b[1;33mAffected services (auto-discovered):\x1b[0m");
        for cfg in &affected {
            match service_map.get(cfg) {
                Some(cmd) => println!("  {cfg} \u{2192} {cmd}"),
                None => println!("  {cfg} \u{2192} /etc/init.d/{cfg} reload"),
            }
        }
    }

    if let Some(packages) = &compiled.resolved_root.packages
        && !packages.is_empty()
    {
        println!("\n\x1b[1;35m[Packages]\x1b[0m");
        for spec in packages {
            let action = PackageAction::parse(spec)?;
            let name = action.name();
            let is_installed = pkg_state.get(name).copied().unwrap_or(false);

            match (action.is_remove(), is_installed) {
                (true, true) => println!("  \x1b[31m- {name}  (To Remove)\x1b[0m"),
                (true, false) => println!("  \x1b[90m{name}  (Already Absent)\x1b[0m"),
                (false, true) => println!("  \x1b[90m{spec}  (Installed)\x1b[0m"),
                (false, false) => println!("  \x1b[32m+ {spec}  (To Install)\x1b[0m"),
            }
        }
    }

    let ssh_keys = &compiled.resolved_root.ssh_keys;
    if !ssh_keys.is_empty() {
        let desired_keys: BTreeSet<String> = ssh_keys
            .iter()
            .map(|k| {
                k.split_whitespace()
                    .take(2)
                    .collect::<Vec<&str>>()
                    .join(" ")
            })
            .collect();
        let missing: Vec<&String> = desired_keys
            .iter()
            .filter(|k| !remote_keys.contains(k.as_str()))
            .collect();
        println!("\n\x1b[1;35m[SSH Keys] ({} desired)\x1b[0m", ssh_keys.len());
        if missing.is_empty() {
            println!(
                "  \x1b[90mAll {} key(s) already synced\x1b[0m",
                ssh_keys.len()
            );
        } else {
            println!(
                "  \x1b[32m+ {}/{} key(s) to deploy\x1b[0m",
                missing.len(),
                ssh_keys.len()
            );
        }
    }

    if compiled.secrets.contains_key("root_password") {
        println!("\n\x1b[1;35m[Root Password]\x1b[0m");
        if remote_shadow.is_empty() {
            println!("  \x1b[32mWill be set (target has no root password)\x1b[0m");
        } else {
            println!("  \x1b[90mManaged (target root password already set)\x1b[0m");
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]

    fn extract_desired_map_indexes_anonymous_sections_per_type() {
        use crate::config::models::{Section, SectionData};
        use indexmap::IndexMap;
        use serde_json::Value;
        // Per-type indexing yields @rule[0], @redirect[0], @rule[1]; a global
        // enumerate() would produce @rule[2] and misalign with `uci show`.
        let mut sections = IndexMap::new();
        sections.insert(
            "firewall".into(),
            Section::List(vec![
                SectionData {
                    section_type: "rule".into(),
                    options: IndexMap::from([("target".into(), Value::String("ACCEPT".into()))]),
                },
                SectionData {
                    section_type: "redirect".into(),
                    options: IndexMap::from([("dest".into(), Value::String("lan".into()))]),
                },
                SectionData {
                    section_type: "rule".into(),
                    options: IndexMap::from([("target".into(), Value::String("DROP".into()))]),
                },
            ]),
        );
        let mut configs = IndexMap::new();
        configs.insert("firewall".into(), sections);

        let map = extract_desired_map(&configs);
        assert!(map.contains_key("firewall.@rule[0]"));
        assert!(map.contains_key("firewall.@redirect[0]"));
        assert!(map.contains_key("firewall.@rule[1]"));
        assert!(!map.contains_key("firewall.@rule[2]"));
        assert_eq!(
            map.get("firewall.@rule[0].target"),
            Some(&"ACCEPT".to_string())
        );
        assert_eq!(
            map.get("firewall.@rule[1].target"),
            Some(&"DROP".to_string())
        );
        assert_eq!(
            map.get("firewall.@redirect[0].dest"),
            Some(&"lan".to_string())
        );
    }

    #[test]
    fn extract_desired_map_named_section_shifts_anonymous_index() {
        use crate::config::models::{Section, SectionData};
        use indexmap::IndexMap;
        use serde_json::Value;
        let mut sections = IndexMap::new();
        sections.insert(
            "docker".into(),
            Section::Named(SectionData {
                section_type: "zone".into(),
                options: IndexMap::from([("name".into(), Value::String("docker".into()))]),
            }),
        );
        sections.insert(
            "zone".into(),
            Section::List(vec![SectionData {
                section_type: "zone".into(),
                options: IndexMap::from([("name".into(), Value::String("lan".into()))]),
            }]),
        );
        let mut configs = IndexMap::new();
        configs.insert("firewall".into(), sections);

        let map = extract_desired_map(&configs);
        assert_eq!(map.get("firewall.docker"), Some(&"zone".to_string()));
        assert_eq!(map.get("firewall.docker.name"), Some(&"docker".to_string()));
        assert_eq!(map.get("firewall.@zone[1].name"), Some(&"lan".to_string()));
        assert!(!map.contains_key("firewall.@zone[0]"));
    }

    #[test]
    fn parse_uci_show_strips_quotes() {
        let input =
            "network.lan=interface\nnetwork.lan.proto='static'\nnetwork.lan.ipaddr='192.168.1.1'\n";
        let map = parse_uci_show(input);
        assert_eq!(map.get("network.lan.proto"), Some(&"static".to_string()));
        assert_eq!(
            map.get("network.lan.ipaddr"),
            Some(&"192.168.1.1".to_string())
        );
    }

    #[test]
    fn sanitize_escaped_single_quote() {
        assert_eq!(sanitize_uci_value("'admin'\\''s WiFi'"), "admin's WiFi");
    }

    #[test]
    fn sanitize_array() {
        assert_eq!(sanitize_uci_value("'a' 'b' 'c'"), "a\u{1f}b\u{1f}c");
    }

    #[test]
    fn sanitize_list_preserves_internal_spaces() {
        assert_eq!(sanitize_uci_value("'my city' 'c'"), "my city\u{1f}c");
        assert_eq!(sanitize_uci_value("'my city'"), "my city");
        assert_ne!(
            sanitize_uci_value("'my city' 'c'"),
            sanitize_uci_value("'my city c'")
        );
    }

    #[test]
    fn sanitize_list_escaped_quote() {
        assert_eq!(
            sanitize_uci_value("'admin'\\''s net' 'other'"),
            "admin's net\u{1f}other"
        );
    }

    #[test]
    fn sanitize_plain_string() {
        assert_eq!(sanitize_uci_value("'hello'"), "hello");
    }

    #[test]
    fn sanitize_no_quotes() {
        assert_eq!(sanitize_uci_value("interface"), "interface");
    }

    #[test]
    fn val_str_array_matches_parse() {
        let desired = val_str(&serde_json::Value::Array(vec![
            "my city".into(),
            "c".into(),
        ]));
        assert_eq!(desired, Some("my city\u{1f}c".into()));
        assert_eq!(sanitize_uci_value("'my city' 'c'"), desired.unwrap());
    }

    #[test]
    fn show_val_renders_list_for_humans() {
        assert_eq!(show_val("a\u{1f}b\u{1f}c"), "a, b, c");
        assert_eq!(show_val("my city\u{1f}c"), "my city, c");
        assert_eq!(show_val("static"), "static");
    }

    #[test]
    fn val_str_types() {
        assert_eq!(
            val_str(&serde_json::Value::String("hello".into())),
            Some("hello".into())
        );
        assert_eq!(val_str(&serde_json::Value::Bool(true)), Some("1".into()));
        assert_eq!(
            val_str(&serde_json::json!([1, "two", true])),
            Some("1\u{1f}two\u{1f}1".into())
        );
    }

    #[test]
    fn parse_services_direct_initd() {
        let input = "network:/etc/init.d/network reload\ndropbear:/etc/init.d/dropbear reload\n";
        let map = parse_services(input);
        assert_eq!(
            map.get("network"),
            Some(&"/etc/init.d/network reload".to_string())
        );
        assert_eq!(
            map.get("dropbear"),
            Some(&"/etc/init.d/dropbear reload".to_string())
        );
    }

    #[test]
    fn parse_services_none_excluded() {
        let input = "wireless:none\nfirewall:/etc/init.d/firewall reload\n";
        let map = parse_services(input);
        assert!(!map.contains_key("wireless"));
        assert!(map.contains_key("firewall"));
    }

    #[test]
    fn parse_services_empty() {
        let map = parse_services("");
        assert!(map.is_empty());
    }

    #[test]
    fn build_discovery_command_contains_separator() {
        let cmd = build_discovery_command(&["network", "wireless"]);
        assert!(cmd.contains(SERVICE_SEPARATOR));
        assert!(cmd.contains("uci -q show"));
        assert!(cmd.contains("config_load"));
    }

    #[test]
    fn build_state_command_opkg_probes_packages() {
        let cmd =
            build_state_command(&["luci".into(), "tcpdump".into()], PkgBackend::Opkg).unwrap();
        assert!(cmd.contains("opkg status"));
        assert!(cmd.contains("luci"));
        assert!(cmd.contains(STATE_SEPARATOR));
        assert!(cmd.contains("authorized_keys"));
        assert!(cmd.contains("/etc/shadow"));
    }

    #[test]
    fn build_state_command_apk_probes_packages() {
        let cmd = build_state_command(&["luci".into()], PkgBackend::Apk).unwrap();
        assert!(cmd.contains("apk info -e"));
    }

    #[test]
    fn build_state_command_probes_removal_without_dash() {
        let cmd = build_state_command(&["-wpad-basic-mbedtls".into()], PkgBackend::Opkg).unwrap();
        assert!(cmd.contains("wpad-basic-mbedtls"));
        assert!(!cmd.contains("opkg status \"-wpad"));
        assert!(cmd.contains("for p in 'wpad-basic-mbedtls'"));
    }

    #[test]
    fn parse_package_state_marks_installed() {
        let out = "luci:yes\ntcpdump:no\n";
        let map = parse_package_state(out);
        assert_eq!(map.get("luci"), Some(&true));
        assert_eq!(map.get("tcpdump"), Some(&false));
    }
}
