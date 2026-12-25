//! Extra facts about indexed elements: accessibility states, the choice a
//! `<select>` shows, and file inputs that a styled button hides.

use std::collections::HashMap;

use serde_json::Value;

use crate::dom::{attr_value, node_tag, EnhancedNode, SelectorMapCandidate};
use crate::dom_tree::{DomTree, Link, Node};

/// States worth telling a caller, from a node's accessibility properties.
pub(crate) fn ax_states(properties: &HashMap<String, Value>) -> Vec<&'static str> {
    let on = |name: &str| properties.get(name) == Some(&Value::Bool(true));
    let mut states = Vec::new();
    // A tristate: "true", "false" or "mixed".
    if let Some(checked) = properties.get("checked") {
        states.push(if checked == "false" {
            "unchecked"
        } else {
            "checked"
        });
    }
    if properties.contains_key("expanded") {
        states.push(if on("expanded") {
            "expanded"
        } else {
            "collapsed"
        });
    }
    if on("selected") {
        states.push("selected");
    }
    // Chrome also flags aria-disabled, but only native `disabled` stops input,
    // and such an element is never focusable.
    if on("disabled") && !on("focusable") {
        states.push("disabled");
    }
    if on("focused") {
        states.push("focused");
    }
    states
}

/// The label a `<select>` shows. Its own text is every option label run together.
pub(crate) fn select_text(
    tree: &DomTree,
    select: usize,
    nodes: &HashMap<i64, EnhancedNode>,
) -> Option<String> {
    let options: Vec<_> = elements(tree, select, "option").collect();
    let label = |(at, _): &(usize, &Node)| {
        // Not through the shadow root: Chrome keeps a copy of the text there.
        tree.walk(*at, |node| node.link == Link::Child)
            .filter(|(_, node)| node.node_type == 3)
            .flat_map(|(_, node)| node.node_value.split_whitespace())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let selected = options.iter().find(|(_, option)| {
        nodes
            .get(option.backend_node_id.inner())
            .is_some_and(|node| node.option_selected)
    });
    let text = match selected {
        Some(option) => label(option),
        // Nothing chosen: the first option is often the placeholder.
        None => format!("{} ({} options)", label(options.first()?), options.len()),
    };
    (!text.is_empty()).then_some(text)
}

/// Adds the file inputs that have no index of their own, after everything visible.
///
/// Most upload widgets hide the real input behind a styled button. Its node still
/// takes files, so it needs an index.
pub(crate) fn add_hidden_file_inputs(tree: &DomTree, candidates: &mut Vec<SelectorMapCandidate>) {
    for (_, input) in elements(tree, 0, "input") {
        let is_file =
            attr_value(input, "type").is_some_and(|kind| kind.eq_ignore_ascii_case("file"));
        if !is_file
            || candidates
                .iter()
                .any(|candidate| candidate.is_node(input.backend_node_id))
        {
            continue;
        }
        let name = ["aria-label", "name", "id"]
            .into_iter()
            .find_map(|name| attr_value(input, name).filter(|value| !value.trim().is_empty()))
            .unwrap_or_default();
        candidates.push(SelectorMapCandidate::hidden_file_input(
            input.backend_node_id,
            name,
        ));
    }
}

/// Elements with `tag` from `at` down, through shadow roots and frames. Template
/// content is inert, so it is left out.
fn elements<'a>(
    tree: &'a DomTree,
    at: usize,
    tag: &'a str,
) -> impl Iterator<Item = (usize, &'a Node)> + 'a {
    tree.walk(at, |node| node.link != Link::TemplateContent)
        .filter(move |(_, node)| node.node_type == 1 && node_tag(node) == tag)
}

#[cfg(test)]
mod tests {
    use super::ax_states;
    use serde_json::json;

    #[test]
    fn states_follow_the_accessibility_properties() {
        for (properties, want) in [
            (json!({}), vec![]),
            (json!({"checked": "true"}), vec!["checked"]),
            (json!({"checked": "mixed"}), vec!["checked"]),
            (json!({"checked": "false"}), vec!["unchecked"]),
            (json!({"expanded": false}), vec!["collapsed"]),
            (
                json!({"expanded": true, "focusable": true}),
                vec!["expanded"],
            ),
            (json!({"selected": false}), vec![]),
            (json!({"disabled": true}), vec!["disabled"]),
            (json!({"disabled": true, "focusable": true}), vec![]),
            (
                json!({"selected": true, "focused": true}),
                vec!["selected", "focused"],
            ),
        ] {
            let map = serde_json::from_value(properties.clone()).unwrap();
            assert_eq!(ax_states(&map), want, "{properties}");
        }
    }
}
