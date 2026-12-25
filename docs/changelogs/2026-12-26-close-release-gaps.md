# Gaps of the 1.0 release closed

Date: 2026-12-26
Plan: [close the gaps](../plans/2026-12-25-close-release-gaps/2026-12-25-close-release-gaps.md)

## Read before upgrading

- **`*` in a domain rule stays within one label**, as upstream decided. A prohibited
  `*ads*`, `10.*` or `192.168.*` no longer blocks what it did. The server names each such
  entry in a warning at start. Write `*.example.com`, or set
  `BROWSER_USE_BLOCK_IP_ADDRESSES=true` for address ranges.
- **With domain rules in force, a link to a file on a forbidden host is refused too.**
  Such downloads went through before.
- **On a Mac, a Chromium that Playwright installed in `~/Library/Caches/ms-playwright` is
  found now** and wins over the installed Google Chrome, unless `CHROME` or a similar
  variable names one.
- **`cdp('Target.createTarget', url=...)` opens the tab blank first** and raises when the
  page is refused.

## Clicks and keys that got lost

A DevTools command that sends input succeeds even when no page receives it, so each of
these was reported as a success. See the
[lesson](../learning/2026-12-26-a-sent-click-is-not-a-click.md).

- Links to other apps: Chrome's prompt took every later click on the site, and a `mailto:`
  link opened a draft on the user's machine. Both are
  [stopped and reported](../issues/2026-12-25-app-links-swallow-clicks.md).
- An element scrolled out of its frame or scroll box was not clicked.
- A new window took no input before its first paint, up to 5.5 s on Linux.

## Navigation

- **A forbidden page is refused before its request leaves the browser**, whoever asked
  for it: a link, a script, a redirect, a popup, a cell or the agent. It was reset after
  loading before. In an attached browser this covers the tabs we opened.
- Domain rules accept a path without a scheme (`example.com/docs`). A prohibited one
  blocked nothing before.
- `browser_go_back` waits for the page, and a back that was refused or opened no page is
  an error.
- A tab that closes by itself, or a refused new tab, no longer breaks the next tools.

## Pages

- Service workers run. They never did, so a page that waited for one hung.
- `browser_get_state` reads pages nested deeper than about 60 elements; it failed on them.
  Pages with hundreds of input fields no longer take seconds.
- A page that navigates while it is read is read again instead of failing.

## Agent and cells

- The judge holds back a finished answer for 45 s at most, and the report says when it gave
  no verdict. It could take 180 s. Once a run that ended in 8 s came back after 155 s; the
  cause was not found.
- `allowed_domains` of a run is lifted at its end even while another command is stuck.
- `wait_for_network_idle()` no longer waits for requests of a page that is gone. This was
  the flaky `frames_uploads_and_network_idle`: 21 of 141 runs failed before, 0 of 194 after.
- A command waiting on a tab that crashes fails at once instead of after 20 s.
- Two servers that start at the same moment no longer delete each other's profile.

## Upstream

Merged up to `9eee74e3a`. The
[map](../plans/2026-12-25-close-release-gaps/upstream-map.md) says for each of its 32
commits whether it applies to the Rust server.

## Tests on GitHub

`.github/workflows/rust.yml` runs the lints, the whole suite and one session in a visible
window on Linux and macOS for every push that changes `rust/`. The Python workflows run on
`franky-rust` as well. See
[what CI covers](../practices/deploy-browser-use-rs.md#what-ci-covers).

## Left open

- `browser_click` by index scrolls to an element below the fold and uses the mouse. The build
  before called `click()`, which reached three kinds that are lost now: a button that jumps
  away under the mouse, one that the page moves within the last few milliseconds (both are
  still reported as clicked), and one that the page removes when it scrolls (an error).
- Two Chrome tests of the Python suite fail now and then on GitHub, one of them upstream
  too. Neither was changed.
- Upstream's own `browser_use/repl/network_idle.py` has the logic that was wrong in our
  `wait_for_network_idle()`. It was neither tested nor changed.
- In an attached browser the first request of a popup still leaves before it is judged.
