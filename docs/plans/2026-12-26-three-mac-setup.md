# Set up the MCP server and the CLI on three Macs

Date: 2026-12-26 · Owner: Claude · Status: complete

Asked for by the owner: `browser-use-rs` as MCP server and CLI on the main MacBook, MBP-local
and `franks-mac-mini`.

- [x] Compare the three: binary, model settings, clients, registrations.
- [x] Install the released binary on the mini and run a session there.
- [x] Register every installed client that the
      [setup guide](../usage/tools/mcp-multi-agent-setup.md) covers, with a backup and a check
      that no other setting changed.
- [x] Ask each client whether it connects. Qoder did not: fixed in the server, see the
      [change record](../changelogs/2026-12-26-three-mac-setup.md).
- [x] Copy the model settings to the mini, with the owner's consent, and run a real CLI task
      on each Mac.
- [x] Update Chromium on all three, as the owner asked during the work.
- [x] Write, test and install a skill for the Rust version, as the owner asked afterwards.
- [x] Remove the Python commands from the main MacBook, as the owner agreed.
- [x] Install the fixed build on all three and ask the clients again.

Left to the owner: signing in to Kimi Code, Qoder and `agy` on the mini. Not registered, because the guide does
not cover them: Cursor, Gemini CLI, Claude Desktop and WorkBuddy.
