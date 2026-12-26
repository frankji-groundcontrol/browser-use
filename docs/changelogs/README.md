# Change records

- [2026-12-26 — MCP server and CLI on three Macs](2026-12-26-three-mac-setup.md)
  — the mini is set up, OpenCode and Grok are registered, and clients that ask before `initialize` connect.

- [2026-12-26 — Gaps of the 1.0 release closed](2026-12-26-close-release-gaps.md)
  — lost clicks, a navigation guard, service workers, deep pages, and upstream `9eee74e3a`.

- [2026-12-25 — Upstream 1.0 sync and Rust feature alignment](2026-12-25-upstream-1-0-sync/index.md)
  — Python 1.0.12 merged; `browser_exec`, uploads, dialogs and the 1.0 agent loop in Rust.

- [2026-12-25 — MBP-local: the `chromium` command works again](2026-12-25-mbp-local-chromium-wrapper.md)
  — the wrapper follows the newest Playwright build instead of a deleted one.

- [2026-10-25 — Upstream sync and Rust contract ports](2026-10-25-upstream-rust-sync/index.md) — current upstream source plus tested ports, fork hardening and local installation.

- [2026-10-16 — Page focus, Flutter scrolling, and context-free script evaluation](2026-10-16-page-focus-and-flutter-gaps.md)
  — the Flutter index-typing cause was an unfocused initial tab; focus emulation
  replaces the tap-first workaround, `browser_scroll` reaches Flutter lists, and
  every script evaluation drops the pinned execution context.

- [2026-10-15 — Flutter index typing](2026-10-15-flutter-index-typing.md)
  — superseded: `browser_type` by index tapped Flutter fields with a real click
  first, so the text reached the app.

- [2026-10-15 — Closing the review gaps](2026-10-15-close-review-gaps.md)
  — live Flutter check passed, skill copies re-synced, reveal-toggled password
  redaction narrowed, and a stale-execution-context race in `state()` fixed.

- [2026-10-15 — Fixes from the MBP-local WIP review](2026-10-15-mbp-local-wip-review-fixes.md)
  — redaction token lists, trusted-click routing, key accelerators, paste
  safety, and policy coverage for the new input tools.

- [2026-09-16 — Whole-repository hardening and proof](2026-09-16-hardening-review-findings.md)
  — retained findings fixed; Bedrock Converse tools/streaming fixture-proven; Docker daemon and live AWS remain blocked.

- [2026-09-16 — Whole-repository adversarial review](2026-09-16-whole-repo-review.md)
  — evidence-ranked findings and explicit proven, refuted, or blocked gates for
  every tracked production surface.

- [2026-09-16 — DevTools MCP verification and deployment](2026-09-16-devtools-mcp-deployment.md)

Human-readable records of meaningful repository changes — what changed, why, and
how it was verified — so a future maintainer does not have to reconstruct intent
from the diff.

Use a single dated file, `YYYY-MM-DD-title.md`, for an ordinary change. Use a
dated folder, `YYYY-MM-DD-title/`, with an `index.md` plus focused child files
(`summary.md`, `structure.md`, `verification.md`, `migration-notes.md`) when the
change is large enough that one file would be hard to scan.

Keep entries about the change, not the task transcript. Link the related
[plan](../plans/README.md), [issue](../issues/README.md),
[learning](../learning/README.md), [practice](../practices/README.md), and
[usage](../usage/README.md) records instead of restating them. Redact private
identifiers — tokens, API keys, gateway hosts, project refs, account IDs, and
local runtime paths — unless publication was explicitly approved.

## Index

- [2026-09-21 — DOM-click offscreen and tiny nodes](2026-09-21-dom-click-offscreen.md)
  — `browser_click(index)` uses `HTMLElement.click()` for 1×1 / off-viewport
  nodes so Flutter's Enable accessibility placeholder actually runs.
- [2026-09-21 — Upstream sync: live form state and icon labels](2026-09-21-upstream-sync-live-form-state.md)
  — ports `browser_get_state`'s live input `value`/`checked` (with sensitive
  fields redacted) and an image-name label fallback; records what was refuted.
- [2026-09-21 — Flutter coordinate typing](2026-09-21-flutter-coordinate-typing.md)
  — `browser_type` coordinate mode, `browser_paste_at_coordinates`, and
  `browser_press_key` for canvas/Flutter H5 apps.
- [2026-08-27 — Key storage: one `.env`, Keychain fallback, no secrets in agent configs](2026-08-27-key-storage-dotenv-keychain.md)
  — settings resolve env → `.env` → Keychain, so the key lives in one place
  instead of ten plaintext copies across agent config files.
- [2026-08-27 — One LLM config surface, three wire formats](2026-08-27-llm-config-redesign.md)
  — **breaking**: `BROWSER_USE_LLM_*` replaces the `OPENAI_*`/`ANTHROPIC_*`/
  `MODEL_PROVIDER` tangle, Anthropic Messages is implemented for real, and the
  base URL is used exactly as given with `/v1` only as a fallback.
- [2026-08-27 — Upstream sync: 25 commits merged, nothing to port to Rust](2026-08-27-upstream-sync-nothing-to-port.md)
  — upstream's only code changes this window landed in `ChatBrowserUse` and the
  filesystem module, neither of which the Rust port implements; both refuted
  against the real source rather than assumed.
- [2026-08-26 — Multi-agent MCP rollout and docs record system](2026-08-26-mcp-rollout-and-docs-records.md)
  — registered the Rust MCP server with Kimi Code, Qoder, and Grok across two
  hosts, corrected the deploy and setup docs, and added the changelog, handoff,
  and recording-guardrail surfaces this fork was missing.
- [2026-09-15 — Rust security override and DevTools attachment](2026-09-15-rust-security-and-cdp-attach.md) — honors the Python security-disable setting and documents existing CDP attachment.
