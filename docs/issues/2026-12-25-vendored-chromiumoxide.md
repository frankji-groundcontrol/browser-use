# `chromiumoxide` 0.7.0 is vendored with five changes

Status: open
Found: 2026-12-25

`rust/vendor/chromiumoxide` is the published 0.7.0 crate (its source matches the
crates.io archive whose checksum was in `Cargo.lock`) plus about 200 lines, each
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
5. Nothing could reach a page before its own scripts ran, and frames from another site not
   at all. Chrome now holds each new page of a browser launched here until it has the
   listener for [links to other apps](2026-12-25-app-links-swallow-clicks.md). Frames get it
   on their own sessions.

All have to be made inside the crate. Releases 0.8.0, 0.9.0 and 0.9.1 exist; whether
they contain any of the fixes was not checked.

## Fix prompt

Move the workspace to the newest `chromiumoxide`, delete `rust/vendor`, and run
`half_an_emoji_in_the_page_does_not_break_reading_it`,
`a_dialog_in_a_popup_does_not_freeze_the_tools`,
`a_popups_own_dialog_waits_for_the_cells_answer` and the `navigation` tests in `bu-mcp`,
the `app_link` tests in `bu-mcp`, `bu-cdp` and `bu-repl`,
and `a_download_or_a_silent_server_is_no_page_and_spares_the_next_one` in `bu-cdp`. If
one fails, offer that fix upstream and keep only its part of the copy.
