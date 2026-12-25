//! Which deliveries are sent back to the model, and what counts as the delivered text.

use std::{path::Path, sync::LazyLock};

use bu_llm::ToolCall;
use regex::Regex;
use serde_json::Value;

use crate::prompt::{FINISH, FINISH_FROM_REPL};

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("valid pattern")
}

static MARKUP: LazyLock<Regex> = LazyLock::new(|| pattern("</?tool_call>"));
static DUMPS: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?s)^\s*(?:\w+\.)*dumps\(.*\)\s*$"));
/// Markdown link targets.
static LINK: LazyLock<Regex> = LazyLock::new(|| pattern(r"\]\(<?([^)\s>]+)>?\)"));
/// `basket_brief.md`
static FILE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"`([\w./-]+\.(?:md|csv|json|jsonl|txt|tsv|xlsx|html|zip|pdf|png|jpe?g))`")
});
static NOT_A_FILE: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)^(?:[a-z][\w+.-]*:|#|//)"));

pub(crate) fn is_delivery(call: &ToolCall) -> bool {
    matches!(call.name.as_str(), FINISH | FINISH_FROM_REPL)
}

/// A tool call written as text: it ran nothing and is no answer.
pub(crate) fn is_tool_markup(text: &str) -> bool {
    MARKUP.is_match(text)
}

/// Why the delivery at `at` is not the final answer: another one, or any later call, is in the
/// same reply. Models send a stub first and the real result after it.
pub(crate) fn shares_its_reply(calls: &[ToolCall], at: usize) -> Option<String> {
    let others: Vec<&str> = calls
        .iter()
        .enumerate()
        .filter(|(i, call)| *i > at || (*i < at && is_delivery(call)))
        .map(|(_, call)| call.name.as_str())
        .collect();
    (!others.is_empty()).then(|| {
        format!(
            "Not delivered: {} came in the same response as this {}, so it was not the final answer. Deliver once, in a \
             response with no tool call after the delivery: finish_from_repl with the existing records, or finish with \
             the full answer.",
            others.join(", "),
            calls[at].name
        )
    })
}

/// What is wrong with a delivered value: nothing in it, or links to files that were never written.
pub(crate) fn problem(value: &Value, workspace: &Path) -> Option<String> {
    let text = as_text(value);
    let what = if holds_nothing(value) {
        let start: String = text.chars().take(20).collect();
        format!("The result {start:?} is a placeholder, not the answer.")
    } else {
        let mut missing: Vec<&str> = LINK
            .captures_iter(&text)
            .chain(FILE.captures_iter(&text))
            .map(|found| found.get(1).expect("the pattern has a group").as_str())
            .filter(|target| !NOT_A_FILE.is_match(target))
            .filter(|target| {
                let name = target.split('#').next().unwrap_or_default();
                // An answer names a download by its file name.
                !workspace.join(name).exists() && !workspace.join("downloads").join(name).exists()
            })
            .collect();
        missing.sort_unstable();
        missing.dedup();
        if missing.is_empty() {
            return None;
        }
        missing.truncate(10);
        format!(
            "These linked files do not exist in the workspace: {}.",
            missing.join(", ")
        )
    };
    Some(format!(
        "{what} Deliver the actual result: finish_from_repl with the existing records, or finish with the full answer \
         inline. Do not repeat browser actions."
    ))
}

/// Empty lists and objects, null, and text without a letter or a digit. A number or a boolean is a
/// value.
fn holds_nothing(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(_) | Value::Number(_) => false,
        Value::String(text) => !text.contains(char::is_alphanumeric),
        Value::Array(items) => items.iter().all(holds_nothing),
        Value::Object(fields) => fields.values().all(holds_nothing),
    }
}

pub(crate) fn as_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Text delivered as the JSON literal of a string becomes the text itself: the tool recommends
/// `json.dumps(...)`, and models apply it to a string too. An answer that is a quotation keeps its
/// quotes.
pub(crate) fn unquoted(value: Value, expression: &str) -> Value {
    if let Value::String(text) = &value {
        let quoted = text.len() > 1 && text.starts_with('"') && text.ends_with('"');
        if quoted && (text.contains('\\') || DUMPS.is_match(expression)) {
            if let Ok(inner) = serde_json::from_str::<String>(text) {
                return Value::String(inner);
            }
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_dumped_text_is_the_text_and_a_quotation_keeps_its_quotes() {
        let quote = "\"Be yourself; everyone else is already taken.\"";
        for (value, expression, expected) in [
            (json!("a — b\nc").to_string(), "json.dumps(t)", "a — b\nc"),
            (json!("a\nb").to_string(), "dumped", "a\nb"),
            ("[1, 2]".to_owned(), "json.dumps(rows)", "[1, 2]"),
            (quote.to_owned(), "quote", quote),
            (json!(quote).to_string(), "dumps(quote)", quote),
            ("\"a\" and \\ \"b\"".to_owned(), "t", "\"a\" and \\ \"b\""),
            ("\"".to_owned(), "json.dumps(x)", "\""),
        ] {
            assert_eq!(unquoted(json!(value), expression), expected, "{expression}");
        }
        assert_eq!(unquoted(json!([1]), "rows"), json!([1]));
    }

    #[test]
    fn a_result_without_a_value_or_with_missing_files_is_a_problem() {
        let workspace = std::env::temp_dir().join(format!("bu-agent-guard-{}", std::process::id()));
        std::fs::create_dir_all(workspace.join("downloads")).unwrap();
        std::fs::write(workspace.join("out.csv"), "a").unwrap();
        std::fs::write(workspace.join("downloads/invoice.pdf"), "a").unwrap();
        for placeholder in [
            json!("..."),
            json!(""),
            json!(null),
            json!([]),
            json!({"authors": [{"name": " "}]}),
        ] {
            let what = problem(&placeholder, &workspace).unwrap();
            assert!(what.contains("is a placeholder, not the answer."), "{what}");
        }
        for fine in [
            json!("7"),
            json!("日本語"),
            json!(0),
            json!([false]),
            json!("See [out](out.csv#top), `out.csv`, `invoice.pdf` and [site](https://example.com), [up](#top)"),
        ] {
            assert_eq!(problem(&fine, &workspace), None, "{fine}");
        }
        let what = problem(&json!("[b](b.csv) `a.md` [b](<b.csv>)"), &workspace).unwrap();
        assert!(
            what.starts_with(
                "These linked files do not exist in the workspace: a.md, b.csv. Deliver"
            ),
            "{what}"
        );
        std::fs::remove_dir_all(workspace).unwrap();
    }
}
