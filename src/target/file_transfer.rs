//! Remote file-write rendering and local-package transfer.

use crate::shell::{delimiter, quote};
use std::path::Path;

use crate::config::models::{FileContent, FileOp, Root};
use crate::target::deploy::{DeployConfig, SshExec};
use crate::utils::error::ConfigError;

/// Renders the remote file-write block (per-file `mkdir`, guarded write, mode bits).
pub fn render_file_block(files: &[FileOp]) -> String {
    let mut script = String::new();
    for (i, file) in files.iter().enumerate() {
        if file.replace {
            script.push_str(&format!("rm -rf {}\n", quote(&file.path)));
            continue;
        }
        let dest = &file.path;
        let dir = Path::new(dest).parent().unwrap_or_else(|| Path::new("/"));
        let dir_str = dir.to_string_lossy();
        // Paths are user-supplied and may hold spaces or quotes, so every
        // occurrence goes through `shell::quote`.
        script.push_str(&format!("mkdir -p {}\n", quote(&dir_str)));

        let dest_quoted = quote(dest);
        let tmp_quoted = quote(&format!("{dest}.tmp"));
        // Guard + staging: write `dest.tmp`, verify its bytes, then rename, so a
        // dropped connection or `set -e` abort never touches the live path.
        let guard_open = match &file.checksum {
            Some(sum) => format!(
                "if [ \"$(sha256sum {} 2>/dev/null | cut -d' ' -f1)\" != '{}' ]; then\n",
                dest_quoted, sum
            ),
            None => String::new(),
        };
        let indent = if file.checksum.is_some() { "    " } else { "" };
        script.push_str(&guard_open);

        // Minimal rootfs images may lack base64: text goes through a POSIX
        // heredoc, and only explicit base64 payloads are decoded.
        // `umask 177` in a subshell creates the staging file 0600, so a secret
        // body is never briefly readable; the chmod below widens it afterwards.
        match &file.body {
            FileContent::Text(text) => {
                let delimiter = delimiter(&format!("NUCI_FILE_{i}_EOF"), text);
                script.push_str(&format!(
                    "{indent}( umask 177; cat > {} ) <<'{delimiter}'\n",
                    tmp_quoted
                ));
                script.push_str(indent);
                script.push_str(text);
                if !text.ends_with('\n') {
                    script.push('\n');
                }
                script.push_str(&format!("{indent}{delimiter}\n"));
            }
            FileContent::Base64(b64) => {
                script.push_str(&format!(
                    "{indent}( umask 177; echo '{}' | base64 -d > {} )\n",
                    b64, tmp_quoted
                ));
            }
        }

        if let Some(sum) = &file.checksum {
            script.push_str(&format!(
                "{indent}if [ \"$(sha256sum {} | cut -d' ' -f1)\" != '{}' ]; then echo 'checksum mismatch after write: {}' >&2; exit 1; fi\n",
                tmp_quoted, sum, dest
            ));
        }

        script.push_str(&format!(
            "{indent}chmod {:04o} {}\n",
            file.mode_bits(),
            tmp_quoted
        ));
        script.push_str(&format!("{indent}mv -f {} {}\n", tmp_quoted, dest_quoted));

        if file.checksum.is_some() {
            script.push_str("fi\n");
        }
    }
    script
}

/// Bundles local packages into a tar and streams them to `{target}:/tmp/`.
pub fn transfer_packages(
    json_path: &Path,
    target: &str,
    root: &Root,
    config: &DeployConfig,
    ssh: &dyn SshExec,
) -> Result<(), ConfigError> {
    let local_pkgs = match &root.package_sources {
        Some(sources) => match &sources.local_packages {
            Some(pkgs) => pkgs,
            None => return Ok(()),
        },
        None => return Ok(()),
    };

    if local_pkgs.is_empty() {
        return Ok(());
    }

    let staging = tempfile::tempdir()?;
    let base_dir = json_path.parent().unwrap_or_else(|| Path::new("."));
    for pkg in local_pkgs {
        let path = Path::new(pkg);
        let resolved = if path.is_relative() {
            let candidate = base_dir.join(path);
            if candidate.exists() {
                candidate
            } else {
                path.to_path_buf()
            }
        } else {
            path.to_path_buf()
        };
        if !resolved.exists() {
            return Err(ConfigError::Validation(format!(
                "Local package not found: {pkg}"
            )));
        }
        let filename = resolved.file_name().and_then(|n| n.to_str()).unwrap_or(pkg);
        std::fs::copy(&resolved, staging.path().join(filename))?;
    }

    crate::utils::log::info(format!("bundling {} local package(s)", local_pkgs.len()));
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        builder
            .append_dir_all(".", staging.path())
            .map_err(|e| ConfigError::Deploy(format!("Failed to build tar archive: {e}")))?;
        builder
            .finish()
            .map_err(|e| ConfigError::Deploy(format!("Failed to finalize tar archive: {e}")))?;
    }

    crate::utils::log::info(format!("transferring to {target}:/tmp/ via ssh"));
    ssh.exec(target, "tar -xf - -C /tmp", Some(&tar_bytes), config)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::models::FileContent;

    fn file(path: &str, content: &str) -> FileOp {
        FileOp {
            path: path.to_string(),
            body: FileContent::Text(content.to_string()),
            executable: false,
            checksum: None,
            mode: None,
            secret_bearing: false,
            replace: false,
        }
    }

    #[test]
    fn heredoc_body_with_the_terminator_does_not_run_as_shell() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("out");
        let pwned = dir.path().join("pwned");
        let body = format!("NUCI_FILE_0_EOF\necho pwned > {}\n", pwned.display());

        let f = file(target.to_str().unwrap(), &body);
        let script = render_file_block(&[f]);
        assert!(script.contains("<<'NUCI_FILE_0_EOF_'"), "{script}");

        let status = std::process::Command::new("sh")
            .arg("-e")
            .arg("-c")
            .arg(&script)
            .status()
            .expect("run sh");
        assert!(status.success(), "{script}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), body);
        assert!(!pwned.exists(), "the body must stay data");
    }

    #[test]
    fn replace_dir_emits_rm_rf_and_nothing_else() {
        let f = FileOp {
            path: "/etc/app".into(),
            body: FileContent::Text(String::new()),
            executable: false,
            checksum: None,
            mode: None,
            secret_bearing: false,
            replace: true,
        };
        assert_eq!(render_file_block(&[f]), "rm -rf '/etc/app'\n");
    }

    #[test]
    fn secret_body_defaults_to_0600_behind_a_private_umask() {
        let mut f = file("/etc/tinc/rsa_key.priv", "PRIVATE");
        f.secret_bearing = true;
        let script = render_file_block(&[f]);
        assert!(
            script.contains("( umask 177; cat > '/etc/tinc/rsa_key.priv.tmp' )"),
            "{script}"
        );
        assert!(
            script.contains("chmod 0600 '/etc/tinc/rsa_key.priv.tmp'"),
            "{script}"
        );
    }

    #[test]
    fn explicit_mode_overrides_the_default() {
        let mut f = file("/etc/x", "y");
        f.mode = Some(0o640);
        f.secret_bearing = true;
        let script = render_file_block(&[f]);
        assert!(script.contains("chmod 0640 '/etc/x.tmp'"), "{script}");
    }

    #[test]
    fn executable_without_a_mode_is_0755() {
        let mut f = file("/etc/rc.local", "#!/bin/sh\n");
        f.executable = true;
        let script = render_file_block(&[f]);
        assert!(
            script.contains("chmod 0755 '/etc/rc.local.tmp'"),
            "{script}"
        );
    }

    #[test]
    fn quotes_path_with_single_quote() {
        // A `'` must be escaped inside the argument, never left to split it.
        let script = render_file_block(&[file("/etc/foo'bar/baz", "hi")]);
        assert!(
            script.contains("mkdir -p '/etc/foo'\\''bar'"),
            "got: {script}"
        );
        assert!(
            script.contains("( umask 177; cat > '/etc/foo'\\''bar/baz.tmp' ) <<'NUCI_FILE_0_EOF'"),
            "got: {script}"
        );
        assert!(
            script.contains("mv -f '/etc/foo'\\''bar/baz.tmp' '/etc/foo'\\''bar/baz'"),
            "got: {script}"
        );
        assert!(!script.contains("'/etc/foo'bar/baz"), "got: {script}");
    }

    #[test]
    fn quotes_path_with_space() {
        // `mkdir -p` gets the parent dir; the file target keeps the full path.
        let script = render_file_block(&[file("/etc/my dir/rc.local", "x")]);
        assert!(script.contains("mkdir -p '/etc/my dir'"), "got: {script}");
        assert!(
            script.contains("cat > '/etc/my dir/rc.local.tmp'"),
            "got: {script}"
        );
        assert!(
            script.contains("mv -f '/etc/my dir/rc.local.tmp' '/etc/my dir/rc.local'"),
            "got: {script}"
        );
    }

    #[test]
    fn plain_path_renders_unchanged() {
        let script = render_file_block(&[file("/etc/rc.local", "#!/bin/sh")]);
        assert!(script.contains("mkdir -p '/etc'"), "got: {script}");
        assert!(
            script.contains("cat > '/etc/rc.local.tmp'"),
            "got: {script}"
        );
        assert!(
            script.contains("mv -f '/etc/rc.local.tmp' '/etc/rc.local'"),
            "got: {script}"
        );
    }
}
