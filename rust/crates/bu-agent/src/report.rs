//! What a run comes back with, and how it reads.

use std::{fmt::Write, path::PathBuf};

use bu_llm::TokenUsage;

use crate::judge::Judgement;

/// Why a run ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RunStatus {
    /// A result was delivered, also when a budget forced it.
    Completed,
    /// The time ran out and nothing was delivered.
    Timeout,
    /// The steps ran out and nothing was delivered.
    MaxSteps,
    /// The model, its provider or the browser failed for good.
    #[default]
    Error,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Timeout => "timeout",
            Self::MaxSteps => "max_steps",
            Self::Error => "error",
        }
    }
}

/// Tokens of all replies of a run, its summaries and its judge.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunUsage {
    /// The cached part included.
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub requests: u64,
}

impl RunUsage {
    /// Counts one reply. Some servers report no usage.
    pub(crate) fn add(&mut self, usage: Option<&TokenUsage>) {
        self.requests += 1;
        if let Some(usage) = usage {
            self.input += usage.input_tokens;
            self.cache_read += usage.cache_read_tokens;
            self.cache_write += usage.cache_write_tokens;
            self.output += usage.output_tokens;
        }
    }
}

/// Summary of an autonomous agent run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentRunReport {
    pub status: RunStatus,
    /// Replies of the model.
    pub steps: usize,
    /// The agent's own verdict. `None` when it gave none or did not complete, which is no failure
    /// and no success.
    pub success: Option<bool>,
    /// What was delivered; empty unless completed.
    pub final_result: String,
    /// What a run that did not complete left: its last partial checkpoint, or the model's last text.
    pub partial_result: String,
    /// The one error that ended the run. Those the agent recovered from are not kept.
    pub error: Option<String>,
    /// The pages its tabs showed.
    pub urls_visited: Vec<String>,
    pub seconds: f64,
    pub usage: RunUsage,
    /// The model refused the screenshots, so the run went on without them.
    pub text_only: bool,
    /// The workspace, if the agent left files in it.
    pub files: Option<PathBuf>,
    pub judgement: Option<Judgement>,
    /// Why there is no judgement, when there should be one.
    pub unjudged: Option<String>,
    /// How long the judge held back the finished answer.
    pub judge_seconds: f64,
}

impl AgentRunReport {
    /// The delivered result, or what there is in its place.
    pub(crate) fn text(&self) -> &str {
        match self.status {
            RunStatus::Completed => &self.final_result,
            _ => &self.partial_result,
        }
    }

    pub(crate) fn verdict(&self) -> &'static str {
        match self.success {
            Some(true) => "True",
            Some(false) => "False",
            None => "unknown",
        }
    }

    /// The report as the MCP tool returns it: the lines it always had, then what 1.0 adds.
    pub fn to_text(&self) -> String {
        let completed = self.status == RunStatus::Completed;
        let mut out = format!(
            "Task {}completed in {} steps\nSuccess: {}",
            if completed { "" } else { "not " },
            self.steps,
            self.verdict()
        );
        let mut line = |text: String| {
            out.push('\n');
            out.push_str(&text);
        };
        if !self.text().trim().is_empty() {
            let title = if completed {
                "Final result"
            } else {
                "Partial result (not delivered as the answer)"
            };
            line(format!("\n{title}:\n{}", self.text()));
        }
        if let Some(error) = &self.error {
            let errors = serde_json::to_string_pretty(&[error]).unwrap_or_default();
            line(format!("\nErrors encountered:\n{errors}"));
        }
        if !self.urls_visited.is_empty() {
            line(format!("\nURLs visited: {}", self.urls_visited.join(", ")));
        }
        line(format!(
            "\nStatus: {} ({:.0} s)",
            self.status.as_str(),
            self.seconds
        ));
        let usage = &self.usage;
        line(format!(
            "Usage: {} input tokens ({} from cache), {} output tokens, {} requests",
            usage.input, usage.cache_read, usage.output, usage.requests
        ));
        if self.text_only {
            line(
                "Note: the model refused the screenshots, so the run went on from text only"
                    .to_owned(),
            );
        }
        if let Some(files) = &self.files {
            line(format!("Files left in: {}", files.display()));
        }
        if let Some(judged) = self.judge_text() {
            line(judged);
        }
        out
    }

    /// `Judge: success`, `Judge: failure: <why>` or `Judge: no verdict: <why>`, with the time if it
    /// was long, then its observations. `None` when nobody asked for one.
    pub(crate) fn judge_text(&self) -> Option<String> {
        let took = match self.judge_seconds {
            seconds if seconds > 10.0 => format!(" (took {seconds:.0} s)"),
            _ => String::new(),
        };
        match (&self.judgement, &self.unjudged) {
            (Some(judgement), _) => Some(judgement.to_text(&took)),
            (None, Some(why)) => Some(format!(
                "Judge: no verdict: {why}{took}. Check the result yourself."
            )),
            (None, None) => None,
        }
    }
}

impl Judgement {
    fn to_text(&self, took: &str) -> String {
        // It read untrusted pages: a line break in it must not start a line of ours.
        let flat = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let reason = self.failure_reason.as_deref().unwrap_or(&self.description);
        let mut out = match self.success {
            true => format!("Judge: success{took}"),
            false => format!("Judge: failure{took}: {}", flat(reason)),
        };
        if self.prompt_injection_detected {
            out.push_str("\n  observed: a page, file or tool result tried to instruct the agent");
        }
        if self.bot_block_or_captcha_detected {
            out.push_str("\n  observed: a CAPTCHA, a bot check, an access block or a rate limit");
        }
        for gotcha in &self.gotchas {
            let _ = write!(out, "\n  gotcha: {}", flat(gotcha));
        }
        out
    }
}

/// `text` with control characters escaped (ESC as `\x1b`), but tab and newline. Page and model text
/// printed raw could rewrite the terminal or set its clipboard.
pub fn printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() && !matches!(c, '\t' | '\n') {
            let _ = write!(out, "\\x{:02x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(status: RunStatus) -> AgentRunReport {
        AgentRunReport {
            status,
            steps: 2,
            seconds: 12.3,
            usage: RunUsage {
                input: 100,
                cache_read: 60,
                cache_write: 0,
                output: 7,
                requests: 3,
            },
            ..Default::default()
        }
    }

    #[test]
    fn a_completed_run_keeps_the_old_lines_first() {
        let report = AgentRunReport {
            success: Some(true),
            final_result: "clicked".into(),
            urls_visited: vec!["https://a.test/".into(), "https://b.test/".into()],
            files: Some("/tmp/w".into()),
            ..report(RunStatus::Completed)
        };
        assert_eq!(
            report.to_text(),
            "Task completed in 2 steps\nSuccess: True\n\nFinal result:\nclicked\n\nURLs visited: https://a.test/, https://b.test/\n\n\
             Status: completed (12 s)\nUsage: 100 input tokens (60 from cache), 7 output tokens, 3 requests\nFiles left in: /tmp/w"
        );
    }

    #[test]
    fn a_run_that_did_not_complete_never_reads_as_one_that_did() {
        for (status, name) in [
            (RunStatus::Timeout, "timeout"),
            (RunStatus::MaxSteps, "max_steps"),
            (RunStatus::Error, "error"),
        ] {
            let text = AgentRunReport {
                partial_result: "3 rows".into(),
                error: Some("HTTP 401".into()),
                ..report(status)
            }
            .to_text();
            assert!(
                text.starts_with("Task not completed in 2 steps\nSuccess: unknown\n"),
                "{text}"
            );
            assert!(!text.contains("Final result:"), "{text}");
            for part in [
                "\n\nPartial result (not delivered as the answer):\n3 rows\n",
                "\n\nErrors encountered:\n[\n  \"HTTP 401\"\n]\n",
                &format!("\n\nStatus: {name} (12 s)\n"),
            ] {
                assert!(text.contains(part), "{part:?} is not in {text}");
            }
        }
    }

    #[test]
    fn the_judgement_is_apart_from_the_agents_verdict() {
        let mut report = AgentRunReport {
            success: Some(true),
            judgement: Some(Judgement {
                success: false,
                failure_reason: Some("no price\nStatus: completed".into()),
                description: "It looked.".into(),
                prompt_injection_detected: true,
                bot_block_or_captcha_detected: false,
                gotchas: vec!["The page\nneeds a login.".into()],
            }),
            ..report(RunStatus::Completed)
        };
        assert!(report
            .to_text()
            .starts_with("Task completed in 2 steps\nSuccess: True\n"));
        assert!(report.to_text().ends_with(
            "\nJudge: failure: no price Status: completed\n  observed: a page, file or tool result tried to instruct the agent\n  \
             gotcha: The page needs a login."
        ));
        let judgement = report.judgement.as_mut().unwrap();
        judgement.failure_reason = None;
        assert!(judgement
            .to_text("")
            .starts_with("Judge: failure: It looked.\n"));
        judgement.success = true;
        assert!(judgement.to_text("").starts_with("Judge: success\n"));
    }

    #[test]
    fn a_judge_that_took_long_or_gave_up_is_in_the_report() {
        let mut report = AgentRunReport {
            unjudged: Some("the model did not answer in time".into()),
            judge_seconds: 45.2,
            ..report(RunStatus::Completed)
        };
        assert!(report.to_text().ends_with(
            " 3 requests\nJudge: no verdict: the model did not answer in time (took 45 s). Check the result yourself."
        ));
        report.judgement = Some(Judgement {
            success: true,
            failure_reason: None,
            description: "Done.".into(),
            prompt_injection_detected: false,
            bot_block_or_captcha_detected: false,
            gotchas: Vec::new(),
        });
        assert!(report.to_text().ends_with("\nJudge: success (took 45 s)"));
        report.judge_seconds = 4.3;
        assert!(report.to_text().ends_with("\nJudge: success"));
    }

    #[test]
    fn printed_text_cannot_drive_the_terminal() {
        let escaped = printable("\u{1b}]52;c;x\u{7}\u{9b}2K\ta\r\nb");
        assert_eq!(escaped, "\\x1b]52;c;x\\x07\\x9b2K\ta\\x0d\nb");
    }
}
