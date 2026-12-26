//! Three-tree DOM fusion (DOM + DOMSnapshot + AX), interactive detection,
//! and paint-order / bounding-box filtering for the live selector map.

use std::collections::{HashMap, HashSet};

use chromiumoxide::cdp::browser_protocol::{
    dom::BackendNodeId,
    dom_snapshot::{
        ArrayOfStrings, CaptureSnapshotReturns, NodeTreeSnapshot, Rectangle, StringIndex,
    },
};

use crate::dom_tree::{DomTree, Link, Node};
use crate::element_info::{ax_states, select_text};
use crate::geometry::{Rect, RectUnion, CONTAINMENT_THRESHOLD};
use crate::SelectorMapElement;

pub(crate) const REQUIRED_COMPUTED_STYLES: &[&str] = &[
    "display",
    "visibility",
    "opacity",
    "background-color",
    "cursor",
    "pointer-events",
    "position",
    "overflow-y",
];
#[derive(Debug, Clone, Default)]
pub(crate) struct EnhancedNode {
    pub(crate) backend_node_id: Option<BackendNodeId>,
    pub(crate) tag: String,
    pub(crate) attributes: HashMap<String, String>,
    pub(crate) text: String,
    pub(crate) ax_role: Option<String>,
    pub(crate) ax_properties: HashMap<String, serde_json::Value>,
    pub(crate) computed_styles: HashMap<String, String>,
    pub(crate) bounds: Option<Rect>,
    /// The part of `bounds` that shows through the scroll boxes around it; `None` is all of it.
    pub(crate) shown: Option<Rect>,
    pub(crate) paint_order: Option<i64>,
    pub(crate) has_js_click_listener: bool,
    /// Frame that owns the DOMSnapshot document this node's `bounds` came from.
    /// `bounds` are frame-LOCAL, so only rects sharing this id share a coordinate
    /// space and may be compared geometrically.
    pub(crate) document_frame_id: Option<String>,
    /// Live value of an `<input>`/`<textarea>`, which the `value` attribute misses
    /// once JavaScript, autofill, or a framework has set it. Never populated for
    /// sensitive fields — see [`is_sensitive_input`].
    pub(crate) input_value: Option<String>,
    /// Live checked state of a checkbox or radio, which the `checked` attribute
    /// misses once JavaScript has changed it.
    pub(crate) input_checked: Option<bool>,
    /// Whether this `<option>` is the one its `<select>` currently shows.
    pub(crate) option_selected: bool,
    /// This field holds a secret; see [`is_secret_field`].
    pub(crate) secret_field: bool,
}
/// Input types whose live value never enters the snapshot, so it cannot reach a
/// caller, a log, or an LLM prompt by any later serialization.
const SENSITIVE_INPUT_TYPES: &[&str] = &["password", "file", "hidden"];

/// `autocomplete` tokens marking payment, one-time-code, and password fields.
/// `cc-` covers the whole `cc-number`/`cc-csc`/`cc-exp` family.
const SENSITIVE_AUTOCOMPLETE_PREFIXES: &[&str] =
    &["cc-", "one-time-code", "current-password", "new-password"];

/// Substrings of an element's `name`/`id`/`placeholder`/`aria-label` that mark a
/// password or card-security field. This is what is left once a "show password"
/// toggle has flipped `type` to `text` and nothing earlier recorded the field.
/// It deliberately over-matches: hiding a harmless value costs a re-read, leaking
/// a credential does not have an undo.
const SENSITIVE_NAME_MARKERS: &[&str] = &["password", "passwd", "pwd", "passcode", "cvv", "cvc"];

/// Inputs nobody types a secret into, whatever they are called:
/// `<input type=submit name=change_password value="Change password">`.
const UNTYPED_INPUT_TYPES: &[&str] = &[
    "button", "checkbox", "file", "hidden", "image", "radio", "reset", "submit",
];

/// Longest live `value` kept, in characters. A pasted document in a textarea
/// should not be able to flood `browser_get_state`.
const MAX_LIVE_VALUE_CHARS: usize = 200;
/// Longest text of an element, in characters.
const MAX_TEXT_CHARS: usize = 80;
const MAX_IMAGE_ATTRIBUTE_CHARS: usize = 4096;
const MAX_IMAGE_CONTEXTS: usize = 3;
const MAX_IMAGE_DESCENDANTS: usize = 100;

#[derive(Debug, Clone)]
pub(crate) struct SelectorMapCandidate {
    backend_node_id: BackendNodeId,
    tag: String,
    text: String,
    href: Option<String>,
    bounds: Rect,
    value: Option<String>,
    checked: Option<bool>,
    states: Vec<&'static str>,
    hidden: bool,
}

impl SelectorMapCandidate {
    fn backend_node_id_value(&self) -> i64 {
        *self.backend_node_id.inner()
    }

    pub(crate) fn is_node(&self, backend_node_id: BackendNodeId) -> bool {
        self.backend_node_id == backend_node_id
    }

    pub(crate) fn hidden_file_input(backend_node_id: BackendNodeId, name: &str) -> Self {
        Self {
            backend_node_id,
            tag: "input".to_owned(),
            text: short_text(name.to_owned()),
            href: None,
            bounds: Rect::default(),
            value: None,
            checked: None,
            states: Vec::new(),
            hidden: true,
        }
    }

    pub(crate) fn into_element(self, index: usize) -> SelectorMapElement {
        SelectorMapElement {
            index,
            backend_node_id: self.backend_node_id,
            tag: self.tag,
            text: self.text,
            href: self.href,
            x: self.bounds.x + self.bounds.width / 2.0,
            y: self.bounds.y + self.bounds.height / 2.0,
            value: self.value,
            checked: self.checked,
            states: self.states,
            hidden: self.hidden,
        }
    }
}

/// Adds every node to `nodes`. `sensitive_seen` is as in [`merge_snapshot`].
pub(crate) fn collect_enhanced_dom_nodes(
    tree: &DomTree,
    nodes: &mut HashMap<i64, EnhancedNode>,
    sensitive_seen: &HashSet<i64>,
) {
    for (at, node) in tree.nodes.iter().enumerate() {
        let backend_node_id = *node.backend_node_id.inner();
        let tag = node_tag(node);
        let attributes = node_attributes(node);
        let text = if node.node_type == 1 {
            short_text(node_label(tree, at, sensitive_seen))
        } else if node.node_type == 3 {
            short_text(node.node_value.trim().to_owned())
        } else {
            String::new()
        };

        let enhanced = nodes.entry(backend_node_id).or_default();
        enhanced.backend_node_id = Some(node.backend_node_id);
        enhanced.secret_field = is_secret_field(node, sensitive_seen);
        if !tag.is_empty() {
            enhanced.tag = tag;
        }
        if !attributes.is_empty() {
            enhanced.attributes = attributes;
        }
        if !text.is_empty() {
            enhanced.text = text;
        }
    }
}

/// Whether what this element holds is a password, a one-time code or payment data, by its
/// attributes now or in an earlier snapshot.
fn is_secret_field(node: &Node, sensitive_seen: &HashSet<i64>) -> bool {
    let kind = attr_value(node, "type").unwrap_or_default();
    let holds_value = match node_tag(node).as_str() {
        "input" => !UNTYPED_INPUT_TYPES
            .iter()
            .any(|untyped| kind.eq_ignore_ascii_case(untyped)),
        "textarea" | "select" => true,
        _ => attr_value(node, "contenteditable").is_some_and(|value| value != "false"),
    };
    holds_value
        && (sensitive_seen.contains(node.backend_node_id.inner())
            || node
                .attributes
                .iter()
                .flat_map(|attributes| attributes.chunks_exact(2))
                .any(|pair| attribute_is_sensitive(&pair[0], &pair[1])))
}

/// `sensitive_seen` is the backend node ids of this target that looked sensitive
/// in any earlier snapshot. A reveal toggle can later flip a password field to
/// `type=text`, leaving nothing in the attributes to recognise it by, so a node
/// stays redacted once seen. A stale id only ever hides a value, never shows one.
pub(crate) fn merge_snapshot(
    snapshot: &CaptureSnapshotReturns,
    fallback_scroll_x: f64,
    fallback_scroll_y: f64,
    nodes: &mut HashMap<i64, EnhancedNode>,
    sensitive_seen: &mut HashSet<i64>,
) {
    for document in &snapshot.documents {
        // DOMSnapshot often omits (or zeroes) the per-document scroll offset; fall
        // back to the live main-frame scroll so bounds normalize to the viewport —
        // otherwise a scrolled-into-view element is wrongly filtered as off-screen.
        let scroll_x = document
            .scroll_offset_x
            .filter(|value| *value != 0.0)
            .unwrap_or(fallback_scroll_x);
        let scroll_y = document
            .scroll_offset_y
            .filter(|value| *value != 0.0)
            .unwrap_or(fallback_scroll_y);

        let Some(backend_node_ids) = &document.nodes.backend_node_id else {
            continue;
        };
        let document_frame_id = snapshot_string(snapshot, document.frame_id).map(str::to_owned);
        let live_values = live_input_values(snapshot, &document.nodes, sensitive_seen);
        let live_checked = live_checked_indices(&document.nodes);
        for node_index in document
            .nodes
            .option_selected
            .iter()
            .flat_map(|options| &options.index)
        {
            if let Some(id) = usize::try_from(*node_index)
                .ok()
                .and_then(|index| backend_node_ids.get(index))
            {
                nodes.entry(*id.inner()).or_default().option_selected = true;
            }
        }

        for (node_index, backend_node_id) in backend_node_ids.iter().enumerate() {
            let backend_node_id_value = *backend_node_id.inner();
            let enhanced = nodes.entry(backend_node_id_value).or_default();
            enhanced.backend_node_id = Some(*backend_node_id);
            enhanced.document_frame_id = document_frame_id.clone();

            if enhanced.tag.is_empty() {
                if let Some(tag) = document
                    .nodes
                    .node_name
                    .as_ref()
                    .and_then(|names| names.get(node_index))
                    .and_then(|index| snapshot_string(snapshot, *index))
                {
                    enhanced.tag = tag.to_ascii_lowercase();
                }
            }

            if enhanced.text.is_empty() {
                if let Some(text) = document
                    .nodes
                    .node_value
                    .as_ref()
                    .and_then(|values| values.get(node_index))
                    .and_then(|index| snapshot_string(snapshot, *index))
                    .filter(|text| !text.trim().is_empty())
                {
                    enhanced.text = short_text(text.trim().to_owned());
                }
            }

            if enhanced.attributes.is_empty() {
                if let Some(attributes) = document
                    .nodes
                    .attributes
                    .as_ref()
                    .and_then(|attributes| attributes.get(node_index))
                {
                    enhanced.attributes = snapshot_attributes(snapshot, attributes);
                }
            }

            // Live form state, which the DOM attributes do not carry: JavaScript,
            // autofill, and framework bindings set the element property and leave
            // the attribute stale, so a pre-filled field otherwise reads as empty
            // and a JS-toggled checkbox reports the wrong state (upstream #5647).
            //
            // Each field is reported only where it means something. `inputChecked`
            // covers the whole document, so without the type test every text input
            // would claim `checked: false`; and a checkbox's value is the constant
            // "on", which says nothing its checked state doesn't.
            let is_toggle = enhanced
                .attributes
                .get("type")
                .is_some_and(|value| is_toggle_type(value));
            if !is_toggle {
                if let Some(value) = live_values.get(&node_index) {
                    enhanced.input_value = Some(value.clone());
                }
            } else if let Some(checked) = live_checked.as_ref() {
                enhanced.input_checked = Some(checked.contains(&node_index));
            }
        }

        for (layout_index, node_index) in document.layout.node_index.iter().enumerate() {
            let Ok(node_index) = usize::try_from(*node_index) else {
                continue;
            };
            let Some(backend_node_id) = backend_node_ids.get(node_index) else {
                continue;
            };

            let enhanced = nodes.entry(*backend_node_id.inner()).or_default();
            enhanced.backend_node_id = Some(*backend_node_id);

            if let Some(styles) = document.layout.styles.get(layout_index) {
                enhanced.computed_styles = snapshot_computed_styles(snapshot, styles);
            }

            if let Some(bounds) = document
                .layout
                .bounds
                .get(layout_index)
                .and_then(rect_from_snapshot)
            {
                enhanced.bounds = Some(Rect {
                    x: bounds.x - scroll_x,
                    y: bounds.y - scroll_y,
                    width: bounds.width,
                    height: bounds.height,
                });
            }

            if let Some(paint_order) = document
                .layout
                .paint_orders
                .as_ref()
                .and_then(|paint_orders| paint_orders.get(layout_index))
            {
                enhanced.paint_order = Some(*paint_order);
            }

            if enhanced.text.is_empty() {
                if let Some(text) = document
                    .layout
                    .text
                    .get(layout_index)
                    .and_then(|index| snapshot_string(snapshot, *index))
                    .filter(|text| !text.trim().is_empty())
                {
                    enhanced.text = short_text(text.trim().to_owned());
                }
            }
        }
    }
}

/// Live `<input>`/`<textarea>` values keyed by snapshot node index.
///
/// DOMSnapshot reports these in the sparse `inputValue`/`textValue` arrays rather
/// than in `attributes`. Sensitive fields are filtered out here, before the value
/// is ever stored, so no later change to how nodes are serialized can leak one.
fn live_input_values(
    snapshot: &CaptureSnapshotReturns,
    nodes: &NodeTreeSnapshot,
    sensitive_seen: &mut HashSet<i64>,
) -> HashMap<usize, String> {
    let backend_ids = nodes.backend_node_id.as_deref().unwrap_or_default();
    // Record every sensitive-looking node, empty ones included: the value is
    // typed after this snapshot, and the type may flip after that.
    for (node_index, attributes) in nodes.attributes.iter().flatten().enumerate() {
        if attributes_are_sensitive(snapshot, attributes) {
            if let Some(id) = backend_ids.get(node_index) {
                sensitive_seen.insert(*id.inner());
            }
        }
    }

    let mut values = HashMap::new();
    for rare in [nodes.input_value.as_ref(), nodes.text_value.as_ref()]
        .into_iter()
        .flatten()
    {
        for (node_index, string_index) in rare.index.iter().zip(rare.value.iter()) {
            let Ok(node_index) = usize::try_from(*node_index) else {
                continue;
            };
            let seen_sensitive = backend_ids
                .get(node_index)
                .is_some_and(|id| sensitive_seen.contains(id.inner()));
            if seen_sensitive || is_sensitive_input(snapshot, nodes, node_index) {
                continue;
            }
            if let Some(value) = snapshot_string(snapshot, *string_index) {
                values.insert(node_index, cap_live_value(value));
            }
        }
    }
    values
}

/// Snapshot indices of checked checkboxes and radios.
///
/// `None` when the snapshot omits `inputChecked` entirely, which has to stay
/// distinct from "present but empty": the latter means every box is unchecked.
fn live_checked_indices(nodes: &NodeTreeSnapshot) -> Option<HashSet<usize>> {
    let rare = nodes.input_checked.as_ref()?;
    Some(
        rare.index
            .iter()
            .filter_map(|index| usize::try_from(*index).ok())
            .collect(),
    )
}

/// True for password, file, and hidden inputs, for payment, one-time-code, and
/// password autocomplete fields, and for any node whose attributes are missing.
///
/// Reads the snapshot's own attribute array rather than the merged node, because
/// this has to hold before anything is written to [`EnhancedNode`].
fn is_sensitive_input(
    snapshot: &CaptureSnapshotReturns,
    nodes: &NodeTreeSnapshot,
    node_index: usize,
) -> bool {
    let Some(attributes) = nodes
        .attributes
        .as_ref()
        .and_then(|attributes| attributes.get(node_index))
    else {
        // No attribute record means the type cannot be checked, so fail closed.
        return true;
    };

    attributes_are_sensitive(snapshot, attributes)
}

/// [`attribute_is_sensitive`] over one node's flat name/value string indices.
fn attributes_are_sensitive(
    snapshot: &CaptureSnapshotReturns,
    attributes: &ArrayOfStrings,
) -> bool {
    attributes
        .inner()
        .chunks_exact(2)
        .filter_map(|chunk| {
            Some((
                snapshot_string(snapshot, chunk[0])?,
                snapshot_string(snapshot, chunk[1])?,
            ))
        })
        .any(|(name, value)| attribute_is_sensitive(name, value))
}

/// True when a single attribute marks its element as holding a secret.
///
/// `autocomplete` is a space-separated token list in which section and
/// `billing`/`shipping` tokens may precede the field name, so each token is tested
/// on its own: `billing cc-number` is a card field even though the string does
/// not start with `cc-`.
fn attribute_is_sensitive(name: &str, value: &str) -> bool {
    match name.to_ascii_lowercase().as_str() {
        "type" => SENSITIVE_INPUT_TYPES
            .iter()
            .any(|sensitive| value.eq_ignore_ascii_case(sensitive)),
        "autocomplete" => value.split_ascii_whitespace().any(|token| {
            let token = token.to_ascii_lowercase();
            SENSITIVE_AUTOCOMPLETE_PREFIXES
                .iter()
                .any(|prefix| token.starts_with(prefix))
        }),
        "name" | "id" | "placeholder" | "aria-label" => {
            let value = value.to_ascii_lowercase();
            SENSITIVE_NAME_MARKERS
                .iter()
                .any(|marker| value.contains(marker))
        }
        _ => false,
    }
}

/// HTML `type` values are ASCII case-insensitive, so `CHECKBOX` is a checkbox.
fn is_toggle_type(value: &str) -> bool {
    value.eq_ignore_ascii_case("checkbox") || value.eq_ignore_ascii_case("radio")
}

/// Bounds a live value to [`MAX_LIVE_VALUE_CHARS`] on a character boundary,
/// marking the cut so a truncated value is not mistaken for the whole one.
fn cap_live_value(value: &str) -> String {
    let mut chars = value.chars();
    let mut capped: String = chars.by_ref().take(MAX_LIVE_VALUE_CHARS).collect();
    if chars.next().is_some() {
        capped.push('…');
    }
    capped
}

pub(crate) fn visible_backend_node_ids(nodes: &HashMap<i64, EnhancedNode>) -> Vec<BackendNodeId> {
    nodes
        .values()
        .filter(|node| is_visible_enhanced_node(node))
        .filter_map(|node| node.backend_node_id)
        .collect()
}

pub(crate) fn collect_interactive_elements(
    tree: &DomTree,
    enhanced_nodes: &HashMap<i64, EnhancedNode>,
    elements: &mut Vec<SelectorMapCandidate>,
) {
    let mut next = 0;
    while let Some(node) = tree.nodes.get(next) {
        let at = next;
        next += 1;
        if node.node_type != 1 {
            continue;
        }
        let Some(enhanced) = enhanced_nodes.get(node.backend_node_id.inner()) else {
            continue;
        };
        if is_visible_enhanced_node(enhanced) && is_interactive_enhanced_node(enhanced) {
            if let (Some(backend_node_id), Some(bounds)) =
                (enhanced.backend_node_id, enhanced.bounds)
            {
                let mut text = enhanced.text.clone();
                if enhanced.tag == "select" && !enhanced.secret_field {
                    text = select_text(tree, at, enhanced_nodes).unwrap_or(text);
                }
                let image_context = image_context(tree, at);
                if !image_context.is_empty() {
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push_str(&image_context);
                }
                elements.push(SelectorMapCandidate {
                    backend_node_id,
                    tag: enhanced.tag.clone(),
                    text,
                    href: enhanced.attributes.get("href").cloned(),
                    bounds,
                    value: enhanced.input_value.clone(),
                    checked: enhanced.input_checked,
                    states: ax_states(&enhanced.ax_properties),
                    hidden: false,
                });
            }
        }
        // Its parts show what it holds: the editor inside an input, the chosen option.
        if enhanced.secret_field {
            next = node.end;
        }
    }
}

/// Without this the rows scrolled out of a list count as lying over what is above the list.
pub(crate) fn clip_to_scroll_boxes(tree: &DomTree, enhanced: &mut HashMap<i64, EnhancedNode>) {
    // The box that clips what is below each node.
    let mut boxes: Vec<Option<Rect>> = Vec::with_capacity(tree.nodes.len());
    for node in &tree.nodes {
        // The bounds in a frame count from its own corner.
        let around = node.parent.filter(|_| node.link != Link::ContentDocument);
        let mut clip = around.and_then(|parent| boxes[parent]);
        if let Some(element) = enhanced.get_mut(node.backend_node_id.inner()) {
            let style = |name: &str| element.computed_styles.get(name).map_or("", String::as_str);
            if style("position") == "fixed" {
                clip = None;
            }
            let clips = !matches!(style("overflow-y"), "" | "visible")
                && !matches!(element.tag.as_str(), "html" | "body");
            element.shown = clip.and_then(|clip| Some(element.bounds?.intersection(clip)));
            if clips {
                clip = element.shown.or(element.bounds).or(clip);
            }
        }
        boxes.push(clip);
    }
}

/// Drops interactive candidates fully covered by higher-painted opaque elements
/// (e.g. a button under a full-screen modal backdrop). Mirrors Python's PaintOrderRemover.
pub(crate) fn apply_paint_order_occlusion_filter(
    candidates: &mut Vec<SelectorMapCandidate>,
    enhanced: &HashMap<i64, EnhancedNode>,
) {
    // Opaque occluders sorted front-to-back (highest paint order first).
    let mut occluders: Vec<(i64, Option<&str>, Rect)> = enhanced
        .values()
        .filter(|node| is_opaque_enhanced_node(node))
        .filter_map(|node| {
            Some((
                node.paint_order?,
                node.document_frame_id.as_deref(),
                node.shown.or(node.bounds)?,
            ))
        })
        .filter(|(_, _, rect)| !rect.is_empty())
        .collect();
    occluders.sort_by(|a, b| b.0.cmp(&a.0));

    candidates.retain(|candidate| {
        let node = enhanced.get(&candidate.backend_node_id_value());
        let candidate_paint = node.and_then(|node| node.paint_order).unwrap_or(i64::MIN);
        let candidate_document = node.and_then(|node| node.document_frame_id.as_deref());
        let mut union = RectUnion::default();
        for (paint_order, document, rect) in &occluders {
            // Only elements painted strictly above the candidate can occlude it.
            if *paint_order <= candidate_paint {
                break;
            }
            // DOMSnapshot bounds are frame-local, so rects from another document
            // are in a different coordinate space and overlap only by coincidence.
            // Without this, a top-document header culls everything in every iframe.
            if *document != candidate_document {
                continue;
            }
            // Only for speed: each one kept costs the next ones time.
            if !rect.intersects(candidate.bounds) {
                continue;
            }
            union.add(*rect);
            if union.contains(candidate.bounds) {
                return false;
            }
        }
        true
    });
}

/// Collapses a candidate that is >=99% contained inside a propagating interactive
/// parent (a/button/[role=button|link|combobox]) into that parent — a button
/// wrapping icon+text yields one index. Mirrors Python's _apply_bounding_box_filtering.
/// Collapses candidates contained in a propagating interactive ANCESTOR into
/// that ancestor. Mirrors Python's `_apply_bounding_box_filtering`: bounds
/// propagate DOWN the DOM tree (ancestor -> descendant only), never across
/// siblings, so a stretched-link sibling cannot drop a sibling button.
pub(crate) fn apply_bounding_box_containment_filter(
    tree: &DomTree,
    enhanced: &HashMap<i64, EnhancedNode>,
    candidates: &mut Vec<SelectorMapCandidate>,
) {
    let mut excluded: HashSet<i64> = HashSet::new();
    // What each node passes on to the nodes below it.
    let mut propagated: Vec<Option<Rect>> = Vec::with_capacity(tree.nodes.len());
    for node in &tree.nodes {
        let mut bounds = node.parent.and_then(|parent| propagated[parent]);
        if node.node_type == 1 {
            let backend_node_id = *node.backend_node_id.inner();
            if bounds.is_some_and(|bounds| should_exclude_child(backend_node_id, enhanced, bounds))
            {
                excluded.insert(backend_node_id);
            }
            // A propagating element starts new bounds for its whole subtree (even if it
            // was itself excluded).
            bounds = enhanced
                .get(&backend_node_id)
                .filter(|node| is_propagating_element(node))
                .and_then(|node| node.bounds)
                .or(bounds);
        }
        propagated.push(bounds);
    }
    candidates.retain(|candidate| !excluded.contains(&candidate.backend_node_id_value()));
}

/// Mirrors Python's `_should_exclude_child`: exclude a contained descendant
/// unless it independently warrants its own index.
fn should_exclude_child(
    backend_node_id: i64,
    enhanced: &HashMap<i64, EnhancedNode>,
    parent_bounds: Rect,
) -> bool {
    let Some(node) = enhanced.get(&backend_node_id) else {
        return false;
    };
    let Some(child_bounds) = node.bounds else {
        return false;
    };
    if child_bounds.area() <= 0.0 {
        return false;
    }
    if parent_bounds.intersection_area(child_bounds) / child_bounds.area() < CONTAINMENT_THRESHOLD {
        return false;
    }

    // Exception rules — keep the child even though it is contained:
    if matches!(node.tag.as_str(), "input" | "select" | "textarea" | "label") {
        return false;
    }
    if is_propagating_element(node) {
        return false;
    }
    if node.attributes.contains_key("onclick") {
        return false;
    }
    if node
        .attributes
        .get("aria-label")
        .is_some_and(|value| !value.trim().is_empty())
    {
        return false;
    }
    if node.attributes.get("role").is_some_and(|role| {
        matches!(
            role.as_str(),
            "button" | "link" | "checkbox" | "radio" | "tab" | "menuitem" | "option"
        )
    }) {
        return false;
    }

    true
}

/// Mirrors Python's PROPAGATING_ELEMENTS + `_is_propagating_element`. Uses the
/// `role` ATTRIBUTE only (not the AX role); `role=link` and `<select>` are
/// intentionally NOT propagating.
fn is_propagating_element(node: &EnhancedNode) -> bool {
    let role = node.attributes.get("role").map(String::as_str);
    matches!(
        (node.tag.as_str(), role),
        ("a", _)
            | ("button", _)
            | ("div", Some("button"))
            | ("div", Some("combobox"))
            | ("span", Some("button"))
            | ("span", Some("combobox"))
            | ("input", Some("combobox"))
    )
}

/// An element occludes what is behind it iff its background is not fully
/// transparent AND opacity >= 0.8 — mirrors Python's PaintOrderRemover, which
/// skips occluders whose background is exactly `rgba(0, 0, 0, 0)` or opacity < 0.8.
fn is_opaque_enhanced_node(node: &EnhancedNode) -> bool {
    let opacity = node
        .computed_styles
        .get("opacity")
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(1.0);
    if opacity < 0.8 {
        return false;
    }
    node.computed_styles
        .get("background-color")
        .is_some_and(|background| background != "rgba(0, 0, 0, 0)")
}

pub(crate) fn is_click_like_event(event_type: &str) -> bool {
    matches!(
        event_type,
        "click" | "mousedown" | "mouseup" | "pointerdown" | "pointerup"
    )
}

fn is_interactive_enhanced_node(node: &EnhancedNode) -> bool {
    node.has_js_click_listener
        || node.ax_role.as_deref().is_some_and(is_interactive_ax_role)
        || is_interactive_tag(&node.tag)
        || node.attributes.contains_key("onclick")
        || node.attributes.contains_key("contenteditable")
        || node
            .attributes
            .get("tabindex")
            .and_then(|value| value.trim().parse::<i64>().ok())
            .is_some_and(|tabindex| tabindex >= 0)
}

fn is_visible_enhanced_node(node: &EnhancedNode) -> bool {
    if node
        .computed_styles
        .get("display")
        .is_some_and(|display| display.eq_ignore_ascii_case("none"))
    {
        return false;
    }

    if node
        .computed_styles
        .get("visibility")
        .is_some_and(|visibility| visibility.eq_ignore_ascii_case("hidden"))
    {
        return false;
    }

    if node
        .computed_styles
        .get("opacity")
        .and_then(|opacity| opacity.parse::<f64>().ok())
        .is_some_and(|opacity| opacity <= 0.0)
    {
        return false;
    }

    node.bounds
        .is_some_and(|bounds| bounds.width > 0.0 && bounds.height > 0.0)
}

fn is_interactive_ax_role(role: &str) -> bool {
    matches!(
        role.to_ascii_lowercase().as_str(),
        "link"
            | "button"
            | "menuitem"
            | "option"
            | "radio"
            | "checkbox"
            | "tab"
            | "textbox"
            | "combobox"
            | "slider"
            | "spinbutton"
            | "listbox"
            | "switch"
    )
}

fn is_interactive_tag(tag: &str) -> bool {
    matches!(
        tag,
        "a" | "button" | "input" | "select" | "textarea" | "summary" | "label"
    )
}

fn snapshot_string(snapshot: &CaptureSnapshotReturns, index: StringIndex) -> Option<&str> {
    let index = usize::try_from(*index.inner()).ok()?;
    snapshot.strings.get(index).map(String::as_str)
}

fn snapshot_attributes(
    snapshot: &CaptureSnapshotReturns,
    attributes: &ArrayOfStrings,
) -> HashMap<String, String> {
    attributes
        .inner()
        .chunks_exact(2)
        .filter_map(|chunk| {
            let name = snapshot_string(snapshot, chunk[0])?.to_ascii_lowercase();
            let value = snapshot_string(snapshot, chunk[1])?.to_owned();
            Some((name, value))
        })
        .collect()
}

fn snapshot_computed_styles(
    snapshot: &CaptureSnapshotReturns,
    styles: &ArrayOfStrings,
) -> HashMap<String, String> {
    REQUIRED_COMPUTED_STYLES
        .iter()
        .zip(styles.inner())
        .filter_map(|(name, value_index)| {
            Some((
                (*name).to_owned(),
                snapshot_string(snapshot, *value_index)?.to_owned(),
            ))
        })
        .collect()
}

fn rect_from_snapshot(rectangle: &Rectangle) -> Option<Rect> {
    let values = rectangle.inner();
    Some(Rect {
        x: *values.first()?,
        y: *values.get(1)?,
        width: *values.get(2)?,
        height: *values.get(3)?,
    })
}

pub(crate) fn node_tag(node: &Node) -> String {
    let tag = if node.local_name.is_empty() {
        &node.node_name
    } else {
        &node.local_name
    };
    tag.to_ascii_lowercase()
}

fn node_attributes(node: &Node) -> HashMap<String, String> {
    let Some(attributes) = &node.attributes else {
        return HashMap::new();
    };

    attributes
        .chunks_exact(2)
        .map(|chunk| (chunk[0].to_ascii_lowercase(), chunk[1].clone()))
        .collect()
}

/// The ids of the frames whose documents are part of this tree.
pub(crate) fn frame_ids(tree: &DomTree) -> Vec<String> {
    tree.walk(0, |node| node.link != Link::TemplateContent)
        .filter(|(_, node)| node.link == Link::ContentDocument)
        .filter_map(|(_, document)| tree.nodes[document.parent?].frame_id.clone())
        .collect()
}

fn node_label(tree: &DomTree, at: usize, sensitive_seen: &HashSet<i64>) -> String {
    let node = &tree.nodes[at];
    let secret = is_secret_field(node, sensitive_seen);
    ["aria-label", "title", "placeholder", "value", "alt"]
        .into_iter()
        .filter(|name| !(secret && *name == "value"))
        .filter_map(|name| attr_value(node, name))
        .find(|value| !value.trim().is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| text_below(tree, at, sensitive_seen))
}

/// Image clues supplement a control's label, including directly clickable images.
fn image_context(tree: &DomTree, at: usize) -> String {
    let images = tree.walk(at, |node| node.link == Link::Child);
    let contexts: Vec<String> = images
        .take(1 + MAX_IMAGE_DESCENDANTS)
        .filter_map(|(_, node)| image_clues(node))
        .take(MAX_IMAGE_CONTEXTS)
        .collect();
    contexts.join(" ")
}

fn image_clues(node: &Node) -> Option<String> {
    if node_tag(node) == "img" {
        let mut parts = Vec::new();
        for (name, output_name) in [
            ("alt", "image_alt"),
            ("title", "image_title"),
            ("aria-label", "image_label"),
        ] {
            if let Some(value) = attr_value(node, name)
                .filter(|value| {
                    value.chars().take(MAX_IMAGE_ATTRIBUTE_CHARS + 1).count()
                        <= MAX_IMAGE_ATTRIBUTE_CHARS
                })
                .map(str::trim)
            {
                if !value.is_empty() {
                    parts.push(format!("{output_name}={}", short_text(value.to_owned())));
                }
            }
        }
        if let Some(file_name) = attr_value(node, "src").and_then(image_file_name) {
            parts.push(format!("image_src={}", short_text(file_name)));
        }
        return (!parts.is_empty()).then(|| parts.join(" "));
    }
    None
}

/// Last path segment of an image URL, without query or fragment.
fn image_file_name(src: &str) -> Option<String> {
    if src.chars().take(MAX_IMAGE_ATTRIBUTE_CHARS + 1).count() > MAX_IMAGE_ATTRIBUTE_CHARS {
        return None;
    }
    let src = src
        .trim_matches(|ch| ch <= '\u{20}')
        .replace(['\t', '\n', '\r'], "");
    if src.is_empty() || src.to_ascii_lowercase().starts_with("data:") {
        return None;
    }
    // A root base gives relative and scheme-relative sources the same path-only handling.
    let parsed = url::Url::parse("https://image.invalid/")
        .ok()?
        .join(&src)
        .ok()?;
    let path = parsed.path().trim_end_matches('/');
    let file_name = path.rsplit('/').next().unwrap_or(path);
    (!file_name.is_empty()).then(|| file_name.to_owned())
}

/// The text below an element, without what secret fields hold: Chrome keeps the live value of a
/// field as text in its shadow root. It ends where [`short_text`] cuts it anyway, or a deep page
/// would be read again for every element around it.
fn text_below(tree: &DomTree, at: usize, sensitive_seen: &HashSet<i64>) -> String {
    let shown = |node: &Node| {
        matches!(node.link, Link::Child | Link::ShadowRoot)
            && !is_secret_field(node, sensitive_seen)
    };
    let mut text = String::new();
    for (_, node) in tree.walk(at, shown).filter(|(_, node)| node.node_type == 3) {
        for word in node.node_value.split_whitespace() {
            text.push_str(word);
            text.push(' ');
        }
        // A character takes at most 4 bytes.
        if text.len() > 4 * MAX_TEXT_CHARS {
            break;
        }
    }
    text
}

pub(crate) fn short_text(text: String) -> String {
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= MAX_TEXT_CHARS {
        return compact;
    }

    compact.chars().take(MAX_TEXT_CHARS).collect()
}

pub(crate) fn attr_value<'a>(node: &'a Node, name: &str) -> Option<&'a str> {
    node.attributes.as_ref()?.chunks_exact(2).find_map(|chunk| {
        chunk[0]
            .eq_ignore_ascii_case(name)
            .then_some(chunk[1].as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::{
        apply_paint_order_occlusion_filter, attribute_is_sensitive, cap_live_value,
        collect_interactive_elements, image_file_name, is_toggle_type, BackendNodeId, DomTree,
        EnhancedNode, Node, Rect, SelectorMapCandidate, MAX_LIVE_VALUE_CHARS,
    };
    use std::collections::HashMap;

    /// An element and what is below it, as Chrome lists them.
    fn element(
        id: i64,
        tag: &str,
        attributes: &[(&str, &str)],
        children: Vec<Vec<Node>>,
    ) -> Vec<Node> {
        let mut listed = Vec::new();
        for child in children {
            listed.extend(child);
            listed.last_mut().expect("a child").parent_id = Some(id);
        }
        let node = serde_json::from_value(serde_json::json!({
            "nodeId": id,
            "backendNodeId": id,
            "nodeType": 1,
            "nodeName": tag.to_ascii_uppercase(),
            "localName": tag,
            "nodeValue": "",
            "attributes": attributes.iter().flat_map(|(name, value)| [name, value]).collect::<Vec<_>>(),
        }))
        .expect("valid DOM fixture");
        listed.push(node);
        listed
    }

    fn control_text(listed: Vec<Node>, label: &str) -> String {
        let tree = DomTree::new(listed);
        let node = &tree.nodes[0];
        let enhanced = EnhancedNode {
            backend_node_id: Some(node.backend_node_id),
            tag: node.local_name.clone(),
            text: label.to_owned(),
            bounds: Some(Rect {
                x: 0.0,
                y: 0.0,
                width: 50.0,
                height: 50.0,
            }),
            has_js_click_listener: true,
            ..Default::default()
        };
        let nodes = HashMap::from([(*node.backend_node_id.inner(), enhanced)]);
        let mut candidates = Vec::new();
        collect_interactive_elements(&tree, &nodes, &mut candidates);
        assert_eq!(candidates.len(), 1);
        candidates
            .pop()
            .expect("indexed control")
            .into_element(0)
            .text
    }

    /// Random layouts on a small grid, where each cell can be checked on its own.
    #[test]
    fn a_control_is_dropped_only_when_what_is_painted_above_covers_all_of_it() {
        let mut seed = 1_u64;
        let mut below = |limit: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % limit
        };
        let mut dropped = 0;
        for _ in 0..300 {
            let mut nodes = HashMap::new();
            for id in 0..25 {
                let bounds = Rect {
                    x: below(8) as f64,
                    y: below(8) as f64,
                    width: (1 + below(5)) as f64,
                    height: (1 + below(5)) as f64,
                };
                let colour = ["rgb(1, 2, 3)", "rgba(0, 0, 0, 0)"][below(2) as usize].to_owned();
                let node = EnhancedNode {
                    bounds: Some(bounds),
                    paint_order: Some(below(20) as i64),
                    document_frame_id: Some(["page", "frame"][below(2) as usize].to_owned()),
                    computed_styles: HashMap::from([("background-color".to_owned(), colour)]),
                    ..Default::default()
                };
                nodes.insert(id, node);
            }
            let covered = |node: &EnhancedNode, x: f64, y: f64| {
                let cell = Rect {
                    x,
                    y,
                    width: 1.0,
                    height: 1.0,
                };
                nodes.values().any(|over| {
                    over.paint_order > node.paint_order
                        && over.document_frame_id == node.document_frame_id
                        && over.computed_styles["background-color"] == "rgb(1, 2, 3)"
                        && over.bounds.is_some_and(|bounds| bounds.contains(cell))
                })
            };
            let mut candidates: Vec<_> = (0..25)
                .map(|id| SelectorMapCandidate {
                    bounds: nodes[&id].bounds.unwrap(),
                    ..SelectorMapCandidate::hidden_file_input(BackendNodeId::new(id), "")
                })
                .collect();
            apply_paint_order_occlusion_filter(&mut candidates, &nodes);
            for (id, node) in &nodes {
                let bounds = node.bounds.unwrap();
                let all = (0..(bounds.width * bounds.height) as i64).all(|cell| {
                    let (row, column) = (cell / bounds.width as i64, cell % bounds.width as i64);
                    covered(node, bounds.x + column as f64, bounds.y + row as f64)
                });
                let kept = candidates
                    .iter()
                    .any(|candidate| candidate.is_node(BackendNodeId::new(*id)));
                assert_eq!(kept, !all, "{node:?}");
                dropped += usize::from(all);
            }
        }
        assert!(dropped > 100, "{dropped}");
    }

    #[test]
    fn indexed_controls_keep_their_label_and_image_clues() {
        let image_attributes = [
            ("alt", "Payment card"),
            ("title", "Choose card"),
            ("aria-label", "Primary method"),
            ("src", "/logos/card.png?token=must-not-leak#preview"),
        ];
        for node in [
            element(
                1,
                "button",
                &[],
                vec![element(
                    2,
                    "span",
                    &[],
                    vec![element(3, "img", &image_attributes, vec![])],
                )],
            ),
            element(1, "img", &image_attributes, vec![]),
        ] {
            let text = control_text(node, "Existing label");
            for clue in [
                "Existing label",
                "image_alt=Payment card",
                "image_title=Choose card",
                "image_label=Primary method",
                "image_src=card.png",
            ] {
                assert!(text.contains(clue), "missing {clue:?}: {text:?}");
            }
            assert!(!text.contains("must-not-leak"));
        }
    }

    #[test]
    fn indexed_images_omit_browser_normalized_data_sources() {
        for src in [
            "\0Da\nTa:image/png;base64,must-not-leak",
            "\u{1f}da\tta:image/png;base64,must-not-leak\r",
        ] {
            let node = element(1, "img", &[("alt", "Card"), ("src", src)], vec![]);
            let text = control_text(node, "Card");
            assert!(text.contains("image_alt=Card"));
            assert!(
                !text.contains("image_src="),
                "data source exposed: {text:?}"
            );
            assert!(!text.contains("must-not-leak"));
        }
        let node = element(
            1,
            "img",
            &[("src", "\0 /icons/ca\rrd.png?token=private\x1f")],
            vec![],
        );
        assert_eq!(control_text(node, ""), "image_src=card.png");
    }

    #[test]
    fn indexed_images_never_use_url_authority_as_a_filename() {
        for (src, want) in [
            ("https://image-user:<password>@image.test", "Safe label"),
            ("https://image-user:<password>@image.test/", "Safe label"),
            (
                "https://image-user:<password>@image.test/?private=hidden#preview",
                "Safe label",
            ),
            ("//image-user:<password>@image.test", "Safe label"),
            ("//image-user:<password>@image.test/", "Safe label"),
            (
                "https://image-user:<password>@image.test/icons/card.png?private=hidden#preview",
                "Safe label image_src=card.png",
            ),
            (
                "//image-user:<password>@image.test/icons/card.png",
                "Safe label image_src=card.png",
            ),
        ] {
            let node = element(1, "img", &[("src", src)], vec![]);
            let text = control_text(node, "Safe label");
            assert_eq!(text, want);
            for private_part in ["image-user", "<password>", "image.test", "hidden"] {
                assert!(!text.contains(private_part));
            }
        }
    }

    #[test]
    fn indexed_images_omit_oversized_attributes_before_shortening_them() {
        let oversized_source = format!("/{}/must-not-leak.png", "x".repeat(4096));
        let oversized_label = format!("must-not-leak{}", " ".repeat(4096));
        let node = element(
            1,
            "img",
            &[
                ("src", &oversized_source),
                ("alt", &oversized_label),
                ("title", &oversized_label),
                ("aria-label", &oversized_label),
            ],
            vec![],
        );
        assert_eq!(control_text(node, "Existing label"), "Existing label");

        let source_at_limit = format!("/{}/card.png", "é".repeat(4086));
        let node = element(1, "img", &[("src", &source_at_limit)], vec![]);
        assert_eq!(control_text(node, ""), "image_src=card.png");
    }

    #[test]
    fn indexed_controls_report_at_most_three_image_contexts() {
        let images = || {
            vec![
                element(2, "img", &[("src", "/first.png")], vec![]),
                element(3, "img", &[("src", "/second.png")], vec![]),
                element(4, "img", &[("src", "/third.png")], vec![]),
                element(5, "img", &[("src", "/fourth.png")], vec![]),
            ]
        };
        let node = element(1, "button", &[], images());
        assert_eq!(
            control_text(node, ""),
            "image_src=first.png image_src=second.png image_src=third.png"
        );

        let node = element(1, "img", &[("src", "/self.png")], images());
        assert_eq!(
            control_text(node, ""),
            "image_src=self.png image_src=first.png image_src=second.png"
        );
    }

    #[test]
    fn indexed_controls_stop_image_search_after_one_hundred_descendants() {
        for (ignored, want) in [(99, "image_src=last.png"), (100, "")] {
            let mut children = (0..ignored)
                .map(|id| {
                    element(
                        id + 2,
                        "img",
                        &[("src", "data:image/png;base64,ignored")],
                        vec![],
                    )
                })
                .collect::<Vec<_>>();
            children.push(element(200, "img", &[("src", "/last.png")], vec![]));
            let node = element(1, "button", &[], children);
            assert_eq!(
                control_text(node, ""),
                want,
                "{ignored} preceding descendants"
            );
        }
    }

    #[test]
    fn toggle_types_are_matched_case_insensitively() {
        for value in ["checkbox", "CHECKBOX", "Radio"] {
            assert!(is_toggle_type(value), "{value} is a toggle");
        }
        for value in ["text", "checkboxes", ""] {
            assert!(!is_toggle_type(value), "{value} is not a toggle");
        }
    }

    #[test]
    fn autocomplete_token_lists_are_matched_token_by_token() {
        // `autocomplete` is a token list; section and billing/shipping tokens may
        // come first, so a whole-string prefix test misses all of these.
        for value in [
            "cc-number",
            "billing cc-number",
            "section-pay cc-csc",
            "shipping one-time-code",
            "SECTION-A Billing CC-EXP",
            "current-password",
            "new-password",
            "  billing \t cc-name ",
        ] {
            assert!(
                attribute_is_sensitive("autocomplete", value),
                "autocomplete={value:?} must be redacted"
            );
        }
    }

    #[test]
    fn ordinary_autocomplete_and_types_are_not_redacted() {
        for (name, value) in [
            ("autocomplete", "name"),
            ("autocomplete", "section-cc billing email"),
            ("autocomplete", "off"),
            ("type", "text"),
            ("type", "email"),
            ("name", "username"),
            ("class", "password-strength"),
            ("placeholder", "Search"),
            ("aria-label", "Passenger name"),
        ] {
            assert!(
                !attribute_is_sensitive(name, value),
                "{name}={value:?} must stay visible"
            );
        }
    }

    #[test]
    fn password_like_types_and_names_are_redacted_case_insensitively() {
        for (name, value) in [
            ("type", "password"),
            ("TYPE", "Password"),
            ("type", "file"),
            ("type", "hidden"),
            // A reveal toggle flips type to text; the name is what is left.
            ("name", "user_password"),
            ("id", "LoginPwd"),
            ("name", "passwd"),
            // The visible label is the next-best tell after the name and id.
            ("placeholder", "Password"),
            ("aria-label", "Confirm your passcode"),
            ("name", "card_cvv"),
            ("id", "cvc"),
        ] {
            assert!(
                attribute_is_sensitive(name, value),
                "{name}={value:?} must be redacted"
            );
        }
    }

    #[test]
    fn icon_file_names_come_from_the_url_path_only() {
        for (src, want) in [
            ("/icons/star-outline.png", Some("star-outline.png")),
            ("https://cdn.test/a/b/trash.svg?v=2#x", Some("trash.svg")),
            // Each separator is pinned alone: the row above is cut by `?` first.
            ("/sprites/sprite.svg#star", Some("sprite.svg")),
            ("/icons/a.png?v=2", Some("a.png")),
            ("  icon.png  ", Some("icon.png")),
            ("/icons/folder/", Some("folder")),
            ("DATA:image/png;base64,AAAA", None),
            ("", None),
            ("   ", None),
            ("/", None),
        ] {
            assert_eq!(image_file_name(src).as_deref(), want, "src {src:?}");
        }
    }

    #[test]
    fn live_values_are_capped_on_a_char_boundary() {
        let short = "x".repeat(MAX_LIVE_VALUE_CHARS);
        assert_eq!(cap_live_value(&short), short);

        let long = "é".repeat(MAX_LIVE_VALUE_CHARS + 50);
        let capped = cap_live_value(&long);
        assert_eq!(capped.chars().count(), MAX_LIVE_VALUE_CHARS + 1);
        assert!(capped.ends_with('…'));
    }
}
