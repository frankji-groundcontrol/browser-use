//! Running the autonomous agent from the terminal.
//!
//! Wiring only — the loop itself is `bu_agent::run_task`, the same call the
//! `retry_with_browser_use_agent` MCP tool makes, so CLI and MCP cannot drift
//! in behaviour.

use std::io::{stdout, IsTerminal};

use anyhow::{Context, Result};
use bu_actor::ActorHandle;
use bu_agent::{printable, RunStatus};
use bu_llm::LlmProvider;

use crate::cli::RunOptions;

pub async fn run_task(options: RunOptions) -> Result<()> {
    // Set before the actor spawns: headless-ness is read from the environment
    // when Chromium launches, so reusing that path avoids a second mechanism.
    if options.headful {
        std::env::set_var("BROWSER_USE_HEADLESS", "false");
    }

    let config = bu_llm::LlmConfig::from_env_with_model_override(options.model)
        .context("could not resolve LLM configuration")?;
    let model = config.model.clone();
    let provider: LlmProvider = LlmProvider::from_config(config).await?;

    eprintln!("· model {model}, up to {} steps", options.max_steps);

    let actor = ActorHandle::spawn();
    let run = bu_agent::RunOptions {
        max_steps: options.max_steps,
        use_vision: options.use_vision,
        // One more request per run, and nobody here asked for a second opinion.
        judge: false,
        ..bu_agent::RunOptions::new(options.task)
    };
    let report = bu_agent::run_task(&run, &actor, &provider, |step| eprintln!("· {step}")).await;

    // Prioritized shutdown cancels pending work and reaps owned Chromium before
    // the runtime exits, including on unsuccessful agent reports.
    actor
        .shutdown()
        .await
        .context("failed to shut down browser")?;

    // The answer goes to stdout so it can be piped; progress and the rest go to
    // stderr for the same reason. Page text must not drive a terminal.
    let answer = &report.final_result;
    if !answer.trim().is_empty() {
        if stdout().is_terminal() {
            println!("{}", printable(answer));
        } else {
            println!("{answer}");
        }
    }
    if !report.partial_result.trim().is_empty() {
        eprintln!("· partial result: {}", printable(&report.partial_result));
    }
    eprintln!(
        "· {} in {} step{}, {:.0} s, {} input and {} output tokens",
        report.status.as_str(),
        report.steps,
        if report.steps == 1 { "" } else { "s" },
        report.seconds,
        report.usage.input,
        report.usage.output,
    );
    if let Some(files) = &report.files {
        eprintln!("· files left in {}", files.display());
    }
    if let Some(error) = &report.error {
        eprintln!("· error: {}", printable(error));
    }

    // Exit non-zero when the agent did not succeed, so the CLI composes with
    // shell control flow instead of always looking like it worked. An answer
    // without a verdict is not a failure.
    if report.status != RunStatus::Completed || report.success == Some(false) {
        anyhow::bail!("agent did not complete successfully");
    }
    Ok(())
}
