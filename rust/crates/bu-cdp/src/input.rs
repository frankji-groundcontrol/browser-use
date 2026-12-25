//! Form filling by node. Everything here acts on the node itself, never on the top
//! document's `activeElement`: for a field in a frame or a shadow root that is the
//! frame or the host.

use anyhow::{anyhow, ensure, Context, Result};
use chromiumoxide::cdp::{
    browser_protocol::{
        dom::{BackendNodeId, FocusParams, ResolveNodeParams},
        input::InsertTextParams,
    },
    js_protocol::runtime::{
        CallArgument, CallFunctionOnParams, ExceptionDetails, ReleaseObjectGroupParams,
        RemoteObject, RemoteObjectId,
    },
};
use serde_json::{json, Value};

use super::{closed_tab::has_closed, BrowserPage};

/// What typing into an indexed element did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeOutcome {
    /// The element is a native `<select>`; the option with this label was picked.
    Selected(String),
    /// Text went into a field.
    Typed {
        /// The field holds a secret, so neither text may be shown.
        sensitive: bool,
        /// What the field holds instead, when that is not the text typed.
        shown: Option<String>,
    },
}

const OBJECT_GROUP: &str = "browser-use-input";

/// The field that takes the text once `this` has focus: `this`, or the one its page moved focus
/// to, as a combobox does with an input inside it or in an overlay. Chrome gives text for anything
/// else to the field that had focus before.
const FIELD: &str = r#"function() {
    const custom = el => el === this && el.tagName.includes('-') && 'value' in el;
    const takes = el => el.isContentEditable || el.tagName === 'TEXTAREA' || custom(el)
        || el.tagName === 'INPUT' && !['button', 'checkbox', 'file', 'hidden', 'image', 'radio', 'reset', 'submit'].includes(el.type);
    let active = this.ownerDocument.activeElement;
    while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement;
    let up = active;
    while (up && up !== this) up = up.parentNode || up.host;
    const field = [up, active, this].find(el => el && takes(el));
    if (!field) {
        const kind = this.tagName === 'INPUT' ? this.type + ' input' : '<' + this.tagName.toLowerCase() + '>';
        throw new Error('a ' + kind + ' takes no text' + (this.type === 'file' ? ': give it files with browser_upload_file' : ''));
    }
    if (field.disabled || field.readOnly) throw new Error('the field is ' + (field.disabled ? 'disabled' : 'read-only'));
    return field;
}"#;

/// Why `this` cannot take focus.
const NO_FOCUS: &str = r#"function() {
    if (this.matches(':disabled')) return 'the field is disabled';
    const label = this.tagName === 'LABEL' ? '; use the index of the field it names' : '';
    return 'a <' + this.tagName.toLowerCase() + '> cannot take focus, so it takes no text' + label;
}"#;

/// True when `this` is an input such as a date or a slider, which takes a value but no typed text.
const FILL_NATIVE: &str = r#"function(value) {
    if (this.tagName !== 'INPUT' || !['date', 'time', 'datetime-local', 'month', 'week', 'range', 'color'].includes(this.type))
        return false;
    const view = this.ownerDocument.defaultView;
    const setter = Object.getOwnPropertyDescriptor(view.HTMLInputElement.prototype, 'value').set;
    const probe = this.cloneNode(false);
    setter.call(probe, value);
    // These two are never empty: they turn what they cannot read into a default.
    const unread = this.type === 'range' ? !value.trim() || !isFinite(value)
        : this.type === 'color' ? probe.value === '#000000' && value !== '#000000'
        : value !== '' && probe.value === '';
    if (unread) throw new Error('invalid native input value');
    setter.call(this, value);
    this.dispatchEvent(new view.Event('input', { bubbles: true }));
    this.dispatchEvent(new view.Event('change', { bubbles: true }));
    if (this.value !== probe.value) throw new Error('native input value was reverted');
    return true;
}"#;

const CLEAR: &str = r#"function() {
    const view = this.ownerDocument.defaultView;
    if (this instanceof view.HTMLInputElement || this instanceof view.HTMLTextAreaElement) {
        // React patches the INSTANCE value setter to track values, so a direct
        // `el.value = ''` makes its tracker conclude nothing changed: the input
        // event is ignored and the controlled component keeps the old text. Go
        // through the prototype's native setter to get past it.
        const proto = this instanceof view.HTMLTextAreaElement
            ? view.HTMLTextAreaElement.prototype
            : view.HTMLInputElement.prototype;
        try {
            Object.getOwnPropertyDescriptor(proto, 'value').set.call(this, '');
        } catch (e) {
            this.value = '';
        }
    } else if (this.isContentEditable) {
        this.textContent = '';
    } else {
        // Web components keep their own setter; the HTMLInputElement one throws
        // Illegal invocation on them.
        this.value = '';
    }
    this.dispatchEvent(new view.Event('input', { bubbles: true }));
    this.dispatchEvent(new view.Event('change', { bubbles: true }));
}"#;

/// Modern frameworks (Vue 3 v-model, React controlled inputs) sometimes miss the
/// final value because the native event races with their reactivity tick. Sending
/// the events again is a no-op when they already saw the change.
const NOTIFY: &str = r#"function() {
    const view = this.ownerDocument.defaultView;
    this.dispatchEvent(new view.Event('input', { bubbles: true }));
    this.dispatchEvent(new view.Event('change', { bubbles: true }));
}"#;

/// What the field holds, and whether it hides that.
const READ: &str = "function() { \
    return [this.isContentEditable ? this.innerText : this.value, this.type === 'password']; }";

/// The focused element, through shadow roots and same-origin frames.
const FOCUSED: &str = r#"(() => {
    let active = document.activeElement;
    for (let inner = active; inner; inner = inner.shadowRoot?.activeElement || inner.contentDocument?.activeElement)
        active = inner;
    return active;
})()"#;

/// Controls that take focus but no typing, as a quoted selector.
const NO_CARET: &str = "'button, select, input:is([type=button], [type=checkbox], [type=color], \
    [type=file], [type=image], [type=radio], [type=range], [type=reset], [type=submit])'";

impl BrowserPage {
    /// Empties a field so that `text` can replace what it held.
    ///
    /// A `<select>` and a native date or time input take their value here instead;
    /// `None` means the text still has to be typed.
    pub async fn replace_field(
        &self,
        backend_node_id: i64,
        text: &str,
    ) -> Result<Option<TypeOutcome>> {
        let element = self
            .current_element_by_backend_node_id(backend_node_id)
            .await?;
        if element.tag == "select" {
            let picked = self
                .pick_option(backend_node_id, json!({ "typed": text }))
                .await?;
            return Ok(Some(TypeOutcome::Selected(picked.label)));
        }
        let field = self.focused_field(backend_node_id).await?;
        if self.call_on(&field, FILL_NATIVE, &[text.into()]).await? == true {
            let held = self.call_on(&field, READ, &[]).await.unwrap_or_default();
            self.release_objects().await;
            return Ok(Some(TypeOutcome::Typed {
                sensitive: false,
                shown: differing(&held[0], text),
            }));
        }
        self.call_on(&field, CLEAR, &[])
            .await
            .context("failed to clear focused element")?;
        Ok(None)
    }

    /// Focuses a node, types `text` where its focus leads, and reads the field back.
    pub async fn type_into_backend_node_id(
        &self,
        backend_node_id: i64,
        text: &str,
    ) -> Result<TypeOutcome> {
        let field = self.focused_field(backend_node_id).await?;
        if !text.is_empty() {
            self.insert_text(text).await?;
            // Typing may have moved on to another page or replaced the field.
            let _ = self.call_on(&field, NOTIFY, &[]).await;
        }
        let held = self.call_on(&field, READ, &[]).await.unwrap_or_default();
        self.release_objects().await;
        Ok(TypeOutcome::Typed {
            sensitive: held[1] == true
                || self
                    .sensitive_nodes_guard()
                    .get(self.page.target_id().inner())
                    .is_some_and(|nodes| nodes.contains(&backend_node_id)),
            shown: differing(&held[0], text),
        })
    }

    /// Types into whatever has focus. Returns whether that is a password field.
    pub(crate) async fn insert_text_into_focused_element(&self, text: &str) -> Result<bool> {
        let secret = self.password_is_focused().await;
        self.insert_text(text).await?;
        let notified = self.eval(format!(
            "(el => {{ if (!el) return false; ({NOTIFY}).call(el); return el.type === 'password' }})({FOCUSED})"
        ));
        match notified.await {
            Err(error) if has_closed(&error) => Ok(secret),
            notified => notified
                .context("failed to dispatch framework input events after typing")?
                .into_value()
                .context("failed to read the focused element"),
        }
    }

    /// Fails when the focused control takes no typing: Chrome would give the text, and a clear
    /// before it, to the field that had focus earlier.
    pub(crate) async fn require_typing_focus(&self) -> Result<()> {
        let control: String = self
            .eval(format!(
                "(el => !el?.matches({NO_CARET}) ? '' : el.tagName === 'INPUT' ? el.type + ' input' \
                    : '<' + el.tagName.toLowerCase() + '>')({FOCUSED})"
            ))
            .await
            .context("failed to read the focused element")?
            .into_value()
            .context("failed to read the focused element")?;
        ensure!(
            control.is_empty(),
            "a {control} has focus at these coordinates, and it takes no typed text; use its index \
             from browser_get_state"
        );
        Ok(())
    }

    /// Whether a password field has focus.
    pub(crate) async fn password_is_focused(&self) -> bool {
        self.eval(format!("{FOCUSED}?.type === 'password'"))
            .await
            .is_ok_and(|result| result.into_value().unwrap_or(false))
    }

    async fn insert_text(&self, text: &str) -> Result<()> {
        if let Err(insert_error) = self.page.execute(InsertTextParams::new(text)).await {
            self.dispatch_text_as_key_events(text)
                .await
                .with_context(|| {
                    format!("failed to type text after insertText failed: {insert_error}")
                })?;
        }
        Ok(())
    }

    /// Focuses a node and finds the field that takes text now.
    async fn focused_field(&self, backend_node_id: i64) -> Result<RemoteObjectId> {
        let node = self.node_object(backend_node_id).await?;
        let focus = FocusParams::builder()
            .backend_node_id(BackendNodeId::new(backend_node_id))
            .build();
        if let Err(error) = self.page.execute(focus).await {
            let why = self.call_on(&node, NO_FOCUS, &[]).await.unwrap_or_default();
            return Err(match why.as_str() {
                Some(why) => anyhow!("{why}"),
                None => anyhow!(error).context("failed to focus the element"),
            });
        }
        self.call(&node, FIELD, Vec::new(), false)
            .await?
            .object_id
            .context("the focused field has no remote object")
    }

    /// The node as a JavaScript object. [`Self::release_objects`] frees it.
    pub(crate) async fn node_object(&self, backend_node_id: i64) -> Result<RemoteObjectId> {
        self.page
            .execute(
                ResolveNodeParams::builder()
                    .backend_node_id(BackendNodeId::new(backend_node_id))
                    .object_group(OBJECT_GROUP)
                    .build(),
            )
            .await
            .with_context(|| format!("backend node id {backend_node_id} is gone"))?
            .result
            .object
            .object_id
            .with_context(|| format!("backend node id {backend_node_id} has no remote object"))
    }

    pub(crate) async fn release_objects(&self) {
        let _ = self
            .page
            .execute(ReleaseObjectGroupParams::new(OBJECT_GROUP))
            .await;
    }

    /// Calls `function` with `object` as `this`, in that object's own frame.
    pub(crate) async fn call_on(
        &self,
        object: &RemoteObjectId,
        function: &str,
        arguments: &[Value],
    ) -> Result<Value> {
        let arguments = arguments
            .iter()
            .map(|value| CallArgument::builder().value(value.clone()).build());
        let result = self.call(object, function, arguments.collect(), true);
        Ok(result.await?.value.unwrap_or_default())
    }

    pub(crate) async fn call(
        &self,
        object: &RemoteObjectId,
        function: &str,
        arguments: Vec<CallArgument>,
        by_value: bool,
    ) -> Result<RemoteObject> {
        let call = CallFunctionOnParams::builder()
            .object_id(object.clone())
            .function_declaration(function)
            .arguments(arguments)
            .object_group(OBJECT_GROUP)
            .return_by_value(by_value)
            .build()
            .map_err(|error| anyhow!("invalid script: {error}"))?;
        let returned = self.page.execute(call).await?.result;
        match &returned.exception_details {
            Some(exception) => Err(anyhow!("{}", exception_text(exception))),
            None => Ok(returned.result),
        }
    }
}

/// What an exception says, without its stack.
pub(crate) fn exception_text(details: &ExceptionDetails) -> &str {
    let text = details
        .exception
        .as_ref()
        .and_then(|exception| exception.description.as_deref())
        .unwrap_or(&details.text);
    let line = text.lines().next().unwrap_or(text);
    line.strip_prefix("Error: ").unwrap_or(line)
}

/// What a field holds, when that is not the text typed.
fn differing(held: &Value, typed: &str) -> Option<String> {
    let held = held.as_str().filter(|held| !same_text(held, typed))?;
    Some(held.to_owned())
}

/// Whether a field holds what was typed, apart from what every field changes:
/// line endings, and the non-breaking spaces and last line break of rich text.
fn same_text(held: &str, typed: &str) -> bool {
    let plain = |text: &str| {
        text.replace("\r\n", "\n")
            .replace('\u{a0}', " ")
            .trim_end()
            .to_owned()
    };
    plain(held) == plain(typed)
}

#[cfg(test)]
mod tests {
    use super::same_text;

    #[test]
    fn read_back_ignores_only_what_every_field_changes() {
        assert!(same_text("a\nb", "a\r\nb"));
        assert!(same_text("two\u{a0}words\n", "two words"));
        assert!(same_text("", ""));
        assert!(!same_text("Zur", "Zurich"));
        assert!(!same_text("ab", "a\nb"));
        assert!(!same_text("old", ""));
    }
}
