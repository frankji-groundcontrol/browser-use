# Deploying `browser-use-rs` (build → install → verify)

The Rust MCP server all eight coding agents run (Claude Code, Codex CLI,
OpenCode, Hermes, Grok, Qoder, Kimi Code, Antigravity CLI — see
[usage/tools/mcp-multi-agent-setup.md](../usage/tools/mcp-multi-agent-setup.md)).
Deploys must survive macOS code-signing and be *verified*, not assumed — the
ladder below caught a SIGKILLed install and a request-ordering race on first use.

## Build + install

```bash
cd rust
# Verify BOTH feature configurations first: the release build has no
# `live-chrome`, so a helper that is gated behind it compiles in tests and
# breaks here. Ask for the exit code -- `cargo build | tail -1` reports tail's
# status, which once installed a STALE binary over a failed build.
cargo test --features live-chrome -- --test-threads=1
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --features live-chrome -- -D warnings
cargo build --release          # must succeed on its own, unpiped

# NEVER `cp` over the live binary: macOS caches signatures per inode and
# SIGKILLs (exit 137) an in-place overwrite. Fresh inode + ad-hoc re-sign:
cp ~/.local/bin/browser-use-rs ~/.local/bin/browser-use-rs.prev-$(date +%Y%m%d)  # rollback
rm -f ~/.local/bin/browser-use-rs
install -m 755 target/release/browser-use-rs ~/.local/bin/browser-use-rs
codesign -f -s - ~/.local/bin/browser-use-rs
```

See [issues/2026-08-02-macos-sigkill-on-inplace-binary-overwrite.md](../issues/2026-08-02-macos-sigkill-on-inplace-binary-overwrite.md).

## No GitHub Actions

The owner decided on 2026-12-26 that this fork does not use GitHub Actions. Every gate runs
on our own machines: the steps above on a Mac, the next section for Linux. A push to
`franky-rust` starts nothing. Keep it that way when upstream's workflows change in a merge.

Before a release also run these, which the steps above leave out:

```bash
cargo fmt --all --check
cargo clippy --all-targets --all-features -- -D warnings
# one session in a visible window, on a desktop where a browser window may open:
BROWSER_USE_HEADLESS=false cargo test -p bu-core --features live-chrome --test browser_exec a_session_works
```

## Linux

Any Linux container with 5 CPUs and 10 GB runs the suite in about 10 minutes after setup. With
Apple's `container` on a Mac:

```bash
container run -d --name bu-linux --cpus 5 --memory 10G --volume "$PWD/rust:/src:ro" ubuntu:24.04 sleep 14400
container exec -it bu-linux bash
# inside, as root:
apt-get update && apt-get install -y build-essential ca-certificates curl git libssl-dev pkg-config procps python3 rsync sudo xauth xvfb
useradd -m ci && echo 'ci ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/ci && su - ci   # Chrome refuses root
# inside, as ci: install rustup and uv, then
rsync -a --exclude target /src/ ~/rust/ && cd ~/rust
uvx playwright install --with-deps --no-shell chromium
cargo test --locked --workspace --features live-chrome --no-fail-fast -- --test-threads=1
BROWSER_USE_HEADLESS=false xvfb-run -a cargo test --locked -p bu-core --features live-chrome --test browser_exec -- a_session_works_over_stdio
```

Remove it with `container rm -f bu-linux`. The first `cargo` command downloads the pinned
toolchain without saying so; do not stop it.

## Second host: check the deployed copy, not git

Where `~/.local/bin/browser-use-rs` is a *copy* rather than a symlink into
`target/release/`, git is blind to it: a clean tree, a matching HEAD, and a
no-op `cargo build` can all coexist with agents running months-old code. Hash
the installed file against **its own host's** build tree — mtime and size both
mislead, and cross-host hashes differ for identical source built by different
toolchains:

```bash
shasum -a256 ~/.local/bin/browser-use-rs \
             ~/Software/browser-use/rust/target/release/browser-use-rs
```

See [issues/2026-08-26-installed-binary-drift-from-build-tree.md](../issues/2026-08-26-installed-binary-drift-from-build-tree.md).

## Verification ladder

1. **Exec check** — `~/.local/bin/browser-use-rs --mcp </dev/null; echo $?`
   must print an rmcp error and exit `1`. Exit `137` = broken signature.
2. **Protocol probe** — pipe `initialize` + `tools/list` JSON-RPC lines over
   stdio; assert serverInfo `name=browser-use` and the expected tool count
   (**23**, or **21** when `BROWSER_USE_DISABLE_EXEC=true` removes `browser_exec` and
   `retry_with_browser_use_agent`; it was 21 from `3c6a553e7` and 19 on 2026-08-26. 15 match the Python 0.x server,
   `browser_type` with Python's schema plus coordinate mode, and 6 additions:
   `browser_set_viewport`, `browser_read_clipboard`, `browser_select_option`,
   `browser_paste_at_coordinates`, `browser_press_key`, `browser_upload_file`. The
   expected count is `TOOL_COUNT` in `bu-mcp/src/tests.rs`; change both together). Bound it with
   `timeout`: the server keeps running after `tools/list`, so an unbounded
   pipe hangs rather than reporting a count.
3. **Registration** — verify each intended client separately. For Codex,
   confirm that browser-use is present and enabled in its effective config;
   probe the read-back command, then reopen the client and check `/mcp`. Keep
   config/credential values out of output. The installed-binary probe alone
   missed an absent Codex registration on 2026-10-25.
   `claude mcp list` shows `✔ Connected`; for the other
   agents, `qoder mcp list`, `grok mcp doctor browser-use` (name the server —
   a bare `grok mcp doctor` probes every configured server and stalls on any
   unreachable one), and for Kimi a one-shot
   `kimi -p "List only the names of your available browser_* tools."`
   (`kimi doctor` does **not** validate `mcp.json`).
4. **Live smoke** — drive it as a *sequential* client (send one request, read
   its response, then send the next): navigate → `browser_screenshot` with
   `path` → `browser_set_viewport` → screenshot again, then open the saved
   images to eyeball the result (the mobile capture should show the page's
   media query actually applied).

## Gotcha: batched requests race

rmcp handles requests **concurrently**; the actor serializes in *arrival*
order. Writing several `tools/call` lines to stdin in one shot can apply a
viewport *after* the screenshot that was "sent" later. Real MCP clients await
each response, so this never bites in production — but a shell-piped smoke
test must do the same (small Python driver with `readline` per request).

## Rollback

Repoint to the kept `browser-use-rs.prev-YYYYMMDD` copy, or to the Python
wrapper per the rollback note in
[plans/2026-07-05-rust-rewrite/progress.md](../plans/2026-07-05-rust-rewrite/progress.md).
