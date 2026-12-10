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

pub(crate) fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    push_escaped_single_quotes(&mut out, s);
    out.push('\'');
    out
}

/// Standard base64 with `=` padding, for inlining a binary `source` file.
pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(TABLE[(n >> 18) as usize & 0x3f] as char);
        out.push(TABLE[(n >> 12) as usize & 0x3f] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 0x3f] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 0x3f] as char
        } else {
            '='
        });
    }
    out
}

pub(crate) fn extract_package_name(file_name: &str) -> &str {
    let without_ext = file_name
        .strip_suffix(".ipk")
        .or_else(|| file_name.strip_suffix(".apk"))
        .unwrap_or(file_name);

    if file_name.ends_with(".ipk") || without_ext.contains('_') {
        without_ext.split('_').next().unwrap_or(without_ext)
    } else {
        let parts: Vec<&str> = without_ext.split('-').collect();
        let split_idx = parts
            .iter()
            .skip(1)
            .position(|p| p.as_bytes().first().is_some_and(u8::is_ascii_digit))
            .map_or(parts.len(), |i| i + 1);
        if split_idx == parts.len() {
            without_ext
        } else {
            let name_len =
                parts[..split_idx].iter().map(|p| p.len()).sum::<usize>() + split_idx - 1;
            &without_ext[..name_len]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_escaped_single_quotes_no_alloc() {
        let mut out = String::new();
        push_escaped_single_quotes(&mut out, "hello");
        assert_eq!(out, "hello");

        out.clear();
        push_escaped_single_quotes(&mut out, "it's");
        assert_eq!(out, "it'\\''s");
    }

    #[test]
    fn base64_encode_pads_like_the_standard() {
        for (input, expected) in [
            (b"".as_slice(), ""),
            (b"a".as_slice(), "YQ=="),
            (b"hello".as_slice(), "aGVsbG8="),
            (&[0x00, 0xff][..], "AP8="),
            (&[0xff, 0xfe, 0xfd][..], "//79"),
        ] {
            assert_eq!(base64_encode(input), expected);
        }
    }

    #[test]
    fn extract_package_name_from_file() {
        for (input, expected) in [
            ("luci-app-nlbwmon_0.3-1_all.ipk", "luci-app-nlbwmon"),
            ("luci-app-nlbwmon_0.3-1_all.apk", "luci-app-nlbwmon"),
            ("luci.ipk", "luci"),
            ("luci-app_1.0", "luci-app"),
            ("zlib-1.3.1-r1.apk", "zlib"),
            (
                "luci-theme-proton2025-1.2.9-r1.apk",
                "luci-theme-proton2025",
            ),
            ("3proxy-0.9.3-r1.apk", "3proxy"),
            ("foo-bar.apk", "foo-bar"),
            ("foo.apk", "foo"),
        ] {
            assert_eq!(extract_package_name(input), expected);
        }
    }
}
