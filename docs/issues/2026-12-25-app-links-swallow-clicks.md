# After a link to another app, clicks on that site do nothing

Status: resolved; the mail test on Linux has not run yet
Found: 2026-12-25

Click a link that belongs to another app (`facetime:`, `ftp:`; by the same mechanism
`slack:` or `zoommtg:`) and every later `browser_click` on that site reports success but
does nothing. An iframe with such a URL has the same effect without a click. A `mailto:`
link starts the mail app of whoever sits at the machine.

## Cause

Chrome asks "Open this app?" in a prompt of its own. The prompt keeps mouse and keys from
the tab, and no DevTools command shows or closes it. It goes away when the tab moves to
another site. Measured: 60 of 60 clicks lost on the same site after `ftp://x/`, none after
a visit to another one. For `mailto:` Chrome does not ask at all.

## Done

The code is in `rust/crates/bu-cdp/src/app_links.rs`; the
[architecture page](../architecture/12-rust-implementation.md#links-to-other-apps) says how
it works.

- `browser_navigate`, `goto_url`, `new_tab` and the raw commands behind them refuse these
  URLs before Chrome sees them (`refuse_app_url`).
- In a browser launched here no page raises the prompt or starts an app. Links, scripts and
  forms are stopped and the page stays as it is. A frame or a redirect ends on an error
  page. The next reply names the link.
- Where nothing may be stopped, a click or key that the prompt would swallow is an error
  that says how to go on.

## What is left

- With a profile of the user (`BROWSER_USE_USER_DATA_DIR`) there is no block list, because
  it would have to be written into that profile. The first page of a frame or a new tab,
  and a redirect, can still raise the prompt or start the mail app there. The reply says so
  and lost clicks are errors.
- In an attached browser, a link that opens in a new tab is reported, but the prompt over
  that tab is not known: a click in the empty tab counts as a success.
- `a_mail_link_starts_no_mail_app` is compiled for Linux only. Do not test with `mailto:`
  on a machine in use.
