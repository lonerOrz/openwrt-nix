pub(crate) fn named_section_key(config: &str, name: &str) -> String {
    format!("{config}.{name}")
}

pub(crate) fn anonymous_section_key(config: &str, ty: &str, idx: usize) -> String {
    format!("{config}.@{ty}[{idx}]")
}

pub(crate) fn named_option_key(config: &str, name: &str, opt: &str) -> String {
    format!("{config}.{name}.{opt}")
}

pub(crate) fn anonymous_option_key(config: &str, ty: &str, idx: usize, opt: &str) -> String {
    format!("{config}.@{ty}[{idx}].{opt}")
}

/// Whether a `uci show` key refers to a named section root (`config.name`).
pub(crate) fn is_named_section_key(key: &str) -> bool {
    !key.contains('@') && !key.contains('[') && key.matches('.').count() == 1
}

/// Splits an anonymous `uci show` key into `(config, type)`; accepts
/// `config.@type[N]` and `config.@type[N].opt`, and rejects named keys.
pub(crate) fn anonymous_section_type(key: &str) -> Option<(&str, &str)> {
    let (config, rest) = key.split_once('.')?;
    if config.is_empty() {
        return None;
    }
    let rest = rest.strip_prefix('@')?;
    let open = rest.find('[')?;
    let close = open + rest[open..].find(']')?;
    let ty = &rest[..open];
    if ty.is_empty() {
        return None;
    }
    let tail = &rest[close + 1..];
    if !tail.is_empty() && !tail.starts_with('.') {
        return None;
    }
    Some((config, ty))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_named_and_anonymous_keys() {
        assert_eq!(named_section_key("network", "lan"), "network.lan");
        assert_eq!(
            anonymous_section_key("system", "system", 0),
            "system.@system[0]"
        );
        assert_eq!(
            named_option_key("network", "lan", "proto"),
            "network.lan.proto"
        );
        assert_eq!(
            anonymous_option_key("system", "system", 0, "hostname"),
            "system.@system[0].hostname"
        );
    }

    #[test]
    fn classifies_named_vs_anonymous() {
        assert!(is_named_section_key("network.lan"));
        assert!(is_named_section_key("wireless.default_radio0"));
        assert!(!is_named_section_key("system.@system[0]"));
        assert!(!is_named_section_key("config.@type[2]"));
        assert!(!is_named_section_key("network.lan.proto"));
        assert!(!is_named_section_key("network.lan.foo"));
    }

    #[test]
    fn parses_anonymous_section_type() {
        assert_eq!(
            anonymous_section_type("system.@system[0]"),
            Some(("system", "system"))
        );
        assert_eq!(
            anonymous_section_type("system.@system[0].hostname"),
            Some(("system", "system"))
        );
        assert_eq!(
            anonymous_section_type("firewall.@zone[12].name"),
            Some(("firewall", "zone"))
        );
    }

    #[test]
    fn rejects_non_anonymous_keys() {
        assert_eq!(anonymous_section_type("network.lan"), None);
        assert_eq!(anonymous_section_type("network.lan.proto"), None);
        assert_eq!(anonymous_section_type(".@type[0]"), None);
        assert_eq!(anonymous_section_type("config.@type"), None);
        assert_eq!(anonymous_section_type(""), None);
    }
}
