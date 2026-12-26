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
- **On arm64 Linux and Intel Macs a Chromium that Playwright installed is found again.** Its
  folders are named `chrome-linux-arm64` and `chrome-mac-x64` now.
- **`cdp('Target.createTarget', url=...)` opens the tab blank first** and, with domain
  rules in force, raises when the page is refused.
- **In your own Chrome (`BROWSER_USE_CDP_URL`) `browser_navigate` opens a new tab.** It took
  over the tab in front before, with whatever was typed there. It still uses a tab of yours
  that the agent switched to or worked in.
- **Going back can fail now.** `browser_go_back` is an error when there is no earlier page
  or when that page does not come: an empty answer, a download, an error page, or a server
  that is silent for 20 s.

## Clicks and keys that got lost

A DevTools command that sends input succeeds even when no page receives it, so each of
these was reported as a success. See the
[lesson](../learning/2026-12-26-a-sent-click-is-not-a-click.md).

- Links to other apps: Chrome's prompt took every later click on the site, and a `mailto:`
  link opened a draft on the user's machine. Both are
  [stopped and reported](../issues/2026-12-25-app-links-swallow-clicks.md).
- An element scrolled out of its frame or scroll box was not clicked. `browser_click` by
  index now scrolls to the element and uses the mouse. If something lies over it, the error
  names that.
- A new window took no input before its first paint, up to 5.5 s on Linux.

## Navigation

- **A forbidden page is refused before its request leaves the browser**, whoever asked
  for it: a link, a script, a redirect, a popup, a cell or the agent. It was reset after
  loading before. In an attached browser this covers the tabs we opened.
- Domain rules accept a path without a scheme (`example.com/docs`). A prohibited one
  blocked nothing before.
- `browser_go_back` waits for the page. Called while a clicked link is still loading, it
  first waits up to 2 s for that page, so that it does not go back one page too far.
- A tab that closes by itself, or a refused new tab, no longer breaks the next tools. A
  command that was under way in it fails at once instead of after 20 to 30 s.
- Closing the current tab of an attached browser goes on in a tab of ours, never in one of
  yours that the agent did not choose.
- A page that failed to load is shown with the address that failed, and judged by it.
- A page whose script goes somewhere forbidden no longer counts as still loading.
- With domain rules in force a cell cannot get around them with
  `Network.loadNetworkResource`, `Target.exposeDevToolsProtocol` or
  `Target.sendMessageToTarget`.

## Pages

- Service workers run, also in a tab that a cell has used. They never did, so a page that
  waited for one hung.
- Rows scrolled out of a list no longer hide the buttons above the list from
  `browser_get_state`. In the release before, one scrolled chat or inbox was enough.
- One tab that does not answer no longer holds up the list of tabs: each gets 1 s.
- `browser_get_state` reads pages nested deeper than about 60 elements; it failed on them.
  Pages with hundreds of input fields no longer take seconds.
- A page that navigates while it is read is read again instead of failing.
- Typing or pasting text that makes its tab close succeeds, and the clipboard is restored.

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

## How it was checked

- 529 Rust tests on a Mac (Chromium 158) and on arm64 Linux (Chromium 161), one session in a
  visible window on Linux, formatting, and clippy in three configurations. The seven
  problems from the last review each have a test that failed before the fix.
- 2,550 clicks compared with the release before: 2,276 right in both, 131 only now, 56 only
  before. 53 of those 56 are errors that say what happened, on two pages that redraw or
  remove the button.
- Installed on both Macs from `e309f1556`: a session of 15 checks over stdio passed there,
  with one real extraction (3 s) and one real agent run (7 to 11 s). The release before
  fails seven of these checks.
- Three reviewers used the candidate as a client would: everyday pages, an attached browser,
  and the code. None found a reason not to release; what they found is fixed or below.
- The Linux run was made in a local container. GitHub blocked Actions for this repository on
  2026-12-26, after about 51 runs in 9 hours, and a push started nothing after that. The first
  local run failed at once, because no browser was found: the arm64 folder name above.

## Left open

Clicks and navigation:

- `browser_click` by index scrolls to an element below the fold and uses the mouse. The build
  before called `click()`, which reached three kinds that are lost now: a button that jumps
  away under the mouse, one that the page moves within the last few milliseconds (both are
  still reported as clicked), and one that the page removes when it scrolls (an error).
- `browser_go_back` right after a click still goes one page too far if the server needs more
  than about 2 s for the clicked page.
- What is inside a closed `<details>` is still listed by `browser_get_state`.
- A page with 61 or more frames inside one another cannot be read.

Attached browser:

- The first request of a popup still leaves before it is judged.
- While our server is stopped (a debugger, `SIGSTOP`), frames and workers from other sites
  that start in your open tabs wait for it.
- Attached Chrome 158 crashed in about 1 of 150 test runs. The cause is unknown, and it
  happened with the release before as well.

Processes and files:

- A browser of ours that is silent for 5 s is taken for dead and replaced.
- A server that is killed leaves its `browser-use-repl-*` and `browser-use-downloads-*`
  directories in the temporary directory.

Python tree, not changed:

- Two Chrome tests fail now and then on GitHub, one of them upstream too.
- Upstream's `browser_use/repl/network_idle.py` has the logic that was wrong in our
  `wait_for_network_idle()`.
