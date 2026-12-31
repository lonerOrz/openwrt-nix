//! Structured UCI command model and its renderer.
//!
//! Ops render one shell command each so `set -e` aborts at the first failure.

use crate::cmd;
use crate::config::models::Section;
use crate::config::uci_key::{added_option_key, named_option_key};
use crate::shell::{guard, push_escaped_single_quotes};
use crate::utils::error::NuciError;
use indexmap::IndexMap;
use serde_json::Value;
use std::fmt::Write as FmtWrite;

/// A reference to a named UCI section (`config.name`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UciSectionRef {
    Named { config: String, name: String },
}

impl UciSectionRef {
    fn key(&self) -> String {
        match self {
            UciSectionRef::Named { config, name } => format!("{config}.{name}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UciScalar {
    String(String),
    Integer(i64),
    Boolean(bool),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UciValue {
    Scalar(UciScalar),
    List(Vec<UciScalar>),
}

impl UciValue {
    fn try_from_json(val: &Value) -> Result<Self, NuciError> {
        fn scalar(item: &Value) -> Result<UciScalar, NuciError> {
            match item {
                Value::String(s) => Ok(UciScalar::String(s.clone())),
                Value::Number(n) => {
                    let i = n.as_i64().ok_or_else(|| {
                        NuciError::Validation(format!(
                            "{n} is not a supported (integer) value type"
                        ))
                    })?;
                    Ok(UciScalar::Integer(i))
                }
                Value::Bool(b) => Ok(UciScalar::Boolean(*b)),
                _ => Err(NuciError::Validation(format!(
                    "{item:?} is not a supported list value type"
                ))),
            }
        }

        match val {
            Value::String(s) => Ok(UciValue::Scalar(UciScalar::String(s.clone()))),
            Value::Number(n) => {
                let i = n.as_i64().ok_or_else(|| {
                    NuciError::Validation(format!("{n} is not a supported value type"))
                })?;
                Ok(UciValue::Scalar(UciScalar::Integer(i)))
            }
            Value::Bool(b) => Ok(UciValue::Scalar(UciScalar::Boolean(*b))),
            Value::Array(arr) => {
                let mut elems = Vec::with_capacity(arr.len());
                for item in arr {
                    elems.push(scalar(item)?);
                }
                Ok(UciValue::List(elems))
            }
            _ => Err(NuciError::Validation(format!(
                "{val:?} is not a supported option value type"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UciCommand {
    /// Guarded so a missing section does not abort the script under `set -e`.
    DeleteNamed {
        section: UciSectionRef,
    },
    /// Adds an anonymous section and keeps its ID for the options that follow.
    /// `@type[N]` would also count named sections the target keeps.
    Add {
        config: String,
        section_type: String,
    },
    SetSectionType {
        path: String,
        type_name: String,
    },
    Set {
        path: String,
        value: UciValue,
    },
    AddList {
        path: String,
        value: UciScalar,
    },
}

/// Wipes the anonymous sections of a declared list type before rebuilding it;
/// named sections of that type stay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UciWipe {
    pub config: String,
    pub section_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigUciCommands {
    pub config: String,
    pub wipes: Vec<UciWipe>,
    pub body: Vec<UciCommand>,
}

pub fn compile_uci_commands(
    configs: &IndexMap<String, IndexMap<String, Section>>,
) -> Result<Vec<ConfigUciCommands>, NuciError> {
    let mut out = Vec::new();

    for (config_name, sections) in configs {
        let mut wipes: Vec<UciWipe> = Vec::new();
        let mut body: Vec<UciCommand> = Vec::new();
        let mut wiped_types: std::collections::HashSet<String> = std::collections::HashSet::new();

        for (section_name, section) in sections {
            match section {
                Section::List(arr) => {
                    for list_obj in arr {
                        let ty = list_obj.section_type.as_str();
                        if wiped_types.insert(ty.to_string()) {
                            wipes.push(UciWipe {
                                config: config_name.clone(),
                                section_type: ty.to_string(),
                            });
                        }
                    }

                    for list_obj in arr.iter() {
                        let ty = list_obj.section_type.as_str();
                        body.push(UciCommand::Add {
                            config: config_name.clone(),
                            section_type: ty.to_string(),
                        });

                        for (option_name, option) in &list_obj.options {
                            let key = added_option_key(config_name, option_name);
                            let value = UciValue::try_from_json(option)?;
                            append_option(&mut body, key, value);
                        }
                    }
                }
                Section::Named(section) => {
                    let name = section_name.clone();
                    let ty = section.section_type.clone();
                    let section_ref = UciSectionRef::Named {
                        config: config_name.clone(),
                        name: name.clone(),
                    };
                    body.push(UciCommand::DeleteNamed {
                        section: section_ref,
                    });
                    body.push(UciCommand::SetSectionType {
                        path: format!("{config_name}.{name}"),
                        type_name: ty,
                    });

                    for (option_name, option) in &section.options {
                        let key = named_option_key(config_name, &name, option_name);
                        let value = UciValue::try_from_json(option)?;
                        append_option(&mut body, key, value);
                    }
                }
            }
        }

        out.push(ConfigUciCommands {
            config: config_name.clone(),
            wipes,
            body,
        });
    }

    Ok(out)
}

fn append_option(body: &mut Vec<UciCommand>, key: String, value: UciValue) {
    match value {
        UciValue::Scalar(scalar) => body.push(UciCommand::Set {
            path: key,
            value: UciValue::Scalar(scalar),
        }),
        UciValue::List(elems) => {
            for elem in elems {
                body.push(UciCommand::AddList {
                    path: key.clone(),
                    value: elem,
                });
            }
        }
    }
}

fn render_value_scalar(out: &mut String, scalar: &UciScalar) {
    match scalar {
        UciScalar::String(s) => {
            out.push('\'');
            push_escaped_single_quotes(out, s);
            out.push('\'');
        }
        UciScalar::Integer(n) => {
            let _ = write!(out, "'{n}'");
        }
        UciScalar::Boolean(b) => {
            let _ = write!(out, "'{}'", if *b { "1" } else { "0" });
        }
    }
}

fn render_set_line(out: &mut String, path: &str, value: &UciValue) {
    match value {
        UciValue::Scalar(scalar) => {
            let mut rendered = String::new();
            render_value_scalar(&mut rendered, scalar);
            out.push_str(&cmd::uci::set_line(path, &rendered));
            out.push('\n');
        }
        UciValue::List(elems) => {
            for elem in elems {
                let mut rendered = String::new();
                render_value_scalar(&mut rendered, elem);
                out.push_str(&cmd::uci::add_list(path, &rendered));
                out.push('\n');
            }
        }
    }
}

pub(crate) fn render_wipe(out: &mut String, config: &str, section_type: &str) {
    out.push_str(&cmd::uci::wipe_anonymous(config, section_type));
    out.push('\n');
}

pub fn render_config(out: &mut String, cmd: &ConfigUciCommands) {
    let config_name = &cmd.config;

    let mut shell_cmds = String::new();
    for wipe in &cmd.wipes {
        render_wipe(&mut shell_cmds, &wipe.config, &wipe.section_type);
    }

    let mut uci_cmds = String::new();
    for command in &cmd.body {
        match command {
            UciCommand::DeleteNamed { section } => {
                let key = section.key();
                uci_cmds.push_str(&guard(&cmd::uci::get(&key), &cmd::uci::delete(&key)));
                uci_cmds.push('\n');
            }
            UciCommand::Add {
                config,
                section_type,
            } => {
                uci_cmds.push_str(&cmd::uci::add_captured(config, section_type));
                uci_cmds.push('\n');
            }
            UciCommand::SetSectionType { path, type_name } => {
                uci_cmds.push_str(&cmd::uci::set_line(path, type_name));
                uci_cmds.push('\n');
            }
            UciCommand::Set { path, value } => {
                render_set_line(&mut uci_cmds, path, value);
            }
            UciCommand::AddList { path, value } => {
                let mut rendered = String::new();
                render_value_scalar(&mut rendered, value);
                uci_cmds.push_str(&cmd::uci::add_list(path, &rendered));
                uci_cmds.push('\n');
            }
        }
    }

    debug_assert!(shell_cmds.is_empty() || !uci_cmds.is_empty());
    out.push_str(&shell_cmds);

    if !uci_cmds.is_empty() {
        // `touch` first so `set`/`add` have a file, then commit per config so a
        // failing op cannot reach this config's commit.
        out.push_str(&cmd::fs::touch(&format!("/etc/config/{config_name}")));
        out.push('\n');
        out.push_str(&uci_cmds);
        let _ = writeln!(out, "uci commit {config_name}");
    }
}

pub fn compile_and_render(
    writer: &mut String,
    configs: &IndexMap<String, IndexMap<String, Section>>,
) -> Result<(), NuciError> {
    for cmd in compile_uci_commands(configs)? {
        render_config(writer, &cmd);
    }
    Ok(())
}

/// The lines that add one anonymous section and set its options.
#[cfg(test)]
pub(crate) fn added(config: &str, ty: &str, opts: &[(&str, &str)]) -> String {
    let mut out = format!("{}\n", cmd::uci::add_captured(config, ty));
    for (opt, value) in opts {
        let key = added_option_key(config, opt);
        out.push_str(&cmd::uci::set_line(&key, &format!("'{value}'")));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::models::SectionData;
    use indexmap::IndexMap;

    fn wipe(config: &str, ty: &str) -> String {
        let mut out = String::new();
        render_wipe(&mut out, config, ty);
        out
    }

    #[test]
    fn wipe_deletes_only_anonymous_sections() {
        let line = wipe("firewall", "rule");
        assert_eq!(
            line,
            "for s in $(uci show firewall | sed -n 's/^firewall\\.\\(@rule\\[[0-9]*\\]\\)=.*/\\1/p' | awk '{a[NR]=$0} END {for (i=NR; i>0; i--) print a[i]}'); do uci -q delete \"firewall.$s\"; done\n"
        );
        assert!(!line.contains("while uci -q delete"), "{line}");
    }

    fn named(
        config: &str,
        name: &str,
        ty: &str,
        opts: &[(&str, &str)],
    ) -> IndexMap<String, IndexMap<String, Section>> {
        let mut options = IndexMap::new();
        for (k, v) in opts {
            options.insert((*k).to_string(), Value::String((*v).to_string()));
        }
        let mut sections = IndexMap::new();
        sections.insert(
            name.to_string(),
            Section::Named(SectionData {
                section_type: ty.to_string(),
                options,
            }),
        );
        let mut configs = IndexMap::new();
        configs.insert(config.to_string(), sections);
        configs
    }

    #[test]
    fn scalar_value_renders_quoted() {
        let mut out = String::new();
        render_set_line(
            &mut out,
            "system.hostname",
            &UciValue::Scalar(UciScalar::String("test".into())),
        );
        assert_eq!(out, "uci set system.hostname='test'\n");
    }

    #[test]
    fn number_value_renders_quoted() {
        let mut out = String::new();
        render_set_line(
            &mut out,
            "dhcp.start",
            &UciValue::Scalar(UciScalar::Integer(100)),
        );
        assert_eq!(out, "uci set dhcp.start='100'\n");
    }

    #[test]
    fn bool_true_renders_one() {
        let mut out = String::new();
        render_set_line(
            &mut out,
            "wifi.enabled",
            &UciValue::Scalar(UciScalar::Boolean(true)),
        );
        assert_eq!(out, "uci set wifi.enabled='1'\n");
    }

    #[test]
    fn bool_false_renders_zero() {
        let mut out = String::new();
        render_set_line(
            &mut out,
            "wifi.enabled",
            &UciValue::Scalar(UciScalar::Boolean(false)),
        );
        assert_eq!(out, "uci set wifi.enabled='0'\n");
    }

    #[test]
    fn list_value_renders_add_list_per_item() {
        let mut out = String::new();
        render_set_line(
            &mut out,
            "net.dns",
            &UciValue::List(vec![
                UciScalar::String("a".into()),
                UciScalar::String("b".into()),
            ]),
        );
        assert!(out.contains("add_list net.dns='a'"));
        assert!(out.contains("add_list net.dns='b'"));
    }

    #[test]
    fn quote_in_value_is_escaped() {
        let mut out = String::new();
        render_set_line(
            &mut out,
            "sys.name",
            &UciValue::Scalar(UciScalar::String("it's".into())),
        );
        assert_eq!(out, "uci set sys.name='it'\\''s'\n");
    }

    #[test]
    fn json_rejects_null() {
        assert!(UciValue::try_from_json(&Value::Null).is_err());
    }

    #[test]
    fn json_rejects_object() {
        let obj = serde_json::json!({"nested": "value"});
        let err = UciValue::try_from_json(&obj).unwrap_err();
        assert!(format!("{err}").contains("not a supported option value type"));
    }

    #[test]
    fn json_rejects_list_of_objects() {
        let arr = Value::Array(vec![serde_json::json!({"bad": true})]);
        let err = UciValue::try_from_json(&arr).unwrap_err();
        assert!(format!("{err}").contains("not a supported list value type"));
    }

    #[test]
    fn named_section_renders_delete_guard_and_set() {
        let cfg = named("network", "lan", "interface", &[("proto", "static")]);
        let mut out = String::new();
        compile_and_render(&mut out, &cfg).unwrap();
        assert!(out.contains("if uci -q get network.lan; then uci -q delete network.lan; fi"));
        assert!(out.contains("set network.lan=interface"));
        assert!(out.contains("set network.lan.proto='static'"));
        assert!(out.contains("uci set network.lan=interface"));
        assert!(out.contains("uci set network.lan.proto='static'"));
        assert!(out.contains("uci commit network"));
    }

    #[test]
    fn anonymous_options_follow_their_add() {
        let mut sections = IndexMap::new();
        let mut rule1 = IndexMap::new();
        rule1.insert("target".to_string(), Value::String("ACCEPT".into()));
        let mut redirect = IndexMap::new();
        redirect.insert("dest".to_string(), Value::String("lan".into()));
        let mut rule2 = IndexMap::new();
        rule2.insert("target".to_string(), Value::String("DROP".into()));
        sections.insert(
            "fw".to_string(),
            Section::List(vec![
                SectionData {
                    section_type: "rule".into(),
                    options: rule1,
                },
                SectionData {
                    section_type: "redirect".into(),
                    options: redirect,
                },
                SectionData {
                    section_type: "rule".into(),
                    options: rule2,
                },
            ]),
        );
        let mut configs = IndexMap::new();
        configs.insert("firewall".to_string(), sections);

        let mut out = String::new();
        compile_and_render(&mut out, &configs).unwrap();
        assert!(out.contains(&added("firewall", "rule", &[("target", "ACCEPT")])));
        assert!(out.contains(&added("firewall", "redirect", &[("dest", "lan")])));
        assert!(out.contains(&added("firewall", "rule", &[("target", "DROP")])));
        assert!(out.contains(wipe("firewall", "rule").as_str()));
        assert!(out.contains(wipe("firewall", "redirect").as_str()));
        assert!(out.contains("uci commit firewall"));
    }
    #[test]
    fn heterogeneous_output_is_byte_exact() {
        let mut sections = IndexMap::new();
        let mut rule1 = IndexMap::new();
        rule1.insert("target".to_string(), Value::String("ACCEPT".into()));
        let mut redirect = IndexMap::new();
        redirect.insert("dest".to_string(), Value::String("lan".into()));
        let mut rule2 = IndexMap::new();
        rule2.insert("target".to_string(), Value::String("DROP".into()));
        sections.insert(
            "fw".to_string(),
            Section::List(vec![
                SectionData {
                    section_type: "rule".into(),
                    options: rule1,
                },
                SectionData {
                    section_type: "redirect".into(),
                    options: redirect,
                },
                SectionData {
                    section_type: "rule".into(),
                    options: rule2,
                },
            ]),
        );
        let mut configs = IndexMap::new();
        configs.insert("firewall".to_string(), sections);

        let mut out = String::new();
        compile_and_render(&mut out, &configs).unwrap();

        let expected = format!(
            "{}{}touch /etc/config/firewall
_nuci_section=$(uci add firewall rule)
uci set firewall.${{_nuci_section}}.target='ACCEPT'
_nuci_section=$(uci add firewall redirect)
uci set firewall.${{_nuci_section}}.dest='lan'
_nuci_section=$(uci add firewall rule)
uci set firewall.${{_nuci_section}}.target='DROP'
uci commit firewall
",
            wipe("firewall", "rule"),
            wipe("firewall", "redirect")
        );
        assert_eq!(out, expected, "byte-exact mismatch:\n{out}");
    }

    #[test]
    fn named_section_output_is_byte_exact() {
        let cfg = named("network", "lan", "interface", &[("proto", "static")]);
        let mut out = String::new();
        compile_and_render(&mut out, &cfg).unwrap();

        let expected = "\
touch /etc/config/network
if uci -q get network.lan; then uci -q delete network.lan; fi
uci set network.lan=interface
uci set network.lan.proto='static'
uci commit network
";
        assert_eq!(out, expected, "byte-exact mismatch:\n{out}");
    }

    #[test]
    fn anonymous_options_ignore_named_sections_of_the_type() {
        let mut sections = IndexMap::new();
        sections.insert(
            "docker".to_string(),
            Section::Named(SectionData {
                section_type: "zone".to_string(),
                options: IndexMap::from([("name".to_string(), Value::String("docker".into()))]),
            }),
        );
        sections.insert(
            "zone".to_string(),
            Section::List(vec![SectionData {
                section_type: "zone".to_string(),
                options: IndexMap::from([("name".to_string(), Value::String("lan".into()))]),
            }]),
        );
        let mut configs = IndexMap::new();
        configs.insert("firewall".to_string(), sections);

        let mut out = String::new();
        compile_and_render(&mut out, &configs).unwrap();

        assert!(out.contains("uci set firewall.docker.name='docker'"));
        assert!(out.contains(&added("firewall", "zone", &[("name", "lan")])));
        assert!(!out.contains("@zone["), "{out}");
    }

    #[test]
    fn two_list_keys_of_same_type_share_one_wipe() {
        let mut sections = IndexMap::new();
        sections.insert(
            "zone".to_string(),
            Section::List(vec![SectionData {
                section_type: "zone".to_string(),
                options: IndexMap::from([("name".to_string(), Value::String("lan".into()))]),
            }]),
        );
        sections.insert(
            "zones".to_string(),
            Section::List(vec![SectionData {
                section_type: "zone".to_string(),
                options: IndexMap::from([("name".to_string(), Value::String("guest".into()))]),
            }]),
        );
        let mut configs = IndexMap::new();
        configs.insert("firewall".to_string(), sections);

        let mut out = String::new();
        compile_and_render(&mut out, &configs).unwrap();

        assert_eq!(
            out.matches(wipe("firewall", "zone").as_str()).count(),
            1,
            "one wipe per type:\n{out}"
        );
        assert!(
            out.contains(&added("firewall", "zone", &[("name", "lan")])),
            "{out}"
        );
        assert!(
            out.contains(&added("firewall", "zone", &[("name", "guest")])),
            "{out}"
        );
    }

    #[test]
    fn anonymous_section_precedes_named_section_in_file_order() {
        let mut sections = IndexMap::new();
        sections.insert(
            "zone".to_string(),
            Section::List(vec![SectionData {
                section_type: "zone".to_string(),
                options: IndexMap::from([("name".to_string(), Value::String("lan".into()))]),
            }]),
        );
        sections.insert(
            "docker".to_string(),
            Section::Named(SectionData {
                section_type: "zone".to_string(),
                options: IndexMap::from([("name".to_string(), Value::String("docker".into()))]),
            }),
        );
        let mut configs = IndexMap::new();
        configs.insert("firewall".to_string(), sections);

        let mut out = String::new();
        compile_and_render(&mut out, &configs).unwrap();

        assert!(out.contains(&added("firewall", "zone", &[("name", "lan")])));
        assert!(out.contains("uci set firewall.docker.name='docker'"));
    }

    #[test]
    fn never_emits_batch_heredoc() {
        let cfg = named("system", "system", "system", &[("hostname", "r")]);
        let mut out = String::new();
        compile_and_render(&mut out, &cfg).unwrap();
        assert!(!out.contains("batch"));
        assert!(!out.contains("<<"));
    }
}
