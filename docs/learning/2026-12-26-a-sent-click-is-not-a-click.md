# A sent click is not a click

Learned: 2026-12-26, closing the gaps of the 1.0 release.

`Input.dispatchMouseEvent` answers `{}` whether or not a page received the event. Within
one day four different causes made `browser_click` report "Clicked element 1" while nothing
was clicked:

- Chrome's own "open this app?" prompt, which no DevTools command can see;
- a new window that had not painted yet;
- a target scrolled out of its frame or scroll box, so that the point showed something else;
- a new tab under such a prompt, where only its opener was known to have one.

More than 440 tests had passed. Each cause showed up only when a client that knew nothing
of the code did ordinary things in a row and then looked at the page.

- Test an action by its effect in the page, never by the answer of the command.
- Say "clicked" only if the event can have reached the element. Where that is uncertain,
  name what is known.
- Check for the opposite error as well. A first version refused clicks on seven kinds of
  page that would have received them, which is worse than a missed warning.
- After a fix, let someone else attack it. Of the 32 defects found here, 13 were in the
  new code itself.
