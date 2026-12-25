# After a link to another app, clicks on that site do nothing

Status: open; opening such a URL directly is fixed
Found: 2026-12-25

Click a link that belongs to another app (`facetime:`, `ftp:`; by the same mechanism
`slack:` or `zoommtg:`) and every later `browser_click` on that site reports success but
does nothing. An iframe with such a URL has the same effect without a click.

## Cause

Chrome asks "Open this app?" in a prompt of its own. The prompt blocks input to the tab,
and no DevTools command shows or closes it. It goes away when the tab moves to another
site. Measured: 60 of 60 clicks lost on the same site after `ftp://x/`, none after a
visit to another one. The build installed before this release lost them too.

The prompt appears only if the Mac has an app for the scheme. `mailto:` did not block
clicks; Chrome may pass it to the mail app without asking.

## Done

`browser_navigate`, `goto_url`, `new_tab` and the raw commands behind them refuse these
URLs before Chrome sees them (`refuse_app_url` in `rust/crates/bu-cdp/src/navigation.rs`).

## Fix prompt

Make clicks work after a clicked app link or an iframe with one. Look first for a Chrome
switch or profile preference that rejects external protocols in a browser we launch.
Otherwise detect that a click reached no page and return an error that says to open
another site first. Do not test with `mailto:` on a machine in use.
