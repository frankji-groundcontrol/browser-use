//! The loop: ask the model, run its cells, take its delivery.

use std::time::{Duration, Instant};

use bu_actor::ActorHandle;
use bu_llm::{
    Completion, CompletionRequest, ConversationMessage, LlmError, LlmErrorKind, LlmProvider,
    ToolCall, ToolChoice,
};
use bu_repl::{Mode, Repl};
use serde_json::Value;

use crate::{
    delivery::{as_text, is_delivery, is_tool_markup, problem, shares_its_reply, unquoted},
    judge::judge,
    prompt::{self, DELIVERY_REPAIR, DELIVER_NOW, FINISH, NOT_RUN, NO_TIME, PYTHON},
    report::{printable, AgentRunReport, RunStatus, RunUsage},
    transcript::Transcript,
    RunOptions,
};

const CELL_TIMEOUT: Duration = Duration::from_secs(120);
const SUMMARY_TIMEOUT: Duration = Duration::from_secs(120);
const LAST_PAGE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the judge, with its look at the last page, may hold back a finished answer.
const JUDGE_TIMEOUT: Duration = Duration::from_secs(45);
/// Replies in a row that held nothing to run, after which only a delivery is asked for. Failed
/// cells do not count: the model learns from them.
const MAX_UNUSABLE_REPLIES: usize = 3;
const CUT_OFF: &str = "Your last reply was cut off at the output limit and nothing in it was run. Send a shorter one: \
split long code over several calls, and deliver data that is in the REPL with finish_from_repl.";
/// The delivery-only request, and one repair.
const DELIVERY_REQUESTS: usize = 2;

/// Runs one task on the browser behind `actor`, on its current tab. `on_step` hears of every cell.
/// Failures are in the report; dropping the future stops the run and its cell.
pub async fn run_task(
    options: &RunOptions,
    actor: &ActorHandle,
    llm: &LlmProvider,
    on_step: impl FnMut(&str) + Send,
) -> AgentRunReport {
    let started = Instant::now();
    let repl = Repl::new(actor.clone(), Mode::Agent);
    let mut report = AgentRunReport::default();
    let workspace = match repl.workspace() {
        Ok(workspace) => workspace,
        Err(error) => {
            report.error = Some(format!("{error:#}"));
            return report;
        }
    };
    tracing::info!(
        "Task: {} (workspace {})",
        printable(&first(&options.task, 200)),
        workspace.display()
    );

    // Declared before `run`, whose worker has to be gone when this goes.
    let mut scratch = Scratch(Some(workspace.clone()));
    let system = prompt::system(&workspace, &actor.policy(), bu_actor::attaches());
    let end = started + options.timeout;
    let mut run = Run {
        options,
        llm,
        on_step,
        transcript: Transcript::new(system, &options.task),
        deliver_at: started + delivery_at(options.timeout),
        end,
        turn: 0,
        steps: 0,
        usage: RunUsage::default(),
        unusable: 0,
        over: None,
        ending: None,
        unforced: false,
        text_only: false,
        split_turn: None,
        repaired: false,
        last_text: String::new(),
        delivered: None,
        error: None,
        repl,
        workspace,
    };
    let in_time = tokio::time::timeout_at(end.into(), run.drive())
        .await
        .is_ok();

    report.steps = run.steps;
    report.usage = run.usage;
    report.text_only = run.text_only;
    report.urls_visited = run.repl.visited();
    let undelivered = run.ending.take();
    (report.status, report.error) = match (run.error.take(), &run.delivered, undelivered) {
        (Some(error), ..) => (RunStatus::Error, Some(error)),
        (None, Some(_), _) => (RunStatus::Completed, None),
        (None, None, Some(ending)) if in_time => (ending.status, ending.error),
        _ => (RunStatus::Timeout, None),
    };
    if report.status == RunStatus::Completed {
        (report.final_result, report.success) = run.delivered.take().unwrap_or_default();
    } else {
        let saved = || Some(as_text(&run.repl.partial()?["value"]));
        report.partial_result = run
            .delivered
            .take()
            .map(|(text, _)| text)
            .or_else(saved)
            .unwrap_or(run.last_text);
    }
    report.seconds = started.elapsed().as_secs_f64();
    match &report.error {
        Some(error) => tracing::error!("{}", printable(error)),
        None => tracing::info!(
            "{} in {} steps, {:.0}s",
            report.status.as_str(),
            report.steps,
            report.seconds
        ),
    }

    let ended = Instant::now();
    // A run that ended in an error had a model that does not answer usefully: it cannot judge either.
    let judged = options.judge && report.steps > 0 && report.status != RunStatus::Error;
    let sees = options.use_vision && !report.text_only;
    let last_page = if judged && sees && !report.urls_visited.is_empty() {
        last_page(&run.repl).await
    } else {
        None
    };
    run.repl.close().await;
    if judged {
        let (last_page, by) = (last_page.as_deref(), ended + JUDGE_TIMEOUT);
        match judge(options, &run.transcript, last_page, llm, by, &mut report).await {
            Ok(judgement) => report.judgement = Some(judgement),
            Err(why) => report.unjudged = Some(why),
        }
        report.judge_seconds = ended.elapsed().as_secs_f64();
        tracing::info!("{}", printable(&report.judge_text().unwrap_or_default()));
    }
    if has_files(&run.workspace) || report.text().contains("screenshots/") {
        report.files = scratch.0.take();
    }
    report
}

/// The workspace of a run whose caller has not been told of it. It goes with the run, also with one
/// that is cancelled, because it can show private pages; not so what the agent saved for the user.
struct Scratch(Option<std::path::PathBuf>);

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Some(workspace) = self.0.take().filter(|workspace| !has_files(workspace)) {
            let _ = std::fs::remove_dir_all(workspace);
        }
    }
}

/// When the delivery-only turn starts: at 90% of the time, or earlier on a short one, which
/// leaves the last request up to 30 s.
fn delivery_at(timeout: Duration) -> Duration {
    let reserve = (timeout / 2).min(Duration::from_secs(30));
    timeout - reserve.max(timeout / 10)
}

/// The page as the run left it. A hidden tab is left alone: its capture can hang, and showing it
/// would switch the tab the user looks at.
async fn last_page(repl: &Repl) -> Option<Vec<u8>> {
    let code = "js('document.visibilityState') == 'hidden' or screenshot()";
    // Around the call as well: it may start a new worker first, and settles with the browser after.
    let shot = repl.exec(code, LAST_PAGE_TIMEOUT);
    let shot = tokio::time::timeout(LAST_PAGE_TIMEOUT, shot).await;
    shot.ok()?.images.pop()
}

/// Whether there is more in the workspace than the agent's own bookkeeping.
fn has_files(workspace: &std::path::Path) -> bool {
    let entries = std::fs::read_dir(workspace).into_iter().flatten().flatten();
    entries
        .filter_map(|entry| entry.file_name().into_string().ok())
        .any(|name| {
            ![
                "worker.py",
                "cells",
                "context",
                "screenshots",
                "partial.json",
            ]
            .contains(&name.as_str())
        })
}

fn first(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// Only a delivery is accepted any more.
struct Ending {
    /// Requests made for it, this turn's included.
    requests: usize,
    /// What the run is when they deliver nothing.
    status: RunStatus,
    error: Option<String>,
}

impl Ending {
    fn new(status: RunStatus, error: Option<String>) -> Self {
        Self {
            requests: 0,
            status,
            error,
        }
    }
}

struct Run<'a, F> {
    options: &'a RunOptions,
    llm: &'a LlmProvider,
    on_step: F,
    repl: Repl,
    workspace: std::path::PathBuf,
    transcript: Transcript,
    deliver_at: Instant,
    end: Instant,
    /// Requests that could act or deliver, this one included; `steps` counts those answered.
    turn: usize,
    steps: usize,
    usage: RunUsage,
    unusable: usize,
    /// Set during a turn: the next one is for the delivery.
    over: Option<Ending>,
    ending: Option<Ending>,
    /// The model refused a forced delivery.
    unforced: bool,
    /// The model refused images: it gets no more of them.
    text_only: bool,
    /// The one turn whose deliveries were refused because it held more than one call for the end.
    split_turn: Option<usize>,
    /// An empty delivery was sent back; the next is taken as it is.
    repaired: bool,
    last_text: String,
    delivered: Option<(String, Option<bool>)>,
    /// What ended the run, whatever was delivered.
    error: Option<String>,
}

impl<F: FnMut(&str) + Send> Run<'_, F> {
    /// Returns once something is delivered or nothing more can be.
    async fn drive(&mut self) {
        loop {
            self.turn += 1;
            if self.ending.is_none() {
                let over = self.over.take().or_else(|| self.budget_spent());
                if over.is_some() {
                    self.transcript.tell(DELIVER_NOW);
                }
                self.ending = over;
            }
            if let Some(ending) = &mut self.ending {
                if ending.requests == DELIVERY_REQUESTS {
                    return;
                }
                ending.requests += 1;
            }
            let reply = match self.ask().await {
                Ok(reply) => reply,
                Err(error) => {
                    let tell = match error.kind {
                        LlmErrorKind::OutputCap => CUT_OFF.to_owned(),
                        LlmErrorKind::InvalidReply => {
                            format!("Your last reply was not used: {error}")
                        }
                        LlmErrorKind::Timeout => {
                            tracing::warn!("{error} Asking again");
                            error.to_string()
                        }
                        // The delivery has time of its own, which such a failure may not outlast.
                        _ if error.is_transient()
                            && self.ending.is_none()
                            && self.is_near_delivery() =>
                        {
                            tracing::warn!("{error} Asking for the delivery only");
                            self.over =
                                Some(Ending::new(RunStatus::Error, Some(error.to_string())));
                            continue;
                        }
                        _ => {
                            self.error = Some(error.to_string());
                            return;
                        }
                    };
                    let answered = error.kind != LlmErrorKind::Timeout;
                    self.steps += usize::from(answered);
                    // One cut off to leave time for the delivery is not the model's fault.
                    if answered || Instant::now() < self.deliver_at {
                        self.unusable(&error.to_string());
                    }
                    self.transcript.tell(tell);
                    continue;
                }
            };
            self.steps += 1;
            if !reply.text.trim().is_empty() {
                self.last_text = reply.text.clone();
            }
            let (text, calls) = (reply.text.clone(), reply.tool_calls.clone());
            self.transcript.push(reply.into());
            if calls.is_empty() {
                self.take_text(text);
            } else {
                self.run_calls(&calls).await;
            }
            if self.delivered.is_some() {
                return;
            }
        }
    }

    fn budget_spent(&self) -> Option<Ending> {
        let status = if self.turn > self.options.max_steps {
            RunStatus::MaxSteps
        } else if Instant::now() >= self.deliver_at {
            RunStatus::Timeout
        } else {
            return None;
        };
        Some(Ending::new(status, None))
    }

    /// Whether the client may have given up because its next wait would have reached into the time
    /// of the delivery. It never waits longer than a minute.
    fn is_near_delivery(&self) -> bool {
        self.deliver_at.saturating_duration_since(Instant::now()) <= Duration::from_secs(61)
    }

    /// Nothing can follow this turn, so its delivery is taken whatever it looks like.
    fn is_last_turn(&self) -> bool {
        let ending = self.ending.as_ref();
        ending.is_some_and(|ending| ending.requests == DELIVERY_REQUESTS)
    }

    /// Counts a turn in which nothing ran.
    fn unusable(&mut self, why: &str) {
        self.unusable += 1;
        if self.unusable == MAX_UNUSABLE_REPLIES && self.ending.is_none() {
            self.error = Some(format!(
                "{MAX_UNUSABLE_REPLIES} model turns in a row were unusable; the last: {why}"
            ));
            self.over = Some(Ending::new(RunStatus::Error, None));
        }
    }

    // --- the model ---

    async fn ask(&mut self) -> Result<Completion, LlmError> {
        self.transcript.prune_images();
        if self.transcript.is_long() {
            self.compact().await;
        }
        loop {
            let delivery_only = self.ending.is_some();
            let forced = delivery_only && !self.unforced;
            // `python` is refused on the delivery turn either way.
            let with_python = !delivery_only || self.llm.signs_thinking();
            let request = CompletionRequest {
                messages: self.transcript.to_send(),
                tools: prompt::tools(with_python),
                tool_choice: if forced {
                    ToolChoice::Required
                } else {
                    ToolChoice::Auto
                },
                deadline: Some(self.answer_by()),
            };
            let error: LlmError = match self.llm.complete(request).await {
                Ok(reply) => {
                    self.usage.add(reply.usage.as_ref());
                    return Ok(reply);
                }
                Err(error) => error.into(),
            };
            if error.usage.is_some() {
                self.usage.add(error.usage.as_ref());
            }
            match error.kind {
                LlmErrorKind::ToolChoiceRejected if forced => {
                    tracing::warn!("the model rejected the forced delivery tool choice; asking again without forcing it");
                    self.unforced = true;
                }
                // Not again: without images the request cannot be refused for them.
                LlmErrorKind::ImageRejected => {
                    tracing::warn!("{error} Going on without images");
                    self.text_only = true;
                    self.transcript
                        .remove_images(0, "[screenshot removed: the model refused it]");
                }
                // Once per turn: it leaves two turns, and there is nothing before those to summarize.
                LlmErrorKind::ContextWindow if self.compact().await => {
                    tracing::warn!(
                        "the request was over the context window; sending it again with a summary of the older turns"
                    );
                }
                _ => return Err(error),
            }
        }
    }

    /// A request never runs into the time of the delivery turn, and that turn's never past the end.
    fn answer_by(&self) -> Instant {
        let by = match self.ending {
            Some(_) => self.end,
            None => self.deliver_at,
        };
        by.max(Instant::now() + Duration::from_secs(1))
    }

    /// Replaces the older turns by a summary. A failure keeps them, and the next request tries again.
    async fn compact(&mut self) -> bool {
        let Some(mut compaction) = self.transcript.compaction() else {
            return false;
        };
        compaction.request.deadline = Some(self.answer_by().min(Instant::now() + SUMMARY_TIMEOUT));
        let done = async {
            let request = std::mem::take(&mut compaction.request);
            let reply = self.llm.at_low_effort()?.complete(request).await?;
            self.usage.add(reply.usage.as_ref());
            self.transcript
                .compact(compaction, &reply.text, &self.workspace)
        };
        let done = done.await;
        if let Err(error) = &done {
            // One that was cut off was billed all the same.
            let cut_off = error.downcast_ref::<LlmError>();
            if let Some(usage) = cut_off.and_then(|error| error.usage.as_ref()) {
                self.usage.add(Some(usage));
            }
            tracing::warn!("Compaction failed, continuing with the full history: {error:#}");
        }
        done.is_ok()
    }

    // --- its replies ---

    /// A reply without a call is the answer, unless there is nothing in it.
    fn take_text(&mut self, text: String) {
        if is_tool_markup(&text) {
            if self.ending.is_none() {
                let error = "the model wrote its tool calls as text and delivered nothing";
                self.ending = Some(Ending::new(RunStatus::Error, Some(error.to_owned())));
            }
            self.transcript.tell(format!(
                "That reply wrote a tool call as text; it was not run. {DELIVERY_REPAIR}\n\nYour reply, not delivered yet:\n{text}"
            ));
        } else if text.trim().is_empty() {
            self.unusable("the reply was empty");
            self.transcript.tell("Your last reply was empty. Call python to go on, or finish_from_repl or finish to deliver the result.");
        } else if let Some(refusal) = self.refusal(&Value::String(text.clone())) {
            self.transcript.tell(refusal);
        } else {
            self.delivered = Some((text, None));
        }
    }

    /// Runs the calls in order, up to an accepted delivery.
    async fn run_calls(&mut self, calls: &[ToolCall]) {
        let mut shown = Vec::new();
        let mut used = false;
        let mut cells = 0;
        for (at, call) in calls.iter().enumerate() {
            let result = if call.name == PYTHON {
                match call.arguments["code"].as_str() {
                    _ if self.ending.is_some() => NOT_RUN.to_owned(),
                    None => {
                        "Not run: python needs `code`, a string with the code to run.".to_owned()
                    }
                    Some(code) => {
                        used = true;
                        cells += 1;
                        let (text, images) = self.cell(code).await;
                        if !images.is_empty() {
                            shown.push((cells, images));
                        }
                        text
                    }
                }
            } else if is_delivery(call) {
                used = true;
                match self.take_delivery(calls, at).await {
                    Ok(delivered) => {
                        self.delivered = Some(delivered);
                        break;
                    }
                    Err(refusal) => refusal,
                }
            } else {
                format!(
                    "Unknown tool name: '{}'. Available tools: python, finish_from_repl, finish.",
                    first(&call.name, 100)
                )
            };
            self.transcript.push(ConversationMessage::Tool {
                call_id: call.id.clone(),
                content: result.into(),
            });
        }
        for (cell, images) in shown {
            self.transcript.show(cell, &images);
        }
        if used {
            self.unusable = 0;
        } else {
            self.unusable("none of its calls could be run");
        }
    }

    /// Runs one cell. Returns what the model reads and sees.
    async fn cell(&mut self, code: &str) -> (String, Vec<Vec<u8>>) {
        let left = self.deliver_at.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return (NO_TIME.to_owned(), Vec::new());
        }
        let timeout = left.clamp(Duration::from_secs(1), CELL_TIMEOUT);
        let mut outcome = self.repl.exec(code, timeout).await;

        let line = code.lines().find(|line| !line.trim().is_empty());
        let mut step = format!(
            "step {}: {}",
            self.turn,
            first(line.unwrap_or_default(), 120)
        );
        if outcome.failed {
            let error = outcome.output.trim_end().lines().last();
            step.push_str(&format!(" -> {}", first(error.unwrap_or_default(), 200)));
        }
        let step = printable(&step);
        tracing::info!("{step}");
        (self.on_step)(&step);

        let mut text = outcome.output;
        if outcome.browser_gone {
            // A model left without a browser goes looking for another one, such as the user's own.
            text.push_str("\n[The browser is gone and could not be started again. Finish with what you have.]");
            let error = "the browser is gone and could not be started again".to_owned();
            self.over = Some(Ending::new(RunStatus::Error, Some(error)));
        }
        let blind = match (self.options.use_vision, self.text_only) {
            (false, _) => Some("use_vision=False"),
            (true, true) => Some("the model refuses images"),
            (true, false) => None,
        };
        if let Some(why) = blind.filter(|_| !outcome.images.is_empty()) {
            text = format!("{text}\n(screenshot not shown: {why}; read the page as text)");
            text = text.trim().to_owned();
            outcome.images.clear();
        }
        if text.trim().is_empty() {
            text = "(no output)".to_owned();
        }
        (text, outcome.images)
    }

    /// The delivered text and verdict, or what the model has to do instead.
    async fn take_delivery(
        &mut self,
        calls: &[ToolCall],
        at: usize,
    ) -> Result<(String, Option<bool>), String> {
        if self.ending.is_none() && self.split_turn.is_none_or(|turn| turn == self.turn) {
            if let Some(refusal) = shares_its_reply(calls, at) {
                self.split_turn = Some(self.turn);
                return Err(refusal);
            }
        }
        let arguments = &calls[at].arguments;
        let success = match &arguments["success"] {
            Value::Null => None,
            Value::Bool(success) => Some(*success),
            other => return Err(format!("Not delivered: success must be true or false, not {other}. Leave it out if you cannot tell.")),
        };
        let value = if calls[at].name == FINISH {
            let result = arguments["result"].as_str();
            Value::from(result.ok_or(
                "Not delivered: finish needs `result`, a string. For data in the REPL use finish_from_repl.",
            )?)
        } else {
            let expression = arguments["expression"].as_str();
            let expression = expression
                .ok_or("Not delivered: finish_from_repl needs `expression`, a string with a Python expression.")?;
            let value = self.repl.eval(expression).await.map_err(|error| {
                let error = error.to_string();
                let skip = error.chars().count().saturating_sub(2000);
                format!(
                    "Expression failed: {}",
                    error.chars().skip(skip).collect::<String>()
                )
            })?;
            unquoted(value, expression)
        };
        match self.refusal(&value) {
            Some(refusal) => Err(refusal),
            None => Ok((as_text(&value), success)),
        }
    }

    /// Sends one empty delivery of a run back, but not from its last turn.
    fn refusal(&mut self, value: &Value) -> Option<String> {
        if self.repaired {
            return None;
        }
        let refusal = problem(value, &self.workspace)?;
        if self.is_last_turn() {
            tracing::warn!(
                "Delivered as it is on the last request: {}",
                printable(&refusal)
            );
            return None;
        }
        self.repaired = true;
        Some(refusal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_delivery_turn_gets_a_tenth_of_the_time_or_up_to_thirty_seconds() {
        for (timeout, expected) in [(1700, 1530), (300, 270), (100, 70), (8, 4), (4, 2)] {
            let seconds = Duration::from_secs;
            assert_eq!(delivery_at(seconds(timeout)), seconds(expected));
        }
    }
}
