# Playwright's headless shell is chosen over full Chromium, and its clipboard reads are empty

Status: fixed on a work branch, not installed
Found: 2026-12-25

`browser_read_clipboard` on MBP-local returns 0 characters right after a page's Copy
button was clicked, without an error. The same check passes on the other Mac.

## Cause

`chromium_candidates` in `rust/crates/bu-cdp/src/discovery.rs` sorts folder names as
text. `_` sorts after `-`, so `chromium_headless_shell-*` always comes before
`chromium-*`, whatever the revision. The comment above it promises the opposite order.

Measured on MBP-local with unmodified code, one build at a time: the two clipboard
tests and `switch_tab_focuses_a_tab_this_session_never_drove` fail with headless shell
1255 and pass with full Chromium 1217, 1243 and 1254.

Only a host whose `~/.cache/ms-playwright` leads to both kinds of build is affected.

## Resolution

Full builds are compared by numeric revision first; a headless shell is used only when
there is no full build. The fix is on `sync/integ`, not installed yet. It was not
shipped alone because full Chromium makes `browser_go_back` wait 5 s and saves
downloads to `~/Downloads`; both are fixed in the same release.

Done when: the clipboard check passes against the installed binary on MBP-local.
