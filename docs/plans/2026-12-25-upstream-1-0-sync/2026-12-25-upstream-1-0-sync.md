# Upstream 1.0 sync and Rust feature alignment

Date: 2026-12-25
Owner: Claude
Status: in progress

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

- [ ] Merge upstream and reapply fork policies.
- [ ] LLM layer: 429 budget and classification, failures inside HTTP 200, `store: false`,
      output cap, no default temperature, no redirects with a key, usage, prompt caching.
- [ ] Browser layer: URL policy fixes, dialogs, screenshots, full error chains.
- [ ] REPL: raw CDP channel, worker, helpers, `browser_exec`, server instructions.
- [ ] Agent: transcript loop with `python` and `finish`, budgets, delivery turn, judge.
- [ ] Review the combined diff, run the release gates, push, and install on both Macs.
