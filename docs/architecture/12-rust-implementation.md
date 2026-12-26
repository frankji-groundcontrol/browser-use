# 12 · Rust implementation (`browser-use-rs`)

The MCP server deployed on this host is a from-scratch **Rust reimplementation**
of `browser-use --mcp`, living in the Cargo workspace under
[`rust/`](../../rust) on branch `franky-rust`. It exposes 23 MCP tools: the
shared browser surface plus Rust-specific additions. This is a partial port,
not byte-identical Python API or implementation parity. Docs `00`–`11` describe
the Python design; the table below names the Rust runtime boundaries.

The living build log is
[plans/2026-07-05-rust-rewrite/progress.md](../plans/2026-07-05-rust-rewrite/progress.md);
the staged plan is [parity-plan.md](../plans/2026-07-05-rust-rewrite/parity-plan.md).

## Crate map

| Crate | Concern | Design doc |
| --- | --- | --- |
| `bu-core` | The `browser-use-rs` binary (`--mcp` entry). | [07](07-mcp-integration.md) |
| `bu-mcp` | rmcp server: `lib.rs` (tool handlers + dispatch), `tools.rs` (tool defs), `exec.rs` (`browser_exec`, server instructions), `agent.rs` (`retry_with_browser_use_agent`, progress), `tests.rs`. | [04](04-tools-and-action-registry.md), [07](07-mcp-integration.md) |
| `bu-actor` | Single-owner actor serializing all browser work; URL-policy enforcement; per-command timeout; `current.rs` (the current tab, also when it closes), `repl.rs` (what the REPL shares). | [00](00-system-overview.md), [02](02-event-bus-and-watchdogs.md), [08](08-actor-scripting-api.md) |
| `bu-repl` | Persistent Python cells for `browser_exec` and the agent: `worker.py` (embedded, standard library only), `worker.rs` (its process), `cdp.rs` (raw DevTools socket), `host.rs`/`tabs.rs`/`commands.rs`/`dialogs.rs`/`events.rs` (shared tab, dialogs, URL policy). | — |
| `bu-cdp` | Chromium via `chromiumoxide`: `lib.rs` (`BrowserSession`/`BrowserPage`), `dom_tree.rs` (the page's nodes as a list), `dom.rs` (three-tree fusion + filtering), `geometry.rs` (`Rect`/`RectUnion`), `security.rs` (`UrlPolicy`, upstream 1.0's domain rules), `nav_guard.rs` (refuses pages before their request), `discovery.rs` (Chromium/env), `aim.rs` (where to click an element), `input.rs`/`select.rs`/`upload.rs` (acting on form controls), `navigation.rs` (opening pages, going back), `closed_tab.rs` (what takes the place of a closed tab), `clipboard.rs` (taking pasted text off the clipboard), `read.rs` (reading a page that moves on meanwhile), `page_events.rs` (dialogs, failed loads), `app_links.rs` (links to other apps), `downloads.rs`, `identity.rs` (is an indexed element still there), `capture.rs` (screenshots). | [01](01-cdp-transport-and-session-manager.md), [03](03-dom-perception-pipeline.md) |
| `bu-agent` | Upstream 1.0's agent: `run.rs` (loop, budgets), `prompt.rs` (system prompt, tools), `transcript.rs` (history, image pruning, compaction), `delivery.rs` (checks on a result), `judge.rs`, `report.rs`. | [05](05-agent-control-loop.md) |
| `bu-llm` | Provider-agnostic LLM: `client.rs` (HTTP, time limits), `retry.rs`, `error.rs` (`LlmError`), one module per wire format (`responses.rs`, `openai.rs`, `anthropic.rs`, feature-gated `bedrock.rs`), `LlmProvider` enum. | [06](06-llm-provider-abstraction.md) |
| `bu-dom` | `extract_clean_markdown` for `browser_extract_content`. | [03](03-dom-perception-pipeline.md) |
| `bu-bus`, `bu-config`, `bu-session`, `bu-tools` | Reserved empty crates, not runtime implementations. Their proposed responsibilities currently live in `bu-actor`, `bu-cdp`, `bu-llm`, and `bu-mcp`; do not depend on them for functionality. | — |

Several implementation files exceed the repository's preferred module size.
Tests live in sibling `tests.rs` / `live_tests.rs` files. A crate name alone is
not evidence that the corresponding Python subsystem has been ported.

## Concurrency: the single-owner actor

The Python server relies on an event bus + watchdogs ([02](02-event-bus-and-watchdogs.md)).
The Rust design instead funnels **every** browser operation through one
`BrowserActor` task (`bu-actor`): callers hold an `ActorHandle` and send
`Command`s over an mpsc channel, each carrying a `oneshot` reply. This fixes the
within-process race where rmcp spawns a task per request — no two commands ever
touch Chromium concurrently. Two robustness properties fall out:

- **Stable element indexes** — the actor remembers which `backendNodeId` each index
  of a snapshot meant, per document (loader id). Within that document an index hits
  the same element or fails with "call browser_get_state again", whatever the page,
  a cell or an earlier click changed in between (no TOCTOU wrong-click). A document
  without a snapshot is numbered on demand.
- **Per-command 90 s timeout** — a wedged renderer (e.g. an `onclick` that spins
  forever) is dropped and the actor survives; a later command still responds.
  Overridable via `BROWSER_USE_COMMAND_TIMEOUT_MS`.

Multi-process isolation is stronger than Python's shared profile: each Chromium
launch gets a unique `user_data_dir`.

## Python cells: `browser_exec`

One long-lived `python3` child (3.9 or newer, first on `PATH`) keeps the
namespace. It holds no browser connection: every helper is a request over a
private pipe, and `bu-repl` sends the DevTools command itself on its own socket
to the same browser. So the URL policy applies to raw `cdp()` calls, a killed
worker leaves the browser alone, and variables survive a browser relaunch.

- **One tab.** Before a cell's first browser command the REPL takes the actor's
  active tab; after `new_tab`, `switch_tab` or `close_tab` the actor follows it.
- **50 s replies.** A cell runs on its own thread. If its call ends first it keeps
  running, and later calls return the rest. Only `browser_close_all` or the end
  of the server stops it, with everything it started.
- **Exclusion.** `browser_exec` and `retry_with_browser_use_agent` refuse to run
  beside each other. `BROWSER_USE_DISABLE_EXEC=true` turns both off and lists
  neither, because the agent runs Python too.
- **Environment.** The child gets an allowlist: no keys, no `BROWSER_USE_CDP_URL`.
  This keeps secrets out of printed output; it is not a sandbox.
- **Deeply nested JSON.** A command fails at once when its answer nests deeper than 128
  levels, such as `DOM.getDocument` with `depth=-1` on a page nested 60 elements deep, or
  when its parameters do. So does a value for `finish_from_repl`. The error names a way that
  works.
- **Whole numbers beyond 64 bits.** `finish_from_repl` refuses a value that holds one, because
  the server would round it. A partial checkpoint keeps such a value as JSON text.
- **Policy limit.** `Page.navigate`, `Target.createTarget` and every `http_get` hop
  are checked first, and the [navigation guard](#security-url-access-policy) refuses
  what a page does by itself. Around every other command the tab's own frame tree is
  checked, because the browser's record of the URL lags behind a navigation: the result
  of a command that ended up on a disallowed page is withheld, and the tab is reset to
  `about:blank`. A tab in an attached browser that we did not open is refused but
  never reset. Python's own network access is not restricted.

## JavaScript dialogs

An open `alert`, `confirm`, `prompt` or `beforeunload` freezes its page. Whoever
drives the browser owns its dialogs:

- For the `browser_*` tools, `bu-cdp/page_events.rs` accepts a dialog as it opens
  (a prompt with its default text), and the next result reports what it said.
- Once a cell runs, dialogs stay open. The cell is told within seconds and answers
  with `cdp("Page.handleJavaScriptDialog", accept=...)`, in that cell or a later one.
  Chrome lets only a client answer that was attached when the dialog opened, so for a
  popup's own dialog, or one from before the cell, the actor's connection does it. A
  dialog in a tab that is not current is named, with its tab, in the reply.
- Calling another browser tool, even while a cell still runs, or stopping the worker
  hands them back and accepts one that is still open. A cell that starts while the
  tool is at work gets them when it is done.

In an attached browser the tabs we opened, and their popups, stay ours. In a tab the
user opened a dialog is ours only while a `browser_*` command acts on that tab, its
click settle time included. One that opens at another time, or that a cell raises
there, is left open, and a command on that tab fails at once and names it.

Reports are capped: repeats in a row become one line with a count, and only the last
20 lines are kept.

## Navigation

`browser_navigate` waits up to 20 s for a page to arrive and then 8 s for it to load.
Only the second wait may end in a success, with a note. A URL without a scheme, a
download, an empty answer or a silent server is an error, and the tab keeps its page.
`browser_go_back` has the same two waits and the same errors. It watches for the tab's next
document instead of a load event, which a page from the back/forward cache never fires, and
follows the page's request to know when none will come. It is also an error if the tab has no
earlier page, or if the URL policy refused where it led.

## When the current tab closes

A sign-in window closes itself, and in an attached browser its user can close any tab. The
tab that opened it is the current one then, or else any other. In an attached browser the
others are the user's, so there the opener takes over only if browser-use opened it, or if
the model switched to it or sent it input before; otherwise a new blank tab does. The reply
says so once, usually that of the command during which it happened (`bu-actor/current.rs`). A
click, a key, text or `browser_go_back` that comes later was meant for the page that is gone:
it fails once, and nothing is sent. A cell gets its own `tab-closed` error instead.

Text that makes the page close its tab, as a one-time code does, has arrived, and the command
succeeds. What `browser_paste_at_coordinates` put on the clipboard is then replaced by what was
there before from a blank background tab, which closes at once (`bu-cdp/clipboard.rs`).

## Clicks by index

Chrome gives a mouse click to whatever is at that point and reports success either way. So
`browser_click` with an index first asks Chrome what lies in the middle of the element
(`aim.rs`, `DOM.getNodeForLocation`):

- The element, a part of it, its label or, when it takes no mouse itself, what it lies in:
  the click goes there, and nothing scrolls.
- Anything else: the element is scrolled into view, through every frame and scroll box
  around it. If its middle is still covered, 24 more spots of its box are tried, but none
  on another control inside it, and then once more with the element in the middle of the
  screen, away from bars at the edges.
- If no spot is free, the click goes to the middle all the same, because an overlay often
  handles it, and the reply names what took it. An overlay that spans the whole element
  counts as covering all of it, even if its round corners leave a bit free.
- An element that no scrolling brings on screen, such as Flutter's 1×1 placeholder, gets
  `HTMLElement.click()`. So does one that was off the screen and is covered once it is
  there, or hidden, as an item of a menu that closes when the page scrolls.

Right before the press the box of the element is read once more, and if the page has moved
it, the aim is taken again, once. A click can still miss an element that moves in the last
few milliseconds or jumps away under the mouse. One that the page removes when it scrolls
is an error.

Chrome names the wrong place for a link in text set in columns and for everything in a
frame under CSS zoom. Columns are corrected in the page itself, but not in a frame. Where
nothing corrects the place, the reply says which element took the click. Clicks at
coordinates go where they are told. Typing and selecting by index use no mouse.

## Links to other apps

Chrome hands `mailto:` to the mail app without asking. For `slack:` and the like it asks
in a prompt that no DevTools command sees or closes, and until the tab leaves the site its
page gets no mouse and no keys. `bu-cdp/app_links.rs` keeps pages from getting there:

- **A URL we are asked to open** is refused (`refuse_app_url`). Its list of the browser's
  own schemes also makes the two guards below.
- **A listener in every page of a browser launched here**, also in popups, tabs of a cell
  and frames, runs in a JavaScript world of its own. It cancels a link, a script or a form,
  and the page stays as it is. Chrome holds a popup until it has the listener. It would not
  hold the page of a tab that a cell or a tool opens, so that tab is blank first. The
  listener hears of navigations and, on its own, of clicks on links, after every handler of
  the page. Those are for navigations nobody announces: in a page without an origin
  (`data:`, a sandbox), of a frame that sends the tab around it elsewhere, or to a new tab.
- **A block list in the throwaway profile** stops what no listener hears of: the first page
  of a frame or a tab, a redirect, and a script or form in the two cases above. These end on
  an error page. A profile of the user gets no block list, so there the next point applies
  to those.
- **Where nothing is stopped**, in an attached browser or such a profile, the request marks
  the tab, or the new tab that the link opened. Before the next click or key there the mouse
  is moved over a spot of ours, on top of the page. The command is an error that names the
  link only if Chrome certainly dropped that move. When the page hides the mouse from us or
  the spot does not show, as in an SVG file, the input is sent. Typing by index still works,
  because that text does not come through the keyboard.

What was stopped or asked for is a notice in the next reply, or in the cell's own.

## Secret fields

Password, one-time-code and card fields are recognised by their attributes, or by an
earlier snapshot of the same page (`dom.rs`, `is_secret_field`). `browser_get_state`
shows neither their value nor any text derived from it: the shadow text of the field,
the label around it, the option a `<select>` shows, or a computed name that quotes it.

## Downloads

A browser launched here saves every file to one private directory of the server, set at
launch on the actor's connection: Chrome would go back to the user's `~/Downloads` when
the connection that set it closes, so cells may not set another. The next reply of any
tool, or the cell's own, says `[download saved: <path>]`, or that one is still running.
An agent's workspace shows the directory as `downloads/`. An attached browser keeps its
own settings and its downloads are not reported.

## Vendored `chromiumoxide`

[`rust/vendor/chromiumoxide`](../../rust/vendor/chromiumoxide) is the published
0.7.0 with eight changes inside the crate; its `Cargo.toml` explains them. See the
[follow-up](../issues/2026-12-25-vendored-chromiumoxide.md).

## DOM perception ([03](03-dom-perception-pipeline.md))

`bu-cdp/dom.rs` fuses three CDP trees keyed by `backendNodeId`:
`DOM.getFlattenedDocument` (pierce), `DOMSnapshot.captureSnapshot` (computed styles,
paint order, DOM rects), and `Accessibility.getFullAxTree`. The first lists the nodes that
`DOM.getDocument` nests, whose answer cannot be read from about 60 elements deep.
`dom_tree.rs` keeps them as a list, parents first, and every walk is a loop over it, so
depth costs no stack. Interactive detection combines a JS-listener probe
(`DOM.resolveNode` → `DOMDebugger.getEventListeners`), AX roles, and tag/onclick/tabindex
heuristics. The element set is then filtered to match Python's serializer exactly:

- **Paint-order occlusion** (`PaintOrderRemover`): an element fully covered by
  higher-painted **opaque** rects is dropped. Opaque = background ≠
  `rgba(0, 0, 0, 0)` and opacity ≥ 0.8. Uses a disjoint-rect union (`geometry.rs`).
- **Bounding-box containment** (`_apply_bounding_box_filtering`): **tree-based** —
  a propagating interactive ancestor's bounds propagate down the DOM (never across
  siblings), collapsing a ≥99%-contained descendant unless a carve-out applies
  (form control, `label`, nested propagating child, `onclick`, non-empty
  `aria-label`, or `role` in button/link/checkbox/radio/tab/menuitem/option).
  `PROPAGATING_ELEMENTS` is the exact tag+role whitelist (`role=link` excluded).

## Agent loop ([05](05-agent-control-loop.md))

`bu-agent` ports upstream 1.0's loop (see
[13 — the Python 1.0 engine](13-python-1-0-engine.md)); the JSON-action loop of 0.x
is gone. The model has three native tools: `python` runs a cell in a `bu-repl`
namespace of its own, and `finish_from_repl` and `finish` deliver the result. The
whole conversation goes out with every request.

- **Cells.** One at a time, killed after 120 s, in a private workspace directory.
  What `screenshot()` and `show_image()` show follows the tool results as a user
  message, which every wire format accepts. Above 20 messages with images, all but
  the newest 2 lose them. `use_vision=false` sends no image anywhere. When the
  model refuses images, the run goes on from text and the report says so.
- **Budgets.** `max_steps` turns may act. A run they leave unfinished gets one turn
  that can only deliver, and one repair. So does a run at 90% of its 1700 s, or
  earlier on a shorter one. Cells and requests stop where that turn starts.
- **Failures.** Failed cells never end a run. Three turns in a row without anything
  to run lead to the delivery turn and status `error`. A provider failure or a
  browser that cannot be started again ends the acting at once, and no further
  request is made to dress up the result: the report holds the last
  `checkpoint(..., partial=True)`, else the model's last text. One exception: a rate
  limit, server or connection error in the last minute before the delivery turn
  leads to that turn, which has time of its own.
- **Long runs.** Above 180,000 characters, or when the provider says the request is
  too long, everything before the last two turns becomes a summary with a link to
  the full text in the workspace.
- **Claude's thinking** is [signed](https://platform.claude.com/docs/en/build-with-claude/preserved-thinking/prefix-checks)
  together with the system prompt, the tools and every earlier message, and refused
  once any of them changed. So with `anthropic-messages` the delivery turn still
  lists `python`, which then runs nothing, and whenever old images or turns are
  replaced, the thinking after them is left out.
- **Judge.** One more request to the same model, at low effort, with the trace and
  the last 4 distinct screenshots. Its verdict stands beside the agent's own, which
  is `unknown` when the agent gave none. It holds back a finished answer for 45 s at
  most, the look at the last page and all retries included; then the report says
  `Judge: no verdict` and why. A judge that took over 10 s has its time in the report.
- **Report.** `Task completed in N steps` (or `Task not completed ...`), `Success`,
  the result, the error and the visited pages as before, then status, usage, where
  files were left, and the judgement. Only status `error` sets `isError`.

A client that sends a progress token gets a notification after every cell and at
least every 25 s. Differences from upstream: the model's context window is unknown
here, so the default budget for unknown models applies; the judge reads a trace
instead of continuing the conversation; and there is no web search, captcha solver,
secret store or feedback.

## LLM providers ([06](06-llm-provider-abstraction.md))

`bu-llm::LlmProvider` uses explicit `BROWSER_USE_LLM_*` configuration for
OpenAI chat, OpenAI Responses or Anthropic Messages, with Bedrock Converse
behind the `bedrock` feature. Endpoint, API key, API kind and model are explicit;
legacy provider variables do not select a backend. `complete` and `stream`
share one request path: a 429 gets 11 attempts and honours the
provider's own wait up to 60 s, a server or connection error gets 6, and a reply
that fails or breaks off after it started is repeated once. So is an unstreamed
request whose connection broke, because it may have been answered and billed. An
exhausted quota or a withheld reply (`content_filter`, `refusal`) is reported at once.
A caller can set a deadline, which bounds both the waits and the answer. Failures
downcast to `LlmError`, whose kind tells a caller what it can do; its text names the
root cause and carries neither the key nor the gateway's host. Requests are stateless
(`store: false`), so `Completion::replay` holds the reasoning the next request has
to send back.

Simple and typed Anthropic requests share image-source conversion: data schemes
and MIME types are case-insensitive, payload bytes are preserved, and remote
HTTPS image URLs remain image sources. Bedrock remote-image downloading remains
unsupported. See the [current applicability matrix](../plans/2026-10-25-local-install-sync/2026-10-25-local-install-sync.upstream-matrix.md)
for proven contracts and broader gaps.

## Security: URL access policy

`bu-cdp/security.rs` follows upstream 1.0's `DomainRules`
([`domains.py`](../../browser_use/domains.py)): allowed/prohibited domains with
globs, ports, paths and root-domain www handling, and `block_ip_addresses`
covering dotted/decimal/hex/octal IPv4 (exotic Unicode forms are canonicalized
by the `url` crate's IDNA). A `*` inside a host stays within one label: `app*.example.com`
does not match `app1.eu.example.com`. Only `*` alone and `*.example.com` span
several, so a prohibited `*ads*` blocks no host with a dot, and the server logs a
warning about such a prohibited pattern when it starts. The table at the top
of the file lists every form. The policy is sourced from `BROWSER_USE_ALLOWED_DOMAINS` /
`BROWSER_USE_PROHIBITED_DOMAINS` / `BROWSER_USE_BLOCK_IP_ADDRESSES`, and
`retry_with_browser_use_agent`'s `allowed_domains` argument scopes an override for
that run (restored when it ends or is cancelled, even while another command still holds
the browser; agent runs serialized behind a mutex so concurrent runs can't corrupt the
base policy).

While the policy restricts anything, `bu-cdp/nav_guard.rs` has Chrome hold each request
for a document (`Fetch.enable`) until the same rules have judged its URL. A forbidden
page never gets a request, whether a link, a script, a form, a redirect, a popup, a cell
or a tool asked for it, and neither does a download from a forbidden site. The tab keeps
the page it had, and the reply says once `[blocked: <host> is not in allowed_domains
(...). The browser did not load <url>]`; a `goto_url`, `browser_navigate` or
`browser_go_back` that ends this way fails with that text instead. Frames and
subresources are not filtered. It costs one to two milliseconds per page.

- **Whose tabs.** In a browser launched here all of them. In an attached one only those we
  opened, so the user's own navigation is never held, and `new_tab` leaves a blank tab of
  the user alone. In a tab the user opened, `goto_url`, `browser_navigate` and clicks work,
  but a link or redirect can load a forbidden page there. It stays, and that call or the
  next one fails and says that the tab shows it. A popup of our tab is guarded once
  it is known, which is after its first request has left. After a lost connection to an
  attached browser, tabs opened before it are no longer guarded.
- **No deadlock.** A held page waits for its answer, so the answer waits for nothing: each
  is a task of its own, and the browser handle is a read-write lock that only closing
  takes for writing.
- **What it cannot see.** A page that is prefetched, prerendered, restored from the
  back/forward cache or served by its site's own service worker commits without a request.

The checks after the fact catch those, on **every** navigation and content path:
pre-check before navigating, post-redirect reset, new-tab targets,
`guard_active_url` at every observation op (`get_state`/`get_html`/`screenshot`/
`switch_tab`/`close_tab`/`list_sessions`/`page_state`/`go_back`) resetting a
disallowed active page to `about:blank`, and `tabs()` filtering disallowed
background tabs (e.g. from `window.open`). This closed a class of leaks a 3-round
adversarial verification surfaced. Chrome's error page counts as the address that failed, so
that of an allowed site stays and that of a forbidden one is reset. Before it goes back,
`browser_go_back` judges the page by the tab's history, because a tab that waits for a slow
server runs no script.

## Hardening provenance

Historical audits and fixes are recorded in
[progress.md](../plans/2026-07-05-rust-rewrite/progress.md). Current acceptance is
recorded in the completed [hardening plan](../plans/2026-09-16-hardening-review-findings/2026-09-16-hardening-review-findings.md);
historical test counts do not establish current or full parity.

## Build, test, deploy

```bash
# build the binary (add --features bedrock for AWS)
cargo build --manifest-path rust/Cargo.toml -p bu-core --release

# hermetic tests + lint
cargo test  --manifest-path rust/Cargo.toml
cargo clippy --manifest-path rust/Cargo.toml --all-targets -- -D warnings

# live-Chrome tests (serial — parallel is flaky from concurrent launches, not a bug)
cargo test --manifest-path rust/Cargo.toml --features live-chrome -- --test-threads=1
```

Deployment (install + per-agent registration + env, incl. the required `/v1` base
URL) is in [usage/tools/mcp-multi-agent-setup.md](../usage/tools/mcp-multi-agent-setup.md).
CI ([`rust.yml`](../../.github/workflows/rust.yml)) runs all of this on Linux and macOS,
and one session in a visible window; see
[deploying](../practices/deploy-browser-use-rs.md#what-ci-covers).

## Prior art

`browser_use/beta/` drives a separate native Rust core over JSON-RPC; its wire
contract is the conformance oracle, not code owned here — see
[11-beta-rust-bridge.md](11-beta-rust-bridge.md). This workspace is an independent
implementation.
