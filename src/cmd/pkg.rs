use crate::config::models::PkgBackend;
use crate::config::package::PackageAction;
use crate::utils::error::NuciError;

pub(crate) const STATE_SEPARATOR: &str = "===NUCI_STATE===";

pub(crate) fn state(packages: &[String], backend: PkgBackend) -> Result<String, NuciError> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_opkg_probes_packages() {
        let cmd = state(&["luci".into(), "tcpdump".into()], PkgBackend::Opkg).unwrap();
        assert!(cmd.contains("opkg status"));
        assert!(cmd.contains("luci"));
        assert!(cmd.contains(STATE_SEPARATOR));
        assert!(cmd.contains("authorized_keys"));
        assert!(cmd.contains("/etc/shadow"));
    }

    #[test]
    fn state_apk_probes_packages() {
        let cmd = state(&["luci".into()], PkgBackend::Apk).unwrap();
        assert!(cmd.contains("apk info -e"));
    }

    #[test]
    fn state_probes_removal_without_dash() {
        let cmd = state(&["-wpad-basic-mbedtls".into()], PkgBackend::Opkg).unwrap();
        assert!(cmd.contains("wpad-basic-mbedtls"));
        assert!(!cmd.contains("opkg status \"-wpad"));
        assert!(cmd.contains("for p in 'wpad-basic-mbedtls'"));
    }
}
