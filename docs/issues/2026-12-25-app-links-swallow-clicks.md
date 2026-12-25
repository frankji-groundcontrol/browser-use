# After a link to another app, clicks on that site do nothing

Status: resolved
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
  that says how to go on, also in the new tab of a link that opened one. When it is not
  certain that Chrome drops the input, it is sent.
- `a_mail_link_starts_no_mail_app` runs in CI on Linux only. Do not test with `mailto:` on a
  machine in use.

## What is left

- Chrome announces no navigation in a page without an origin (a `data:` page, one sent with
  `Content-Security-Policy: sandbox`, a sandboxed frame), nor when a frame of another site
  sets `top.location`. A clicked link is stopped there too, but not one whose click the page
  keeps from bubbling, not one in a closed shadow root, and not a script or a form: the tab,
  or the sandboxed frame, ends on an error page that says why, and what was typed in it is
  gone.
- On any page, a middle click on a link of these two kinds opens a second tab, with an error
  page or, on a profile of the user, blank.
- With a profile of the user (`BROWSER_USE_USER_DATA_DIR`) there is no block list, because
  it would have to be written into that profile. Those scripts and forms, the first page of
  a frame, `window.open` and a redirect can still raise the prompt or start the mail app
  there. The reply says so and lost clicks are errors.
- A lost click still counts as a success on a page under the prompt where the check cannot
  be certain: an SVG or XML file, a page that keeps mouse moves from every other script, or
  one that removes elements it did not add. The same goes for the second of two new tabs
  that one page opened for another app, if the first was used in between.
