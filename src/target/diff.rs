use std::collections::{BTreeMap, BTreeSet};
use std::io::{IsTerminal, Write};
use std::path::Path;

use crate::cmd::{self, pkg::STATE_SEPARATOR, svc::SERVICE_SEPARATOR};
use crate::compile::pipeline::compile_config;
use crate::config::models::PkgBackend;
use crate::config::package::PackageAction;
use crate::config::uci_key::anonymous_section_type;
use crate::target::capabilities::{discover_package_manager, resolve_backend};
use crate::target::deploy::{SshExec, secret_policy};
use crate::target::desired::{
    Desired, LIST_SEP, declared_list_types, desired, kept_sections, raw_uci_configs,
};
use crate::utils::error::NuciError;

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

/// Whether `rawUci` deletes `key` or a section containing it.
fn removed_under(key: &str, removed: &BTreeSet<String>) -> bool {
    let mut prefix = key;
    loop {
        if removed.contains(prefix) {
            return true;
        }
        match prefix.rsplit_once('.') {
            Some((parent, _)) => prefix = parent,
            None => return false,
        }
    }
}

/// `config.section` for a `uci show` key, named or `@type[N]`.
fn section_root(key: &str) -> Option<String> {
    let (config, rest) = key.split_once('.')?;
    let section = rest.split('.').next()?;
    Some(format!("{config}.{section}"))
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

/// The dump holds the target's current values, including a rotated secret's old
/// plaintext.
fn print_remote_block(
    config: &crate::target::deploy::DeployConfig,
    banner: &str,
    output: &str,
    err: &mut dyn Write,
) {
    if config.show_secrets {
        let _ = writeln!(err, "{banner} --");
        let _ = writeln!(err, "{output}");
    } else {
        let _ = writeln!(
            err,
            "{banner}: {} line(s), hidden (--show-secrets to print) --",
            output.lines().count()
        );
    }
}

struct Style {
    on: bool,
}

impl Style {
    fn paint(&self, code: &str, text: impl std::fmt::Display) -> String {
        if self.on {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }
}

pub fn run(
    json_path: &Path,
    target: &str,
    config: &crate::target::deploy::DeployConfig,
    secrets_dir: Option<&Path>,
    ssh: &dyn SshExec,
) -> Result<(), NuciError> {
    let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    run_with(
        json_path,
        target,
        config,
        secrets_dir,
        ssh,
        &mut out,
        &mut err,
        color,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "the writer seam keeps `run`'s output injection explicit"
)]
pub(crate) fn run_with(
    json_path: &Path,
    target: &str,
    config: &crate::target::deploy::DeployConfig,
    secrets_dir: Option<&Path>,
    ssh: &dyn SshExec,
    out: &mut dyn Write,
    err: &mut dyn Write,
    color: bool,
) -> Result<(), NuciError> {
    let style = Style { on: color };
    let compiled = compile_config(
        json_path,
        secrets_dir,
        secret_policy(config.no_sops, config.require_resolved),
        None,
    )?;
    let raw_uci = compiled
        .resolved_root
        .raw_uci
        .as_deref()
        .unwrap_or_default();

    let wiped = declared_list_types(&compiled.resolved_root.settings);

    let mut configs: BTreeSet<String> = compiled.resolved_root.settings.keys().cloned().collect();
    configs.extend(raw_uci_configs(raw_uci));
    let remove_targets: BTreeSet<String> = compiled
        .resolved_root
        .remove
        .iter()
        .flatten()
        .cloned()
        .collect();
    configs.extend(
        remove_targets
            .iter()
            .filter_map(|entry| entry.split_once('.').map(|(config, _)| config.to_string())),
    );
    let managed: Vec<&str> = configs.iter().map(String::as_str).collect();

    if managed.is_empty() {
        let _ = writeln!(out, "No settings defined in config.");
        return Ok(());
    }

    let uci_cmd = cmd::svc::discovery(&managed);
    let _ = writeln!(
        err,
        "Fetching current configuration & services from {target} (read-only)..."
    );
    let remote_output = ssh.exec(target, &uci_cmd, None, config)?;
    if config.verbose {
        print_remote_block(config, "-- remote uci output", &remote_output, err);
    }

    let mut parts = remote_output.splitn(2, SERVICE_SEPARATOR);
    let uci_output = parts.next().unwrap_or("");
    let services_output = parts.next().unwrap_or("");

    let remote = parse_uci_show(uci_output);
    let kept = kept_sections(
        &compiled.resolved_root.settings,
        compiled.resolved_root.remove.as_deref().unwrap_or_default(),
        uci_output,
    );
    // Comparison must use plaintext: a rotated secret changes the value, and a
    // masked comparison would report every secret as unchanged.
    let Desired {
        map: desired_map,
        removed,
    } = desired(&compiled.resolved_root.settings, raw_uci, &kept);
    let masked_desired: BTreeMap<String, String> = desired_map
        .iter()
        .map(|(key, value)| (key.clone(), compiled.secrets.redact(value)))
        .collect();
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
                let _ = writeln!(err, "nuci: warn: {e}");
                discovered
            }
        }
    } else {
        PkgBackend::try_from(declared_pm.as_str())?
    };
    let packages = compiled.resolved_root.packages.clone().unwrap_or_default();
    let state_cmd = cmd::pkg::state(&packages, backend)?;
    let state_output = ssh.exec(target, &state_cmd, None, config)?;
    if config.verbose {
        print_remote_block(config, "-- remote state output", &state_output, err);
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

    let all_keys: BTreeSet<&String> = remote.keys().chain(desired_map.keys()).collect();
    // A changed masked value marks the key secret-bearing; a plain value that
    // contains a secret substring is over-masked, which errs safe.
    let secret_bearing: BTreeSet<&str> = desired_map
        .iter()
        .filter(|(key, value)| masked_desired.get(*key) != Some(*value))
        .map(|(key, _)| key.as_str())
        .collect();

    let (mut adds, mut dels, mut mods, mut same) = (0u32, 0u32, 0u32, 0u32);
    let mut ignored = 0u32;
    let mut affected = BTreeSet::new();

    let _ = writeln!(
        out,
        "\n{}\n",
        style.paint("1;36", format!("=== Configuration Diff ({target}) ==="))
    );
    if !config.show_secrets && !secret_bearing.is_empty() {
        let _ = writeln!(
            out,
            "{}",
            style.paint(
                "90",
                "Secret values are masked as <secret:name>; pass --show-secrets to print plaintext."
            )
        );
    }

    // Deploy replaces a declared list wholesale and deletes only what `remove`
    // names or a raw line deletes; anything else on the target survives.
    let deletes = |key: &str| -> bool {
        removed_under(key, &removed)
            || section_root(key).is_some_and(|root| remove_targets.contains(&root))
            || anonymous_section_type(key)
                .is_some_and(|(config, ty)| wiped.contains(&format!("{config}.@{ty}")))
    };

    for key in all_keys {
        if !desired_map.contains_key(key) && !deletes(key) {
            ignored += 1;
            continue;
        }
        let carries_secret = secret_bearing.contains(key.as_str());
        match (remote.get(key), desired_map.get(key)) {
            (None, Some(d)) => {
                let shown = if config.show_secrets {
                    d.as_str()
                } else {
                    // Identically-shaped roots, so the key is always present; never print `d`.
                    masked_desired
                        .get(key)
                        .map_or("(value hidden)", |s| s.as_str())
                };
                let _ = writeln!(
                    out,
                    "{}",
                    style.paint("32", format!("+ {key}={}", show_val(shown)))
                );
                adds += 1;
                if let Some(cfg) = key.split('.').next() {
                    affected.insert(cfg.to_string());
                }
            }
            (Some(r), None) => {
                let _ = writeln!(
                    out,
                    "{}",
                    style.paint("31", format!("- {key}={}", show_val(r)))
                );
                dels += 1;
                if let Some(cfg) = key.split('.').next() {
                    affected.insert(cfg.to_string());
                }
            }
            (Some(r), Some(d)) if r != d => {
                // A hidden rotated secret is still a change.
                mods += 1;
                if let Some(cfg) = key.split('.').next() {
                    affected.insert(cfg.to_string());
                }
                if carries_secret && !config.show_secrets {
                    // A rotated secret's old value is no longer in the map.
                    let masked = masked_desired
                        .get(key)
                        .map_or("(value hidden)", |s| s.as_str());
                    let _ = writeln!(
                        out,
                        "{}",
                        style.paint(
                            "33",
                            format!(
                                "~ {key}={} (changed; previous value hidden)",
                                show_val(masked)
                            )
                        )
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "{}",
                        style.paint("31", format!("- {key}={}", show_val(r)))
                    );
                    let _ = writeln!(
                        out,
                        "{}",
                        style.paint("32", format!("+ {key}={}", show_val(d)))
                    );
                }
            }
            _ => same += 1,
        }
    }

    let _ = writeln!(
        out,
        "\n{} {}, {}, {}, {same} unchanged.",
        style.paint("1", "Summary:"),
        style.paint("32", format!("{adds} to add")),
        style.paint("31", format!("{dels} to remove")),
        style.paint("33", format!("{mods} to change")),
    );
    if ignored > 0 {
        let _ = writeln!(
            out,
            "{}",
            style.paint(
                "90",
                format!("{ignored} key(s) deploy leaves untouched were ignored.")
            )
        );
    }

    if !affected.is_empty() {
        let _ = writeln!(
            out,
            "\n{}",
            style.paint("1;33", "Affected services (auto-discovered):")
        );
        for cfg in &affected {
            match service_map.get(cfg) {
                Some(cmd) => {
                    let _ = writeln!(out, "  {cfg} \u{2192} {cmd}");
                }
                None => {
                    let _ = writeln!(out, "  {cfg} \u{2192} /etc/init.d/{cfg} reload");
                }
            }
        }
    }

    // Secret interpolation never touches `packages`, so this section needs no masking.
    if let Some(packages) = &compiled.resolved_root.packages
        && !packages.is_empty()
    {
        let _ = writeln!(out, "\n{}", style.paint("1;35", "[Packages]"));
        for spec in packages {
            let action = PackageAction::parse(spec)?;
            let name = action.name();
            let is_installed = pkg_state.get(name).copied().unwrap_or(false);

            let line = match (action.is_remove(), is_installed) {
                (true, true) => style.paint("31", format!("  - {name}  (To Remove)")),
                (true, false) => style.paint("90", format!("  {name}  (Already Absent)")),
                (false, true) => style.paint("90", format!("  {spec}  (Installed)")),
                (false, false) => style.paint("32", format!("  + {spec}  (To Install)")),
            };
            let _ = writeln!(out, "{line}");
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
        let _ = writeln!(
            out,
            "\n{}",
            style.paint("1;35", format!("[SSH Keys] ({} desired)", ssh_keys.len()))
        );
        if missing.is_empty() {
            let _ = writeln!(
                out,
                "  {}",
                style.paint(
                    "90",
                    format!("All {} key(s) already synced", ssh_keys.len())
                )
            );
        } else {
            let _ = writeln!(
                out,
                "  {}",
                style.paint(
                    "32",
                    format!("+ {}/{} key(s) to deploy", missing.len(), ssh_keys.len())
                )
            );
        }
    }

    if compiled.secrets.contains_key("root_password") {
        let _ = writeln!(out, "\n{}", style.paint("1;35", "[Root Password]"));
        if remote_shadow.is_empty() {
            let _ = writeln!(
                out,
                "  {}",
                style.paint("32", "Will be set (target has no root password)")
            );
        } else {
            let _ = writeln!(
                out,
                "  {}",
                style.paint("90", "Managed (target root password already set)")
            );
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target::deploy::DeployConfig;
    use crate::target::desired::{KeptSections, val_str};

    struct DiffSsh {
        uci_show: String,
    }

    impl SshExec for DiffSsh {
        fn exec(
            &self,
            _target: &str,
            cmd: &str,
            _stdin_data: Option<&[u8]>,
            _config: &DeployConfig,
        ) -> Result<String, NuciError> {
            if cmd.contains("command -v apk") {
                return Ok("opkg\n".into());
            }
            if cmd.contains("uci -q show") {
                return Ok(format!("{}\n{}", self.uci_show, SERVICE_SEPARATOR));
            }
            Ok(String::new())
        }
    }

    fn wifi_config(key: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            format!(
                r#"{{"packageManager":"opkg","settings":{{"wireless":{{"default_radio0":{{"_type":"wifi-iface","key":"{key}"}}}}}}}}"#
            ),
        )
        .unwrap();
        dir
    }

    fn secrets_dir(wifi_pass: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("secrets.json"),
            format!(r#"{{"wifi_pass":"{wifi_pass}"}}"#),
        )
        .unwrap();
        dir
    }

    fn diff_config(show_secrets: bool, verbose: bool) -> DeployConfig {
        DeployConfig {
            port: 22,
            identity_file: None,
            force: false,
            no_sops: false,
            show_secrets,
            require_resolved: false,
            verbose,
            watchdog_timeout: 60,
        }
    }

    fn run_diff(
        config_dir: &tempfile::TempDir,
        secrets: &tempfile::TempDir,
        remote_key: &str,
        config: &DeployConfig,
    ) -> (String, String) {
        let ssh = DiffSsh {
            uci_show: format!("wireless.default_radio0.key='{remote_key}'"),
        };
        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        run_with(
            &config_dir.path().join("config.json"),
            "root@target",
            config,
            Some(secrets.path()),
            &ssh,
            &mut out,
            &mut err,
            false,
        )
        .unwrap();
        (
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn run_with_uci(config_json: &str, uci_show: &str) -> String {
        run_with_uci_color(config_json, uci_show, false)
    }

    fn run_with_uci_color(config_json: &str, uci_show: &str, color: bool) -> String {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.json"), config_json).unwrap();
        let ssh = DiffSsh {
            uci_show: uci_show.to_string(),
        };
        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        run_with(
            &dir.path().join("config.json"),
            "root@target",
            &diff_config(false, false),
            None,
            &ssh,
            &mut out,
            &mut err,
            color,
        )
        .unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn color_flag_controls_ansi_escapes() {
        let config = r#"{"packageManager":"opkg","settings":{"network":{"lan":{"_type":"interface","proto":"static"}}}}"#;
        let uci = "network.lan=interface\nnetwork.lan.proto='static'";
        assert!(run_with_uci_color(config, uci, true).contains("\x1b["));
        assert!(!run_with_uci_color(config, uci, false).contains("\x1b["));
    }

    #[test]
    fn raw_uci_secret_is_masked_in_the_report() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{"packageManager":"opkg","settings":{"wireless":{"default_radio0":{"_type":"wifi-iface","ssid":"home"}}},"rawUci":["uci set wireless.default_radio0.key='@wifi_pass@'"]}"#,
        )
        .unwrap();
        let secrets = secrets_dir("hunter2");
        let ssh = DiffSsh {
            uci_show: "wireless.default_radio0=wifi-iface\nwireless.default_radio0.ssid='home'\nwireless.default_radio0.key='old'".into(),
        };
        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        run_with(
            &dir.path().join("config.json"),
            "root@target",
            &diff_config(false, false),
            Some(secrets.path()),
            &ssh,
            &mut out,
            &mut err,
            false,
        )
        .unwrap();
        let report = format!(
            "{}{}",
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap()
        );
        assert!(
            report.contains("wireless.default_radio0.key=<secret:wifi_pass>"),
            "{report}"
        );
        assert!(!report.contains("hunter2"), "{report}");
    }

    #[test]
    fn remove_target_is_reported_without_touching_its_siblings() {
        let report = run_with_uci(
            r#"{"packageManager":"opkg","settings":{},"remove":["network.old"]}"#,
            "network.old=interface\nnetwork.old.disabled='1'\nnetwork.wan=interface",
        );
        assert!(report.contains("- network.old=interface"), "{report}");
        assert!(report.contains("- network.old.disabled=1"), "{report}");
        assert!(!report.contains("network.wan"), "{report}");
        assert!(
            report.contains("1 key(s) deploy leaves untouched were ignored"),
            "{report}"
        );
    }

    #[test]
    fn remove_target_already_gone_reports_nothing() {
        let report = run_with_uci(
            r#"{"packageManager":"opkg","settings":{},"remove":["network.old"]}"#,
            "network.wan=interface",
        );
        assert!(report.contains("0 to remove"), "{report}");
        assert!(
            report.contains("1 key(s) deploy leaves untouched were ignored"),
            "{report}"
        );
    }

    #[test]
    fn raw_uci_only_config_does_not_report_its_named_sections() {
        // Deploy never discovers a config absent from `settings`, so its sections
        // survive; only the raw line's own key is a change.
        let report = run_with_uci(
            r#"{"packageManager":"opkg","settings":{"firewall":{}},"rawUci":["uci set network.lan.proto='x'"]}"#,
            "network.lan=interface\nnetwork.lan.proto='y'",
        );
        assert!(!report.contains("- network.lan=interface"), "{report}");
        assert!(report.contains("+ network.lan.proto=x"), "{report}");
    }

    #[test]
    fn undeclared_named_section_is_not_reported() {
        let report = run_with_uci(
            r#"{"packageManager":"opkg","settings":{"network":{"lan":{"_type":"interface","proto":"static"}}}}"#,
            "network.lan=interface\nnetwork.lan.proto='static'\nnetwork.wan=interface",
        );
        assert!(!report.contains("network.wan"), "{report}");
        assert!(report.contains("2 unchanged"), "{report}");
        assert!(
            report.contains("1 key(s) deploy leaves untouched were ignored"),
            "{report}"
        );
    }

    #[test]
    fn kept_named_section_shifts_the_compared_list_index() {
        // Deploy keeps `firewall.foo` and appends the list after it.
        let config = r#"{"packageManager":"opkg","settings":{"firewall":{"zones":[{"_type":"zone","name":"lan"}]}}}"#;
        let before = run_with_uci(
            config,
            "firewall.foo=zone\nfirewall.foo.name='pkg'\nfirewall.@zone[1]=zone\nfirewall.@zone[1].name='old'",
        );
        assert!(before.contains("- firewall.@zone[1].name=old"), "{before}");
        assert!(before.contains("+ firewall.@zone[1].name=lan"), "{before}");
        assert!(!before.contains("firewall.foo"), "{before}");
        assert!(!before.contains("@zone[0]"), "{before}");

        let after = run_with_uci(
            config,
            "firewall.foo=zone\nfirewall.foo.name='pkg'\nfirewall.@zone[1]=zone\nfirewall.@zone[1].name='lan'",
        );
        assert!(
            after.contains("0 to add, 0 to remove, 0 to change"),
            "{after}"
        );
    }

    #[test]
    fn declared_list_type_reports_extra_anonymous_sections() {
        let report = run_with_uci(
            r#"{"packageManager":"opkg","settings":{"firewall":{"rule":[{"_type":"rule","target":"ACCEPT"}]}}}"#,
            "firewall.@rule[0]=rule\nfirewall.@rule[0].target='ACCEPT'\nfirewall.@rule[1]=rule",
        );
        assert!(report.contains("- firewall.@rule[1]=rule"), "{report}");
        assert!(!report.contains("- firewall.@rule[0]"), "{report}");
    }

    #[test]
    fn raw_uci_value_change_is_reported() {
        let report = run_with_uci(
            r#"{"packageManager":"opkg","settings":{"network":{"lan":{"_type":"interface","proto":"static"}}},"rawUci":["uci set network.lan.proto='pppoe'"]}"#,
            "network.lan=interface\nnetwork.lan.proto='static'",
        );
        assert!(report.contains("- network.lan.proto=static"), "{report}");
        assert!(report.contains("+ network.lan.proto=pppoe"), "{report}");
    }

    #[test]
    fn undeclared_anonymous_type_is_left_alone() {
        let report = run_with_uci(
            r#"{"packageManager":"opkg","settings":{"firewall":{}},"rawUci":["uci set firewall.@rule[0].dest='wan'"]}"#,
            "firewall.@rule[0]=rule\nfirewall.@rule[0].target='ACCEPT'",
        );
        assert!(report.contains("+ firewall.@rule[0].dest=wan"), "{report}");
        assert!(!report.contains("- firewall.@rule[0]"), "{report}");
        assert!(!report.contains("@rule[0].target"), "{report}");
        assert!(
            report.contains("2 key(s) deploy leaves untouched were ignored"),
            "{report}"
        );
    }

    #[test]
    fn protected_type_section_removed_by_raw_uci_is_reported() {
        let report = run_with_uci(
            r#"{"packageManager":"opkg","settings":{"firewall":{}},"rawUci":["uci delete firewall.@rule[0]"]}"#,
            "firewall.@rule[0]=rule\nfirewall.@rule[0].target='ACCEPT'",
        );
        assert!(report.contains("- firewall.@rule[0]=rule"), "{report}");
        assert!(
            report.contains("- firewall.@rule[0].target=ACCEPT"),
            "{report}"
        );
    }

    #[test]
    fn declared_anonymous_type_is_compared_even_when_raw_uci_references_it() {
        let report = run_with_uci(
            r#"{"packageManager":"opkg","settings":{"firewall":{"rule":[{"_type":"rule","target":"ACCEPT"}]}},"rawUci":["uci set firewall.@rule[0].target='DROP'"]}"#,
            "firewall.@rule[0]=rule\nfirewall.@rule[0].target='ACCEPT'\nfirewall.@rule[1]=rule\nfirewall.@rule[1].target='REJECT'",
        );
        assert!(
            report.contains("+ firewall.@rule[0].target=DROP"),
            "{report}"
        );
        assert!(report.contains("- firewall.@rule[1]"), "{report}");
    }

    #[test]
    fn rotated_secret_prints_neither_plaintext_and_counts_one_change() {
        let config_dir = wifi_config("@wifi_pass@");
        let secrets = secrets_dir("new-plaintext-key");
        let (out, err) = run_diff(
            &config_dir,
            &secrets,
            "old-plaintext-key",
            &diff_config(false, false),
        );
        let report = format!("{out}{err}");

        assert!(
            report.contains(
                "~ wireless.default_radio0.key=<secret:wifi_pass> (changed; previous value hidden)"
            ),
            "rotated secret must print one masked line, got:\n{report}"
        );
        assert!(
            !report.contains("old-plaintext-key"),
            "the remote (previous) plaintext must never be printed:\n{report}"
        );
        assert!(
            !report.contains("new-plaintext-key"),
            "the desired plaintext must never be printed:\n{report}"
        );
        assert!(
            out.contains("1 to change"),
            "a rotated secret must count as one modification:\n{out}"
        );
        assert!(
            out.contains("--show-secrets"),
            "the masked header must point at --show-secrets:\n{out}"
        );
    }

    #[test]
    fn show_secrets_prints_both_values() {
        let config_dir = wifi_config("@wifi_pass@");
        let secrets = secrets_dir("new-plaintext-key");
        let (out, _) = run_diff(
            &config_dir,
            &secrets,
            "old-plaintext-key",
            &diff_config(true, false),
        );

        assert!(out.contains("old-plaintext-key"), "{out}");
        assert!(out.contains("new-plaintext-key"), "{out}");
        assert!(!out.contains("<secret:wifi_pass>"), "{out}");
    }

    #[test]
    fn verbose_remote_dump_is_hidden_unless_show_secrets() {
        let config_dir = wifi_config("@wifi_pass@");
        let secrets = secrets_dir("new-plaintext-key");

        let (out, err) = run_diff(
            &config_dir,
            &secrets,
            "old-plaintext-key",
            &diff_config(false, true),
        );
        let report = format!("{out}{err}");
        assert!(
            !report.contains("old-plaintext-key") && !report.contains("new-plaintext-key"),
            "the verbose remote dump must not leak a rotated secret:\n{report}"
        );
        assert!(
            err.contains("hidden (--show-secrets to print)"),
            "the hidden dump must still be announced:\n{err}"
        );

        let (out, err) = run_diff(
            &config_dir,
            &secrets,
            "old-plaintext-key",
            &diff_config(true, true),
        );
        let report = format!("{out}{err}");
        assert!(report.contains("old-plaintext-key"), "{report}");
        assert!(report.contains("new-plaintext-key"), "{report}");
    }

    #[test]
    fn unchanged_secret_is_counted_and_printed_as_unchanged() {
        let config_dir = wifi_config("@wifi_pass@");
        let secrets = secrets_dir("same-plaintext-key");
        let (out, err) = run_diff(
            &config_dir,
            &secrets,
            "same-plaintext-key",
            &diff_config(false, false),
        );
        let report = format!("{out}{err}");

        assert!(!report.contains("same-plaintext-key"), "{report}");
        assert!(out.contains("0 to change"), "{out}");
        assert!(out.contains("1 unchanged"), "{out}");
    }

    #[test]
    fn non_secret_change_keeps_todays_output() {
        let config_dir = wifi_config("plain-key");
        let secrets = secrets_dir("unreferenced");
        let (out, _) = run_diff(
            &config_dir,
            &secrets,
            "other-key",
            &diff_config(false, false),
        );

        assert!(
            out.contains("- wireless.default_radio0.key=other-key"),
            "{out}"
        );
        assert!(
            out.contains("+ wireless.default_radio0.key=plain-key"),
            "{out}"
        );
        assert!(out.contains("1 to change"), "{out}");
    }

    #[test]
    fn no_sops_keeps_placeholder_in_comparison() {
        let config_dir = wifi_config("@wifi_pass@");
        let ssh = DiffSsh {
            uci_show: "wireless.default_radio0.key='@wifi_pass@'".into(),
        };
        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        let config = DeployConfig {
            no_sops: true,
            ..diff_config(false, false)
        };
        run_with(
            &config_dir.path().join("config.json"),
            "root@target",
            &config,
            None,
            &ssh,
            &mut out,
            &mut err,
            false,
        )
        .unwrap();

        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("0 to change"), "{out}");
        assert!(out.contains("1 unchanged"), "{out}");
    }

    #[test]

    fn desired_map_indexes_anonymous_sections_per_type() {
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

        let map = desired(&configs, &[], &KeptSections::new()).map;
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
    fn desired_map_named_section_shifts_anonymous_index() {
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

        let map = desired(&configs, &[], &KeptSections::new()).map;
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
    fn parse_package_state_marks_installed() {
        let out = "luci:yes\ntcpdump:no\n";
        let map = parse_package_state(out);
        assert_eq!(map.get("luci"), Some(&true));
        assert_eq!(map.get("tcpdump"), Some(&false));
    }
}
