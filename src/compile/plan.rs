//! `rawUci` renders last, so an escape-hatch line can override typed settings.

use std::collections::{BTreeMap, BTreeSet};

use crate::cmd;
use crate::compile::uci::{ConfigUciCommands, compile_uci_commands, render_config};
use crate::config::models::Root;
use crate::shell::guard;
use crate::utils::error::NuciError;

pub struct Plan {
    removals: BTreeMap<String, Removal>,
    configs: Vec<ConfigUciCommands>,
    raw_uci: Vec<String>,
}

struct Removal {
    sections: BTreeSet<String>,
    /// The config has no typed body, so this block commits it itself.
    commit_here: bool,
}

impl Plan {
    pub fn build(root: &Root) -> Result<Self, NuciError> {
        let mut removals: BTreeMap<String, Removal> = BTreeMap::new();
        for entry in root.remove.iter().flatten() {
            let Some((config, section)) = entry.split_once('.') else {
                continue;
            };
            let commit_here = root.settings.get(config).is_none_or(|s| s.is_empty());
            removals
                .entry(config.to_string())
                .or_insert_with(|| Removal {
                    sections: BTreeSet::new(),
                    commit_here,
                })
                .sections
                .insert(section.to_string());
        }
        Ok(Self {
            removals,
            configs: compile_uci_commands(&root.settings)?,
            raw_uci: root.raw_uci.clone().unwrap_or_default(),
        })
    }

    pub fn render(&self) -> String {
        let mut out = String::with_capacity(4096);
        self.render_removals(&mut out);
        for config in &self.configs {
            render_config(&mut out, config);
        }
        self.render_raw(&mut out);
        out
    }

    fn render_removals(&self, out: &mut String) {
        if self.removals.is_empty() {
            return;
        }
        out.push_str("\n# Remove named sections listed in `remove`\n");
        for (config, removal) in &self.removals {
            if removal.commit_here {
                out.push_str("_nuci_removed=0\n");
            }
            for section in &removal.sections {
                let key = format!("{config}.{section}");
                let mark = if removal.commit_here {
                    "; _nuci_removed=1"
                } else {
                    ""
                };
                out.push_str(&guard(
                    &cmd::uci::get_quiet(&key),
                    &format!("{}{mark}", cmd::uci::delete(&key)),
                ));
                out.push('\n');
            }
            if removal.commit_here {
                out.push_str(&guard(
                    "[ \"$_nuci_removed\" = 1 ]",
                    &cmd::uci::commit(config),
                ));
                out.push('\n');
            }
        }
    }

    fn render_raw(&self, out: &mut String) {
        if self.raw_uci.is_empty() {
            return;
        }
        let needed: BTreeSet<&str> = self
            .raw_uci
            .iter()
            .filter_map(|line| raw_uci_config_name(line))
            .collect();
        if !needed.is_empty() {
            out.push_str("\n# Ensure config files exist for raw UCI lines below\n");
            for config in &needed {
                out.push_str(&cmd::fs::touch(&format!("/etc/config/{config}")));
                out.push('\n');
            }
        }
        out.push_str("\n# Raw UCI escape hatch (verbatim)\n");
        for line in &self.raw_uci {
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
}

pub(crate) fn raw_uci_config_name(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let config = if let Some(rest) = trimmed.strip_prefix("uci set ") {
        rest.split('.').next()
    } else if let Some(rest) = trimmed.strip_prefix("uci add ") {
        rest.split_whitespace().next()
    } else {
        None
    };
    config.filter(|c| !c.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::models::{Section, SectionData};
    use indexmap::IndexMap;

    fn root_with(remove: &[&str], settings: IndexMap<String, IndexMap<String, Section>>) -> Root {
        Root {
            package_manager: "opkg".into(),
            settings,
            packages: None,
            package_sources: None,
            ssh_keys: vec![],
            secrets: None,
            raw_uci: None,
            remove: Some(remove.iter().map(|s| (*s).to_string()).collect()),
            restart_services: None,
            root_password_secret: None,
            files: None,
        }
    }

    #[test]
    fn removal_only_config_commits_itself() {
        let plan = Plan::build(&root_with(&["network.old"], IndexMap::new())).unwrap();
        let out = plan.render();
        assert!(out.contains("_nuci_removed=0"), "{out}");
        assert!(
            out.contains("if [ \"$_nuci_removed\" = 1 ]; then uci commit network; fi"),
            "{out}"
        );
    }

    #[test]
    fn removal_next_to_a_body_leaves_the_commit_to_it() {
        let mut sections = IndexMap::new();
        sections.insert(
            "lan".into(),
            Section::Named(SectionData {
                section_type: "interface".into(),
                options: IndexMap::new(),
            }),
        );
        let settings = IndexMap::from([("network".to_string(), sections)]);
        let plan = Plan::build(&root_with(&["network.old"], settings)).unwrap();
        let out = plan.render();
        assert!(!out.contains("_nuci_removed"), "{out}");
        assert!(out.contains("uci commit network"), "{out}");
    }

    #[test]
    fn raw_lines_emit_their_touch_lines() {
        let mut root = root_with(&[], IndexMap::new());
        root.raw_uci = Some(vec!["uci set network.lan.proto='static'".into()]);
        let out = Plan::build(&root).unwrap().render();
        assert!(out.contains("touch /etc/config/network"), "{out}");
        assert!(out.contains("uci set network.lan.proto='static'"), "{out}");
    }
}
