use std::path::{Path, PathBuf};

use crate::compile::pipeline::{compile_config, render_uci_plan};
use crate::compile::secrets::SecretPolicy;
use crate::target::deploy::secret_policy;
use crate::target::{deploy, diff};
use crate::utils::log;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "nuci",
    about = "Declarative OpenWrt UCI configuration compiler and deployer"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Compile a config JSON into a deployable UCI/package/file plan (no SSH)")]
    Compile {
        #[arg(help = "Path to the source UCI config JSON")]
        json: PathBuf,
        #[arg(short, long, help = "Directory of per-key SOPS-encrypted secret files")]
        secrets_dir: Option<PathBuf>,
        #[arg(
            long,
            overrides_with = "no_sops",
            help = "Skip SOPS decryption (compile without secrets)"
        )]
        no_sops: bool,
        #[arg(
            long,
            overrides_with = "show_secrets",
            help = "Print secret plaintext instead of <secret:name>"
        )]
        show_secrets: bool,
        #[arg(
            long,
            overrides_with = "require_resolved",
            help = "Fail if a @name@ placeholder is unresolved (only meaningful with --no-sops)"
        )]
        require_resolved: bool,
        #[arg(long, help = "Also emit package-management commands in the plan")]
        with_packages: bool,
    },

    #[command(about = "Deploy a config JSON to a target router over SSH with rollback watchdog")]
    Deploy {
        #[arg(help = "Path to the source UCI config JSON")]
        json: PathBuf,
        #[arg(short, long, help = "Target host (user@host) to deploy to")]
        target: String,
        #[arg(
            short,
            long,
            default_value_t = 22,
            overrides_with = "port",
            help = "SSH port of the target"
        )]
        port: u16,
        #[arg(
            short,
            long,
            overrides_with = "identity",
            help = "SSH identity (private key) file path"
        )]
        identity: Option<PathBuf>,
        #[arg(short, long, help = "Directory of per-key SOPS-encrypted secret files")]
        secrets_dir: Option<PathBuf>,
        #[arg(short, long, help = "Force apply even if target already matches")]
        force: bool,
        #[arg(short, long, help = "Skip SOPS decryption")]
        no_sops: bool,
        #[arg(
            long,
            default_value_t = 60,
            overrides_with = "watchdog_timeout",
            help = "Watchdog timeout in seconds before rollback triggers"
        )]
        watchdog_timeout: u64,
        #[arg(
            short,
            long,
            overrides_with = "verbose",
            help = "Print per-stage banners and enable remote set -x tracing"
        )]
        verbose: bool,
    },

    #[command(
        about = "Show the diff between the local config and the live target state (no changes applied)"
    )]
    Diff {
        #[arg(help = "Path to the source UCI config JSON")]
        json: PathBuf,
        #[arg(short, long, help = "Target host (user@host) to compare against")]
        target: String,
        #[arg(
            short,
            long,
            default_value_t = 22,
            overrides_with = "port",
            help = "SSH port of the target"
        )]
        port: u16,
        #[arg(
            short,
            long,
            overrides_with = "identity",
            help = "SSH identity (private key) file path"
        )]
        identity: Option<PathBuf>,
        #[arg(short, long, help = "Directory of per-key SOPS-encrypted secret files")]
        secrets_dir: Option<PathBuf>,
        #[arg(long, overrides_with = "no_sops", help = "Skip SOPS decryption")]
        no_sops: bool,
        #[arg(
            long,
            overrides_with = "show_secrets",
            help = "Print secret plaintext instead of <secret:name>"
        )]
        show_secrets: bool,
        #[arg(
            long,
            overrides_with = "require_resolved",
            help = "Fail if a @name@ placeholder is unresolved (only meaningful with --no-sops)"
        )]
        require_resolved: bool,
        #[arg(
            short,
            long,
            overrides_with = "verbose",
            help = "Print per-stage banners and enable remote set -x tracing"
        )]
        verbose: bool,
    },
}

/// Exits the process when a command fails.
pub fn run() {
    let cli = Cli::parse();

    match cli.command {
        Some(Command::Compile {
            json,
            secrets_dir,
            no_sops,
            show_secrets,
            require_resolved,
            with_packages,
        }) => {
            run_compile(
                &json,
                secrets_dir.as_deref(),
                secret_policy(no_sops, require_resolved),
                show_secrets,
                with_packages,
            );
        }
        Some(Command::Deploy {
            json,
            target,
            port,
            identity,
            secrets_dir,
            force,
            no_sops,
            watchdog_timeout,
            verbose,
        }) => {
            let config = deploy::DeployConfig {
                port,
                identity_file: identity.map(|p| p.to_string_lossy().into_owned()),
                force,
                no_sops,
                show_secrets: false,
                require_resolved: false,
                watchdog_timeout,
                verbose,
            };
            if let Err(e) = deploy::run(
                &json,
                &target,
                &config,
                secrets_dir.as_deref(),
                &deploy::RealSsh,
            ) {
                log::error(&e);
                std::process::exit(1);
            }
        }
        Some(Command::Diff {
            json,
            target,
            port,
            identity,
            secrets_dir,
            no_sops,
            show_secrets,
            require_resolved,
            verbose,
        }) => {
            let config = deploy::DeployConfig {
                port,
                identity_file: identity.map(|p| p.to_string_lossy().into_owned()),
                force: false,
                no_sops,
                show_secrets,
                require_resolved,
                watchdog_timeout: 60,
                verbose,
            };
            if let Err(e) = diff::run(
                &json,
                &target,
                &config,
                secrets_dir.as_deref(),
                &deploy::RealSsh,
            ) {
                log::error(&e);
                std::process::exit(1);
            }
        }
        None => {
            log::error("no command given");
            eprintln!(
                "usage:\n  nuci compile <JSON_FILE> [OPTIONS]\n  nuci diff <JSON_FILE> --target <HOST> [OPTIONS]\n  nuci deploy <JSON_FILE> --target <HOST> [OPTIONS]\nrun `nuci <SUBCOMMAND> --help` for details"
            );
            std::process::exit(1);
        }
    }
}

fn run_compile(
    json_path: &Path,
    secrets_dir: Option<&Path>,
    policy: SecretPolicy,
    show_secrets: bool,
    with_packages: bool,
) {
    match compile_config(json_path, secrets_dir, policy, None) {
        Ok(compiled) => {
            // `99-nuci-bootstrap` runs this output verbatim at first boot, and
            // package-manager commands there would fail (the imagebuilder bakes
            // packages into the image), so `--with-packages` is opt-in.
            let (plan, packages) = if show_secrets {
                (compiled.plan.render(), &compiled.package_commands)
            } else {
                // Render the twin rather than redacting the plaintext plan: redaction
                // would also mask coincidental substrings in unrelated values.
                (
                    render_uci_plan(&compiled.masked_root),
                    &compiled.masked_package_commands,
                )
            };
            print!("{plan}");
            if with_packages && !packages.is_empty() {
                println!(
                    "\n# Package-manager operations (run after UCI apply-done sentinel)\n{packages}"
                );
            }
        }
        Err(e) => {
            log::error(&e);
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deploy(args: &[&str]) -> (u16, Option<String>, bool, u64) {
        let mut argv = vec!["nuci", "deploy", "cfg.json", "--target", "root@host"];
        argv.extend_from_slice(args);
        match Cli::try_parse_from(argv).unwrap().command {
            Some(Command::Deploy {
                port,
                identity,
                verbose,
                watchdog_timeout,
                ..
            }) => (
                port,
                identity.map(|p| p.to_string_lossy().into_owned()),
                verbose,
                watchdog_timeout,
            ),
            _ => panic!("expected a deploy command"),
        }
    }

    /// The Nix module injects its flags before the CLI passthrough, so a repeated
    /// flag must resolve to the last occurrence and the CLI value wins.
    #[test]
    fn repeated_flags_resolve_to_the_last_occurrence() {
        let (port, identity, verbose, _) = deploy(&[
            "--port",
            "1111",
            "--port",
            "2222",
            "--identity",
            "/a",
            "--identity",
            "/b",
        ]);
        assert_eq!(port, 2222);
        assert_eq!(identity.as_deref(), Some("/b"));
        assert!(!verbose);

        let (port, _, _, timeout) =
            deploy(&["--watchdog-timeout", "10", "--watchdog-timeout", "99"]);
        assert_eq!(port, 22);
        assert_eq!(timeout, 99);
    }

    #[test]
    fn cli_value_overrides_the_module_injected_one() {
        let (port, identity, verbose, timeout) = deploy(&[
            // module-injected
            "--port",
            "2222",
            "--identity",
            "/tmp/from-module",
            "--watchdog-timeout",
            "60",
            // CLI passthrough
            "--port",
            "3333",
            "--identity",
            "/tmp/from-cli",
            "--watchdog-timeout",
            "90",
        ]);
        assert_eq!(port, 3333);
        assert_eq!(identity.as_deref(), Some("/tmp/from-cli"));
        assert_eq!(timeout, 90);
        assert!(!verbose);
    }

    #[test]
    fn repeated_bool_flag_stays_enabled() {
        let (_, _, verbose, _) = deploy(&["--verbose", "--verbose"]);
        assert!(verbose);
    }

    #[test]
    fn defaults_apply_when_flags_are_absent() {
        let (port, identity, verbose, timeout) = deploy(&[]);
        assert_eq!(port, 22);
        assert_eq!(identity, None);
        assert!(!verbose);
        assert_eq!(timeout, 60);
    }
}
