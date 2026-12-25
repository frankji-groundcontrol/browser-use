//! Takes credentials out of provider error text, which quotes them back.

use std::sync::LazyLock;

use regex::{Captures, Regex};

const REDACTED: &str = "<credential>";
/// What an error may add to a transcript.
const MAX_CHARS: usize = 1_000;
/// Far more than is shown, so a key cut in half here is never part of it.
const MAX_SCANNED: usize = 64 * MAX_CHARS;

/// Keys by their issuer's prefix, whole or as a provider masks them
/// (`sk-proj-****kX0A`, `AIzaSy...Q2w`), AWS key ids and JWTs.
static KEYS: LazyLock<Regex> = LazyLock::new(|| {
    let prefix = r"(?:sk-ant-|sk-|sk_|rk_|bu_|gsk_|xai-|hf_|ghp_|gho_|ghs_|ghu_|github_pat_|glpat-|xox[abpr]-|nvapi-|pplx-|r8_|phc_|AIza)";
    Regex::new(&format!(
        r"(^|[^A-Za-z0-9])(?:{prefix}[A-Za-z0-9_-]{{0,64}}(?:\*{{2,}}|\.{{3}}|…)[A-Za-z0-9_.*…-]{{0,96}}|{prefix}[A-Za-z0-9_-]{{8,}}|(?:AKIA|ASIA)[0-9A-Z]{{16}}|eyJ[A-Za-z0-9_-]{{8,}}\.[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]*)?)"
    ))
    .expect("valid pattern")
});
/// The key a 401 quotes, whatever its form: `API key provided: 1234****5678`.
static KEY_PROVIDED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(api[ _-]?key(?: provided)?:\s*)[^\s'",;)]+"#).expect("valid pattern")
});
static AUTHORIZATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(authorization["']?\s*[=:]\s*["']?(?:bearer|basic)\s+)[^\s"'<>,;]+"#)
        .expect("valid pattern")
});
static BEARER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b((?:bearer|basic)\s+)([A-Za-z0-9._~+/=-]{8,})").expect("valid pattern")
});

/// `text` without `api_key` or anything shaped like a key, at most [`MAX_CHARS`] long.
pub(crate) fn scrub(text: &str, api_key: &str) -> String {
    let mut out: String = text.chars().take(MAX_SCANNED).collect();
    // A shorter one is a placeholder ("x", "ollama") that ordinary words contain.
    if api_key.len() >= 8 {
        out = out.replace(api_key, REDACTED);
    }
    let keep = format!("${{1}}{REDACTED}");
    let out = AUTHORIZATION.replace_all(&out, &keep);
    let out = BEARER.replace_all(&out, |found: &Captures| {
        // "Basic information" is prose; a token has a digit or a capital inside it.
        let token = &found[2];
        let is_token = token[1..].contains(|c: char| c.is_ascii_digit() || c.is_ascii_uppercase());
        format!("{}{}", &found[1], if is_token { REDACTED } else { token })
    });
    let out = KEYS.replace_all(&out, &keep);
    let out = KEY_PROVIDED.replace_all(&out, &keep);
    match out.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => format!("{}…", &out[..end]),
        None => out.into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_replaced_whole_or_masked() {
        for (text, kept, gone) in [
            ("401 - {'message': 'Incorrect API key provided: sk-...***...eeb', 'type': 'x'}", "'type': 'x'", "eeb"),
            ("Incorrect API key provided: sk-proj-****************kX0A. You can find your key at", "You can find your key", "kX0A"),
            ("Incorrect API key provided: 1234****5678.", "Incorrect API key provided", "5678"),
            ("bad key sk-abc12******************xyz9 used", "bad key", "xyz9"),
            ("API key AIzaSy...Q2w is invalid", "is invalid", "Q2w"),
            ("stored key bu_1234...abcd rejected", "rejected", "abcd"),
            ("(HTTP 401: Incorrect API key provided: dummy-key); check it", "provided: <credential>); check it", "dummy"),
            ("Your api key: ****f3a1 is invalid", "Your api key: <credential> is invalid", "f3a1"),
            ("keys sk-ant-api03-abcdefgh ghp_abcdefgh1234 end", "keys <credential> <credential> end", "abcdefgh"),
            ("aws AKIAIOSFODNN7EXAMPLE", "aws <credential>", "AKIA"),
            ("jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig", "jwt <credential>", "eyJ"),
            ("Authorization: Bearer example-token-1", "Authorization: Bearer <credential>", "example"),
            ("authorization: bearer abcdefghijklmnopqrst", "authorization: bearer <credential>", "abcdef"),
            ("sent Basic dXNlcjpwYXNzMTIz", "sent Basic <credential>", "dXNl"),
            ("key my-own-gateway-key refused", "key <credential> refused", "gateway"),
        ] {
            let out = scrub(text, "my-own-gateway-key");
            assert!(out.contains(kept) && !out.contains(gone), "{out}");
        }
    }

    #[test]
    fn ordinary_text_is_unchanged_and_long_text_is_cut() {
        for text in [
            "***important*** and sk-learn stay",
            "Basic information about the bearer capability",
            "the model `x` does not exist",
        ] {
            assert_eq!(scrub(text, "x"), text);
        }
        assert_eq!(scrub(&"é".repeat(5_000), "").chars().count(), MAX_CHARS + 1);
        // The key straddles the cut: it is replaced before the text is shortened.
        let straddling = format!("{} sk-abcdefghijkl", "a".repeat(MAX_CHARS - 5));
        assert!(!scrub(&straddling, "").contains("sk-"));
    }
}
