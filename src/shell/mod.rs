//! Every shell fragment the crate emits is built here; emitters compose these
//! primitives.

/// Wraps `s` in single quotes, escaping embedded quotes as `'\''`.
pub(crate) fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    push_escaped_single_quotes(&mut out, s);
    out.push('\'');
    out
}

/// Appends `s` escaped for an open single-quoted run.
pub(crate) fn push_escaped_single_quotes(out: &mut String, s: &str) {
    if !s.contains('\'') {
        out.push_str(s);
        return;
    }
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
}

/// `if {condition}; then {body}; fi`, one line so `set -e` aborts on a failing
/// body; `body` carries no trailing `;`.
pub(crate) fn guard(condition: &str, body: &str) -> String {
    format!("if {condition}; then {body}; fi")
}

/// A heredoc terminator that `body` cannot end: the marker grows until no line
/// of the body equals it. `lines()` strips `\r`, so this errs safe.
pub(crate) fn delimiter(prefix: &str, body: &str) -> String {
    let mut delimiter = prefix.to_string();
    while body.lines().any(|line| line == delimiter) {
        delimiter.push('_');
    }
    delimiter
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_wraps_and_escapes() {
        assert_eq!(quote("hello"), "'hello'");
        assert_eq!(quote("it's"), "'it'\\''s'");
        assert_eq!(quote(""), "''");
    }

    #[test]
    fn guard_wraps_one_line() {
        assert_eq!(
            guard("[ -x /bin/true ]", "/bin/true"),
            "if [ -x /bin/true ]; then /bin/true; fi"
        );
    }

    #[test]
    fn delimiter_avoids_the_body() {
        assert_eq!(delimiter("EOF", "plain"), "EOF");
        assert_eq!(delimiter("EOF", "a\nEOF\nb"), "EOF_");
        assert_eq!(delimiter("EOF", "a\nEOF_\nEOF\n"), "EOF__");
    }

    #[test]
    fn push_escaped_leaves_a_clean_string_untouched() {
        let mut out = String::new();
        push_escaped_single_quotes(&mut out, "a b$c");
        assert_eq!(out, "a b$c");
    }
}
