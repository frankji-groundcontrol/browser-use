//! Taking text off the clipboard that a tool put there.

use std::time::Duration;

use anyhow::{ensure, Context, Result};
use chromiumoxide::cdp::{
    browser_protocol::{
        emulation::SetFocusEmulationEnabledParams,
        target::{CloseTargetParams, CreateTargetParams},
    },
    js_protocol::runtime::EvaluateParams,
};

use crate::BrowserPage;

impl BrowserPage {
    /// Puts back the text the clipboard held. Where this tab cannot do it any more, because what was
    /// pasted closed it or led to a page without a clipboard, a blank tab does.
    pub(crate) async fn restore_clipboard(&self, text: &str) {
        if self.write_clipboard(text).await.is_ok() {
            return;
        }
        if let Err(error) = self.copy_in_a_blank_tab(text).await {
            tracing::warn!(%error, "the pasted text may still be on the clipboard");
        }
    }

    async fn copy_in_a_blank_tab(&self, text: &str) -> Result<()> {
        let browser = self.guard.browser().context("the browser is gone")?;
        let browser = browser.read().await;
        let mut blank = CreateTargetParams::new("about:blank");
        blank.background = Some(true);
        let tab = browser.new_page(blank).await?;
        // `navigator.clipboard` does not exist on a blank page.
        let mut copy = EvaluateParams::new(format!(
            "document.addEventListener('copy', event => {{ event.preventDefault(); \
             event.clipboardData.setData('text/plain', {}) }}); document.execCommand('copy')",
            serde_json::Value::from(text)
        ));
        copy.user_gesture = Some(true);
        let copied = async {
            // A page copies only while it has focus.
            tab.execute(SetFocusEmulationEnabledParams::new(true))
                .await?;
            tab.execute(copy).await
        };
        let copied = copied.await;
        let id = tab.target_id().clone();
        browser.execute(CloseTargetParams::new(id.clone())).await?;
        // Until it is off the list it could be taken for a tab to go on in.
        let gone = async {
            while browser.get_page(id.clone()).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(1), gone).await;
        let copied = copied?.result.result.value;
        ensure!(copied == Some(true.into()), "the page did not copy");
        Ok(())
    }
}
