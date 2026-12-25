# Upstream 1.0 sync and Rust feature alignment

Date: 2026-12-25

Upstream browser-use 1.0 replaced its engine: the agent writes Python in a persistent
session that drives the browser over raw CDP. This change merges upstream 1.0.12 and
gives `browser-use-rs` the same capabilities without removing any existing tool.

## Read before upgrading

- **`browser_exec` runs arbitrary Python as you**, with your files and network. A
  client that already auto-approves every `browser-use` tool approves it too, without
  a new prompt. `BROWSER_USE_DISABLE_EXEC=true` removes it and the agent tool.
- **`retry_with_browser_use_agent` is a different agent.** It writes Python instead of
  picking one action per step, so it needs `python3` 3.9 or newer. It stops acting
  after 1700 s, and a run that fails is now a tool error. The same model judges each
  finished run in one more request; `judge: false` turns that off.
- **Model requests changed.** No temperature or output cap is sent unless configured,
  `openai-responses` calls are streamed with `store: false`, and a request never
  follows a redirect. `browser_extract_content` gives up on the model after 49 s.
- **Another browser may be used.** Full Chromium now wins over Playwright's headless
  shell, as was always documented.
- **`browser_upload_file` can send any file you can read to the open page**, and
  `BROWSER_USE_DISABLE_EXEC` does not turn it off.
- **Dialogs no longer freeze the tools.** They are accepted and reported, unless Python
  cells are driving, which answer them themselves. In an attached browser, a dialog in
  a tab you opened is left to you unless a tool is acting on that tab at that moment.
- **Downloads have a place.** A browser started by the server saves files to a private
  temporary directory, never to `~/Downloads`, and a reply names each file.
- **An element index is only good for what it showed.** Within one document it hits the
  element that `browser_get_state` listed or fails and asks for a new
  `browser_get_state`; it is no longer looked up again in a page that has changed.
- **`allowed_domains` of the wrong type is an error.** It used to be ignored, which
  meant no restriction.
- **The Rust workspace is Unix-only**, because the Python worker uses process groups.

## Added

- `browser_exec`: persistent Python cells on the same browser and tab as the other
  tools, with a reply within 50 s and code that keeps running past it.
- `browser_upload_file`: local files into a file input, including hidden ones.
- `browser_screenshot`: `full` and `max_dim`.
- `browser_get_state`: element states, hidden file inputs, `notices`, `load_error`.
- Server instructions, `--cli-mcp` as an alias of `--mcp`, progress notifications for
  agent runs, and client cancellation that really stops a run.
- `BROWSER_USE_LLM_REASONING_EFFORT`, prompt caching for Claude, and token usage in the
  agent's report.

## Fixed

- Typing, clearing and selecting inside iframes and shadow roots hit the wrong element.
- A Chrome 159 accessibility property made the whole accessibility tree disappear.
- `browser_read_clipboard` returned an empty string on Playwright's headless shell.
- Domain rules: ports, subdomains of a prohibited domain, international names and
  trailing dots; no rules now restricts nothing. A tab the user opened in an attached
  browser is refused, never blanked.
- Rate limits, exhausted quotas, failures inside an HTTP 200 and cut-off responses are
  told apart. Errors name their cause and never the gateway address or the key.
- A reply that the provider withheld (`content_filter`, Claude's `refusal`) is an error
  and no longer passes for the answer.
- `browser_navigate` reported success for a URL without a scheme, a download or a
  server that never answered, and then lost the next navigation too. These are errors
  now, and the next navigation works.
- Opening a link to another app, such as `ftp:`, made every later click on the site do
  nothing. It is refused now; a *clicked* one
  [still does that](../../issues/2026-12-25-app-links-swallow-clicks.md).
- `browser_go_back` took 5 s whenever the page came from the back/forward cache.
- Passwords, one-time codes and card data showed in the `text` of `browser_get_state`.
- `browser_type` wrote into the previously focused field when the target was a slider
  or colour input (they are set now), emptied read-only fields, and could delete a field
  inside the wrapper it was given.
- Chromium left by a killed server was never ended on macOS.
- A prohibited URL with a path covers every path and query that starts with it.
- Elements in same-origin iframes have their labels and states.

## Not ported

Browser Use Cloud (login, remote browsers, captcha solver, web search), telemetry and
feedback, `mode='ultrafast'`, secret typing, and Python library features. Browser-level
blocking of a disallowed page is also missing: a page that navigates itself can load
briefly before its tab is reset.

## Python tree

Taken from upstream, with this fork's policies reapplied: see
[13 — Python 1.0 engine](../../architecture/13-python-1-0-engine.md#fork-policies-on-top-of-upstream).
The 0.x engine and the fork's fixes to it are gone; `902978d29` is the last tree that
has them.

See [verification](verification.md) and the
[plan](../../plans/2026-12-25-upstream-1-0-sync/2026-12-25-upstream-1-0-sync.md).
