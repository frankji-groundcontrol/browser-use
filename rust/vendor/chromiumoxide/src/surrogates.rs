//! Vendored change; see the note in Cargo.toml.

/// Replaces every unpaired UTF-16 surrogate escape in a JSON text with `\ufffd`.
///
/// Valid pairs, and a `\\u` that is an escaped backslash followed by a `u`, are left alone.
pub fn replace_lone_surrogates(json: String) -> String {
    if !json.contains("\\ud") && !json.contains("\\uD") {
        return json;
    }
    let mut bytes = json.into_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'\\' {
            at += 1;
            continue;
        }
        at += match escaped_unit(&bytes, at) {
            Some(0xD800..=0xDBFF)
                if matches!(escaped_unit(&bytes, at + 6), Some(0xDC00..=0xDFFF)) =>
            {
                12
            }
            Some(0xD800..=0xDFFF) => {
                bytes[at + 2..at + 6].copy_from_slice(b"fffd");
                6
            }
            Some(_) => 6,
            None => 2,
        };
    }
    String::from_utf8(bytes).expect("only ASCII hex digits were replaced")
}

/// The code unit of the `\uXXXX` escape starting at `at`.
fn escaped_unit(bytes: &[u8], at: usize) -> Option<u32> {
    let hex = bytes.get(at..at + 6)?.strip_prefix(b"\\u")?;
    hex.iter().try_fold(0, |unit, digit| {
        Some(unit * 16 + (*digit as char).to_digit(16)?)
    })
}
