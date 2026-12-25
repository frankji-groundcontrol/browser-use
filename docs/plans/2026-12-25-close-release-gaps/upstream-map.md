# Upstream commits 68dd14f0b..9eee74e3a against the Rust server

All 32 commits are merged into the Python tree without conflicts. This table says what
each one means for [the Rust server](../../architecture/12-rust-implementation.md).
"Ported" had a failing test first. "Has it" was checked in the Rust source and by the
test named there.

| Commit | What | Rust | Where, or why not |
| --- | --- | --- | --- |
| `f101d8820` | `page_info()` returns `{dialog}` when an alert opens mid-call | has it | `worker.py`; no test held it, now `page_info_reports_a_dialog_that_opens_while_it_asks_the_page` does |
| `e6a189a2d` | formatting | no | Python only |
| `34f4ed313` | pydantic-ai 2.80.0, two CVEs | no | not a dependency of the Rust server |
| `fae223f9a` | the settle after a click does not wait for worker scripts | no | the Rust click waits a fixed time; `wait_for_network_idle` already skips worker scripts |
| `25f389116` | one conversion less for oversized images | no | Rust converts no images: Chrome scales the capture |
| `722258bb4` | index of bare hosts for long domain lists | no | speed only: 2.6 ms for a check against 10,000 patterns |
| `63b4db793` | wheel test without checkouts | no | Python workflow |
| `08f279c93` | settle: preflights count, worker starts do not | no | as `fae223f9a`; probed: the request itself is in flight during its preflight, so the idle helper waits |
| `3745f1971` | no second cleanup after a remote upload | ported | `worker.py`, `an_upload_through_the_page_removes_its_parts_once` |
| `b1a12e004` | shorter tests | no | Python tests |
| `873226233` | a fresh tab in the pruning test | no | Python tests |
| `e5f1dc7a9` | download fixture timing put back | no | Python tests |
| `a2c48f21d` | suffix search for repeated downloads resumes | no | speed only; Rust picks the same names by asking the disk |
| `3f752831e` | visible text is searched near the last match | no | speed of the ultrafast mode, which Rust does not have |
| `239ee6a17` | domain index: first eight rules | no | as `722258bb4` |
| `1154bb996` | settle: early worker failures | no | as `fae223f9a` |
| `a53ce304f` | domain index: fallback | no | as `722258bb4` |
| `4f03670ce` | domain index equals the scan | no | as `722258bb4`; Rust always scans |
| `de61102a3` | a `*` inside a host stays within one label | ported | `security.rs`, `a_star_inside_a_host_stays_within_one_label` |
| `170f25a56` | QA skill: tunnels and task draining | no | Python skill for the cloud |
| `c3ea7f13c` | paths and path globs without a scheme | ported | `security.rs`, `a_path_works_without_a_scheme` |
| `451751745` | more encodings of a secret are redacted | no | cells get no secrets, so there is nothing to redact |
| `7cb298b6c` | ultrafast prompt: never force a covered or disabled target | has it | `prompt.rs`: "Inspect overlays and disabled controls first" |
| `f95a6bee6` | price fallback only for dated snapshots | no | Rust reports tokens, not cost |
| `2886556a7` | a summary cut off at the output limit is not used | has it, one part ported | `bu-llm` refuses the reply and the history stays; its tokens were missing from the usage: `a_summary_that_was_cut_off_is_not_used_but_counts_as_usage` |
| `746dafedc` | Docker cache in pull requests | no | Python image |
| `6d9757530` | domain index: paths use the full parser | no | as `722258bb4` |
| `106675fe8` | a cut-off call with arguments that are no object is retried | has it | a cut-off reply is never run and the model is told: `bad_calls_and_failed_cells_do_not_end_a_run` |
| `60452c61d` | domain index test | no | Python tests |
| `6120b67e9` | QA skill: polling limits | no | Python skill for the cloud |
| `e664a3580` | README picture | no | taken with the merge |
| `4e74933c7` | filelock 4.3.0 for developers | no | Python only |

## Where the domain rules differ from upstream

Compared by running both on the same patterns and URLs. All of it concerns the allowed
list, unless it says otherwise.

Stricter in Rust:

- A path ends at a `/`: `example.com/docs` does not allow `/docs-old`.
- A query has to match as a whole, and a `*` in it is no wildcard: neither
  `example.com/find?q=` nor `example.com/find?q=*` allows `/find?q=abc`. Leave the query
  out: `example.com/find` allows every one.

Wider in Rust:

- A `*` in a port also works without a scheme: `localhost:*` and `localhost:80*` allow any
  port that fits. Upstream allows none. As prohibited patterns they block in Rust only.
- Numbers beside a `*` in a host: `10.0.*.*` allows `10.0.0.7`. Upstream reads the label
  `10` as an address of its own and never matches. A prohibited one blocks in Rust only.
- `example.com/docs/` also allows `/docs`.
- Paths are compared percent-encoded, so `example.com/ü` allows `/%C3%BC`. A prohibited
  one blocks it in Rust only.
- A `#fragment`: `example.com/a#b` allows `/a#b`, and a prohibited one blocks `/a`.
  Upstream never matches such a pattern.
- A query also counts for the paths below: `example.com/docs?a=1` allows `/docs/x?a=1`.
- Odd spellings: a `?` in a port (`example.com:8?80`) stands for one digit,
  `example.com/docs/../x` allows `/x`, `example.com//` allows every page of the host, and
  `example.com.` also allows `www.example.com`.

Not supported in Rust: character classes such as `[a-z]` beside a `*`. An allowed or
prohibited pattern with one matches nothing.
