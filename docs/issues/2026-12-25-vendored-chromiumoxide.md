# `chromiumoxide` 0.7.0 is vendored with two fixes

Status: open
Found: 2026-12-25

`rust/vendor/chromiumoxide` is the published 0.7.0 crate (its source matches the
crates.io archive whose checksum was in `Cargo.lock`) plus about 50 lines, each
marked "vendored change":

1. Half of a cut emoji arrives as a lone `\udXXX` escape, which `serde_json`
   refuses. The reply was dropped and its command waited 30 s.
2. A popup that opens a dialog while it loads freezes before the page is set up,
   and until then a page takes no commands. Browser-level listeners now hear of
   the dialog and can answer it on its session.

Both have to be made inside the crate. Releases 0.8.0, 0.9.0 and 0.9.1 exist; whether
they contain either fix was not checked.

## Fix prompt

Move the workspace to the newest `chromiumoxide`, delete `rust/vendor`, and run
`half_an_emoji_in_the_page_does_not_break_reading_it` and
`a_dialog_in_a_popup_does_not_freeze_the_tools` in `bu-mcp`. If either fails, offer
that fix upstream and keep only its part of the copy.
