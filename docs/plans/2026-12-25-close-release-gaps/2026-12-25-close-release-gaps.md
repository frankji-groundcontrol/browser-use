# Close the gaps left by the 1.0 release

Date: 2026-12-25
Owner: Claude
Status: in progress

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

- [ ] App links: stop them in browsers we launch, say so, and report swallowed input
      where we may not interfere (an attached Chrome, a profile of the user).
- [ ] Navigation guard: a disallowed page is refused before its request leaves the
      browser, as upstream's `Guard` does. The checks after the fact stay.
- [ ] Merge upstream `68dd14f0b..9eee74e3a` and port what applies
      ([commit by commit](upstream-map.md)).
- [ ] CI: Rust on Linux and macOS, one headed run on each, and the Python workflows on
      `franky-rust`.
- [ ] The judge cannot hold a finished answer for minutes; the cause of the flaky
      `frames_uploads_and_network_idle`; DevTools messages that chromiumoxide drops.
- [ ] Integrate, review once, fix, run every gate, install on both Macs.

## Not in this plan

Whether `browser_exec` stays on by default is the owner's decision. Browser Use Cloud,
captcha solving, web search and telemetry stay out.
