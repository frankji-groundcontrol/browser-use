# Upstream 1.0 sync and Rust feature alignment

Date: 2026-12-25
Owner: Claude
Status: complete

## Outcome

- Merge upstream `3df5806a0..68dd14f0b` (Python 0.13.13 to 1.0.12, 738 commits).
- Align `browser-use-rs` with the features 1.0 introduced.
- Install the same source on both developer Macs.
- Push directly to `franky-rust`, now the fork's default branch. No pull requests.

## Starting state

- Both Macs were first synchronized at `902978d29`. The second Mac's 15 dirty files
  were byte-identical to `3c6a553e7`, already an ancestor, so nothing was lost.
- The second Mac still ran a `browser-use-rs` built on 2026-09-22.

## What changed upstream

1.0 is a rewrite. The 0.x engine the Rust port was modelled on is deleted, and the
agent now writes Python in a persistent REPL over raw CDP. See
[13 — Python 1.0 engine](../../architecture/13-python-1-0-engine.md).

## Decisions

1. **The 21 existing Rust tools stay.** Every agent on both Macs calls them. Upstream
   removed its versions; 1.0 capabilities are added next to them.
2. **`browser_exec` is the alignment target**: a persistent Python REPL whose CDP calls
   are proxied through Rust, so the URL policy and dialog handling stay in one place.
   chromiumoxide 0.7 cannot carry it (fixed 30 s timeout, no arbitrary session id), so
   Rust opens one raw CDP WebSocket on the first call.
3. **The worker is one standard-library Python file** embedded in the binary.
4. **Not ported:** Browser Use Cloud (login, remote browsers, captcha solver, web
   search), telemetry and feedback, multi-agent tab ownership, and Python library APIs.
5. **Merge conflicts:** deletions are accepted. Fork policies are reapplied on 1.0
   rather than dropped; see the policy table in page 13.

## Slices

- [x] Merge upstream and reapply fork policies: `9047c4afa`, pushed. `franky-rust` is
      the default branch; PR #1 is closed.
- [x] LLM, browser, REPL and agent slices, integrated on `sync/integ` as `a6a3e08ea`.
      387 of 390 Rust tests passed; the other 3 needed updating for the merge and pass.
- [x] Independent review and black-box client test: 56 defects, 5 of them blockers. A
      second reviewer confirmed the 35 from code review; the tester reproduced the
      other 21 on the built server.
- [x] Model and agent fixes (`4ea365224`) and browser fixes (`12af9d373`), merged into
      `sync/integ` as `961362070`.
- [x] REPL fixes (`89f0aca06`): wrong element after a cell, domain-limit bypass
      through a redirect, lost tabs, dialogs, download location.
- [x] Merge everything, pass the full suite (441 tests) and replay the five blockers. The
      replay found one more defect, fixed for direct navigation (`794e9012d`).
- [x] Push `25ff38f18`, install on both Macs, and pass the clipboard check on MBP-local.

Evidence: [verification](../../changelogs/2026-12-25-upstream-1-0-sync/verification.md).
Left open: [app links swallow clicks](../../issues/2026-12-25-app-links-swallow-clicks.md).

## Host repairs asked for by the owner

- [x] The `chromium` command on MBP-local:
      [change record](../../changelogs/2026-12-25-mbp-local-chromium-wrapper.md).
- [x] Empty clipboard reads on MBP-local, delivered by this release:
      [issue](../../issues/2026-12-25-headless-shell-chosen-over-full-chromium.md).

## Open question for the owner

Whether `browser_exec` stays on by default. It runs Python as the user, so a client that
auto-approves every browser-use tool approves it too.
