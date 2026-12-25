//! Whether what an earlier snapshot named is still there.

use anyhow::{Context, Result};
use chromiumoxide::cdp::browser_protocol::page::GetFrameTreeParams;

use crate::BrowserPage;

impl BrowserPage {
    /// Names the document the page shows. Every navigation that loads one gives it a new name, and
    /// node ids are only unique within one.
    pub async fn document_id(&self) -> Result<String> {
        let tree = self
            .page
            .execute(GetFrameTreeParams::default())
            .await
            .context("failed to read which document the page shows")?;
        Ok(tree.result.frame_tree.frame.loader_id.into())
    }

    /// Whether a node is still part of the page. Chrome keeps one that a script removed for a while.
    pub async fn holds_node(&self, backend_node_id: i64) -> bool {
        let Ok(node) = self.node_object(backend_node_id).await else {
            return false;
        };
        let held = "function() { return this.isConnected && !!this.ownerDocument.defaultView }";
        let held = self.call_on(&node, held, &[]).await;
        self.release_objects().await;
        held.is_ok_and(|held| held == true)
    }
}
