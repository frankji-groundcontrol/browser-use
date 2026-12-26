# MCP server: multi-agent setup

How to install browser-use as an MCP **server** and register it with several
coding agents at once (Claude Code, OpenAI Codex CLI, OpenCode, Hermes, Kimi
Code, Qoder, Grok, Antigravity CLI), so each agent can drive a real browser through the same
tools.

> **What's deployed here.** The server in production on this host is the Rust
> reimplementation, **`browser-use-rs --mcp`** (crate workspace under
> [`rust/`](../../../rust), branch `franky-rust`) — a drop-in replacement for the
> Python `browser-use --mcp`: its `tools/list` is a superset of Python's, with
> 15 of Python's 16 tools byte-identical (see [the tool surface](#the-tool-surface)). See
> [architecture/12-rust-implementation.md](../../architecture/12-rust-implementation.md)
> for the design. The original Python setup is kept at the end as a rollback
> path. Secrets and private endpoints are shown as placeholders.

## The tool surface

`browser-use-rs --mcp` speaks MCP over stdio and exposes **23 tools** — 15 with
names/schemas byte-identical to the Python 0.x server, `browser_type` (Python's
schema plus a coordinate mode, so `index` is optional), 6 additions, and
upstream 1.0's `browser_exec`:

- **14 low-level primitives** — `browser_navigate`, `browser_click`,
  `browser_type`, `browser_get_state`, `browser_get_html`, `browser_screenshot`,
  `browser_scroll`, `browser_go_back`, `browser_list_tabs`, `browser_switch_tab`,
  `browser_close_tab`, `browser_list_sessions`, `browser_close_session`,
  `browser_close_all`. These need **no LLM key**; the calling agent is the brain.
- **2 LLM-backed tools** — `browser_extract_content` (page → structured answer)
  and `retry_with_browser_use_agent` (an autonomous sub-agent that writes Python
  for the same browser, so it needs `python3` as well). These call the server's own
  OpenAI-compatible (or AWS Bedrock) model, so they need `BROWSER_USE_LLM_*`
  configured (§3). An agent run can take 28 minutes: a client with a shorter limit
  should send a progress token, and gets a notification at least every 25 s. By
  default the same model judges the finished run in one more request, which may
  hold back the answer for 45 s at most; `judge: false` leaves that out.
- **6 fork-only additions** — `browser_upload_file` (local files into a file input,
  including the hidden ones behind styled buttons), `browser_paste_at_coordinates` and
  `browser_press_key` (keyboard input for canvas pages such as Flutter Web, where
  there is no element to index; `browser_press_key` takes combos like `Meta+a`
  and runs the editing command, not just the key event),
  `browser_set_viewport` (check responsive layouts
  at a real width without relaunching, so the session survives),
  `browser_read_clipboard` (capture text a page only exposes via a "Copy"
  button), and `browser_select_option` (drive native `<select>` dropdowns, which
  cannot be opened by synthetic mouse clicks under CDP). See
  [browser-sessions-and-login.md](browser-sessions-and-login.md).

- **`browser_exec`** — Python in a persistent namespace on the same browser and
  tab, for loops, extraction, uploads, dialogs, iframes and raw CDP. Needs
  `python3` 3.9 or newer on the server's `PATH`; no LLM key. A call replies within
  50 s; code still running keeps running, and `code: ""` waits for it.

> **`browser_exec` and `retry_with_browser_use_agent` run arbitrary code as you**,
> with your files and network. The agent's code is written by the model after
> reading web pages, which can try to mislead it. A client that already
> auto-approves every `browser-use` tool approves both after an upgrade: review
> those rules first, or set `BROWSER_USE_DISABLE_EXEC=true`, which removes
> both.

### Flutter Web and canvas pages

Click the `Enable accessibility` control first (a 1×1 `flt-semantics-placeholder`
at (-1, -1), index 0). An index click on a tiny or off-screen node is activated
with a DOM `click()` instead of a mouse event, which would miss it; afterwards
`browser_get_state` should list the real controls. If the tree stays empty, take
a `browser_screenshot` and use `browser_type` or `browser_paste_at_coordinates`
with coordinates. Checked on a real Flutter Web 3.44.8 login page (2026-10-15,
headless, locally built; the binary was a debug build from this tree): the index
click removes the placeholder and `Email`, `Password` and `Log in` appear.
`browser_type` by index into a Flutter field works because the server makes every
page it drives report itself focused; Chromium's initial tab starts unfocused and
Flutter dropped the first text typed into it
([issue](../../issues/2026-10-15-flutter-index-typing-drops-text.md)). Flutter builds
nodes lazily, so a field below the fold is not in `browser_get_state` yet: call
`browser_scroll` (a wheel event at the viewport centre when the window cannot
scroll; it may take two calls) until it appears. Checked on Flutter 3.44.8 only,
headless, as CanvasKit and as a WasmGC build. If the typed text does not show up,
fall back to coordinates.

## 1. Build & install the Rust binary

```bash
cd rust
cargo build -p bu-core --release           # -> rust/target/release/browser-use-rs
install -m755 target/release/browser-use-rs ~/.local/bin/browser-use-rs
```

Ensure `~/.local/bin` is on `PATH`. For AWS Bedrock support build with
`--features bedrock` (off by default so the OpenAI-compatible binary stays lean).

If a server is already running (agents keep the MCP subprocess alive), the copy
fails with *"Text file busy"*; unlink first so running processes keep the old
inode: `rm -f ~/.local/bin/browser-use-rs && cp … ~/.local/bin/browser-use-rs`,
then restart the agent to pick it up.

## 2. Chromium (headless-safe, auto-discovered)

Chromium is **not bundled**. The binary uses the first set of
`PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH`, `PLAYWRIGHT_CHROME_EXECUTABLE_PATH`,
`CHROMIUM_PATH` or `CHROME` that names a file; else the newest full Chromium under
`PLAYWRIGHT_BROWSERS_PATH` if that is set, then `~/.cache/ms-playwright`, then `~/Library/Caches/ms-playwright` (Playwright's folder on
macOS); else an installed Chrome. A `chromium_headless_shell-*` is
used only when that directory has no full build, because the shell's clipboard reads
come back empty. Install or update it with:

```bash
PLAYWRIGHT_SKIP_BROWSER_GC=1 npx -y playwright@latest install --no-shell chromium
```

The variable keeps the older builds, which other tools on the machine may still use; without
it Playwright deletes those it thinks nobody needs. A running server keeps its browser and
takes the new build at its next start. macOS checks a new build once when it first starts, so
start it once by hand: three test runs that started it at the same moment failed after 9 s.

Chromium's sandbox stays on. If a launch fails for any reason, the server retries
once with `--no-sandbox` and logs a warning; Ubuntu 23.10+/24.04 needs that
(`apparmor_restrict_unprivileged_userns=1`). Inside another sandbox (`sandbox-exec` on
macOS) Chromium starts but its pages crash, which is no failed launch, so every tool
times out: run the server outside it, or point `CHROME` at a script that starts the
browser with `--no-sandbox`. Headless
is the default; set `BROWSER_USE_HEADLESS=true` explicitly if you want to be sure.

Unlike the Python server, **each process gets its own unique `user_data_dir`**,
so multiple agents can drive browsers in parallel with no `SingletonLock`
contention.

## 3. Environment

The LLM is configured by four variables. Nothing else selects a backend — in
particular, exporting `OPENAI_API_KEY` for some other tool can no longer change
which model the agent talks to.

| Var | Purpose |
| --- | --- |
| `BROWSER_USE_LLM_BASE_URL` | Endpoint base. Used **exactly as given** for the first request. |
| `BROWSER_USE_LLM_API_KEY` | Credential. Sent as `Authorization: Bearer` (OpenAI) or `x-api-key` (Anthropic). |
| `BROWSER_USE_LLM_API` | Wire format: `openai-responses` (default), `openai-chat`, `anthropic-messages`, or `bedrock` (needs the `bedrock` build). |
| `BROWSER_USE_LLM_MODEL` | Model id. Required — there is no default. |
| `BROWSER_USE_LLM_TEMPERATURE` | Optional; not sent unless set. Current Claude and OpenAI reasoning models reject it. |
| `BROWSER_USE_LLM_MAX_TOKENS` | Optional output cap; not sent unless set, except on `anthropic-messages`, which requires one and gets `16384`. Reasoning tokens count against it. |
| `BROWSER_USE_LLM_REASONING_EFFORT` | Optional; not sent unless set. Passed on as given (`low`, `medium`, `high`, …). Not supported with `bedrock`. |

`openai-responses` requests are streamed and sent with `store: false`. Requests
never follow a redirect, so the base URL has to be the final one.

Route per format: `{base}/responses`, `{base}/chat/completions`, `{base}/messages`.

### Where the key lives

Each setting resolves through three layers, most explicit first:

1. **The process environment** — what an agent's MCP config passes. Still wins,
   so a single agent can be pinned to a different model or endpoint.
2. **`~/.config/browser-use/.env`** — the single source for everything else.
   Override the path with `BROWSER_USE_ENV_FILE`.
3. **The macOS Keychain**, service `browser-use-llm` — consulted for
   `BROWSER_USE_LLM_API_KEY` only, since it stores a password rather than a
   configuration.

So the normal setup is one file and **no secret in any agent's config**:

```bash
mkdir -p ~/.config/browser-use && chmod 700 ~/.config/browser-use
umask 077 && cat > ~/.config/browser-use/.env <<'EOF'
BROWSER_USE_LLM_BASE_URL=https://…/v1
BROWSER_USE_LLM_API=openai-responses
BROWSER_USE_LLM_MODEL=gpt-5.6-sol
BROWSER_USE_LLM_API_KEY=sk-…
EOF
```

To keep the key out of the filesystem entirely, omit it from the `.env` and put
it in the Keychain instead — it must be seeded from a **local terminal**, since a
non-interactive SSH session cannot unlock the login keychain:

```bash
security add-generic-password -U -a "$USER" -s browser-use-llm -w 'sk-…'
```

Rotation is then one command (or one file), not an edit across every agent.

> **Why this exists.** The key used to be copied literally into all five agent
> configs per host, and `~/.grok/config.toml` was created world-readable (0644)
> holding it. `grok`'s own `auth.json` is 0600, so the exposure was specific to
> the file that MCP env blocks land in. Check permissions after any
> `grok mcp add`: see
> [issues/2026-08-27-agent-config-world-readable-secrets.md](../../issues/2026-08-27-agent-config-world-readable-secrets.md).

**Base URL: exact first, `/v1` as a fallback.** The URL you set is the URL used.
Only if that route 404s — or answers 200 with an HTML landing page, which is how
gateways signal a wrong root — is the alternate root tried once (a bare host
gains `/v1`; a versioned one loses it). This is worth pinning correctly: on the
gateway in use here, `/v1/chat/completions` serves JSON while `/chat/completions`
returns the console's HTML, so setting the base to `https://…/v1` saves a wasted
round trip on every call.

**"Browser Use" means two different things — don't conflate them.** This
repository is the browser-automation *tool*. Browser Use also sells a hosted
*model* service (the `bu-*` family) at `llm.api.browser-use.com`, on a separate
account with its own key from `cloud.browser-use.com`. The tool does not require
it: point `BROWSER_USE_LLM_BASE_URL` at whatever model provider you already use.
A key for your own gateway will **not** authenticate against `llm.api.browser-use.com`,
and vice versa.

The `bu-*` models are ordinary LLMs, marketed as faster and cheaper for browser
tasks rather than more capable — so a frontier general model is a reasonable or
better choice, trading their speed for stronger reasoning.

If you *do* want that service, it needs no special provider — it is an
OpenAI-compatible endpoint:

```bash
BROWSER_USE_LLM_BASE_URL=https://llm.api.browser-use.com/v1
BROWSER_USE_LLM_API=openai-chat
BROWSER_USE_LLM_MODEL=bu-2-0
```

A 401 or 402 from that host is reported with the fix (invalid key / exhausted
credits and where to top up) rather than as a bare HTTP status.

Browser-side settings are unchanged:

| Var | Purpose |
| --- | --- |
| `BROWSER_USE_HEADLESS` | `true` for servers. |
| `BROWSER_USE_ALLOWED_DOMAINS` | Optional comma-separated allowlist; navigation off-list is refused before its request is sent, and the tab keeps its page. In a browser attached with `BROWSER_USE_CDP_URL` this holds only in tabs browser-use opened: in a tab you opened, a link or redirect can still load such a page, and the tab stays on it. Entries: `example.com`, `*.example.com` (all subdomains), `example.com/docs`, `https://example.com`. A `*` elsewhere in a host stays within one label. |
| `BROWSER_USE_PROHIBITED_DOMAINS` | Optional denylist (consulted when no allowlist is set). Same entries, and the same limit to browser-use's own tabs; `example.com` covers its subdomains here. A `*` inside a host stays within one label, so `10.*` blocks no address and `*ads*` no host with a dot: write `*.example.com`, or set `BROWSER_USE_BLOCK_IP_ADDRESSES` for addresses. The server logs a warning about each such entry when it starts. |
| `BROWSER_USE_BLOCK_IP_ADDRESSES` | `true` to reject bare-IP navigation (SSRF hardening). |
| `BROWSER_USE_CDP_URL` | Attach to an already-running Chrome instead of launching one. `browser_navigate` opens a new tab there unless the agent switched to a tab of yours or used it. |
| `BROWSER_USE_USER_DATA_DIR` | Reuse a profile across runs so logins survive. |
| `BROWSER_USE_DISABLE_EXEC` | `true` removes `browser_exec` and `retry_with_browser_use_agent`: both run Python as the user. |

> **Removed 2026-08-27.** `OPENAI_API_KEY`, `OPENAI_BASE_URL`, `ANTHROPIC_API_KEY`,
> `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `MODEL_PROVIDER`,
> `BROWSER_USE_OPENAI_API`, and `BROWSER_USE_API_KEY` are no longer read at all.
> The old `ANTHROPIC_*` path never spoke Anthropic — it sent OpenAI-shaped bodies
> and only worked because those gateways serve both protocols; use
> `BROWSER_USE_LLM_API=anthropic-messages` for the real thing.

**No User-Agent workaround is needed.** The Rust client uses `reqwest`'s default
UA, which does not contain `OpenAI`, so gateways that WAF-block the official SDK's
fingerprint accept it directly. (This is why the Python wrapper existed — see §6.)

## 4. Register with each agent

All eight agents launch a local/stdio MCP server; point each at
`browser-use-rs --mcp`. With the model settings in `~/.config/browser-use/.env` (§3) an entry
needs no `env` at all, and that is how the three Macs are set up. The examples below that pass
`BROWSER_USE_LLM_*` are for a client that should use another model.

Checked on 2026-12-26, "yes" means that the client connected (Codex only lists its servers as
enabled; Hermes is installed on none of the three):

| | Claude Code | Codex | OpenCode | Grok | Qoder | Kimi Code | Antigravity (`agy`) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| main MacBook | yes | enabled | yes | yes | registered; its quota was used up and it started no server | yes | yes |
| MBP-local | yes | enabled | yes | yes | yes | yes | yes |
| `franks-mac-mini` | yes | enabled | yes | not installed | yes, needs a sign-in | registered, needs a sign-in | registered, needs a sign-in |

| Agent | Config file | Has an `mcp add` CLI |
| --- | --- | --- |
| Claude Code | `~/.claude.json` | yes |
| Codex CLI | `~/.codex/config.toml` | yes |
| OpenCode | `~/.config/opencode/opencode.jsonc` | yes |
| Hermes | `~/.hermes/config.yaml` | no |
| Grok | `~/.grok/config.toml` | yes |
| Qoder | `~/.qoder/settings.json` | yes |
| Kimi Code | `~/.kimi-code/mcp.json` | **no — edit the file** |
| Antigravity CLI | `~/.gemini/config/mcp_config.json` | yes |

**Claude Code** (env values passed by `${VAR}` reference, expanded at spawn):

```bash
claude mcp add browser-use -s user \
  -e BROWSER_USE_LLM_API_KEY='${BROWSER_USE_LLM_API_KEY}' \
  -e BROWSER_USE_LLM_BASE_URL='${BROWSER_USE_LLM_BASE_URL}' \
  -e BROWSER_USE_LLM_API='openai-responses' \
  -e BROWSER_USE_LLM_MODEL='gpt-5.6-sol' -e BROWSER_USE_HEADLESS='true' \
  -- browser-use-rs --mcp
```

**Codex CLI** — register the installed binary in `~/.codex/config.toml`:

```bash
codex mcp add browser-use --env BROWSER_USE_HEADLESS=true -- \
  "$HOME/.local/bin/browser-use-rs" --mcp
```

Use an absolute executable path so registration does not depend on the client's
PATH. The resulting entry is equivalent to:

```toml
[mcp_servers.browser-use]
command = "/absolute/path/to/browser-use-rs"
args = ["--mcp"]
enabled = true
[mcp_servers.browser-use.env]
BROWSER_USE_HEADLESS = "true"
```

21 of the 23 tools need no LLM credential; the two model-backed
tools use the separate settings described in §3. Keep credentials out of this
entry. Verify that Codex lists the registration as enabled, then launch its
read-back command for sequential initialization, tool discovery and a local
browser smoke. A working executable alone does not establish registration.
Reopen an existing Codex client to load a newly added entry; `/mcp` shows the
active server inventory. See [OpenAI's MCP configuration documentation](https://learn.chatgpt.com/docs/extend/mcp?surface=cli).

Codex CLI 0.164.0 normalized unrelated config fields while adding the entry in
the 2026-10-25 repair. Preserve a private 0600 backup and compare other settings
after the edit. This repair appended only the new TOML entry to the original
file, preserving its existing bytes. Never print a raw config or MCP env dump
when it may contain credentials.

**OpenCode** 2 — where the config has `mcp.servers`, or no server yet:

```bash
opencode mcp add --global browser-use -- ~/.local/bin/browser-use-rs --mcp
```

Where the servers stand directly under `mcp`, as in version 1, that command would mix the two
layouts in one file. Add the entry by hand in the old one, which version 2 still reads:

```json
"browser-use": {
  "type": "local",
  "command": ["/Users/me/.local/bin/browser-use-rs", "--mcp"],
  "enabled": true
}
```

**Hermes** — top-level `browser-use` under the MCP servers key in `config.yaml`:

```yaml
browser-use:
  command: browser-use-rs
  args: [--mcp]
  enabled: true
  env:
    BROWSER_USE_LLM_API_KEY: "${BROWSER_USE_LLM_API_KEY}"
    BROWSER_USE_LLM_BASE_URL: "https://…/v1"
    BROWSER_USE_LLM_API: "openai-responses"
    BROWSER_USE_LLM_MODEL: "gpt-5.6-sol"
    BROWSER_USE_HEADLESS: "true"
```

**Grok** — `grok mcp add` writes `[mcp_servers.browser-use]` into
`~/.grok/config.toml`. Everything after `--` is the server command:

```bash
grok mcp add browser-use -s user \
  -e BROWSER_USE_LLM_API_KEY="$BROWSER_USE_LLM_API_KEY" \
  -e BROWSER_USE_LLM_BASE_URL="$BROWSER_USE_LLM_BASE_URL" \
  -e BROWSER_USE_LLM_API='openai-responses' -e BROWSER_USE_LLM_MODEL='gpt-5.6-sol' \
  -- ~/.local/bin/browser-use-rs --mcp
```

**Qoder** — `qoder mcp add` writes a `stdio` entry into `~/.qoder/settings.json`:

```bash
qoder mcp add browser-use -s user -t stdio \
  -e BROWSER_USE_LLM_API_KEY="$BROWSER_USE_LLM_API_KEY" \
  -e BROWSER_USE_LLM_BASE_URL="$BROWSER_USE_LLM_BASE_URL" \
  -e BROWSER_USE_LLM_API='openai-responses' -e BROWSER_USE_LLM_MODEL='gpt-5.6-sol' \
  -- ~/.local/bin/browser-use-rs --mcp
```

**Antigravity CLI** — the Antigravity app reads the same file where
`~/.gemini/antigravity/mcp_config.json` is a link to it; "Antigravity IDE" has its own:

```bash
agy mcp add browser-use -- ~/.local/bin/browser-use-rs --mcp
```

**Kimi Code** — no `mcp` subcommand, so merge into `~/.kimi-code/mcp.json`
directly (user-global; Kimi honours `$KIMI_CODE_HOME` first). Merge rather than
overwrite, so sibling servers survive:

```bash
F=~/.kimi-code/mcp.json
jq '.mcpServers["browser-use"] = {
      command: "/Users/me/.local/bin/browser-use-rs", args: ["--mcp"],
      env: {BROWSER_USE_LLM_API_KEY: env.BROWSER_USE_LLM_API_KEY,
            BROWSER_USE_LLM_BASE_URL: env.BROWSER_USE_LLM_BASE_URL,
            BROWSER_USE_LLM_API: "openai-responses",
            BROWSER_USE_LLM_MODEL: "gpt-5.6-sol"}
    }' "$F" > "$F.tmp" && mv "$F.tmp" "$F" && chmod 600 "$F"
```

`kimi doctor` validates `config.toml`/`tui.toml` but **not** `mcp.json`, so check
the server actually loaded with a one-shot prompt instead:
`kimi -p "List only the names of your available browser_* tools."` — expect 22
`browser_*` names (the 23rd tool, `retry_with_browser_use_agent`, does not carry
the prefix).

Verify: `claude mcp get browser-use` (expect ✔ Connected; run it in a folder Claude Code
trusts), `opencode mcp list` (twice: the first call in a folder says that there are no
servers), `codex mcp get browser-use`, `hermes gateway restart && hermes gateway status`, `qoder mcp list`
(to a file: through a pipe its end can be missing), and `grok mcp doctor browser-use` (naming the server matters — a bare `grok mcp
doctor` probes *every* configured server and stalls on any unreachable one). A
quick manual smoke test — pipe `initialize` then `tools/list` into
`browser-use-rs --mcp` and expect 23 tools.

> `qoder mcp get <name>` prints the server's `env` block in plaintext, API key
> included. Prefer `qoder mcp list` when the output might be shared.

MCP servers run as agent subprocesses. After reinstalling the binary or changing
env, **restart the agent session** (or its gateway, e.g. `hermes gateway
restart`) so it respawns the new binary — a long-lived subprocess keeps the old
one until then.

## 5. Install the skill

[`rust/skills/browser-use/SKILL.md`](../../../rust/skills/browser-use/SKILL.md) tells an agent
what it cannot know from the tools: that `browser-use-rs` exists when it has only a shell, and
what to do when a site wants the user's login. Copy it to `~/.agents/skills`, which most
clients read, and link it for those that read only their own folder:

```bash
mkdir -p ~/.agents/skills/browser-use ~/.claude/skills ~/.qoder/skills
cp rust/skills/browser-use/SKILL.md ~/.agents/skills/browser-use/
for d in ~/.claude/skills ~/.qoder/skills; do ln -sfn ../../.agents/skills/browser-use $d/browser-use; done
```

The skills under `skills/` in this repository are upstream's. They teach the Python command
`browser-use`, which attaches to the user's running Chrome, so do not install both under the
same name.

## 6. Rollback to the Python server

The Python install is retained for rollback. Repoint an agent's `browser-use`
command back to the Python wrapper, which patches the OpenAI SDK's User-Agent,
optionally appends `/v1` (`BROWSER_USE_MCP_FORCE_V1=1`), and defaults to
headless:

```bash
claude mcp remove browser-use -s user
claude mcp add browser-use -s user \
  -e OPENAI_API_KEY='${OPENAI_API_KEY}' -e OPENAI_BASE_URL='${OPENAI_BASE_URL}' \
  -- ~/.local/share/uv/tools/browser-use/bin/python ~/.config/browseruse/mcp-launch.py
```

Background on the three gateway obstacles the wrapper fixes (`/v1` path, model
family, User-Agent WAF):
[learning/2026-07-05-openai-gateway-sdk-fingerprint-block.md](../../learning/2026-07-05-openai-gateway-sdk-fingerprint-block.md).
