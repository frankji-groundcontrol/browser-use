# Plan records

Dated, living task plans. A plan is opened at the **start** of a multi-step task
and kept current as work proceeds — it is the checklist that keeps the task from
losing an aspect, not a writeup produced at the end.

## Task board

The authoritative cross-task status view. Several tasks may be `in progress` at
once, but each needs a real owner and a current next action. Update the row and
the detailed plan together whenever work starts, blocks, changes owner, or
completes; keep checklists, decisions, and evidence in the plan rather than
growing this table.

| Task | Status | Owner | Depends on / blocker | Next action | Updated | Plan |
| --- | --- | --- | --- | --- | --- | --- |
| MCP server and CLI on three Macs | complete | Claude | None | Owner signs in to Kimi Code, Qoder and `agy` on the mini | 2026-12-26 | [plan](2026-12-26-three-mac-setup.md) |
| Close the gaps left by the 1.0 release | complete | Claude | None | None | 2026-12-26 | [plan](2026-12-25-close-release-gaps/2026-12-25-close-release-gaps.md) |
| Upstream 1.0 sync and Rust feature alignment | complete | Claude | None | None; `browser_exec` stays on by default | 2026-12-25 | [plan](2026-12-25-upstream-1-0-sync/2026-12-25-upstream-1-0-sync.md) |
| Local installation and remote sync | complete | Codex | Existing Codex client needs reload | Restart Codex to load the verified 21-tool registration; build cache remains clean | 2026-10-25 | [plan](2026-10-25-local-install-sync/2026-10-25-local-install-sync.md) |
| Close the review gaps (skill-sync drift, sticky redaction, stale execution context, live Flutter check) | complete locally | Claude | Installed locally 2026-10-25; other hosts separate | Deploy remaining hosts per the practice | 2026-10-25 | [changelog](../changelogs/2026-10-15-close-review-gaps.md) |
| Flutter `browser_type` by index drops text; Flutter scrolling; context-free script evaluation | complete locally | Claude | Installed locally 2026-10-25; Flutter evidence remains one version, headless only | Deploy remaining hosts per the practice | 2026-10-25 | [changelog](../changelogs/2026-10-16-page-focus-and-flutter-gaps.md) |
| Review fixes for the MBP-local WIP (1 blocker, 12 should-fix, 18 nits) | complete locally | Claude | Installed locally 2026-10-25; other hosts separate | Deploy remaining hosts per the practice (21 tools) | 2026-10-25 | [issue record](../issues/2026-10-15-mbp-local-wip-review-findings.md) |
| DOM-click offscreen / tiny nodes (Flutter a11y) | complete locally | Cursor | Local installed build verified 2026-10-25 | Deploy remaining hosts per the practice | 2026-10-25 | [plan](2026-09-21-dom-click-offscreen.md) |
| Flutter coordinate typing — `browser_type` coordinates, `browser_paste_at_coordinates`, `browser_press_key` | complete locally | Claude | Local 21-tool build installed 2026-10-25; no new Flutter-specific live probe | Deploy remaining hosts per the practice | 2026-10-25 | [changelog](../changelogs/2026-09-21-flutter-coordinate-typing.md) |
| Upstream live form state port — live `value`/`checked` in the selector map | complete locally | Claude | No plan was opened (recorded retroactively) | None; sensitive-field redaction is locked by tests | 2026-10-15 | [changelog](../changelogs/2026-09-21-upstream-sync-live-form-state.md) |
| Whole-repository adversarial review | complete | Codex | Docker daemon, real provider credentials, and beta child-process matrix unavailable locally | Remediate SEC-01/02/03/04/05 and REL-01/02 first | 2026-09-16 | [plan](2026-09-16-whole-repo-review/2026-09-16-whole-repo-review.md) |
| Whole-repository hardening and proof | complete | Codex | Docker daemon and real provider credentials unavailable locally | Recorded fixtures plus honest environment blocks | 2026-09-16 | [plan](2026-09-16-hardening-review-findings/2026-09-16-hardening-review-findings.md) |
| DevTools attachment and Rust MCP deployment | in progress | Codex | Live verification before release | Probe current Chrome, then install on three hosts | 2026-09-16 | [plan](2026-09-16-devtools-deploy/2026-09-16-devtools-deploy.md) |
| Docs structure cleanup — add the missing record surfaces and guardrail | complete | Claude | — | Shipped as `405ba249c`; live on both hosts | 2026-08-27 | [plan](2026-08-26-docs-structure-cleanup/2026-08-26-docs-structure-cleanup.md) |
| Unify the binary deploy layout across both hosts | pending | Unassigned | Needs a call: symlink vs file copy | Pick one, then record it in the deploy practice | 2026-08-27 | [issue](../issues/2026-08-26-installed-binary-drift-from-build-tree.md) |
| LLM config redesign — one `BROWSER_USE_LLM_*` surface, three wire formats | complete | Claude | — | Anthropic path still unverified against a real endpoint | 2026-08-27 | [plan](2026-08-27-rust-chatbrowseruse/2026-08-27-rust-chatbrowseruse.md) |
| Rust rewrite — reimplement browser-use in Rust with TDD | in progress | Unassigned | — | Resume at the next step named in the plan | 2026-07-05 | [plan](2026-07-05-rust-rewrite/index.md) |
| Franky repo setup — repoint the fork, document install, organize docs | in progress | Unassigned | — | Confirm remaining setup items or close the plan | 2026-07-05 | [plan](2026-07-05-franky-repo-setup/index.md) |

## Plan registry

One entry per detailed plan, so historical plans stay discoverable.

- [2026-12-26 — MCP server and CLI on three Macs](2026-12-26-three-mac-setup.md)
- [2026-12-25 — Close the 1.0 release gaps](2026-12-25-close-release-gaps/2026-12-25-close-release-gaps.md)
- [2026-12-25 — Upstream 1.0 sync](2026-12-25-upstream-1-0-sync/2026-12-25-upstream-1-0-sync.md)
  — merge Python 1.0.12, align `browser-use-rs` with its features, and install on both Macs.

- [2026-10-25 — Rust upstream sync and local installation](2026-10-25-local-install-sync/2026-10-25-local-install-sync.md)
  — compare upstream contracts, port applicable Rust behavior, publish the fork and verify the local signed MCP install.

- [2026-09-21 — DOM-click offscreen or tiny nodes](2026-09-21-dom-click-offscreen.md)
  — index-click Flutter's 1×1 `Enable accessibility` placeholder via
  `HTMLElement.click()` instead of a mouse event at `(-1, -1)`.

- [2026-09-16 — DevTools attachment and deployment](2026-09-16-devtools-deploy/2026-09-16-devtools-deploy.md)
  — verify current Chrome attachment and deploy on local, MBP2 and franky-frank.

- [2026-09-16 — Whole-repository adversarial review](2026-09-16-whole-repo-review/2026-09-16-whole-repo-review.md)
  — review every tracked production surface and preserve proof, gaps, and
  remediation order.

- [2026-07-05 — Franky repo setup](2026-07-05-franky-repo-setup/index.md) —
  repoint to the fork, document the local install, organize repo docs.
- [2026-07-05 — Rust rewrite](2026-07-05-rust-rewrite/index.md) — modular plan
  to re-implement browser-use in Rust with TDD on the `franky-rust` branch.
- [2026-08-27 — LLM config redesign](2026-08-27-rust-chatbrowseruse/2026-08-27-rust-chatbrowseruse.md)
  — replace the scattered LLM env surface with `BROWSER_USE_LLM_*`, implement
  Anthropic Messages for real, and use the base URL exactly as given.
- [2026-08-26 — Docs structure cleanup](2026-08-26-docs-structure-cleanup/2026-08-26-docs-structure-cleanup.md)
  — add the changelog, handoff, and recording-guardrail surfaces this fork was
  missing, without disturbing upstream-owned files.

## Which shape to use

Pick by whether the plan carries a tracker, because that decides the path:

| Situation | Path |
| --- | --- |
| Small plan, no tracker | `docs/plans/YYYY-MM-DD-title.md` |
| Phases, logs, or decisions, no tracker | `docs/plans/YYYY-MM-DD-title/index.md` plus child files |
| **Carries a tracker** | `docs/plans/YYYY-MM-DD-title/` with **every file repeating the slug**: `YYYY-MM-DD-title.md`, `YYYY-MM-DD-title.track.yaml`, `YYYY-MM-DD-title.track.history.jsonl` |

Inside a tracked folder there is never a bare `index.md` or `track.yaml`, and
never a tracker hidden elsewhere in the repo. The slug prefix is what keeps
files distinguishable in fuzzy-open and editor tabs once many plans exist, and
it stops a plan and its tracker drifting apart under a rename.

Promoting a flat plan to folder form is `mkdir` + `mv` — the **filename never
changes**, but the path gains a level, so re-point this README's rows, changelog
links, and the plan's own relative links (`../architecture/` becomes
`../../architecture/`). Promoting an `index.md` folder plan to the tracked form
renames `index.md` to `YYYY-MM-DD-title.md`; fix inbound links in the same
change, because the tracker script validates its own path but not a stale entry
file.

## Division of labour

The technical lead defines milestone outcomes and acceptance evidence; the dev
worker — any capable coding client — authors the concrete engineering plan and
owns implementation. See
[technical lead and dev worker operations](../practices/2026-08-26-technical-lead-dev-worker-operations.md).
