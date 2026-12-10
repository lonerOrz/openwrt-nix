//! The desired UCI state: `settings` in deploy order, then every `rawUci` line
//! applied on top. Deploy emits raw lines after the typed block, so they win.

use std::collections::{BTreeMap, BTreeSet};

use crate::config::models::Section;
use crate::config::uci_key::{
    anonymous_option_key, anonymous_section_key, named_option_key, named_section_key,
};
use crate::config::validation::is_valid_uci_type;
use indexmap::IndexMap;

/// \u{1f} (Unit Separator) cannot occur in a UCI value, so it delimits list
/// elements without escaping.
pub(crate) const LIST_SEP: &str = "\u{1f}";

pub(crate) fn val_str(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(if *b { "1" } else { "0" }.to_string()),
        serde_json::Value::Array(arr) => {
            let items: Vec<String> = arr.iter().filter_map(val_str).collect();
            if items.is_empty() {
                None
            } else {
                Some(items.join(LIST_SEP))
            }
        }
        _ => None,
    }
}

/// One section, in the order deploy writes it.
struct PlannedSection {
    /// `None` for an anonymous section.
    name: Option<String>,
    ty: String,
    options: IndexMap<String, String>,
}

type Plan = BTreeMap<String, Vec<PlannedSection>>;

/// The desired state plus the paths `rawUci` deletes, so a protected type's
/// surviving sections are not mistaken for removed ones.
pub(crate) struct Desired {
    pub map: BTreeMap<String, String>,
    pub removed: BTreeSet<String>,
}

pub(crate) fn desired(
    settings: &IndexMap<String, IndexMap<String, Section>>,
    raw_uci: &[String],
) -> Desired {
    let mut plan = plan_settings(settings);
    let mut removed = BTreeSet::new();
    // Keys under sections the plan does not hold: `rawUci` can address a section
    // that only exists on the target.
    let mut extra: BTreeMap<String, String> = BTreeMap::new();

    for line in raw_uci {
        if let Some(op) = parse_raw_uci(line) {
            apply_op(&mut plan, &mut extra, &mut removed, op);
        }
    }

    let mut map = render(&plan);
    for (key, value) in extra {
        map.insert(key, value);
    }
    Desired { map, removed }
}

fn plan_settings(configs: &IndexMap<String, IndexMap<String, Section>>) -> Plan {
    let mut plan = Plan::new();
    for (config, sections) in configs {
        let mut planned = Vec::new();
        for (name, section) in sections {
            match section {
                Section::Named(section) => planned.push(PlannedSection {
                    name: Some(name.clone()),
                    ty: section.section_type.clone(),
                    options: options_of(&section.options),
                }),
                Section::List(items) => {
                    for item in items {
                        planned.push(PlannedSection {
                            name: None,
                            ty: item.section_type.clone(),
                            options: options_of(&item.options),
                        });
                    }
                }
            }
        }
        plan.insert(config.clone(), planned);
    }
    plan
}

fn options_of(options: &IndexMap<String, serde_json::Value>) -> IndexMap<String, String> {
    options
        .iter()
        .filter_map(|(k, v)| val_str(v).map(|s| (k.clone(), s)))
        .collect()
}

/// `@type[N]` counts every section of a type in file order, named ones included.
fn render(plan: &Plan) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (config, sections) in plan {
        let mut next: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for section in sections {
            let ty = section.ty.as_str();
            match &section.name {
                Some(name) => {
                    *next.entry(ty).or_insert(0) += 1;
                    map.insert(named_section_key(config, name), section.ty.clone());
                    for (opt, value) in &section.options {
                        map.insert(named_option_key(config, name, opt), value.clone());
                    }
                }
                None => {
                    let counter = next.entry(ty).or_insert(0);
                    let idx = *counter;
                    *counter += 1;
                    map.insert(anonymous_section_key(config, ty, idx), section.ty.clone());
                    for (opt, value) in &section.options {
                        map.insert(anonymous_option_key(config, ty, idx, opt), value.clone());
                    }
                }
            }
        }
    }
    map
}

/// Anonymous `(config, type)` pairs a `rawUci` line may create or address; the
/// orphan wipe runs before raw lines, so a type they still reference must survive
/// or `uci set firewall.@rule[0].x=y` fails.
pub(crate) fn raw_uci_protected_types(raw: &[String]) -> BTreeSet<(&str, &str)> {
    let mut out = BTreeSet::new();
    for line in raw {
        for token in line.split_whitespace() {
            if let Some((config, rest)) = token.split_once(".@") {
                let ty = rest.split('[').next().unwrap_or("");
                if is_valid_uci_type(config) && is_valid_uci_type(ty) {
                    out.insert((config, ty));
                }
            }
        }
        // `uci add <config> <type>` names the type without an `@` path.
        if let Some(rest) = line.trim().strip_prefix("uci add ") {
            let mut parts = rest.split_whitespace();
            if let (Some(config), Some(ty)) = (parts.next(), parts.next()) {
                out.insert((config, ty));
            }
        }
    }
    out
}

/// `config.@type` keys whose sections survive deploy untouched: `rawUci`
/// protects the type, and no settings list declares it, so no wipe runs.
pub(crate) fn protected_undeclared_types(
    settings: &IndexMap<String, IndexMap<String, Section>>,
    raw_uci: &[String],
) -> BTreeSet<String> {
    let declared: BTreeSet<(&str, &str)> = settings
        .iter()
        .flat_map(|(config, sections)| {
            sections.values().flat_map(move |section| match section {
                Section::List(items) => items
                    .iter()
                    .map(move |item| (config.as_str(), item.section_type.as_str()))
                    .collect::<Vec<_>>(),
                Section::Named(_) => Vec::new(),
            })
        })
        .collect();

    raw_uci_protected_types(raw_uci)
        .into_iter()
        .filter(|pair| !declared.contains(pair))
        .map(|(config, ty)| format!("{config}.@{ty}"))
        .collect()
}

enum RawUciOp {
    Set { path: String, value: String },
    AddList { path: String, value: String },
    Delete { path: String },
    Add { config: String, ty: String },
    Rename { path: String, name: String },
    Reorder { path: String, pos: usize },
    Other,
}

fn apply_op(
    plan: &mut Plan,
    extra: &mut BTreeMap<String, String>,
    removed: &mut BTreeSet<String>,
    op: RawUciOp,
) {
    match op {
        RawUciOp::Set { path, value } => {
            let Some((config, section, opt)) = split_path(&path) else {
                return;
            };
            match (resolve(plan, config, section), opt) {
                (Some(idx), Some(opt)) => {
                    plan.get_mut(config).expect("resolved")[idx]
                        .options
                        .insert(opt.to_string(), value);
                }
                (Some(idx), None) => plan.get_mut(config).expect("resolved")[idx].ty = value,
                (None, None) if !section.starts_with('@') => {
                    plan.entry(config.to_string())
                        .or_default()
                        .push(PlannedSection {
                            name: Some(section.to_string()),
                            ty: value,
                            options: IndexMap::new(),
                        });
                }
                (None, _) => {
                    extra.insert(path, value);
                }
            }
        }
        RawUciOp::AddList { path, value } => {
            let Some((config, section, Some(opt))) = split_path(&path) else {
                return;
            };
            match resolve(plan, config, section) {
                Some(idx) => {
                    let entry = plan.get_mut(config).expect("resolved")[idx]
                        .options
                        .entry(opt.to_string())
                        .or_default();
                    if !entry.is_empty() {
                        entry.push_str(LIST_SEP);
                    }
                    entry.push_str(&value);
                }
                None => {
                    let entry = extra.entry(path).or_default();
                    if !entry.is_empty() {
                        entry.push_str(LIST_SEP);
                    }
                    entry.push_str(&value);
                }
            }
        }
        RawUciOp::Delete { path } => {
            let Some((config, section, opt)) = split_path(&path) else {
                return;
            };
            removed.insert(path.clone());
            match (resolve(plan, config, section), opt) {
                (Some(idx), Some(opt)) => {
                    plan.get_mut(config).expect("resolved")[idx]
                        .options
                        .shift_remove(opt);
                }
                (Some(idx), None) => {
                    plan.get_mut(config).expect("resolved").remove(idx);
                }
                (None, _) => {}
            }
            extra.remove(&path);
        }
        RawUciOp::Add { config, ty } => {
            plan.entry(config).or_default().push(PlannedSection {
                name: None,
                ty,
                options: IndexMap::new(),
            });
        }
        RawUciOp::Rename { path, name } => {
            let Some((config, section, _)) = split_path(&path) else {
                return;
            };
            let Some(idx) = resolve(plan, config, section) else {
                return;
            };
            plan.get_mut(config).expect("resolved")[idx].name = Some(name);
            removed.insert(path);
        }
        RawUciOp::Reorder { path, pos } => {
            let Some((config, section, _)) = split_path(&path) else {
                return;
            };
            let Some(idx) = resolve(plan, config, section) else {
                return;
            };
            let sections = plan.get_mut(config).expect("resolved");
            let moved = sections.remove(idx);
            let pos = pos.min(sections.len());
            sections.insert(pos, moved);
        }
        RawUciOp::Other => {}
    }
}

/// Configs a `rawUci` line can touch. Deploy discovers only declared configs, so
/// a config named solely by a raw line must be added to the query list.
pub(crate) fn raw_uci_configs(raw: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in raw {
        let Some(op) = parse_raw_uci(line) else {
            continue;
        };
        let path = match op {
            RawUciOp::Set { path, .. }
            | RawUciOp::AddList { path, .. }
            | RawUciOp::Delete { path }
            | RawUciOp::Rename { path, .. }
            | RawUciOp::Reorder { path, .. } => path,
            RawUciOp::Add { config, .. } => {
                out.insert(config);
                continue;
            }
            RawUciOp::Other => continue,
        };
        if let Some((config, _, _)) = split_path(&path) {
            out.insert(config.to_string());
        }
    }
    out
}

/// `config.section[.option]`; the section may be `@type[N]`.
fn split_path(path: &str) -> Option<(&str, &str, Option<&str>)> {
    let mut parts = path.splitn(3, '.');
    let config = parts.next().filter(|s| !s.is_empty())?;
    let section = parts.next().filter(|s| !s.is_empty())?;
    let opt = parts.next().filter(|s| !s.is_empty());
    Some((config, section, opt))
}

fn resolve(plan: &Plan, config: &str, section: &str) -> Option<usize> {
    let sections = plan.get(config)?;
    let Some(rest) = section.strip_prefix('@') else {
        return sections
            .iter()
            .position(|s| s.name.as_deref() == Some(section));
    };
    let (ty, idx) = rest.split_once('[')?;
    let idx: usize = idx.strip_suffix(']')?.parse().ok()?;
    let mut seen = 0;
    for (i, s) in sections.iter().enumerate() {
        if s.ty == ty {
            if seen == idx {
                return Some(i);
            }
            seen += 1;
        }
    }
    None
}

fn parse_raw_uci(line: &str) -> Option<RawUciOp> {
    let words = shell_words(line.trim())?;
    if words.first().map(String::as_str) != Some("uci") {
        return None;
    }
    let verb = words.get(1)?.as_str();
    let args = &words[2..];
    Some(match verb {
        "set" | "add_list" => {
            let (path, value) = args.first()?.split_once('=')?;
            if verb == "set" {
                RawUciOp::Set {
                    path: path.into(),
                    value: value.into(),
                }
            } else {
                RawUciOp::AddList {
                    path: path.into(),
                    value: value.into(),
                }
            }
        }
        "delete" => RawUciOp::Delete {
            path: args.first()?.clone(),
        },
        "add" => RawUciOp::Add {
            config: args.first()?.clone(),
            ty: args.get(1)?.clone(),
        },
        "rename" => {
            let (path, name) = split_pair(args)?;
            RawUciOp::Rename {
                path: path.into(),
                name: name.into(),
            }
        }
        "reorder" => {
            let (path, pos) = split_pair(args)?;
            RawUciOp::Reorder {
                path: path.into(),
                pos: pos.parse().ok()?,
            }
        }
        _ => RawUciOp::Other,
    })
}

/// `uci rename`/`reorder` accept both `path=value` and `path value`.
fn split_pair(args: &[String]) -> Option<(&str, &str)> {
    let first = args.first()?;
    match first.split_once('=') {
        Some(pair) => Some(pair),
        None => Some((first.as_str(), args.get(1)?.as_str())),
    }
}

/// Splits a line the way `sh` would, for the syntax `validate_raw_uci` allows:
/// no command substitution, so only quoting and escapes matter.
fn shell_words(line: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => cur.push(c),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            c @ ('"' | '\\' | '$' | '`') => cur.push(c),
                            c => {
                                cur.push('\\');
                                cur.push(c);
                            }
                        },
                        c => cur.push(c),
                    }
                }
            }
            '\\' => {
                in_word = true;
                cur.push(chars.next()?);
            }
            '#' if !in_word => break,
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    Some(words)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::models::{Section, SectionData};
    use serde_json::Value;

    fn options(pairs: &[(&str, &str)]) -> IndexMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), Value::String((*v).to_string())))
            .collect()
    }

    fn one(
        config: &str,
        sections: Vec<(&str, Section)>,
    ) -> IndexMap<String, IndexMap<String, Section>> {
        let sections = sections
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        IndexMap::from([(config.to_string(), sections)])
    }

    fn named(ty: &str, opts: &[(&str, &str)]) -> Section {
        Section::Named(SectionData {
            section_type: ty.into(),
            options: options(opts),
        })
    }

    fn anon(ty: &str, opts: &[(&str, &str)]) -> Section {
        Section::List(vec![SectionData {
            section_type: ty.into(),
            options: options(opts),
        }])
    }

    fn get<'a>(d: &'a Desired, key: &str) -> Option<&'a str> {
        d.map.get(key).map(String::as_str)
    }

    #[test]
    fn settings_alone_match_the_generator_index() {
        let settings = one(
            "firewall",
            vec![
                ("docker", named("zone", &[("name", "docker")])),
                ("zone", anon("zone", &[("name", "lan")])),
            ],
        );
        let d = desired(&settings, &[]);
        assert_eq!(get(&d, "firewall.docker"), Some("zone"));
        assert_eq!(get(&d, "firewall.@zone[1].name"), Some("lan"));
        assert!(!d.map.contains_key("firewall.@zone[0]"));
    }

    #[test]
    fn raw_set_overrides_a_settings_option() {
        let settings = one(
            "network",
            vec![("lan", named("interface", &[("proto", "static")]))],
        );
        let d = desired(&settings, &["uci set network.lan.proto='pppoe'".into()]);
        assert_eq!(get(&d, "network.lan.proto"), Some("pppoe"));
    }

    #[test]
    fn raw_set_reaches_a_section_only_the_target_has() {
        let settings = one("firewall", vec![]);
        let d = desired(&settings, &["uci set firewall.@rule[0].dest='wan'".into()]);
        assert_eq!(get(&d, "firewall.@rule[0].dest"), Some("wan"));
        assert!(d.removed.is_empty());
    }

    #[test]
    fn raw_add_list_appends_with_the_list_separator() {
        let settings = one("firewall", vec![("zone", anon("zone", &[("name", "lan")]))]);
        let d = desired(
            &settings,
            &[
                "uci add_list firewall.@zone[0].network='wan'".into(),
                "uci add_list firewall.@zone[0].network='lan2'".into(),
            ],
        );
        assert_eq!(get(&d, "firewall.@zone[0].network"), Some("wan\u{1f}lan2"));
    }

    #[test]
    fn raw_delete_removes_a_section_and_its_options() {
        let settings = one(
            "network",
            vec![("lan", named("interface", &[("proto", "static")]))],
        );
        let d = desired(&settings, &["uci delete network.lan".into()]);
        assert!(!d.map.keys().any(|k| k.starts_with("network.lan")));
        assert!(d.removed.contains("network.lan"));
    }

    #[test]
    fn raw_add_appends_an_anonymous_section() {
        let settings = one(
            "firewall",
            vec![("rule", anon("rule", &[("target", "ACCEPT")]))],
        );
        let d = desired(&settings, &["uci add firewall rule".into()]);
        assert_eq!(get(&d, "firewall.@rule[0].target"), Some("ACCEPT"));
        assert_eq!(get(&d, "firewall.@rule[1]"), Some("rule"));
    }

    #[test]
    fn raw_rename_moves_keys_and_keeps_the_type_slot() {
        let settings = one(
            "network",
            vec![
                ("lan", named("interface", &[("proto", "static")])),
                ("iface", anon("interface", &[("proto", "dhcp")])),
            ],
        );
        let d = desired(&settings, &["uci rename network.lan=lan0".into()]);
        assert_eq!(get(&d, "network.lan0.proto"), Some("static"));
        assert!(!d.map.contains_key("network.lan"));
        assert!(d.removed.contains("network.lan"));
        assert_eq!(get(&d, "network.@interface[1].proto"), Some("dhcp"));
    }

    #[test]
    fn raw_reorder_renumbers_anonymous_sections() {
        let settings = one(
            "wireless",
            vec![(
                "iface",
                Section::List(vec![
                    SectionData {
                        section_type: "wifi-iface".into(),
                        options: options(&[("ssid", "a")]),
                    },
                    SectionData {
                        section_type: "wifi-iface".into(),
                        options: options(&[("ssid", "b")]),
                    },
                ]),
            )],
        );
        let d = desired(&settings, &["uci reorder wireless.@wifi-iface[0]=1".into()]);
        assert_eq!(get(&d, "wireless.@wifi-iface[0].ssid"), Some("b"));
        assert_eq!(get(&d, "wireless.@wifi-iface[1].ssid"), Some("a"));
    }

    #[test]
    fn shell_quoting_is_honoured() {
        let settings = one("x", vec![]);
        assert_eq!(
            get(
                &desired(&settings, &["uci set x.y.z='a b'".into()]),
                "x.y.z"
            ),
            Some("a b")
        );
        assert_eq!(
            get(
                &desired(&settings, &["uci set x.y.z='a'\\''b'".into()]),
                "x.y.z"
            ),
            Some("a'b")
        );
        assert_eq!(
            get(
                &desired(&settings, &["uci set x.y.z=\"a b\"".into()]),
                "x.y.z"
            ),
            Some("a b")
        );
    }

    #[test]
    fn unknown_verbs_and_malformed_lines_are_ignored() {
        let settings = one("x", vec![]);
        let d = desired(
            &settings,
            &[
                "uci commit x".into(),
                "uci set no-equals".into(),
                "not uci".into(),
            ],
        );
        assert!(d.map.is_empty());
    }

    #[test]
    fn protected_types_exclude_declared_ones() {
        let settings = one("firewall", vec![("rule", anon("rule", &[]))]);
        let raw = vec![
            "uci set firewall.@zone[0].name='x'".to_string(),
            "uci set firewall.@rule[0].x='y'".to_string(),
        ];
        let protected = protected_undeclared_types(&settings, &raw);
        assert!(protected.contains("firewall.@zone"));
        assert!(!protected.contains("firewall.@rule"));
    }

    #[test]
    fn raw_uci_configs_collects_paths_and_adds() {
        let raw = vec![
            "uci set network.lan.proto=x".to_string(),
            "uci add dhcp host".to_string(),
            "uci commit".to_string(),
        ];
        let configs = raw_uci_configs(&raw);
        assert!(configs.contains("network"));
        assert!(configs.contains("dhcp"));
        assert_eq!(configs.len(), 2);
    }
}
