//! `retry_with_browser_use_agent`: a whole run of the browser agent as one tool call.

use std::{convert::Infallible, future::Future, time::Duration};

use bu_agent::{RunOptions, RunStatus};
use rmcp::{
    model::{
        CallToolResult, ContentBlock, ErrorCode, ErrorData, ProgressNotificationParam,
        ProgressToken,
    },
    Peer, RoleServer,
};
use serde_json::{Map, Value};
use tokio::sync::mpsc;

use crate::{
    browser_tool_error, build_agent_llm, cancelled_result, optional_bool, optional_str,
    BrowserUseMcpServer,
};

pub(crate) const TOOL: &str = "retry_with_browser_use_agent";
/// Several MCP clients give up on a call after 60 s without a word, and one step can take longer.
const HEARTBEAT: Duration = Duration::from_secs(25);

/// Where a client that asked for progress hears of it.
pub(crate) struct Progress {
    pub peer: Peer<RoleServer>,
    pub token: ProgressToken,
}

impl Progress {
    /// Passes on every step, and the last one again while nothing happens.
    async fn report(self, mut steps: mpsc::UnboundedReceiver<String>) -> Infallible {
        let mut message = "started".to_owned();
        let mut sent = 0_u32;
        loop {
            sent += 1;
            tokio::select! {
                Some(step) = steps.recv() => message = step,
                () = tokio::time::sleep(HEARTBEAT) => {}
            }
            // It has to grow with every notification, so it does not count steps.
            let param = ProgressNotificationParam::new(self.token.clone(), sent.into())
                .with_message(message.clone());
            if let Err(error) = self.peer.notify_progress(param).await {
                tracing::debug!(%error, "no progress notification");
            }
        }
    }
}

struct Arguments {
    run: RunOptions,
    model: Option<String>,
    allowed_domains: Option<Vec<String>>,
}

/// Refuses what cannot be meant before a browser starts, instead of running something else.
fn parse(arguments: Option<&Map<String, Value>>) -> Result<Arguments, String> {
    let given = |key: &str| {
        arguments
            .and_then(|arguments| arguments.get(key))
            .filter(|value| !value.is_null())
    };
    let task = given("task")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{TOOL} requires a string task argument"))?;
    if task.trim().is_empty() {
        return Err("task is empty: say what the agent should do".to_owned());
    }
    let mut run = RunOptions::new(task);
    if let Some(steps) = given("max_steps") {
        run.max_steps = steps
            .as_u64()
            .filter(|steps| *steps >= 1)
            .and_then(|steps| usize::try_from(steps).ok())
            .ok_or_else(|| format!("max_steps must be a whole number >= 1, not {steps}"))?;
    }
    if let Some(judge) = given("judge") {
        run.judge = judge
            .as_bool()
            .ok_or_else(|| format!("judge must be true or false, not {judge}"))?;
    }
    if let Some(context) = given("judge_context") {
        let context = context
            .as_str()
            .ok_or("judge_context must be a string or null")?;
        run.judge_context = (!context.is_empty()).then(|| context.to_owned());
    }
    if let Some(use_vision) = optional_bool(arguments, "use_vision") {
        run.use_vision = use_vision;
    }
    // Read as "no limits", a mistyped list would let the agent go anywhere.
    let mut allowed_domains: Option<Vec<String>> = given("allowed_domains")
        .map(|domains| serde_json::from_value(domains.clone()))
        .transpose()
        .map_err(|_| "allowed_domains must be a list of strings")?;
    for pattern in allowed_domains.iter_mut().flatten() {
        *pattern = pattern.trim().to_owned();
        if pattern.is_empty() {
            return Err("allowed_domains must not contain an empty pattern".to_owned());
        }
    }
    Ok(Arguments {
        run,
        model: optional_str(arguments, "model").map(str::to_owned),
        // An empty list is no override, so it can never lift the server's own limits.
        allowed_domains: allowed_domains.filter(|domains| !domains.is_empty()),
    })
}

impl BrowserUseMcpServer {
    pub(crate) async fn retry_agent(
        &self,
        arguments: Option<Map<String, Value>>,
        progress: Option<Progress>,
        cancelled: impl Future<Output = ()> + Send,
    ) -> Result<CallToolResult, ErrorData> {
        let Arguments {
            run,
            model,
            allowed_domains,
        } = parse(arguments.as_ref())
            .map_err(|error| ErrorData::new(ErrorCode::INVALID_PARAMS, error, None))?;
        let (heard, steps) = mpsc::unbounded_channel();
        let told = async {
            match progress {
                Some(progress) => progress.report(steps).await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(cancelled, told);
        // Serialize agent runs: only one drives the shared browser at a time, and
        // the scoped-policy save/restore below is reentrancy-safe under overlap.
        let _agent_guard = match self.agent_lock.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                let _ = heard.send("waiting for another agent run".to_owned());
                let guard = tokio::select! {
                    guard = self.agent_lock.lock() => guard,
                    () = &mut cancelled => return Ok(cancelled_result()),
                    never = &mut told => match never {},
                };
                let _ = heard.send("started".to_owned());
                guard
            }
        };
        let _browser = match self.exec.reserve() {
            Ok(browser) => browser,
            Err(refused) => return Ok(refused),
        };

        // Build the LLM BEFORE mutating the policy, so a config error can't
        // return past the restore and leak the scoped policy into the session.
        let provider = match build_agent_llm(model).await {
            Ok(provider) => provider,
            Err(error) => {
                return Ok(browser_tool_error(
                    "retry_with_browser_use_agent failed",
                    error,
                ))
            }
        };

        let restore = match allowed_domains {
            Some(domains) => match self.actor.get_policy().await {
                Ok(base) => {
                    // An explicit list holds even where security is off by default.
                    let scoped = bu_actor::BrowserUrlPolicy {
                        disable_security: false,
                        allowed_domains: domains,
                        ..base.clone()
                    };
                    match self.actor.set_policy(scoped).await {
                        Ok(_) => Some(base),
                        Err(error) => {
                            return Ok(browser_tool_error("browser policy update failed", error))
                        }
                    }
                }
                Err(error) => return Ok(browser_tool_error("browser policy read failed", error)),
            },
            None => None,
        };

        let on_step = |step: &str| {
            let _ = heard.send(step.to_owned());
        };
        // No `?` between set_policy(scoped) and the restore below; run_task
        // returns a report rather than propagating errors, so restore always runs.
        // A cancelled client stops only the run itself, for the same reason.
        let report = tokio::select! {
            report = bu_agent::run_task(&run, &self.actor, &provider, on_step) => Some(report),
            () = &mut cancelled => None,
            never = &mut told => match never {},
        };

        if let Some(base) = restore {
            let _ = self.actor.set_policy(base).await;
        }
        let Some(report) = report else {
            return Ok(cancelled_result());
        };
        let content = vec![ContentBlock::text(report.to_text())];
        Ok(match report.status {
            RunStatus::Error => CallToolResult::error(content),
            _ => CallToolResult::success(content),
        })
    }
}

#[cfg(test)]
#[path = "agent_tests.rs"]
mod tests;
