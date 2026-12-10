use std::collections::{BTreeMap, HashSet};

use crate::shell::guard;

pub(crate) const SERVICE_SEPARATOR: &str = "===NUCI_SERVICES===";

pub(crate) fn reload(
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

// OpenWrt/procd has no inverse mapping from config to owning service, so the
// `config_load` grep heuristic is the only available fallback.
pub(crate) fn discovery(managed: &[&str]) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reload_empty_configs_skips_else() {
        let out = reload(&[], &BTreeMap::new(), &[]);
        assert_eq!(
            out,
            "if [ -x /sbin/reload_config ]; then /sbin/reload_config; fi\n"
        );
        assert!(!out.contains("else\nfi"));
    }

    #[test]
    fn reload_single_config() {
        let out = reload(&["dropbear".into()], &BTreeMap::new(), &[]);
        assert!(out.contains("/etc/init.d/dropbear reload"));
        assert!(!out.contains("network restart"));
    }

    #[test]
    fn reload_uses_dynamic_map() {
        let mut map = BTreeMap::new();
        map.insert("dhcp".into(), "/etc/init.d/dnsmasq reload".into());
        let out = reload(&["dhcp".into()], &map, &[]);
        assert!(out.contains("/etc/init.d/dnsmasq reload"));
        assert!(!out.contains("/etc/init.d/dhcp reload"));
    }

    #[test]
    fn reload_dedup_by_command() {
        let mut map = BTreeMap::new();
        map.insert("network".into(), "/etc/init.d/network restart".into());
        map.insert("wireless".into(), "/etc/init.d/network restart".into());
        let out = reload(&["network".into(), "wireless".into()], &map, &[]);
        assert_eq!(out.matches("network restart").count(), 1);
    }

    #[test]
    fn reload_fallback_to_generic_initd() {
        let out = reload(&["custom-svc".into()], &BTreeMap::new(), &[]);
        assert!(out.contains("/etc/init.d/custom-svc reload"));
    }

    #[test]
    fn reload_nonempty_keeps_primary_reload_config_branch() {
        let out = reload(&["network".into()], &BTreeMap::new(), &[]);
        assert!(out.starts_with("if [ -x /sbin/reload_config ]; then /sbin/reload_config; else"));
        assert!(out.contains("/etc/init.d/network reload"));
        assert!(out.trim_end().ends_with("fi"));
    }

    #[test]
    fn restart_services_append_guarded_restarts() {
        let out = reload(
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
    fn discovery_contains_separator() {
        let cmd = discovery(&["network", "wireless"]);
        assert!(cmd.contains(SERVICE_SEPARATOR));
        assert!(cmd.contains("uci -q show"));
        assert!(cmd.contains("config_load"));
    }
}
