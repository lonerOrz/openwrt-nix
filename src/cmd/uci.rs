pub(crate) fn get(key: &str) -> String {
    format!("uci -q get {key}")
}

pub(crate) fn get_quiet(key: &str) -> String {
    format!("uci -q get {key} >/dev/null 2>&1")
}

pub(crate) fn delete(key: &str) -> String {
    format!("uci -q delete {key}")
}

pub(crate) fn set_line(key: &str, value: &str) -> String {
    format!("uci set {key}={value}")
}

/// Shell variable holding the ID of the section `add_captured` created.
pub(crate) const ADDED_SECTION: &str = "_nuci_section";

/// Adds an anonymous section and stores its ID in `ADDED_SECTION`.
pub(crate) fn add_captured(config: &str, ty: &str) -> String {
    format!("{ADDED_SECTION}=$(uci add {config} {ty})")
}

pub(crate) fn add_list(key: &str, value: &str) -> String {
    format!("uci add_list {key}={value}")
}

pub(crate) fn commit(config: &str) -> String {
    format!("uci commit {config}")
}

/// `@type[N]` counts named sections too, so `delete @type[0]` in a loop takes a
/// named one with it. Delete the anonymous refs last-first so indices hold.
pub(crate) fn wipe_anonymous(config: &str, ty: &str) -> String {
    format!(
        "for s in $(uci show {config} | sed -n 's/^{config}\\.\\(@{ty}\\[[0-9]*\\]\\)=.*/\\1/p' | awk '{{a[NR]=$0}} END {{for (i=NR; i>0; i--) print a[i]}}'); do uci -q delete \"{config}.$s\"; done"
    )
}
