use crate::compile::generator::serialize_package_management;
use crate::compile::plan::{Plan, raw_uci_config_name};
use crate::compile::secrets::SecretMap;
use crate::compile::secrets::{
    SecretPolicy, decrypt_sops_mem, load_secrets_dir, merge_secrets, resolve_file_secrets,
    resolve_secrets,
};
use crate::config::models::{FileContent, FileOp, FileSpec, PkgBackend, Root};
use crate::config::validation::{validate_files, validate_root};
use crate::utils::error::ConfigError;
use crate::utils::helpers::base64_encode;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub struct CompiledConfig {
    /// UCI operations (typed sections, removals, rawUci) only.
    pub plan: Plan,
    pub package_commands: String,
    /// Rendered from `masked_root`, so it is safe to display.
    pub masked_package_commands: String,
    /// Resolved file writes, in deploy order.
    pub files: Vec<FileOp>,
    pub resolved_root: Root,
    /// `resolved_root` with every secret value replaced by `<secret:name>`; safe to display.
    pub masked_root: Root,
    /// Decrypted secrets; read one value via `secrets.get(name)`.
    pub secrets: SecretMap,
}

impl std::fmt::Debug for CompiledConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledConfig")
            .field("plan_len", &self.plan.render().len())
            .field("package_commands_len", &self.package_commands.len())
            .field(
                "masked_package_commands_len",
                &self.masked_package_commands.len(),
            )
            .field("secret_count", &self.secrets.len())
            .finish()
    }
}

pub struct PackageHint {
    pub declared: String,
    pub needs_pm: bool,
}

pub fn read_package_manager_hint(json_path: &Path) -> Result<PackageHint, ConfigError> {
    let file = std::fs::File::open(json_path).map_err(|e| ConfigError::io(json_path, e))?;
    let root: crate::config::models::Root = serde_json::from_reader(std::io::BufReader::new(file))?;
    // Nix modules always emit both lists, empty by default; `is_some()` would
    // trigger a needless runtime capability probe for them.
    let needs_pm = root.packages.as_ref().is_some_and(|p| !p.is_empty())
        || root.package_sources.as_ref().is_some_and(|s| !s.is_empty());
    Ok(PackageHint {
        declared: root.package_manager,
        needs_pm,
    })
}

pub fn compile_config(
    json_path: &Path,
    secrets_dir: Option<&Path>,
    policy: SecretPolicy,
    backend: Option<PkgBackend>,
) -> Result<CompiledConfig, ConfigError> {
    let file = std::fs::File::open(json_path).map_err(|e| ConfigError::io(json_path, e))?;
    let mut root: Root = serde_json::from_reader(std::io::BufReader::new(file))?;
    let specs = root.files.take().unwrap_or_default();
    validate_files(&specs)?;
    validate_root(&root)?;
    let mut files = resolve_file_sources(specs, json_path)?;

    let strict = policy != SecretPolicy::KeepPlaceholders;
    let mut secrets = if policy == SecretPolicy::Decrypt {
        decrypt_sops_mem(&root)?
    } else {
        HashMap::new()
    };

    if let Some(dir) = secrets_dir {
        let dir_secrets =
            load_secrets_dir(dir.to_str().ok_or_else(|| {
                ConfigError::Validation("Invalid secrets directory path".into())
            })?)?;
        merge_secrets(&mut secrets, dir_secrets)?;
    }

    // Both twins resolve from the un-interpolated config; resolving the
    // plaintext root again would find no placeholders left and leak the values.
    let secrets = SecretMap::new(secrets);
    // `chpasswd` reads one `user:password` line per entry, so a newline in the
    // password would either break it or end the heredoc early.
    let password_key = root
        .root_password_secret
        .as_deref()
        .unwrap_or("root_password");
    if let Some(pwd) = secrets.get(password_key)
        && pwd.contains(['\n', '\r'])
    {
        return Err(ConfigError::Validation(format!(
            "root password secret '{password_key}' must be a single line"
        )));
    }
    let masked_root = if policy == SecretPolicy::Decrypt {
        Some(resolve_secrets(root.clone(), &secrets.masked(), false)?)
    } else {
        None
    };

    let resolved_root = resolve_secrets(root, secrets.as_map(), strict)?;
    resolve_file_secrets(&mut files, secrets.as_map(), strict)?;
    let masked_root = masked_root.unwrap_or_else(|| resolved_root.clone());

    // Must run after secret interpolation: a secret substituted into a rawUci
    // line can inject shell metacharacters absent from the original config, and
    // rawUci is emitted verbatim.
    crate::config::validation::validate_raw_uci(resolved_root.raw_uci.as_deref())?;
    validate_raw_uci_config_names(resolved_root.raw_uci.as_deref())?;

    let backend = match backend {
        Some(b) => b,
        None => PkgBackend::try_from(resolved_root.package_manager.as_str())?,
    };

    // Feeds are interpolated, so the package plan needs its own masked twin.
    let mut package_commands = String::with_capacity(1024);
    serialize_package_management(
        &mut package_commands,
        backend,
        resolved_root.package_sources.as_ref(),
        resolved_root.packages.as_deref(),
    )?;
    let mut masked_package_commands = String::with_capacity(1024);
    serialize_package_management(
        &mut masked_package_commands,
        backend,
        masked_root.package_sources.as_ref(),
        masked_root.packages.as_deref(),
    )?;

    Ok(CompiledConfig {
        plan: Plan::build(&resolved_root)?,
        files,
        package_commands,
        masked_package_commands,
        resolved_root,
        masked_root,
        secrets,
    })
}

/// Replace each `source` with the file's bytes, so validation and rendering see
/// a plain `content`. A relative path resolves against the JSON's directory.
/// A directory `source` expands into one entry per file plus a wipe marker.
fn resolve_file_sources(
    specs: Vec<FileSpec>,
    json_path: &Path,
) -> Result<Vec<FileOp>, ConfigError> {
    let base = json_path.parent().unwrap_or_else(|| Path::new("."));
    let mut out = Vec::with_capacity(specs.len());
    for (i, mut spec) in specs.into_iter().enumerate() {
        let Some(source) = spec.source.take() else {
            let body = std::mem::take(&mut spec.content);
            out.push(op_from(spec, body));
            continue;
        };
        let occupied = match &spec.content {
            FileContent::Text(text) => !text.is_empty(),
            FileContent::Base64(data) => !data.is_empty(),
        };
        if occupied {
            return Err(ConfigError::Validation(format!(
                "files[{i}] sets `source` together with `content` or `base64`"
            )));
        }
        let path = base.join(&source);
        let meta = std::fs::metadata(&path).map_err(|e| read_error(i, &path, e))?;
        if meta.is_dir() {
            out.extend(expand_dir(i, &spec, &path)?);
        } else {
            let bytes = std::fs::read(&path).map_err(|e| read_error(i, &path, e))?;
            out.push(op_from(spec, content_of(bytes)));
        }
    }
    Ok(out)
}

fn op_from(spec: FileSpec, body: FileContent) -> FileOp {
    FileOp {
        path: spec.path,
        body,
        mode: spec
            .mode
            .as_deref()
            .and_then(|mode| u32::from_str_radix(mode, 8).ok()),
        executable: spec.executable,
        checksum: spec.checksum,
        replace: false,
        secret_bearing: false,
    }
}

/// Top-level paths a directory `source` must never replace.
const PROTECTED_REPLACE: &[&str] = &[
    "/",
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/etc/config",
    "/home",
    "/lib",
    "/lib64",
    "/media",
    "/mnt",
    "/opt",
    "/overlay",
    "/proc",
    "/rom",
    "/root",
    "/run",
    "/sbin",
    "/srv",
    "/sys",
    "/tmp",
    "/usr",
    "/var",
];

/// A directory `source` replaces `path` with `rm -rf`, so the target is checked
/// against the paths a config must never wipe.
fn expand_dir(index: usize, spec: &FileSpec, dir: &Path) -> Result<Vec<FileOp>, ConfigError> {
    let trimmed = spec.path.trim_end_matches('/');
    if trimmed.is_empty() || PROTECTED_REPLACE.contains(&trimmed) {
        return Err(ConfigError::Validation(format!(
            "files[{index}].source is a directory, so `path` is replaced wholesale; \
             '{}' is not an allowed target",
            spec.path
        )));
    }
    if spec.checksum.is_some() {
        return Err(ConfigError::Validation(format!(
            "files[{index}] sets `checksum` on a directory `source`"
        )));
    }

    let mode = spec
        .mode
        .as_deref()
        .and_then(|mode| u32::from_str_radix(mode, 8).ok());
    let mut paths = Vec::new();
    collect_files(dir, &mut paths).map_err(|e| read_error(index, dir, e))?;

    let mut out = vec![FileOp {
        path: spec.path.clone(),
        body: FileContent::Text(String::new()),
        mode,
        executable: spec.executable,
        checksum: None,
        replace: true,
        secret_bearing: false,
    }];

    let root = spec.path.trim_end_matches('/');
    for path in paths {
        let rel = path.strip_prefix(dir).expect("walked under dir");
        let bytes = std::fs::read(&path).map_err(|e| read_error(index, &path, e))?;
        out.push(FileOp {
            path: format!("{root}/{}", rel.to_string_lossy()),
            body: content_of(bytes),
            mode,
            executable: spec.executable,
            checksum: None,
            replace: false,
            secret_bearing: false,
        });
    }
    Ok(out)
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out)?;
        } else if path.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn content_of(bytes: Vec<u8>) -> FileContent {
    match String::from_utf8(bytes) {
        Ok(text) => FileContent::Text(text),
        Err(e) => FileContent::Base64(base64_encode(e.as_bytes())),
    }
}

fn read_error(index: usize, path: &Path, err: std::io::Error) -> ConfigError {
    ConfigError::Validation(format!(
        "files[{index}].source '{}' cannot be read: {err}",
        path.display()
    ))
}

/// Reject a `rawUci` line whose `uci set`/`uci add` names a config that would
/// produce an unusable `/etc/config/<name>` path.
fn validate_raw_uci_config_names(raw: Option<&[String]>) -> Result<(), ConfigError> {
    for line in raw.unwrap_or_default() {
        if let Some(cfg) = raw_uci_config_name(line)
            && !crate::config::validation::is_valid_config_name(cfg)
        {
            return Err(ConfigError::Validation(format!(
                "rawUci references an invalid UCI config name '{cfg}'"
            )));
        }
    }
    Ok(())
}

/// Render `root` as a UCI plan; the output is plaintext unless `root` is a masked twin.
///
/// # Panics
/// If an option value is not representable as UCI. `validate_root` rejects those
/// before a root is resolved, so only an unvalidated root can reach it.
pub fn render_uci_plan(root: &Root) -> String {
    Plan::build(root)
        .expect("validated root must serialize")
        .render()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_json(s: &str) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(s.as_bytes()).unwrap();
        f
    }

    #[test]
    fn remove_renders_a_guarded_delete_and_commits_an_unmanaged_config() {
        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": {},
                "remove": [ "network.old", "network.legacy" ]
            }"#,
        );
        let out =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap();
        assert!(
            out.plan.render().contains(
                "if uci -q get network.legacy >/dev/null 2>&1; then uci -q delete network.legacy; _nuci_removed=1; fi"
            ),
            "{}",
            out.plan.render()
        );
        assert!(
            out.plan
                .render()
                .contains("if [ \"$_nuci_removed\" = 1 ]; then uci commit network; fi"),
            "{}",
            out.plan.render()
        );
    }

    #[test]
    fn remove_leaves_the_commit_to_a_config_that_has_a_body() {
        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": { "network": { "lan": { "_type": "interface" } } },
                "remove": [ "network.old" ]
            }"#,
        );
        let out =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap();
        assert!(
            out.plan.render().contains(
                "if uci -q get network.old >/dev/null 2>&1; then uci -q delete network.old; fi"
            ),
            "{}",
            out.plan.render()
        );
        assert!(
            !out.plan.render().contains("_nuci_removed"),
            "the typed block already commits:\n{}",
            out.plan.render()
        );
        let removal = out.plan.render().find("network.old").unwrap();
        let typed = out.plan.render().find("touch /etc/config/network").unwrap();
        assert!(removal < typed, "removals must precede the typed block");
    }

    #[test]
    fn file_source_is_inlined_from_the_json_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("body.txt"), "hello from source\n").unwrap();
        let json = dir.path().join("uci.json");
        std::fs::write(
            &json,
            r#"{"packageManager":"opkg","settings":{},"files":[{"path":"/etc/x","source":"body.txt"}]}"#,
        )
        .unwrap();

        let out = compile_config(&json, None, SecretPolicy::RejectPlaceholders, None).unwrap();
        let files = out.files;
        assert_eq!(
            files[0].body,
            crate::config::models::FileContent::Text("hello from source\n".into())
        );
    }

    #[test]
    fn file_source_binary_is_base64_encoded() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("blob"), [0x00u8, 0xff]).unwrap();
        let json = dir.path().join("uci.json");
        std::fs::write(
            &json,
            r#"{"packageManager":"opkg","settings":{},"files":[{"path":"/etc/x","source":"blob"}]}"#,
        )
        .unwrap();

        let out = compile_config(&json, None, SecretPolicy::RejectPlaceholders, None).unwrap();
        let files = out.files;
        assert_eq!(
            files[0].body,
            crate::config::models::FileContent::Base64("AP8=".into())
        );
    }

    #[test]
    fn directory_source_expands_into_a_wipe_and_children() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::write(tree.join("a.txt"), "A").unwrap();
        std::fs::write(tree.join("sub/b.bin"), [0x00u8, 0xff]).unwrap();
        let json = dir.path().join("uci.json");
        std::fs::write(
            &json,
            r#"{"packageManager":"opkg","settings":{},"files":[{"path":"/etc/app","source":"tree"}]}"#,
        )
        .unwrap();

        let out = compile_config(&json, None, SecretPolicy::RejectPlaceholders, None).unwrap();
        let files = out.files;
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["/etc/app", "/etc/app/a.txt", "/etc/app/sub/b.bin"]);
        assert!(files[0].replace, "the first entry wipes the target");
        assert_eq!(files[1].body, FileContent::Text("A".into()));
        assert_eq!(files[2].body, FileContent::Base64("AP8=".into()));
        assert!(!files[1].replace && !files[2].replace);
    }

    #[test]
    fn directory_source_rejects_a_protected_target() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(tree.join("x"), "x").unwrap();
        let json = dir.path().join("uci.json");
        std::fs::write(
            &json,
            r#"{"packageManager":"opkg","settings":{},"files":[{"path":"/etc","source":"tree"}]}"#,
        )
        .unwrap();

        let err = compile_config(&json, None, SecretPolicy::RejectPlaceholders, None).unwrap_err();
        assert!(format!("{err}").contains("not an allowed target"), "{err}");
    }

    #[test]
    fn directory_source_rejects_a_checksum() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(tree.join("x"), "x").unwrap();
        let json = dir.path().join("uci.json");
        std::fs::write(
            &json,
            r#"{"packageManager":"opkg","settings":{},"files":[{"path":"/etc/app","source":"tree","checksum":"2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"}]}"#,
        )
        .unwrap();

        let err = compile_config(&json, None, SecretPolicy::RejectPlaceholders, None).unwrap_err();
        assert!(format!("{err}").contains("checksum"), "{err}");
    }

    #[test]
    fn multi_line_root_password_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("secrets.json"),
            r#"{"root_password":"a\nb"}"#,
        )
        .unwrap();
        let json = dir.path().join("uci.json");
        std::fs::write(&json, r#"{"packageManager":"opkg","settings":{}}"#).unwrap();

        let err = compile_config(&json, Some(dir.path()), SecretPolicy::Decrypt, None).unwrap_err();
        assert!(format!("{err}").contains("single line"), "{err}");
    }

    #[test]
    fn missing_file_source_errors() {
        let dir = tempfile::tempdir().unwrap();
        let json = dir.path().join("uci.json");
        std::fs::write(
            &json,
            r#"{"packageManager":"opkg","settings":{},"files":[{"path":"/etc/x","source":"nope"}]}"#,
        )
        .unwrap();

        let err = compile_config(&json, None, SecretPolicy::RejectPlaceholders, None).unwrap_err();
        assert!(format!("{err}").contains("cannot be read"), "{err}");
    }

    #[test]
    fn file_source_conflicts_with_content() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("body.txt"), "x").unwrap();
        let json = dir.path().join("uci.json");
        std::fs::write(
            &json,
            r#"{"packageManager":"opkg","settings":{},"files":[{"path":"/etc/x","source":"body.txt","content":"inline"}]}"#,
        )
        .unwrap();

        let err = compile_config(&json, None, SecretPolicy::RejectPlaceholders, None).unwrap_err();
        assert!(format!("{err}").contains("together with"), "{err}");
    }

    #[test]
    fn raw_uci_emitted_verbatim_after_typed_batch() {
        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": {
                    "system": { "system": [ { "_type": "system", "hostname": "rauter" } ] }
                },
                "rawUci": [ "uci rename system.@system[0]=sys0" ]
            }"#,
        );
        let out =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap();
        assert!(
            out.plan
                .render()
                .contains("uci rename system.@system[0]=sys0")
        );
        let raw_pos = out.plan.render().find("uci rename").unwrap();
        let typed_pos = out.plan.render().find("add system system").unwrap();
        assert!(
            raw_pos > typed_pos,
            "rawUci should follow typed uci commands"
        );
    }

    #[test]
    fn raw_uci_add_touches_single_config() {
        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": {},
                "rawUci": [ "uci add dropbear dropbear", "uci set network.lan.proto='static'" ]
            }"#,
        );
        let out =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap();
        assert!(out.plan.render().contains("touch /etc/config/dropbear\n"));
        assert!(out.plan.render().contains("touch /etc/config/network\n"));
        assert!(
            !out.plan
                .render()
                .contains("touch /etc/config/dropbear dropbear")
        );
    }

    #[test]
    fn raw_uci_touch_lines_are_sorted_and_deterministic() {
        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": {},
                "rawUci": [
                    "uci set zz.q.c='1'",
                    "uci set a.b.c='1'",
                    "uci set mm.r.c='1'"
                ]
            }"#,
        );
        let first =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap();
        let second =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap();
        assert_eq!(first.plan.render(), second.plan.render());
        let first_plan = first.plan.render();
        let touches: Vec<&str> = first_plan
            .lines()
            .filter(|line| line.starts_with("touch /etc/config/"))
            .collect();
        assert_eq!(
            touches,
            [
                "touch /etc/config/a",
                "touch /etc/config/mm",
                "touch /etc/config/zz",
            ]
        );
    }

    #[test]
    fn raw_uci_secret_cannot_inject_shell_metacharacters() {
        let secrets_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            secrets_dir.path().join("evil.json"),
            r#"{"proto": "static'; touch /tmp/pwned; echo '"}"#,
        )
        .unwrap();
        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": {},
                "rawUci": [ "uci set network.lan.proto='@proto@'" ]
            }"#,
        );
        let err = compile_config(
            json.path(),
            Some(secrets_dir.path()),
            SecretPolicy::RejectPlaceholders,
            None,
        )
        .unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("shell metacharacter"),
            "expected the metacharacter guard to fire, got: {msg}"
        );
    }

    #[test]
    fn raw_uci_secret_without_metacharacters_still_interpolates() {
        let secrets_dir = tempfile::tempdir().unwrap();
        std::fs::write(secrets_dir.path().join("ok.json"), r#"{"proto": "static"}"#).unwrap();
        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": {},
                "rawUci": [ "uci set network.lan.proto='@proto@'" ]
            }"#,
        );
        let out = compile_config(
            json.path(),
            Some(secrets_dir.path()),
            SecretPolicy::RejectPlaceholders,
            None,
        )
        .unwrap();
        assert!(
            out.plan
                .render()
                .contains("uci set network.lan.proto='static'"),
            "got: {}",
            out.plan.render()
        );
    }

    #[test]
    fn option_value_with_nul_byte_is_rejected() {
        let json = write_json(
            "{\n\
                \"packageManager\": \"opkg\",\n\
                \"settings\": { \"network\": { \"lan\": { \"_type\": \"interface\", \"proto\": \"a\\u0000b\" } } }\n\
            }",
        );
        let err =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("cannot be stored reliably"),
            "expected the charset guard to fire, got: {msg}"
        );
    }

    #[test]
    fn option_value_with_newline_is_rejected() {
        let json = write_json(
            "{\n\
                \"packageManager\": \"opkg\",\n\
                \"settings\": { \"network\": { \"lan\": { \"_type\": \"interface\", \"proto\": \"a\\nb\" } } }\n\
            }",
        );
        let err =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("cannot be stored reliably"),
            "expected the charset guard to fire, got: {msg}"
        );
    }

    #[test]
    fn option_value_with_uci_valid_specials_is_accepted() {
        let json = write_json(
            "{\n\
                \"packageManager\": \"opkg\",\n\
                \"settings\": { \"wireless\": { \"radio0\": { \"_type\": \"wifi-iface\",\n\
                    \"ssid\": \"My Net\\u00e9\",\n\
                    \"note\": \"a\\\\b $c 'd' \\\"e\\\"; f # g = h\",\n\
                    \"key\": \"pass word\\twith tab\" } } }\n\
            }",
        );
        let out =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap();
        assert!(
            out.plan
                .render()
                .contains("set wireless.radio0.ssid='My Net\u{e9}'"),
            "got: {}",
            out.plan.render()
        );
    }

    #[test]
    fn list_value_with_nul_byte_is_rejected() {
        let json = write_json(
            "{\n\
                \"packageManager\": \"opkg\",\n\
                \"settings\": { \"system\": { \"ntp\": { \"_type\": \"ntp\",\n\
                    \"server\": [\"ok\", \"bad\\u0000value\"] } } }\n\
            }",
        );
        let err =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("cannot be stored reliably"),
            "expected the charset guard to fire, got: {msg}"
        );
    }

    #[test]
    fn raw_uci_invalid_config_name_errors() {
        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": {},
                "rawUci": [ "uci set a b.c=1" ]
            }"#,
        );
        let err =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap_err();
        assert!(
            format!("{err}").contains("invalid UCI config name"),
            "expected config-name error, got: {err}"
        );
        assert!(
            !format!("{err}").contains(" b.c=1"),
            "error must not echo the secret-bearing raw line contents"
        );
    }
    #[test]
    fn raw_uci_absent_when_not_declared() {
        let json = write_json(r#"{ "packageManager": "opkg", "settings": {} }"#);
        let out =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap();
        assert!(!out.plan.render().contains("Raw UCI escape hatch"));
    }

    #[test]
    fn unknown_package_manager_is_rejected() {
        let json = write_json(r#"{ "packageManager": "apt", "settings": {} }"#);
        let err =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap_err();
        assert!(
            format!("{err}").contains("Unsupported package manager: apt"),
            "expected rejection, got: {err}"
        );
    }

    #[test]
    fn default_package_manager_is_opkg() {
        let json = write_json(r#"{ "settings": {} }"#);
        let out =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap();
        assert!(out.plan.render().is_empty());
    }

    #[test]
    fn secret_interpolation_whitelist_e2e() {
        let dir = tempfile::tempdir().unwrap();
        let secret_path = dir.path().join("secrets.json");
        std::fs::write(
            &secret_path,
            r#"{ "wan_user": "alice", "api_token": "s3cr3t", "pubkey": "AAAAC3NzaC1lZDI1NTE5AAAAIExample" }"#,
        )
        .unwrap();

        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": {
                    "network": { "wan": { "_type": "interface", "username": "@wan_user@" } }
                },
                "rawUci": [ "uci set network.wan.password='@wan_user@'" ],
                "files": [
                    { "path": "/etc/app/conf", "content": "token=@api_token@" }
                ],
                "sshKeys": [ "ssh-ed25519 @pubkey@ user@host" ]
            }"#,
        );

        let out = compile_config(
            json.path(),
            Some(dir.path()),
            SecretPolicy::RejectPlaceholders,
            None,
        )
        .unwrap();

        assert!(
            out.plan
                .render()
                .contains("uci set network.wan.password='alice'"),
            "rawUci should interpolate: {}",
            out.plan.render()
        );
        assert!(
            out.plan
                .render()
                .contains("set network.wan.username='alice'")
        );
        assert_eq!(
            out.resolved_root.ssh_keys[0],
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample user@host"
        );
        match &out.files[0].body {
            crate::config::models::FileContent::Text(s) => assert_eq!(s, "token=s3cr3t"),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[test]
    fn secrets_dir_cross_file_conflict_errors() {
        // Two files claim the same key with different values; the merge must
        // reject rather than keep one. skip_sops = true needs no sops binary.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.json"), r#"{"wifi_pass": "alpha"}"#).unwrap();
        std::fs::write(dir.path().join("b.json"), r#"{"wifi_pass": "beta"}"#).unwrap();

        let json = write_json(r#"{ "packageManager": "opkg", "settings": {} }"#);
        let err = compile_config(
            json.path(),
            Some(dir.path()),
            SecretPolicy::RejectPlaceholders,
            None,
        )
        .unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("conflicts"), "expected conflict, got: {msg}");
        assert!(msg.contains("wifi_pass"), "expected key name, got: {msg}");
        assert!(!msg.contains("alpha"), "plaintext leaked: {msg}");
        assert!(!msg.contains("beta"), "plaintext leaked: {msg}");
    }

    #[test]
    fn secrets_dir_same_value_idempotent_merge_ok() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.json"), r#"{"wifi_pass": "alpha"}"#).unwrap();
        std::fs::write(dir.path().join("b.json"), r#"{"wifi_pass": "alpha"}"#).unwrap();

        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": {
                    "wireless": { "radio0": { "_type": "wifi-iface", "key": "@wifi_pass@" } }
                }
            }"#,
        );
        let out = compile_config(
            json.path(),
            Some(dir.path()),
            SecretPolicy::RejectPlaceholders,
            None,
        )
        .unwrap();
        assert!(
            out.plan
                .render()
                .contains("set wireless.radio0.key='alpha'")
        );
    }

    #[test]
    fn decrypt_policy_masks_the_twin_and_keeps_plaintext_in_the_plan() {
        // No `secrets.sops`: `Decrypt` needs no sops binary, and the directory
        // supplies the secret.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("w.json"), r#"{"wifi_pass": "hunter2"}"#).unwrap();
        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": {
                    "wireless": { "radio0": { "_type": "wifi-iface", "key": "@wifi_pass@" } }
                }
            }"#,
        );

        let out =
            compile_config(json.path(), Some(dir.path()), SecretPolicy::Decrypt, None).unwrap();

        assert!(
            out.plan
                .render()
                .contains("set wireless.radio0.key='hunter2'"),
            "deploy plan must hold plaintext: {}",
            out.plan.render()
        );
        assert_eq!(out.secrets.get("wifi_pass"), Some("hunter2"));

        let masked_plan = render_uci_plan(&out.masked_root);
        assert!(
            masked_plan.contains("set wireless.radio0.key='<secret:wifi_pass>'"),
            "masked plan must not leak: {masked_plan}"
        );
        assert!(!masked_plan.contains("hunter2"), "leaked: {masked_plan}");
    }

    #[test]
    fn keep_placeholders_keeps_placeholders_in_the_rendered_plan() {
        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": {
                    "wireless": { "radio0": { "_type": "wifi-iface", "key": "@wifi_pass@" } }
                },
                "rawUci": [ "uci set network.wan.password='@wan_pass@'" ]
            }"#,
        );

        let out = compile_config(json.path(), None, SecretPolicy::KeepPlaceholders, None).unwrap();

        let plan = render_uci_plan(&out.masked_root);
        assert!(
            plan.contains("set wireless.radio0.key='@wifi_pass@'"),
            "got: {plan}"
        );
        assert!(
            plan.contains("uci set network.wan.password='@wan_pass@'"),
            "got: {plan}"
        );
        assert_eq!(out.plan.render(), plan);
    }

    #[test]
    fn reject_placeholders_errors_on_an_unresolved_placeholder() {
        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": {
                    "wireless": { "radio0": { "_type": "wifi-iface", "key": "@wifi_pass@" } }
                }
            }"#,
        );
        let err =
            compile_config(json.path(), None, SecretPolicy::RejectPlaceholders, None).unwrap_err();
        assert!(
            format!("{err}").contains("wifi_pass"),
            "expected placeholder rejection, got: {err}"
        );
    }

    #[test]
    fn masked_package_commands_mask_interpolated_feeds() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("r.json"), r#"{"repo_name": "private"}"#).unwrap();
        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": {},
                "packageSources": { "opkgFeeds": ["src/gz @repo_name@ https://example.com"] }
            }"#,
        );

        let out =
            compile_config(json.path(), Some(dir.path()), SecretPolicy::Decrypt, None).unwrap();

        assert!(
            out.package_commands
                .contains("src/gz private https://example.com"),
            "got: {}",
            out.package_commands
        );
        assert!(
            out.masked_package_commands
                .contains("src/gz <secret:repo_name> https://example.com"),
            "got: {}",
            out.masked_package_commands
        );
        assert!(!out.masked_package_commands.contains("private"));
    }

    #[test]
    fn compile_debug_never_prints_values() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("w.json"), r#"{"wifi_pass": "hunter2"}"#).unwrap();
        let json = write_json(
            r#"{
                "packageManager": "opkg",
                "settings": {
                    "wireless": { "radio0": { "_type": "wifi-iface", "key": "@wifi_pass@" } }
                }
            }"#,
        );
        let out =
            compile_config(json.path(), Some(dir.path()), SecretPolicy::Decrypt, None).unwrap();
        let dbg = format!("{out:?}");
        assert!(!dbg.contains("hunter2"), "secret leaked: {dbg}");
    }
}

/// Compile-output baselines pinning the emitted shape for
/// `src/compile/testdata/`. They catch accidental changes; the in-container
/// round-trip tests prove correctness.
#[cfg(test)]
mod snapshots {
    use super::*;
    use std::path::PathBuf;

    fn sample(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src/compile/testdata")
            .join(name)
    }

    fn compile_sample(name: &str, backend: PkgBackend) -> CompiledConfig {
        compile_config(
            &sample(name),
            None,
            SecretPolicy::RejectPlaceholders,
            Some(backend),
        )
        .unwrap()
    }

    #[test]
    fn snapshot_uci_basic() {
        let out = compile_sample("uci-basic.json", PkgBackend::Opkg);
        assert!(
            out.plan
                .render()
                .contains("set system.system.hostname='test-router'")
        );
        assert!(out.plan.render().contains("set network.lan.ifname='eth0'"));
        assert!(out.plan.render().contains("set network.lan.proto='static'"));
        assert!(
            out.plan
                .render()
                .contains("set network.lan.ipaddr='192.168.1.1'")
        );
        assert!(!out.plan.render().contains("uci batch"));
        assert!(out.package_commands.is_empty());
    }

    /// Metacharacters are legal UCI content but must stay inside the quotes.
    #[test]
    fn snapshot_uci_metacharacters_stay_quoted() {
        let out = compile_sample("uci-metachars.json", PkgBackend::Opkg);
        assert!(
            out.plan
                .render()
                .contains("set system.system.hostname='OpenWrt-$(evil)'")
        );
        assert!(
            out.plan
                .render()
                .contains("set wireless.default_radio0.key='pa$$w0rd$(whoami)$(curl evil.com)'")
        );
        // Section-type assignments (`uci set system.system=system`) are fixed
        // identifiers, so they are the only `set` lines without a quoted value.
        let mut checked = 0;
        for line in out.plan.render().lines() {
            let Some(rest) = line.strip_prefix("uci set ") else {
                continue;
            };
            let Some((path, value)) = rest.split_once('=') else {
                continue;
            };
            if path == "system.system" || path == "wireless.default_radio0" {
                continue;
            }
            assert!(
                value.starts_with('\'') && value.ends_with('\''),
                "value is not single-quoted: {line}"
            );
            checked += 1;
        }
        assert!(
            checked >= 4,
            "expected several quoted values, got {checked}"
        );
    }

    #[test]
    fn snapshot_uci_heterogeneous_per_type_indexing() {
        let out = compile_sample("uci-heterogeneous.json", PkgBackend::Opkg);
        assert!(out.plan.render().contains("add firewall rule"));
        assert!(out.plan.render().contains("add firewall redirect"));
        assert!(
            out.plan
                .render()
                .contains("set firewall.@rule[0].target='ACCEPT'")
        );
        assert!(
            out.plan
                .render()
                .contains("set firewall.@redirect[0].dest='lan'")
        );
        assert!(
            out.plan
                .render()
                .contains("set firewall.@rule[1].target='DROP'")
        );
        assert!(!out.plan.render().contains("@rule[2]"));
        assert!(!out.plan.render().contains("@redirect[1]"));
    }

    #[test]
    fn snapshot_raw_uci_verbatim_and_config_touch() {
        let out = compile_sample("raw-uci.json", PkgBackend::Opkg);
        let typed = out.plan.render().find("set system").unwrap();
        let raw = out.plan.render().find("# Raw UCI escape hatch").unwrap();
        assert!(typed < raw, "typed UCI must precede rawUci");
        assert!(out.plan.render().contains("touch /etc/config/network"));
        assert!(
            out.plan
                .render()
                .contains("uci rename system.@system[0]=sys0")
        );
        assert!(
            out.plan
                .render()
                .contains("uci set network.lan.proto='static'")
        );
    }

    #[test]
    fn snapshot_packages_opkg() {
        let out = compile_config(
            &sample("packages-opkg.json"),
            None,
            SecretPolicy::RejectPlaceholders,
            Some(PkgBackend::Opkg),
        )
        .unwrap();
        assert!(
            out.package_commands
                .contains("printf '' > /etc/opkg/customfeeds.conf")
        );
        assert!(
            out.package_commands
                .contains("src/gz custom https://example.com/packages")
        );
        assert!(out.package_commands.contains("opkg install 'luci'"));
        assert!(out.package_commands.contains("opkg remove 'luci-ssl'"));
    }

    #[test]
    fn snapshot_packages_apk() {
        let out = compile_config(
            &sample("packages-apk.json"),
            None,
            SecretPolicy::RejectPlaceholders,
            Some(PkgBackend::Apk),
        )
        .unwrap();
        assert!(
            out.package_commands
                .contains("mkdir -p /etc/apk/repositories.d")
        );
        assert!(
            out.package_commands
                .contains("https://example.com/packages")
        );
        assert!(out.package_commands.contains("apk add 'luci'"));
        assert!(out.package_commands.contains("apk del 'luci-ssl'"));
    }

    #[test]
    fn snapshot_files_text_and_binary() {
        let out = compile_sample("files.json", PkgBackend::Opkg);
        assert!(
            out.plan.render().is_empty(),
            "files produce no UCI commands"
        );
        let resolved = &out.files;
        match &resolved[0].body {
            crate::config::models::FileContent::Text(t) => assert_eq!(t, "hello world"),
            _ => panic!("expected text content"),
        }
        match &resolved[1].body {
            crate::config::models::FileContent::Base64(b) => assert_eq!(b, "aGVsbG8="),
            _ => panic!("expected base64 content"),
        }
        assert_eq!(
            resolved[1].checksum.as_deref(),
            Some("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
        );
    }

    #[test]
    fn snapshot_secrets_interpolation() {
        let dir = sample("secrets_dir");
        let out = compile_config(
            &sample("secrets.json"),
            Some(&dir),
            SecretPolicy::RejectPlaceholders,
            Some(PkgBackend::Opkg),
        )
        .unwrap();
        assert!(
            out.plan
                .render()
                .contains("set wireless.default_radio0.key='s3cr3t-wpa-psk'")
        );
        assert!(
            !out.plan.render().contains("@wifi_pass@"),
            "placeholder leaked"
        );
    }
}
