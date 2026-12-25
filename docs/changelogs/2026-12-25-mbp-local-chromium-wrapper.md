# MBP-local: the `chromium` command works again

Date: 2026-12-25

`chromium` on MBP-local was a wrapper with a fixed path to Playwright build 1228.
Playwright deletes old builds when it updates, so the target no longer existed and
the command failed. The wrapper now runs the newest full Chromium under
`~/Library/Caches/ms-playwright`, and says how to install one if there is none.

No repository code changed; the wrapper lives in `~/.local/bin` on that host only.

Verified on the host: `chromium --version` reports 158.0.8127.18, a headless start
answers on its DevTools port, and
`live_tests::attaching_uses_an_existing_browser_and_never_closes_it` (`bu-cdp`), which
failed because of the wrapper, passes without `CHROME` set.

The empty clipboard reads on the same host are a separate problem and still open:
[issue](../issues/2026-12-25-headless-shell-chosen-over-full-chromium.md).
