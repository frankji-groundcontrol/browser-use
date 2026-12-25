# Verification evidence

All builds and browser tests ran on MBP-local with full Playwright Chromium (build
1254), on local pages only.

## Before the port

- Unmodified Rust tree: 4 failures, each with a cause
  ([lesson](../../learning/2026-12-25-explain-a-failing-baseline.md)).
- Merged Python tree: Ruff and Pyright clean. Without Chrome: 1035 passed, 13 failed;
  a test fixture fixed 10, and 3 also fail on pristine upstream. With Chrome: 111
  passed, 33 failed; 15 also fail on pristine upstream, and the other 18 passed when
  run again.

## Review

- Code review by area, each finding checked by a second reviewer: 35 confirmed.
- Black-box client test against the built server: 21 more. 5 of the 56 were blockers.
- Left as they are: the seatbelt retry and the certificate roots of `http_get`, both
  documented, and newlines in `fill_input`, which behave as upstream's do.

## Release gates, on the released code

- `cargo fmt --check`; Clippy with warnings denied for default, `live-chrome` and all
  features: clean.
- Full workspace with `live-chrome`: **441 passed, 0 failed**.
- A separate MCP client replayed the five blockers: a wrong element after a cell, a
  false success for a bad URL, lost tabs, a redirect past `allowed_domains`, and a
  dialog answered for the user. None occurs any more.
- The replay found one more defect that no test had: clicks lost after a link to
  another app. Fixed for direct navigation;
  [the rest](../../issues/2026-12-25-app-links-swallow-clicks.md) is open.

`bu-repl`'s `frames_uploads_and_network_idle` failed about 1 run in 15 under load
earlier. Its cause was not found.

## Not verified

Linux, a visible (headed) Chrome window, and GitHub Actions, which has never run on
this fork.
