//! Screenshots that leave the page as it was.
//!
//! chromiumoxide's own `Page::screenshot` always activates the tab, and for a full
//! page also replaces and then clears the viewport set with `browser_set_viewport`.

use std::time::Duration;

use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use chromiumoxide::cdp::browser_protocol::page::{
    CaptureScreenshotFormat, CaptureScreenshotParams, Viewport,
};

use crate::{BrowserPage, ScreenshotFormat};

/// A hidden tab may paint no frames, and then its capture never answers.
const HIDDEN_CAPTURE_TRY: Duration = Duration::from_secs(10);

impl BrowserPage {
    /// Captures the viewport, or the whole page, in the requested format.
    ///
    /// `max_dim` shrinks the image so that neither side has more pixels than that.
    pub async fn screenshot_image(
        &self,
        full_page: bool,
        format: ScreenshotFormat,
        max_dim: Option<u32>,
    ) -> Result<Vec<u8>> {
        let mut params = CaptureScreenshotParams::builder().capture_beyond_viewport(full_page);
        params = match format {
            // Quality only applies to lossy formats; Chromium rejects it on PNG.
            ScreenshotFormat::Jpeg => params.format(CaptureScreenshotFormat::Jpeg).quality(85),
            ScreenshotFormat::Png => params.format(CaptureScreenshotFormat::Png),
        };
        if full_page || max_dim.is_some() {
            params = params.clip(self.capture_area(full_page, max_dim).await?);
        }
        let shot = self
            .capture(params.build())
            .await
            .context("failed to capture page screenshot")?;
        STANDARD
            .decode(&shot)
            .context("Chromium returned an unreadable screenshot")
    }

    async fn capture_area(&self, full_page: bool, max_dim: Option<u32>) -> Result<Viewport> {
        let metrics = self
            .page
            .layout_metrics()
            .await
            .context("failed to measure the page")?;
        let (x, y, width, height) = if full_page {
            let content = metrics.css_content_size;
            (0.0, 0.0, content.width, content.height)
        } else {
            let view = metrics.css_visual_viewport;
            (
                view.page_x,
                view.page_y,
                view.client_width,
                view.client_height,
            )
        };
        let scale = match max_dim {
            Some(max_dim) => {
                let ratio: f64 = self.eval("window.devicePixelRatio").await?.into_value()?;
                (f64::from(max_dim) / (width.max(height) * ratio)).min(1.0)
            }
            None => 1.0,
        };
        Ok(Viewport {
            x,
            y,
            width,
            height,
            scale,
        })
    }

    /// Whether another tab covers this one.
    pub(crate) async fn is_hidden(&self) -> bool {
        let visibility = self.eval("document.visibilityState");
        tokio::time::timeout(Duration::from_secs(5), visibility)
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|state| state.into_value::<String>().ok())
            .is_some_and(|state| state == "hidden")
    }

    /// In an attached browser, activates a hidden tab only when it cannot be captured
    /// otherwise: that switches the tab its user is looking at.
    async fn capture(&self, params: CaptureScreenshotParams) -> Result<String> {
        if self.is_hidden().await {
            if self.attached {
                let attempt = self.page.execute(params.clone());
                if let Ok(shot) = tokio::time::timeout(HIDDEN_CAPTURE_TRY, attempt).await {
                    return Ok(shot?.result.data.into());
                }
            }
            self.page.activate().await?;
        }
        Ok(self.page.execute(params).await?.result.data.into())
    }
}
