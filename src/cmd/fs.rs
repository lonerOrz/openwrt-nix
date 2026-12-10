use crate::shell::quote;

/// Unquoted: callers pass a validated config name or a constant path.
pub(crate) fn touch(path: &str) -> String {
    format!("touch {path}")
}

pub(crate) fn mkdir_p(path: &str) -> String {
    format!("mkdir -p {}", quote(path))
}

pub(crate) fn rm_rf(path: &str) -> String {
    format!("rm -rf {}", quote(path))
}

/// `umask 077` keeps the staged script's secret plaintext unreadable in /tmp.
pub(crate) fn stage_script() -> String {
    "umask 077; rm -f /tmp/deploy.sh; cat > /tmp/deploy.sh && sh /tmp/deploy.sh".to_string()
}

pub(crate) fn cleanup_deploy() -> String {
    "test -f /tmp/.uci-watchdog-pid && kill $(cat /tmp/.uci-watchdog-pid); \
     rm -rf /etc/.uci-rollback-backup /etc/init.d/nuci_rollback \
            /etc/rc.d/S15nuci_rollback /tmp/.uci-watchdog-pid \
            /tmp/.nuci-deploy-ok /tmp/deploy.sh"
        .to_string()
}

pub(crate) fn drop_staging() -> String {
    "rm -f /tmp/deploy.sh /tmp/.uci-watchdog-pid".to_string()
}
