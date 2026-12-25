//! Accessibility roles, names and states, merged into the DOM nodes.

use std::{borrow::Cow, collections::HashMap};

use chromiumoxide::{cdp::browser_protocol::dom::BackendNodeId, Command, Method};
use serde::Serialize;
use serde_json::Value;

use crate::dom::{short_text, EnhancedNode};

/// Reads the tree as plain JSON. chromiumoxide 0.7's typed version fails as a whole
/// on a property name newer than it (`uninteresting`, in Chrome 159), and every role
/// was then missing.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GetFullAxTree {
    /// One document each; without it, the page's own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) frame_id: Option<String>,
}

impl Method for GetFullAxTree {
    fn identifier(&self) -> Cow<'static, str> {
        "Accessibility.getFullAXTree".into()
    }
}

impl Command for GetFullAxTree {
    type Response = Value;
}

pub(crate) fn merge_ax_tree(tree: &Value, nodes: &mut HashMap<i64, EnhancedNode>) {
    let compact = |text: &str| text.split_whitespace().collect::<String>();
    let secrets: Vec<String> = tree["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|ax_node| {
            let id = ax_node["backendDOMNodeId"].as_i64();
            id.and_then(|id| nodes.get(&id))
                .is_some_and(|node| node.secret_field)
        })
        .filter_map(|ax_node| Some(compact(&text(&ax_node["value"]["value"])?)))
        .filter(|secret| !secret.is_empty())
        .collect();
    for ax_node in tree["nodes"].as_array().into_iter().flatten() {
        let Some(backend_node_id) = ax_node["backendDOMNodeId"].as_i64() else {
            continue;
        };
        let enhanced = nodes.entry(backend_node_id).or_default();
        enhanced.backend_node_id = Some(BackendNodeId::new(backend_node_id));
        enhanced.ax_role = text(&ax_node["role"]["value"]);
        if enhanced.text.is_empty() {
            // The name of an element labelled by one around a field quotes the field's value.
            let quotes_secret =
                |name: &String| secrets.iter().any(|secret| compact(name).contains(secret));
            if let Some(name) = text(&ax_node["name"]["value"]).filter(|name| !quotes_secret(name))
            {
                enhanced.text = short_text(name);
            }
        }
        for property in ax_node["properties"].as_array().into_iter().flatten() {
            if let Some(name) = property["name"].as_str() {
                enhanced
                    .ax_properties
                    .insert(name.to_owned(), property["value"]["value"].clone());
            }
        }
    }
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        Value::Bool(value) => Some(value.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unknown_properties_do_not_cost_the_known_ones() {
        let tree = json!({"nodes": [
            {"nodeId": "1", "ignored": true},
            {"nodeId": "2", "backendDOMNodeId": 7,
             "role": {"type": "role", "value": "button"},
             "name": {"type": "computedString", "value": "Details"},
             "properties": [
                {"name": "uninteresting", "value": {"type": "boolean", "value": true}},
                {"name": "expanded", "value": {"type": "booleanOrUndefined", "value": false}}]},
        ]});
        let mut nodes = HashMap::new();
        merge_ax_tree(&tree, &mut nodes);
        assert_eq!(nodes.len(), 1);
        let node = &nodes[&7];
        assert_eq!(node.ax_role.as_deref(), Some("button"));
        assert_eq!(node.text, "Details");
        assert_eq!(node.ax_properties["expanded"], json!(false));
    }

    #[test]
    fn a_computed_name_never_quotes_a_secret() {
        let ax = |id: i64, name: &str, value: &str| {
            json!({"nodeId": id.to_string(), "backendDOMNodeId": id,
                   "name": {"type": "computedString", "value": name},
                   "value": {"type": "string", "value": value}})
        };
        let tree = json!({"nodes": [
            ax(1, "Card 4111 1111", ""), ax(2, "Card", "4111\u{a0}1111"), ax(3, "Pay", ""),
        ]});
        let secret_field = EnhancedNode {
            secret_field: true,
            ..Default::default()
        };
        let mut nodes = HashMap::from([(2, secret_field)]);
        merge_ax_tree(&tree, &mut nodes);
        let names = [1, 2, 3].map(|id| nodes[&id].text.as_str());
        assert_eq!(names, ["", "Card", "Pay"]);
    }
}
