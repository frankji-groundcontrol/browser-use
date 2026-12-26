# MCP server and CLI on three Macs, and newer MCP clients connect

Date: 2026-12-26
Plan: [set up three Macs](../plans/2026-12-26-three-mac-setup.md)

## Newer clients no longer lose the server

Clients of protocol 2026-07-28 ask `server/discover` before `initialize`, to find out whether
a server is older. `rmcp` 2.1 ended our server over that question. A client that starts it
again never noticed; Qoder's `mcp list` said "Disconnected". The server now answers such a
question with "method not found", which the
[specification](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning)
tells the client to take as "use `initialize`", and stays. The code is in
`rust/crates/bu-mcp/src/handshake.rs`.

`rmcp` 3 does this itself and speaks the new protocol as well. Moving to it is a major upgrade
and was not done; no client in use needs it yet.

## Setup

- `franks-mac-mini` has the server, the CLI and the model settings for the first time.
- OpenCode and Grok are registered on both MacBooks, where they had no entry, and Claude Code,
  Codex, OpenCode, Qoder and Kimi Code on the mini. The Antigravity CLI (`agy`) was missed at
  first and is registered on all three. Every config has a private backup next to
  it, `*.bak-browseruse-20261226`, and nothing else in it changed.
- Kimi Code on the main MacBook attached to a Chrome on a port where nothing listened, so none
  of its browser tools worked. It starts its own browser now, like the other clients.

- Chromium is 161.0.8219.4 (Playwright build 1260) on all three, the newest release on that
  day. It was 151 on the main MacBook, 158 on MBP-local and 145 on the mini. The older builds
  are still there.

- A `browser-use` skill for the Rust version, `rust/skills/browser-use`, is installed on all
  three. It replaces upstream's Python skill of August on the main MacBook; the old copy is in
  `~/.agents/replaced-skills`. Claude Code was tested with and without it. With only a shell it
  never found the program before and gave up; now it runs it. Asked about a site where the user
  is logged in, it searched the user's processes and ports in 3 of 3 runs; now it stopped at the
  sign-in page in 5 of 5.

- The Python commands `browser-use`, `browseruse`, `browser`, `browser-use-tui` and `bu` are
  removed from the main MacBook, the only one that had them, so all three run the Rust version
  only.

The [setup guide](../usage/tools/mcp-multi-agent-setup.md) names what each client needs.
