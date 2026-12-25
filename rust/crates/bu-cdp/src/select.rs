//! Choosing an option of a native `<select>`.

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

use crate::BrowserPage;

/// The option a native `<select>` was set to.
///
/// Native `<select>` dropdowns cannot be operated by synthetic mouse clicks under
/// CDP: the popup needs a real user gesture that `Input.dispatchMouseEvent` does not
/// give, so the option list never renders. Typing does not work either.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectOptionOutcome {
    /// Whether an option was successfully selected and the value stuck.
    pub selected: bool,
    /// The `value` attribute of the selected `<option>`.
    pub value: String,
    /// The visible label text of the selected `<option>`.
    pub label: String,
}

/// `want` holds `value`, `label` or `index` (`browser_select_option`), tried in that
/// order, or `typed` (`browser_type`): a label or value, else the start of one label.
const PICK: &str = r#"function(want) {
    if (this.tagName !== 'SELECT') throw new Error('element is ' + this.tagName + ', not a <select>');
    if (this.disabled) throw new Error('select element is disabled');
    const options = [...this.options];
    const plain = text => String(text).replace(/\s+/g, ' ').trim().toLowerCase();
    const label = option => option.text.trim();
    const off = option => option.disabled || option.parentElement.disabled;
    const list = some => some.slice(0, 40).map(label).join(' | ');
    // One match is the answer; several are not a choice to make for the caller.
    const only = (matches, problem) => {
        if (matches.length > 1) throw new Error(problem + '. Options: ' + list(matches));
        return matches[0];
    };
    const byLabel = wanted => {
        const has = option => plain(option.text).includes(plain(wanted));
        return options.find(option => plain(option.text) === plain(wanted))
            || only(options.filter(option => !off(option) && has(option)),
                'several options match ' + JSON.stringify(wanted))
            || options.find(has);
    };
    const byTyping = wanted => {
        const open = options.filter(option => !off(option));
        const found = open.find(option => [option.text, option.label, option.value].some(text => plain(text) === plain(wanted)))
            || only(open.filter(option => plain(option.label).startsWith(plain(wanted))),
                'several options start with ' + JSON.stringify(wanted));
        if (!found) throw new Error('no option ' + JSON.stringify(wanted) + '. Options: ' + list(open));
        return found;
    };

    const target = want.typed != null ? byTyping(want.typed)
        : (want.value != null && options.find(option => option.value === want.value))
            || (want.label != null && byLabel(want.label))
            || (want.index != null && options[want.index]);
    if (!target) return { available: options.map(option => ({ value: option.value, text: label(option) })) };
    if (off(target)) throw new Error('option is disabled');

    this.focus();
    // Set three ways: React patches the instance value setter on controlled
    // components, so go through the prototype's native one; option.selected and
    // selectedIndex are what Vue and Svelte read.
    const view = this.ownerDocument.defaultView;
    const desc = Object.getOwnPropertyDescriptor(view.HTMLSelectElement.prototype, 'value');
    try { desc.set.call(this, target.value); } catch (e) { this.value = target.value; }
    target.selected = true;
    this.selectedIndex = target.index;
    this.dispatchEvent(new view.Event('input', { bubbles: true, cancelable: true }));
    this.dispatchEvent(new view.Event('change', { bubbles: true, cancelable: true }));
    this.blur();

    // React/Vue can revert a programmatic write if the setter bypass missed.
    if (this.value !== target.value)
        throw new Error('selection reverted by page framework (final value: ' + this.value + ')');
    return { value: this.value, label: label(target) };
}"#;

impl BrowserPage {
    /// Selects an option by value, label text, or index, in that order.
    ///
    /// A label matches without case, and as part of a longer label when only one
    /// option has it.
    pub async fn select_option_backend_node_id(
        &self,
        backend_node_id: i64,
        value: Option<&str>,
        label: Option<&str>,
        option_index: Option<usize>,
    ) -> Result<SelectOptionOutcome> {
        self.current_element_by_backend_node_id(backend_node_id)
            .await?;
        self.pick_option(
            backend_node_id,
            json!({ "value": value, "label": label, "index": option_index }),
        )
        .await
    }

    pub(crate) async fn pick_option(
        &self,
        backend_node_id: i64,
        want: Value,
    ) -> Result<SelectOptionOutcome> {
        let select = self.node_object(backend_node_id).await?;
        let picked = self.call_on(&select, PICK, &[want]).await;
        self.release_objects().await;
        let picked = picked?;
        // Name the choices, so the caller can retry with one that exists.
        if let Some(available) = picked["available"].as_array() {
            let options: Vec<String> = available
                .iter()
                .map(|option| format!("{} (value {})", option["text"], option["value"]))
                .collect();
            return Err(anyhow!(
                "no matching option; available options: {}",
                options.join(", ")
            ));
        }
        let text = |key: &str| {
            picked[key]
                .as_str()
                .map(str::to_owned)
                .context("failed to decode select option result")
        };
        Ok(SelectOptionOutcome {
            selected: true,
            value: text("value")?,
            label: text("label")?,
        })
    }
}
