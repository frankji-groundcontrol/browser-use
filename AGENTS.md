# AGENTS.md Version 2
<guidelines>
This fork's product is `browser-use-rs`, a Rust MCP server and agent under [`rust/`](rust/README.md). The Python tree is
upstream browser-use 1.0 plus a few [fork policies](docs/architecture/13-python-1-0-engine.md#fork-policies-on-top-of-upstream).

# Development Rules
- Use [`uv`](https://github.com/astral-sh/uv) instead of `pip`, tabs, and modern typing (`str | None`).
- Do not replace model names. Users try new models which you will not know about yet.
- Tests use a real REPL worker, a real headless Chrome and a scripted model. Never call paid APIs or create cloud
  browsers in tests.
- One regression test per bug, failing before the fix.
- 0.x options that 1.0 cannot honor raise an error naming the option; [`MIGRATING.md`](MIGRATING.md) lists them.
- Never create example files to show off a feature.
</guidelines>

## Documentation

This fork keeps operating knowledge modular under [`docs/`](docs/index.md):
architecture ([`docs/architecture/`](docs/architecture/index.md)), usage
([`docs/usage/`](docs/usage/README.md)), and durable records —
[changelogs](docs/changelogs/README.md), [learning](docs/learning/README.md),
[plans](docs/plans/README.md), [practices](docs/practices/README.md),
[issues](docs/issues/README.md). Update the nearest index when adding docs.

Taking over work? Start at [`docs/HANDOFF.md`](docs/HANDOFF.md); current per-task
status is the [task board](docs/plans/README.md).

Record meaningful changes under [`docs/changelogs/`](docs/changelogs/README.md) —
one dated file for an ordinary change, a dated folder for a large one. A
`[checkpoint]` commit must stage a changelog entry, its active plan, and the
handoff; ordinary commits only get a warning. See the
[docs-recording guardrail](docs/practices/2026-08-26-docs-recording-guardrail.md).

The technical lead defines milestone outcomes, deliverables, checkpoints, and
acceptance evidence, and reviews developer plans for alignment; the dev worker —
any capable coding client — authors the concrete engineering plan and owns
implementation, TDD, routine verification, and first-pass review. See
[technical lead and dev worker operations](docs/practices/2026-08-26-technical-lead-dev-worker-operations.md).

**This is a fork, and this file now diverges from upstream by design.** The
upstream handbook that used to be embedded here was extracted to
[`docs/usage/library/`](docs/usage/library/README.md) on 2026-08-26, so merges
from `upstream/main` will conflict in this file whenever upstream edits it.
Resolve by keeping this router thin and applying upstream's content change to
the corresponding page under `docs/usage/library/`. See
[the router lesson](docs/learning/2026-08-26-fork-router-editable-region.md) and
[upstream sync](docs/practices/upstream-sync-and-port.md).

### Working rules

- **Plan first.** Open the dated record under [`docs/plans/`](docs/plans/README.md)
  *before editing* and drive the task from it as a live checklist — not a writeup
  produced at the end. For systematic work, run or emulate an engineering review
  on that plan, then implement test-driven: failing test, smallest passing
  change, refactor.
- **Coding baseline** (Karpathy-inspired): state uncertain assumptions, prefer the
  simplest useful change, keep the diff surgical, and define how you will verify
  before claiming completion.
- **Modular implementation.** Do not grow chunky, oversized, or
  mixed-responsibility files. Split them in the same change; when a split is too
  large, record it under [`docs/issues/`](docs/issues/README.md) with the target
  structure and a fix prompt.
- **English-only prose** in `docs/`. Keep non-English text only as an exact quote.
- **Privacy.** Redact secrets, tokens, credentials, and provider identifiers
  (project refs, gateway hosts, account IDs, local runtime paths) before
  committing any record.
- **Verify links and indexes.** Every link must resolve, and the nearest index
  needs updating for each record you add, move, or retire.

## Library documentation

Upstream's library handbook used to be embedded here in full. It now lives under
[`docs/usage/library/`](docs/usage/library/README.md) so this file stays a
router — read the page you need instead of loading ~985 lines every session:

| Page | Covers |
| --- | --- |
| [Quickstart](docs/usage/library/quickstart.md) | Install, pick an LLM, run a first agent |
| [Agent](docs/usage/library/agent.md) | `Agent` basics, all parameters, output format, prompting, supported models |
| [Browser](docs/usage/library/browser.md) | `Browser` basics, all parameters, real local Chrome, remote/cloud browsers |
| [Tools](docs/usage/library/tools.md) | Action registry, adding/removing tools, built-ins, tool responses |
| [Going to production](docs/usage/library/production.md) | Deployment, stealth proxies, cookie sync |
| [Help and telemetry](docs/usage/library/support.md) | Getting help; telemetry and how to disable it |
| [Local setup from source](docs/usage/developers/local-setup.md) | Contributor install, pre-commit, CI suite |
