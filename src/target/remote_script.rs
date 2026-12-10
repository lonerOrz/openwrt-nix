//! Renders the remote deploy script from a secret-resolved `Root`; pure, no IO.

use std::collections::BTreeMap;
use std::collections::HashSet;

use crate::compile::secrets::SecretMap;
use crate::shell::{delimiter, guard, quote};

use crate::config::models::{FileOp, Root};

fn reload_commands(
    modified: &[String],
    service_map: &BTreeMap<String, String>,
    restarts: &[String],
) -> String {
    let mut out = String::with_capacity(512);
    if modified.is_empty() {
        out.push_str("if [ -x /sbin/reload_config ]; then /sbin/reload_config; fi\n");
    } else {
        out.push_str("if [ -x /sbin/reload_config ]; then /sbin/reload_config; else\n");
        let mut seen = HashSet::new();
        for config in modified {
            let cmd = service_map
                .get(config)
                .cloned()
                .unwrap_or_else(|| format!("/etc/init.d/{config} reload"));
            if seen.insert(cmd.clone()) {
                let bin = cmd.split_whitespace().next().unwrap_or(&cmd);
                out.push_str(&format!("  {}\n", guard(&format!("[ -x {bin} ]"), &cmd)));
            }
        }
        out.push_str("fi\n");
    }

    let mut seen = HashSet::new();
    for name in restarts {
        if seen.insert(name) {
            out.push_str(&format!(
                "{}\n",
                guard(
                    &format!("[ -x /etc/init.d/{name} ]"),
                    &format!("/etc/init.d/{name} restart")
                )
            ));
        }
    }
    out
}

/// Installs `S15nuci_rollback`, restoring `/etc/config` on next boot when a
/// rollback is pending.
fn boot_rollback_hook() -> String {
    let body = "#!/bin/sh\n\
if [ \"$1\" = \"boot\" ] || [ \"$1\" = \"start\" ] || [ \"$1\" = \"\" ]; then\n\
    if [ -d /etc/.uci-rollback-backup ]; then\n\
        cp -a /etc/.uci-rollback-backup/* /etc/config/\n\
        rm -rf /etc/.uci-rollback-backup\n\
    fi\n\
    rm -f /etc/init.d/nuci_rollback /etc/rc.d/S15nuci_rollback\n\
fi\n";
    let delimiter = delimiter("BOOT_EOF", body);
    format!(
        "cp -a /etc/config /etc/.uci-rollback-backup\n\
         mkdir -p /etc/init.d /etc/rc.d\n\
         cat > /etc/init.d/nuci_rollback <<'{delimiter}'\n\
         {body}{delimiter}\n\
         ln -sf /etc/init.d/nuci_rollback /etc/rc.d/S15nuci_rollback\n"
    )
}

/// Writes `/etc/dropbear/authorized_keys`, appending the deployer key to prevent lockout.
fn render_ssh_keys(keys: &[String], deployer_key: Option<&str>) -> String {
    if keys.is_empty() {
        return String::new();
    }

    let mut joined = keys.join("\n");
    if let Some(key) = deployer_key {
        let pub_part: String = key
            .split_whitespace()
            .take(2)
            .collect::<Vec<&str>>()
            .join(" ");
        if !joined.contains(&pub_part) {
            crate::utils::log::warn("deployer key not in config; appending to prevent lockout");
            joined = format!("{joined}\n{key}");
        }
    } else {
        crate::utils::log::warn(
            "no active ssh keys in local ssh-agent; ensure root.sshKeys contains your key",
        );
    }

    let delimiter = delimiter("SSHKEYS", &joined);
    format!(
        "mkdir -p /etc/dropbear/ && umask 177 && cat > /etc/dropbear/authorized_keys <<'{delimiter}'\n{joined}\n{delimiter}\n\
         chmod 700 /etc/dropbear && chmod 600 /etc/dropbear/authorized_keys\n"
    )
}

fn render_root_password(root_password: &str) -> String {
    if root_password.is_empty() {
        return String::new();
    }
    // `chpasswd` reads `user:password` from stdin inside a quoted heredoc, so any
    // password content is literal. The `passwd` fallback passes it as `printf`
    // arguments through `shell::quote`, so a `'` cannot break out.
    let body = format!("root:{root_password}");
    let delimiter = delimiter("CHPWD", &body);
    format!(
        "if command -v chpasswd >/dev/null 2>&1; then\n\
         chpasswd <<'{delimiter}'\n{body}\n{delimiter}\n\
         else\n\
         printf '%s\\n%s\\n' {} {} | passwd root >/dev/null 2>&1\n\
         fi\n",
        quote(root_password),
        quote(root_password),
    )
}

/// Arms the detach-on-disconnect watchdog without reloading. It reverts only
/// when `/tmp/.nuci-deploy-ok` is absent, and MUST be armed before the UCI stage.
fn arm_watchdog(reload_cmds: &str, watchdog_timeout: u64) -> String {
    format!(
        "( trap '' HUP; sleep {watchdog_timeout}; \
          if [ -d /etc/.uci-rollback-backup ] && [ ! -f /tmp/.nuci-deploy-ok ]; then \
              cp -a /etc/.uci-rollback-backup/* /etc/config/; \
              {reload_cmds} \
          fi; \
          rm -rf /etc/.uci-rollback-backup /etc/init.d/nuci_rollback /etc/rc.d/S15nuci_rollback /tmp/.uci-watchdog-pid /tmp/.nuci-deploy-ok \
        ) >/dev/null 2>&1 </dev/null & \
          echo $! > /tmp/.uci-watchdog-pid\n"
    )
}

/// Reload tail, backgrounded so it cannot delay the script's exit.
fn render_success_reload(reload_cmds: &str) -> String {
    format!("( sleep 1; {reload_cmds} ) >/dev/null 2>&1 &\n")
}

/// Appends `body` with xtrace off when `verbose` is on: xtrace echoes command
/// arguments but not heredoc bodies, and the remote stderr is mirrored to the local
/// terminal, so any stage that passes a secret as an argument runs untraced.
fn push_guarded(script: &mut String, verbose: bool, body: &str) {
    if body.is_empty() {
        return;
    }
    if verbose {
        script.push_str("set +x\n");
    }
    script.push_str(body);
    if !body.ends_with('\n') {
        script.push('\n');
    }
    if verbose {
        script.push_str("set -x\n");
    }
}

pub struct RenderInput<'a> {
    pub root: &'a Root,
    pub secrets: &'a SecretMap,
    /// Resolved file writes, in deploy order.
    pub files: &'a [FileOp],
    pub uci_commands: String,
    /// Rendered before `files` and UCI so package defaults cannot overwrite them,
    /// and before the watchdog is armed so a slow install cannot trip it.
    pub package_commands: String,
    pub deployer_key: Option<String>,
    pub managed_configs: Vec<String>,
    pub service_map: BTreeMap<String, String>,
    pub watchdog_timeout: u64,
    pub verbose: bool,
}

/// `verbose` adds `set -x` and a per-stage banner, and runs every secret-carrying
/// stage between `set +x` and `set -x`.
pub fn build_remote_script(input: &RenderInput) -> String {
    let RenderInput {
        root,
        secrets,
        files,
        uci_commands,
        package_commands,
        deployer_key,
        managed_configs,
        service_map,
        watchdog_timeout,
        verbose,
    } = input;
    let mut script = String::with_capacity(4096);

    // `set -e` first, so any stage failure aborts with a non-zero exit that the
    // SSH layer reports as a deploy failure.
    script.push_str("set -e\n");
    // `ERR` records the failing line before `EXIT` fires; `-E` carries it into
    // functions. Both are ash extensions; without them the message omits the line.
    script.push_str("set -E 2>/dev/null || :\n");
    if *verbose {
        script.push_str("set -x\n");
    }
    script.push_str("_nuci_stage=start\n");
    script.push_str("_nuci_line=\n");
    script.push_str("trap '_nuci_line=$LINENO' ERR 2>/dev/null || :\n");
    // Report the stage that aborted and, when `ERR` is available, the line of
    // `/tmp/deploy.sh` that did. Subshells do not inherit this trap.
    script.push_str(
        "trap 'st=$?; if [ \"$st\" -ne 0 ]; then w=${_nuci_line:+ at line $_nuci_line}; echo \"nuci: error: stage $_nuci_stage failed (exit $st)$w\" >&2; fi' EXIT\n",
    );
    let stage = |script: &mut String, name: &str| {
        script.push_str(&format!("_nuci_stage={name}\n"));
        if *verbose {
            script.push_str(&format!("echo 'nuci: stage: {name}'\n"));
        }
    };

    stage(&mut script, "ssh-keys");
    push_guarded(
        &mut script,
        *verbose,
        &render_ssh_keys(&root.ssh_keys, deployer_key.as_deref()),
    );

    let password_key = root
        .root_password_secret
        .as_deref()
        .unwrap_or("root_password");
    if let Some(pwd) = secrets.get(password_key) {
        stage(&mut script, "root-password");
        push_guarded(&mut script, *verbose, &render_root_password(pwd));
    }

    if !package_commands.is_empty() {
        stage(&mut script, "packages");
        push_guarded(&mut script, *verbose, package_commands);
    }

    if !files.is_empty() {
        stage(&mut script, "files");
        push_guarded(
            &mut script,
            *verbose,
            &crate::target::file_transfer::render_file_block(files),
        );
    }

    stage(&mut script, "uci");
    // Backup + boot hook first, so a rollback target exists before we mutate.
    script.push_str(&boot_rollback_hook());
    // Arm the watchdog before applying: it reverts only when the "apply done"
    // sentinel is absent, so a mid-apply abort or SSH drop rolls back.
    let reload_cmds = reload_commands(
        managed_configs,
        service_map,
        root.restart_services.as_deref().unwrap_or_default(),
    );
    script.push_str(&arm_watchdog(&reload_cmds, *watchdog_timeout));
    push_guarded(&mut script, *verbose, uci_commands);
    // UCI apply completed. Mark it so the watchdog won't revert a good config.
    script.push_str("touch /tmp/.nuci-deploy-ok\n");

    stage(&mut script, "reload");
    // Only reached after every prior stage succeeded, so a failed apply never
    // reloads a broken config.
    script.push_str(&render_success_reload(&reload_cmds));

    script
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    #[test]
    fn reload_empty_configs_skips_else() {
        let out = reload_commands(&[], &BTreeMap::new(), &[]);
        assert_eq!(
            out,
            "if [ -x /sbin/reload_config ]; then /sbin/reload_config; fi\n"
        );
        assert!(!out.contains("else\nfi"));
    }

    #[test]
    fn reload_single_config() {
        let out = reload_commands(&["dropbear".into()], &BTreeMap::new(), &[]);
        assert!(out.contains("/etc/init.d/dropbear reload"));
        assert!(!out.contains("network restart"));
    }

    #[test]
    fn reload_uses_dynamic_map() {
        let mut map = BTreeMap::new();
        map.insert("dhcp".into(), "/etc/init.d/dnsmasq reload".into());
        let out = reload_commands(&["dhcp".into()], &map, &[]);
        assert!(out.contains("/etc/init.d/dnsmasq reload"));
        assert!(!out.contains("/etc/init.d/dhcp reload"));
    }

    #[test]
    fn reload_dedup_by_command() {
        let mut map = BTreeMap::new();
        map.insert("network".into(), "/etc/init.d/network restart".into());
        map.insert("wireless".into(), "/etc/init.d/network restart".into());
        let out = reload_commands(&["network".into(), "wireless".into()], &map, &[]);
        assert_eq!(out.matches("network restart").count(), 1);
    }

    #[test]
    fn reload_fallback_to_generic_initd() {
        let out = reload_commands(&["custom-svc".into()], &BTreeMap::new(), &[]);
        assert!(out.contains("/etc/init.d/custom-svc reload"));
    }

    #[test]
    fn reload_nonempty_keeps_primary_reload_config_branch() {
        let out = reload_commands(&["network".into()], &BTreeMap::new(), &[]);
        assert!(out.starts_with("if [ -x /sbin/reload_config ]; then /sbin/reload_config; else"));
        assert!(out.contains("/etc/init.d/network reload"));
        assert!(out.trim_end().ends_with("fi"));
    }

    #[test]
    fn boot_rollback_hook_restores_and_self_deletes() {
        let hook = boot_rollback_hook();
        let start = hook.find("if [ \"$1\"").expect("hook has boot guard");
        let end = hook
            .find("BOOT_EOF\n")
            .expect("hook has heredoc terminator");
        let body = &hook[start..end];

        let dir = tempfile::tempdir().unwrap();
        let etc = dir.path().join("etc");
        fs::create_dir_all(etc.join("config")).unwrap();
        fs::create_dir_all(etc.join("init.d")).unwrap();
        fs::create_dir_all(etc.join("rc.d")).unwrap();
        fs::create_dir_all(etc.join(".uci-rollback-backup")).unwrap();
        fs::write(
            etc.join(".uci-rollback-backup").join("system"),
            "config system\n\toption hostname 'good'\n",
        )
        .unwrap();
        fs::write(
            etc.join("config").join("system"),
            "config system\n\toption hostname 'CORRUPTED'\n",
        )
        .unwrap();

        let script = body.replace("/etc", &etc.to_string_lossy());
        let out = Command::new("sh")
            .arg("-c")
            .arg(format!("{script}\n"))
            .output()
            .unwrap();
        assert!(out.status.success(), "hook body failed: {:?}", out);

        let restored = fs::read_to_string(etc.join("config").join("system")).unwrap();
        assert!(restored.contains("good"), "config not restored: {restored}");
        assert!(
            !etc.join(".uci-rollback-backup").exists(),
            "backup not removed"
        );
        assert!(
            !etc.join("init.d").join("nuci_rollback").exists(),
            "init script not removed"
        );
        assert!(
            !etc.join("rc.d").join("S15nuci_rollback").exists(),
            "rc.d symlink not removed"
        );
    }
    #[test]
    fn restart_services_append_guarded_restarts() {
        let out = reload_commands(
            &["network".into()],
            &BTreeMap::new(),
            &["tinc".into(), "tinc".into()],
        );
        assert!(out.contains("reload_config"), "{out}");
        assert_eq!(
            out.matches("if [ -x /etc/init.d/tinc ]; then /etc/init.d/tinc restart; fi")
                .count(),
            1,
            "one guarded restart per service:\n{out}"
        );
    }

    #[test]
    fn root_password_uses_the_configured_secret_key() {
        let json = r#"{"packageManager":"opkg","settings":{},"rootPasswordSecret":"pw"}"#;
        let root: crate::config::models::Root = serde_json::from_str(json).unwrap();
        let secrets = SecretMap::new(
            [("pw".to_string(), "hunter2".to_string())]
                .into_iter()
                .collect(),
        );
        let script = build_remote_script(&RenderInput {
            root: &root,
            secrets: &secrets,
            files: &[],
            uci_commands: String::new(),
            package_commands: String::new(),
            deployer_key: None,
            managed_configs: vec![],
            service_map: BTreeMap::new(),
            watchdog_timeout: 60,
            verbose: false,
        });
        assert!(script.contains("root:hunter2"), "{script}");
    }

    #[test]
    fn failing_stage_is_reported_with_its_line() {
        let (root, secrets, files) = root_with_secret();
        let script = build_remote_script(&RenderInput {
            root: &root,
            secrets: &secrets,
            files: &files,
            uci_commands: String::new(),
            package_commands: String::new(),
            deployer_key: None,
            managed_configs: vec![],
            service_map: BTreeMap::new(),
            watchdog_timeout: 60,
            verbose: false,
        });
        // Everything before the first stage is the preamble; the probe appends
        // the failing command two lines below it.
        let preamble: Vec<&str> = script
            .lines()
            .take_while(|line| !line.starts_with("_nuci_stage=ssh-keys"))
            .collect();
        let probe = format!("{}\n_nuci_stage=packages\nfalse\n", preamble.join("\n"));
        let out = Command::new("sh")
            .arg("-c")
            .arg(&probe)
            .output()
            .expect("run sh");
        assert!(!out.status.success(), "probe must fail");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("nuci: error: stage packages failed"), "{err}");
        let line = preamble.len() + 2;
        assert!(
            err.contains(&format!("at line {line}")),
            "expected the failing line {line} in: {err}"
        );
    }

    #[test]
    fn verbose_emits_stage_markers_and_set_x() {
        let json = r#"{
            "packageManager": "opkg",
            "settings": {},
            "sshKeys": ["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample test"],
            "files": [{ "path": "/etc/nuci-managed.txt", "content": "ok" }]
        }"#;
        let root: crate::config::models::Root = serde_json::from_str(json).expect("valid root");
        let secrets = SecretMap::default();
        let files = vec![crate::config::models::FileOp {
            path: "/etc/nuci-managed.txt".into(),
            body: crate::config::models::FileContent::Text("ok".into()),
            mode: None,
            executable: false,
            checksum: None,
            replace: false,
            secret_bearing: false,
        }];

        let quiet = build_remote_script(&RenderInput {
            root: &root,
            secrets: &secrets,
            files: &files,
            uci_commands: "set system.cfg01=system\n".to_string(),
            package_commands: String::new(),
            deployer_key: None,
            managed_configs: vec![],
            service_map: std::collections::BTreeMap::new(),
            watchdog_timeout: 60,
            verbose: false,
        });
        assert!(
            quiet.contains("set -e"),
            "every script must fail-fast on error"
        );
        assert!(!quiet.contains("set -x"), "quiet must not enable tracing");
        assert!(
            !quiet.contains("nuci: stage:"),
            "quiet must not emit stage banners"
        );

        let verbose = build_remote_script(&RenderInput {
            root: &root,
            secrets: &secrets,
            files: &files,
            uci_commands: "set system.cfg01=system\n".to_string(),
            package_commands: String::new(),
            deployer_key: None,
            managed_configs: vec![],
            service_map: std::collections::BTreeMap::new(),
            watchdog_timeout: 60,
            verbose: true,
        });
        assert!(verbose.contains("set -x"), "verbose must enable tracing");
        assert!(
            verbose.contains("nuci: stage: ssh-keys"),
            "verbose must banner ssh-keys stage"
        );
        assert!(
            verbose.contains("nuci: stage: files"),
            "verbose must banner files stage"
        );
        assert!(
            verbose.contains("nuci: stage: uci"),
            "verbose must banner uci stage"
        );
        assert!(
            verbose.contains("nuci: stage: reload"),
            "verbose must banner reload stage"
        );
        let pos = |s: &str| verbose.find(s).unwrap();
        assert!(pos("nuci: stage: ssh-keys") < pos("nuci: stage: files"));
        assert!(pos("nuci: stage: files") < pos("nuci: stage: uci"));
        assert!(pos("nuci: stage: uci") < pos("nuci: stage: reload"));
    }

    #[test]
    fn packages_run_before_files_and_uci() {
        let (root, secrets, files) = root_with_secret();
        let script = build_remote_script(&RenderInput {
            root: &root,
            secrets: &secrets,
            files: &files,
            uci_commands: "uci set system.cfg01=system\n".to_string(),
            package_commands: "opkg install foo\n".to_string(),
            deployer_key: None,
            managed_configs: vec![],
            service_map: std::collections::BTreeMap::new(),
            watchdog_timeout: 60,
            verbose: true,
        });
        let pos = |s: &str| script.find(s).unwrap_or_else(|| panic!("missing {s:?}"));
        assert!(pos("nuci: stage: ssh-keys") < pos("nuci: stage: packages"));
        assert!(pos("opkg install foo") < pos("nuci: stage: files"));
        assert!(pos("opkg install foo") < pos("nuci: stage: uci"));
        assert!(pos("opkg install foo") < pos("touch /tmp/.nuci-deploy-ok"));
    }

    fn root_with_secret() -> (
        crate::config::models::Root,
        SecretMap,
        Vec<crate::config::models::FileOp>,
    ) {
        let json = r#"{
            "packageManager": "opkg",
            "settings": {},
            "sshKeys": ["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample test"]
        }"#;
        let root: crate::config::models::Root = serde_json::from_str(json).expect("valid root");
        let secrets = SecretMap::new(
            [("root_password".to_string(), "hunter2".to_string())]
                .into_iter()
                .collect(),
        );
        let files = vec![crate::config::models::FileOp {
            path: "/usr/bin/blob".into(),
            body: crate::config::models::FileContent::Base64("aGVsbG8=".into()),
            mode: None,
            executable: false,
            checksum: None,
            replace: false,
            secret_bearing: false,
        }];
        (root, secrets, files)
    }

    #[test]
    fn verbose_guards_secret_stages() {
        let (root, secrets, files) = root_with_secret();
        let script = build_remote_script(&RenderInput {
            root: &root,
            secrets: &secrets,
            files: &files,
            uci_commands: "uci set wireless.w.key='hunter2'\nuci commit wireless\n".to_string(),
            package_commands: "opkg install 'https://user:pw@feed/x.ipk'\n".to_string(),
            deployer_key: None,
            managed_configs: vec![],
            service_map: std::collections::BTreeMap::new(),
            watchdog_timeout: 60,
            verbose: true,
        });
        let pos = |s: &str| script.find(s).unwrap_or_else(|| panic!("missing {s:?}"));

        let stages = ["ssh-keys", "root-password", "packages", "files", "uci"];
        let banners: Vec<usize> = stages
            .iter()
            .map(|s| pos(&format!("nuci: stage: {s}")))
            .collect();
        for (i, stage) in stages.iter().enumerate() {
            let start = banners[i];
            let end = banners.get(i + 1).copied().unwrap_or(script.len());
            let region = &script[start..end];
            let open = region
                .find("set +x\n")
                .unwrap_or_else(|| panic!("{stage} stage must open a trace guard: {region}"));
            let close = region
                .find("set -x\n")
                .unwrap_or_else(|| panic!("{stage} stage must close its trace guard: {region}"));
            assert!(open < close, "{stage} guard must close after it opens");
        }

        let pwd = pos("chpasswd <<'CHPWD'");
        assert!(
            script[..pwd].rfind("set +x\n").expect("password guard") < pwd,
            "password stage must run untraced"
        );
        let pwd_end = pos("CHPWD\n");
        assert!(
            script[pwd_end..]
                .find("set -x\n")
                .expect("password guard close")
                + pwd_end
                < pos("nuci: stage: files"),
            "trace must resume before the next stage"
        );

        let uci = pos("uci set wireless.w.key='hunter2'");
        assert!(script[..uci].rfind("set +x\n").expect("uci guard") < uci);

        let base64 = pos("base64 -d");
        assert!(script[..base64].rfind("set +x\n").expect("files guard") < base64);

        let pkg = pos("opkg install");
        assert!(script[..pkg].rfind("set +x\n").expect("packages guard") < pkg);
    }

    #[test]
    fn quiet_emits_no_trace_control() {
        let (root, secrets, files) = root_with_secret();
        let script = build_remote_script(&RenderInput {
            root: &root,
            secrets: &secrets,
            files: &files,
            uci_commands: "uci set wireless.w.key='hunter2'\n".to_string(),
            package_commands: "opkg install 'x'\n".to_string(),
            deployer_key: None,
            managed_configs: vec![],
            service_map: std::collections::BTreeMap::new(),
            watchdog_timeout: 60,
            verbose: false,
        });
        assert!(!script.contains("set +x"), "got: {script}");
        assert!(!script.contains("set -x"), "got: {script}");
        assert!(script.starts_with("set -e\n"), "got: {script}");
    }

    #[test]
    fn absent_password_stage_has_no_guard() {
        let json = r#"{
            "packageManager": "opkg",
            "settings": {},
            "sshKeys": ["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample test"]
        }"#;
        let root: crate::config::models::Root = serde_json::from_str(json).expect("valid root");
        let secrets = SecretMap::default();
        let script = build_remote_script(&RenderInput {
            root: &root,
            secrets: &secrets,
            files: &[],
            uci_commands: "uci set a.b=1\n".to_string(),
            package_commands: String::new(),
            deployer_key: None,
            managed_configs: vec![],
            service_map: std::collections::BTreeMap::new(),
            watchdog_timeout: 60,
            verbose: true,
        });
        assert!(!script.contains("chpasswd"), "got: {script}");
        assert_eq!(
            script.matches("set +x\n").count(),
            2,
            "only ssh-keys and uci are guarded: {script}"
        );
    }

    #[test]
    fn root_password_fallback_quotes_special_chars() {
        // `'` must be escaped in the `printf` arguments; `%` and `\` stay literal.
        let out = render_root_password("a'b%c\\d");
        assert!(
            out.contains("printf '%s\\n%s\\n' 'a'\\''b%c\\d' 'a'\\''b%c\\d'"),
            "got: {out}"
        );
        // The primary `chpasswd` heredoc body is verbatim.
        assert!(
            out.contains("chpasswd <<'CHPWD'\nroot:a'b%c\\d\nCHPWD"),
            "got: {out}"
        );
    }

    #[test]
    fn root_password_empty_is_noop() {
        assert_eq!(render_root_password(""), "");
    }
}
