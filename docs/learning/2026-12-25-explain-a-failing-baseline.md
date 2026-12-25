# Explain a failing baseline before calling it flaky

Learned: 2026-12-25, preparing the upstream 1.0 release on a second Mac.

Four tests failed on unmodified code there. The machine was loaded and the crates ran
at the same time, so load was the obvious suspect. Rerunning the four alone, twice,
gave the same four failures. Load was not the cause.

There were two real causes: a stale `chromium` wrapper on that host, and a sort order
in our browser discovery that made clipboard reads return an empty string for the
user. Running the same tests against each installed browser build, one at a time,
separated them in 17 seconds.

- Rerun a suspected flake alone before naming it one. A failure that repeats is a
  finding.
- Vary one thing the hosts differ in, such as the browser build, instead of reading
  more code.
- A test that fails only on one host can be the only sign of a bug its owner already has.

The opposite also happened that day: 18 Chrome tests of the Python suite failed on the
merged tree and passed upstream. Rerun with fewer workers, 17 passed, and the last one
passed three times out of three alone. Both answers came from the same step.

Related: [the discovery issue](../issues/2026-12-25-headless-shell-chosen-over-full-chromium.md),
[flaky live tests](../issues/2026-08-27-flaky-live-chrome-tests.md).
