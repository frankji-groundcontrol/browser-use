# 13 · Python 1.0 engine (upstream)

Upstream browser-use 1.0 (1.0.12, merged here up to `9eee74e3a`) replaced the 0.x
design in pages 00–11. The model no longer picks one action per step from a DOM
dump. It writes Python in one persistent REPL that has the
[browser-harness](https://github.com/browser-use/browser-harness) helpers and raw
CDP, on [Pydantic AI](https://ai.pydantic.dev).

```
Agent(task, llm, browser).run()      browser_use/agent/service.py    0.x API on top, lifecycle
  -> resolve_model(llm)              browser_use/llm/__init__.py     model strings, gateway default
  -> Browser.start()                 browser_use/browser/browser.py  cloud | 'chromium' (local.py) | 'chrome' | cdp_url
  -> run(agent, task, Session)       browser_use/agent/loop.py       python tool, finish, budgets, pruning, compaction
       python(code) -> Repl.call()   browser_use/repl/session.py     spawns the worker, allowlisted env, redaction
                    -> worker        browser_use/repl/worker.py      runs cells; helpers, screenshot, checkpoint
  <- AgentHistoryList                browser_use/agent/views.py      status, output, success, usage
```

- The MCP server ([`cli_mcp.py`](../../browser_use/mcp/cli_mcp.py)) exposes
  `browser_exec`, `browser_screenshot`, `browser_login` and `browser_feedback`.
  The 0.x `browser_*` tools now return an error there. The Rust server keeps
  them; see [12](12-rust-implementation.md).
- [`MIGRATING.md`](../../MIGRATING.md) lists every 0.x option and its 1.0 answer.
- The last tree with the 0.x engine is
  [`902978d29`](https://github.com/frankji-groundcontrol/browser-use/tree/902978d29).

## Fork policies on top of upstream

Keep these when merging upstream; `tests/ci/test_release_contracts.py` locks them.

| Policy | Where |
| --- | --- |
| Telemetry is opt-in (`ANONYMIZED_TELEMETRY=true`); upstream is opt-out | [`config.py`](../../browser_use/config.py) |
| Even opted in, visited URLs, hosts, error messages, results and judgements are never sent | `CONTENT_FIELDS` in [`telemetry/views.py`](../../browser_use/telemetry/views.py) |
| A publish is serialized and never cancelled midway | [`publish.yml`](../../.github/workflows/publish.yml) |
| `uv.lock` is required, not optional, in the image and in `bin/setup.sh` | [`Dockerfile`](../../Dockerfile), [`setup.sh`](../../bin/setup.sh) |

Upstream's tests for scrubbing those content fields still run: a fixture in
`tests/ci/conftest.py` lifts the filter for them.
