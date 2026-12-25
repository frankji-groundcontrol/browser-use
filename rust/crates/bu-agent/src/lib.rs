//! The autonomous browser agent behind `retry_with_browser_use_agent`: browser-use 1.0's loop.
//!
//! The model writes Python cells for a persistent REPL on the shared browser (`bu-repl`), sees what
//! they print and show, and delivers with `finish` or `finish_from_repl`. The whole conversation goes
//! out with every request, so nothing it saw has to be written down to survive a step.

use std::time::Duration;

mod delivery;
mod judge;
mod prompt;
mod report;
mod run;
mod transcript;

pub use judge::Judgement;
pub use report::{printable, AgentRunReport, RunStatus, RunUsage};
pub use run::run_task;

/// What to do, and how long to try.
#[derive(Debug, Clone)]
pub struct RunOptions {
    pub task: String,
    /// Model requests that may act. A run they leave unfinished gets one more to deliver what it has.
    pub max_steps: usize,
    /// For model requests and cells together. The delivery turn is taken out of it.
    pub timeout: Duration,
    /// Whether screenshots reach the model. Without it no image is sent anywhere.
    pub use_vision: bool,
    /// Has the same model judge the finished run.
    pub judge: bool,
    /// The caller's own criteria or expected answer, which the judge puts first.
    pub judge_context: Option<String>,
}

impl RunOptions {
    pub fn new(task: impl Into<String>) -> Self {
        Self {
            task: task.into(),
            max_steps: 100,
            timeout: Duration::from_secs(1700),
            use_vision: true,
            judge: true,
            judge_context: None,
        }
    }
}

#[cfg(all(test, feature = "live-chrome"))]
mod live_tests;
#[cfg(test)]
mod provider_tests;
#[cfg(test)]
mod test_server;
#[cfg(test)]
mod tests;
