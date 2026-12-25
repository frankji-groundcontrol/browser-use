//! Reading a page that may be on its way to the next one.

use anyhow::Result;
use chromiumoxide::js::EvaluationResult;

use crate::BrowserPage;

impl BrowserPage {
    /// Runs a script that only reads. Chromium ends any script that waits while a new document
    /// takes over ("Inspected target navigated or closed"); one that reads can ask the new one.
    pub(crate) async fn read(&self, script: &str) -> Result<EvaluationResult> {
        for _ in 0..3 {
            match self.eval(script).await {
                Err(error) if error.to_string().contains("navigated or closed") => {}
                result => return result,
            }
        }
        self.eval(script).await
    }
}
