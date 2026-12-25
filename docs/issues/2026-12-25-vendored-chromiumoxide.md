# `chromiumoxide` 0.7.0 is vendored with eight changes

Status: open
Found: 2026-12-25

`rust/vendor/chromiumoxide` is the published 0.7.0 crate (its source matches the
crates.io archive whose checksum was in `Cargo.lock`) plus about 380 lines, each
marked "vendored change":

1. Half of a cut emoji arrives as a lone `\udXXX` escape, which `serde_json`
   refuses. The reply was dropped and its command waited 30 s.
2. A popup that opens a dialog while it loads freezes before the page is set up,
   and until then a page takes no commands. Browser-level listeners now hear of
   the dialog and can answer it on its session.
3. A navigation that no document follows (a refused URL, a download, a move within the
   page) never resolved, and held back the next one in its tab for 30 s. So did one
   whose caller had given up. Both are now dropped at once.
4. A page whose setup took over 30 s was closed: that popup while its dialog waits
   for a Python cell's answer. The setup now starts over.
5. The crate knows the DevTools protocol of mid-2024, and logged an error for every
   message that did not fit. Chromium 158 sends three such events, each several times
   per page: `Network.requestWillBeSentExtraInfo` and `Network.responseReceivedExtraInfo`
   (the address space `Loopback` is new and `privateNetworkRequestPolicy` is gone), and
   `Page.frameRequestedNavigation` (the reason `initialFrameNavigation` is new). Nothing
   here uses them. Such an event is now skipped with a debug line that names it. An
   answer that does not parse left its command waiting for 30 s; it now fails the
   command at once.
6. Nothing could reach a page before its own scripts ran, and frames from another site not
   at all. In a browser launched here Chrome now holds each page that another one opens until
   it has the listener for [links to other apps](2026-12-25-app-links-swallow-clicks.md).
   Frames get it on their own sessions.
7. No service worker ever ran, so a page that waits for `navigator.serviceWorker.ready` hung.
   Chrome holds whatever a page starts until the client lets it run. The crate did so for a
   service worker but detached from it in the same breath, before Chrome had carried it out.
   It now does not attach to service workers, so they are never held. Other workers are not
   affected.
8. Chrome does not answer a command that is under way when its tab closes, so
   `browser_get_state` or `browser_scroll` took 20 to 30 s to fail when a sign-in window
   closed during it. Such commands and navigations now fail at once.

A nested answer such as that of `DOM.getDocument` still does not parse when the page is
nested about 60 elements deep: `serde_json` reads 128 levels, an element takes two, and
from about 140 elements Chrome itself refuses to write it. Lifting the limit is therefore
not enough. Since 2026-12-26 nothing here needs such an answer for elements.
`browser_get_state` reads `DOM.getFlattenedDocument`, a list, and `browser_get_html` no
longer uses `Page::find_element`, which asks for 100 levels below the element. Frames are
still limited: `Page.getFrameTree`, which names the document a page shows, cannot be read
from 61 frames inside one another, and then `browser_get_state` fails. A cell that asks for a
nested answer fails at once and is told what to use. Chrome calls the list deprecated. Its
successor `DOMSnapshot` is no replacement: it puts slotted nodes below their slot and
leaves out the insides of form controls.

All have to be made inside the crate. Releases 0.8.0, 0.9.0 and 0.9.1 exist; whether
they contain any of the fixes was not checked.

## Fix prompt

Move the workspace to the newest `chromiumoxide`, delete `rust/vendor`, and run
`half_an_emoji_in_the_page_does_not_break_reading_it`,
`a_dialog_in_a_popup_does_not_freeze_the_tools`,
`a_popups_own_dialog_waits_for_the_cells_answer` and the `navigation` tests in `bu-mcp`,
`a_tab_that_closes_under_a_command_ends_it_at_once` in `bu-mcp`,
the `app_link` tests in `bu-mcp`, `bu-cdp` and `bu-repl`, the `worker_tests` in `bu-cdp`, and
`a_download_or_a_silent_server_is_no_page_and_spares_the_next_one`,
`an_event_newer_than_the_client_is_no_error` and
`a_command_whose_answer_cannot_be_read_fails_at_once` in `bu-cdp`. If one fails, offer
that fix upstream and keep only its part of the copy.
