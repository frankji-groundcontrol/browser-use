# Issue records

- [2026-12-25 — Links to other apps swallow clicks](2026-12-25-app-links-swallow-clicks.md) — after a clicked `facetime:` or `slack:` link, later clicks on that site do nothing until the tab visits another site.

- [2026-12-25 — Vendored `chromiumoxide`](2026-12-25-vendored-chromiumoxide.md) — 0.7.0 carries four fixes in `rust/vendor` until a release has them.

- [2026-12-25 — Headless shell chosen over full Chromium](2026-12-25-headless-shell-chosen-over-full-chromium.md)
  — text sorting picks the wrong browser, so clipboard reads are empty on MBP-local; fixed on a work branch, not installed.

- [2026-10-25 — Rust module size follow-up](2026-10-25-rust-module-size-debt.md) — bounded responsibility splits after the upstream behavior ports.

- [2026-09-16 — Whole-repository review findings](2026-09-16-whole-repo-review-findings.md)
  — security, Rust parity, release reliability, and test-quality findings with
  reproducible evidence and rejected/blocked claims.

Concrete, dated records of implementation issues found and how they were
resolved (or deferred). Keep each record scoped to one problem with evidence and
a resolution.

## Index

- [2026-10-15 — `browser_type` by index reports success but Flutter Web never receives the text](2026-10-15-flutter-index-typing-drops-text.md)
  — found by the live Flutter check; cause measured on 2026-10-16 (the initial tab
  is unfocused) and fixed with page-focus emulation. Verified on a real Flutter
  3.44.8 page, not deployed.
- [2026-10-15 — Review findings on the MBP-local WIP](2026-10-15-mbp-local-wip-review-findings.md)
  — one blocker (autocomplete redaction bypasses token lists) and 12 should-fix
  items in the three-slice WIP landed in `3c6a553e7`; resolved with
  mutation-checked tests, 18 nits triaged, not deployed.
- [2026-09-16 — Current Chrome DevTools endpoint is not exposed](2026-09-16-current-chrome-devtools-endpoint.md)

- [2026-08-02 — DOMSnapshot bounds are frame-local: iframe clicks hit the wrong element](2026-08-02-iframe-frame-local-bounds-wrong-click.md)
  — the Rust port's highest-severity finding: wrong-element clicks and
  everything-culled occlusion, fixed via `getContentQuads` (+ forced reflow)
  and per-`frameId` occlusion scoping.
- [2026-08-02 — Off-the-record mode does not work under headless Chromium](2026-08-02-headless-incognito-does-not-work.md)
  — negative result: both `createBrowserContext` and `--incognito` verified
  ineffective, and the encryption-at-rest trap that made the first test
  falsely pass.
- [2026-08-02 — Chromium profiles leaked: 24 dirs / 390 MB](2026-08-02-chromium-profile-leak-and-lock-gc.md)
  — `Drop` cannot delete a profile the browser still holds (and never runs on
  SIGKILL); fixed with an OS-held lock file and a startup sweep.
- [2026-08-02 — CDP viewport-override quirks](2026-08-02-cdp-viewport-override-quirks.md)
  — a 0x0 `setDeviceMetricsOverride` does *not* clear (use
  `clearDeviceMetricsOverride`), and `mobile:true` on a non-responsive page
  lays out at Chrome's 980px fallback.
- [2026-08-02 — macOS SIGKILLs a binary overwritten in place](2026-08-02-macos-sigkill-on-inplace-binary-overwrite.md)
  — `cp` over the live `browser-use-rs` → exit 137; deploy with
  `rm` + `install` + `codesign`.
- [2026-08-02 — `tests/ci` wedge: proxy env + unbounded extension download](2026-08-02-tests-ci-wedge-proxy-and-extension-download.md)
  — two stacked root causes behind a 25-minute silent hang; the "sandbox
  blocks it" diagnosis was wrong.
- [2026-08-02 — `importlib.reload` splits class identity](2026-08-02-importlib-reload-splits-class-identity.md)
  — order-dependent `Tools is Tools` failures (pre-existing on upstream/main);
  test the import-time expression's function directly instead of reloading.
- [2026-08-26 — A clean `git status` hides a stale installed binary](2026-08-26-installed-binary-drift-from-build-tree.md)
  — same HEAD, clean tree, and a no-op `cargo build` on a second host, yet
  agents still ran months-old code; hash the deployed copy against its own
  host's build tree, since mtime and size both mislead.
- [2026-08-27 — Live-Chrome tests fail intermittently under load](2026-08-27-flaky-live-chrome-tests.md)
  — three timing-sensitive tests fail under full-suite load and pass in
  isolation; confirmed pre-existing on clean HEAD, so a red suite here is
  usually noise rather than a regression.
- [2026-08-27 — Agent MCP configs held API keys, one of them world-readable](2026-08-27-agent-config-world-readable-secrets.md)
  — `~/.grok/config.toml` was 0644 with a live key in it while grok's own
  `auth.json` was 0600; re-check the mode after every `grok mcp add`.
- [2026-08-27 — Browser Use cloud support lost two things in the config redesign](2026-08-27-browser-use-cloud-gaps-after-redesign.md)
  — **closed, not applicable**: the `bu-*` models are ordinary LLMs optimized for
  speed, and this deployment runs a stronger general model on its own gateway.
  Kept as a record of what porting to Browser Use cloud would require.
- [2026-08-27 — `browser-use-rs` exits silently and successfully with no arguments](2026-08-27-binary-silently-exits-without-mcp-flag.md)
  — only `--mcp` is recognized; `--help`, `--version`, and a typo'd flag all
  exit 0 with no output, turning a one-character config typo into a silent
  failure.
