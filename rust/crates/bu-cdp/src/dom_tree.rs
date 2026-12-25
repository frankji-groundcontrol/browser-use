//! The page's nodes in one list, parents first.
//!
//! `DOM.getDocument` nests its answer as deep as the page does, two JSON levels per element.
//! `serde_json` reads 128 levels and Chrome writes 300, while its HTML parser nests 512 elements and
//! scripts any number. So this asks for the same nodes as a list, and nobody recurses into them.

use std::{borrow::Cow, collections::HashMap};

use anyhow::{Context, Result};
use chromiumoxide::{
    cdp::browser_protocol::dom::{BackendNodeId, EnableParams},
    Command, Method,
};
use serde::{Deserialize, Serialize};

use crate::BrowserPage;

/// Missing from chromiumoxide because it is deprecated. `DOMSnapshot`, its named successor, lists
/// slotted nodes below their slot and leaves out the insides of form controls.
#[derive(Debug, Serialize)]
struct GetFlattenedDocument {
    depth: i64,
    pierce: bool,
}

impl Method for GetFlattenedDocument {
    fn identifier(&self) -> Cow<'static, str> {
        "DOM.getFlattenedDocument".into()
    }
}

impl Command for GetFlattenedDocument {
    type Response = FlattenedDocument;
}

#[derive(Debug, Deserialize)]
struct FlattenedDocument {
    nodes: Vec<Node>,
}

impl BrowserPage {
    /// The page with its shadow roots, templates and frames, except frames of another process.
    pub(crate) async fn dom_tree(&self) -> Result<DomTree> {
        // The list, unlike `DOM.getDocument`, is refused until then.
        let enabled = self.page.execute(EnableParams::default()).await;
        enabled.context("failed to turn on the DOM domain")?;
        let everything = GetFlattenedDocument {
            depth: -1,
            pierce: true,
        };
        let listed = self.page.execute(everything).await;
        let listed = listed.context("failed to read flattened DOM")?;
        Ok(DomTree::new(listed.result.nodes))
    }
}

/// The parts of a DevTools `DOM.Node` that are used here.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Node {
    node_id: i64,
    pub(crate) parent_id: Option<i64>,
    pub(crate) backend_node_id: BackendNodeId,
    pub(crate) node_type: i64,
    pub(crate) node_name: String,
    pub(crate) local_name: String,
    pub(crate) node_value: String,
    pub(crate) attributes: Option<Vec<String>>,
    pub(crate) frame_id: Option<String>,
    // Chrome lists only children; these are inside their owner until `DomTree::new` lists them too.
    #[serde(default)]
    shadow_roots: Vec<Node>,
    content_document: Option<Box<Node>>,
    template_content: Option<Box<Node>>,
    #[serde(skip)]
    pub(crate) link: Link,
    /// Where its parent, host, frame element or template is in the list.
    #[serde(skip)]
    pub(crate) parent: Option<usize>,
    /// Where the nodes below it end.
    #[serde(skip)]
    pub(crate) end: usize,
}

/// What a node is to its parent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Link {
    #[default]
    Child,
    ShadowRoot,
    ContentDocument,
    TemplateContent,
}

/// Each node is followed by all nodes below it: children, then shadow roots, then the document of a
/// frame, then the content of a template.
#[derive(Debug)]
pub(crate) struct DomTree {
    pub(crate) nodes: Vec<Node>,
}

impl DomTree {
    /// Takes the nodes as Chrome lists them: siblings in order, parents after their children.
    pub(crate) fn new(listed: Vec<Node>) -> Self {
        let mut children: HashMap<i64, Vec<Node>> = HashMap::new();
        let mut waiting = Vec::new();
        for node in listed {
            match node.parent_id {
                Some(parent) => children.entry(parent).or_default().push(node),
                None => waiting.push(node),
            }
        }
        let mut nodes: Vec<Node> = Vec::new();
        while let Some(mut node) = waiting.pop() {
            let below = children.remove(&node.node_id).into_iter().flatten();
            let roots = std::mem::take(&mut node.shadow_roots).into_iter();
            let document = node.content_document.take();
            let template = node.template_content.take();
            let below = below
                .map(|child| (Link::Child, child))
                .chain(roots.map(|root| (Link::ShadowRoot, root)))
                .chain(document.map(|document| (Link::ContentDocument, *document)))
                .chain(template.map(|template| (Link::TemplateContent, *template)));
            let first = waiting.len();
            waiting.extend(below.map(|(link, child)| Node {
                link,
                parent: Some(nodes.len()),
                ..child
            }));
            waiting[first..].reverse();
            nodes.push(node);
        }
        for at in (0..nodes.len()).rev() {
            let end = nodes[at].end.max(at + 1);
            nodes[at].end = end;
            if let Some(parent) = nodes[at].parent {
                nodes[parent].end = nodes[parent].end.max(end);
            }
        }
        Self { nodes }
    }

    /// The node at `at` and those below it, in order. One that `enter` refuses is left out together
    /// with everything below it.
    pub(crate) fn walk<'a>(
        &'a self,
        at: usize,
        enter: impl Fn(&Node) -> bool + 'a,
    ) -> impl Iterator<Item = (usize, &'a Node)> + 'a {
        let mut next = at;
        let end = self.nodes.get(at).map_or(at, |node| node.end);
        std::iter::from_fn(move || {
            while next < end {
                let (at, node) = (next, &self.nodes[next]);
                if enter(node) {
                    next += 1;
                    return Some((at, node));
                }
                next = node.end;
            }
            None
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{DomTree, Link, Node};
    use serde_json::{json, Value};

    fn node(id: i64, parent: Option<i64>, more: Value) -> Node {
        let mut node = json!({
            "nodeId": id, "backendNodeId": id, "parentId": parent, "nodeType": 1,
            "nodeName": "", "localName": "", "nodeValue": "",
        });
        let fields = node.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        serde_json::from_value(node).unwrap()
    }

    fn ids<'a>(nodes: impl Iterator<Item = (usize, &'a Node)>) -> Vec<i64> {
        nodes.map(|(_, node)| node.node_id).collect()
    }

    #[test]
    fn nodes_follow_their_parents_in_document_order() {
        let inside = |id: i64| {
            json!({"nodeId": id, "backendNodeId": id, "nodeType": 11,
                   "nodeName": "", "localName": "", "nodeValue": ""})
        };
        let tree = DomTree::new(vec![
            node(3, Some(2), json!({})),
            node(2, Some(1), json!({})),
            node(6, Some(5), json!({})),
            node(8, Some(7), json!({})),
            node(10, Some(9), json!({})),
            node(4, Some(12), json!({})),
            node(
                12,
                Some(1),
                json!({"templateContent": inside(9), "contentDocument": inside(7), "shadowRoots": [inside(5)]}),
            ),
            node(11, Some(1), json!({})),
            node(1, None, json!({})),
        ]);
        assert_eq!(
            ids(tree.nodes.iter().enumerate()),
            [1, 2, 3, 12, 4, 5, 6, 7, 8, 9, 10, 11]
        );
        assert_eq!(ids(tree.walk(3, |_| true)), [12, 4, 5, 6, 7, 8, 9, 10]);
        assert_eq!(
            ids(tree.walk(0, |node| node.link != Link::ContentDocument)),
            [1, 2, 3, 12, 4, 5, 6, 9, 10, 11]
        );
        assert!(DomTree::new(vec![]).walk(0, |_| true).next().is_none());
    }
}
