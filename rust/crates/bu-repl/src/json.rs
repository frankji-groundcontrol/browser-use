//! JSON from Chrome and Python, where a page can put half a surrogate pair into any string.

use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct Head {
    id: u64,
}

/// Reads a value. serde_json refuses lone surrogate escapes such as `\ud83d`, which JavaScript
/// strings may hold; those become U+FFFD instead of losing the whole text. It also refuses more
/// than 128 levels, and numbers beyond a float.
pub(crate) fn value(text: &str) -> serde_json::Result<Value> {
    serde_json::from_str(text).or_else(|_| serde_json::from_str(&without_lone_surrogates(text)))
}

/// Reads a message. Of one that [`value`] refuses its `id` is left, and an `error` that says so:
/// somebody waits for it.
pub(crate) fn parse(text: &str) -> Option<Value> {
    value(text)
        .or_else(|error| {
            let Head { id } = serde_json::from_str(text)?;
            Ok::<_, serde_json::Error>(
                json!({ "id": id, "error": { "message": error.to_string() } }),
            )
        })
        .ok()
}

fn without_lone_surrogates(text: &str) -> String {
    let unit = |at: usize| {
        text.get(at..at + 6)
            .and_then(|escape| escape.strip_prefix("\\u"))
            .and_then(|hex| u16::from_str_radix(hex, 16).ok())
    };
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = text[at..].find('\\') {
        out.push_str(&text[at..at + found]);
        at += found;
        let taken = match unit(at) {
            Some(0xD800..=0xDBFF) if matches!(unit(at + 6), Some(0xDC00..=0xDFFF)) => 12,
            Some(0xD800..=0xDFFF) => {
                out.push('\u{FFFD}');
                at += 6;
                continue;
            }
            Some(_) => 6,
            // Any other escape is a backslash and one character, which may be a backslash itself.
            None => 1 + text[at + 1..].chars().next().map_or(0, char::len_utf8),
        };
        out.push_str(&text[at..at + taken]);
        at += taken;
    }
    out.push_str(&text[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lone_surrogates_do_not_lose_the_message() {
        let text = r#"{"a":"x\ud83dy","b":"\ud83d\ude42","c":"\\ud83d","d":"\ude42"}"#;
        let value = parse(text).unwrap();
        assert_eq!(value["a"], "x\u{FFFD}y");
        assert_eq!(value["b"], "\u{1F642}");
        assert_eq!(value["c"], "\\ud83d");
        assert_eq!(value["d"], "\u{FFFD}");
        assert!(parse("{\"a\":\"\\").is_none());
    }

    #[test]
    fn a_message_nested_too_deep_keeps_its_id() {
        let deep = |head: &str| format!("{{{head}\"x\":{}{}}}", "[".repeat(5000), "]".repeat(5000));
        let message = parse(&deep("\"id\":7,")).unwrap();
        assert_eq!(message["id"], 7);
        let error = message["error"]["message"].as_str().unwrap();
        assert!(error.starts_with("recursion limit exceeded"), "{error}");
        assert!(parse(&deep("")).is_none());
    }
}
