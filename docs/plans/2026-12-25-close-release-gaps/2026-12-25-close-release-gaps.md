# Close the gaps left by the 1.0 release

Date: 2026-12-25
Owner: Claude
Status: complete (2026-12-26)

## Outcome

Close what the [1.0 alignment](../2026-12-25-upstream-1-0-sync/2026-12-25-upstream-1-0-sync.md)
release reported as open, then release again to both Macs.

## Measured before planning

All on Playwright Chromium build 1254, headless, with `ftp:` links.

- Chrome's "open this app?" prompt comes up for links, scripts, forms, iframes and
  redirects. Nothing in DevTools clears it but leaving the page and losing its state.
- `mailto:` never asks: Chrome starts the mail app at once. So a click by an agent opens
  a draft on the user's machine.
- `Fetch.enable` does not see these navigations. A `navigate` listener in an isolated
  world stops links, scripts and forms and leaves the page as it was. A block list in
  the profile stops iframes and redirects. Together no case raised the prompt, and
  `data:`, `file:`, `blob:`, `chrome:`, `javascript:` and downloads still work.
- `Fetch.enable` for documents costs no measurable time (10.1 ms per navigation with and
  without) and keeps the back/forward cache.
- The slow agent reply did not come back in 10 runs: the judge took 1.9 to 4.3 s.
- GitHub Actions is on for the fork, with 0 runs so far.

## Slices

- [x] App links: stop them in browsers we launch, say so, and report swallowed input
      where we may not interfere (an attached Chrome, a profile of the user).
- [x] Navigation guard: a disallowed page is refused before its request leaves the
      browser, as upstream's `Guard` does. The checks after the fact stay.
- [x] Merge upstream `68dd14f0b..9eee74e3a` and port what applies
      ([commit by commit](upstream-map.md)).
- [x] CI: Rust on Linux and macOS, one headed run on each, and the Python workflows on
      `franky-rust`.
- [x] The judge cannot hold a finished answer for minutes; the cause of the flaky
      `frames_uploads_and_network_idle`; DevTools messages that chromiumoxide drops.
- [x] Integrate, review once, fix, run every gate, install on both Macs.

## Result

Released as `e309f1556` and installed on both Macs. See the
[changelog](../../changelogs/2026-12-26-close-release-gaps.md) for the changes, the checks
and what is left open. Two things differ from the plan:

- There were three rounds of review instead of one, because each found defects in the fixes
  of the round before.
- The CI slice was built and then removed: GitHub blocked Actions for this repository after
  about 51 runs, and the owner decided not to use it. The final merge was tested on a Mac and
  in a local Linux container.

## Not in this plan

`browser_exec` stays on by default, as the owner decided on 2026-12-26. Browser Use Cloud,
captcha solving, web search and telemetry stay out.
