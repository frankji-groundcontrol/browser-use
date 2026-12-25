use chromiumoxide::surrogates::replace_lone_surrogates;

#[test]
fn only_unpaired_surrogate_escapes_are_replaced() {
    for (json, want) in [
        (r#""cut \ud83d""#, "\"cut \u{fffd}\""),
        (r#""\udE00 low first""#, "\"\u{fffd} low first\""),
        (r#""\uD83D\uDE00""#, "\"\u{1f600}\""),
        (r#""\ud83d\ud83d\ude00""#, "\"\u{fffd}\u{1f600}\""),
        (r#""\ud83d\n\ud83d""#, "\"\u{fffd}\\n\u{fffd}\""),
        // An escaped backslash followed by the letters `ud83d`.
        (r#""\\ud83d""#, r#""\\ud83d""#),
        (r#""\\\ud83d""#, "\"\\\\\u{fffd}\""),
        ("\"é \\u00e9\"", "\"é é\""),
    ] {
        let fixed = replace_lone_surrogates(json.to_owned());
        let read: String = serde_json::from_str(&fixed).unwrap_or_else(|e| panic!("{json}: {e}"));
        let want: String = serde_json::from_str(want).unwrap();
        assert_eq!(read, want, "{json}");
    }
}
