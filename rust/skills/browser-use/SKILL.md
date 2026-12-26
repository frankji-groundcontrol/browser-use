---
name: browser-use
description: Use when the user asks for browser-use, or a task needs a real browser - clicking, typing, forms, pages built by JavaScript, screenshots, uploads, downloads - or a site where the user is logged in.
---

# browser-use

`browser-use-rs` drives a real Chromium on this machine, with an empty profile of its own.

| You have | Do this |
| --- | --- |
| tools named `browser_navigate`, `browser_get_state`, `browser_exec`, ... | Use them. They come with their own instructions. |
| only a shell | `browser-use-rs "<task>"` |

For a public page or an API that a plain HTTP request can read, use your fetch tool instead.

## From a shell

```bash
browser-use-rs -n 20 "Open https://example.com/contact, fill in the form with name Ada and message Hello, send it, and quote the confirmation."
```

An agent with its own model does the whole task and closes its browser at the end. So put
everything that belongs together into one task, with full URLs and what to report back. Its
answer on stdout is the result; one run is enough. Progress and errors go to stderr, and the
exit code is 0 only if the task succeeded.

`-n` is the step budget (default 10), `--vision` lets it see screenshots, `--headful` shows the
window. If it says that it "could not resolve LLM configuration", this machine has no model
settings: tell the user, who has the key. The Python command `browser-use` is another program.

## Sites where the user is logged in

The logins, cookies and tabs of the user's Chrome are not in this browser. Open the site once:
the user may have set up one of the two ways below. If it asks to sign in, they have not. Stop
there and ask which one they want:

1. **Attach to a Chrome they start for this:** Chrome with `--remote-debugging-port=9222
   --user-data-dir=<a folder of its own>`, where they log in once. Then set
   `BROWSER_USE_CDP_URL=http://127.0.0.1:9222`.
2. **Keep a profile for browser-use:** set `BROWSER_USE_USER_DATA_DIR=<folder>`. They log in once
   in a visible window (`BROWSER_USE_HEADLESS=false`) and stay logged in.

Either variable goes in front of `browser-use-rs`, or into the `env` of the MCP server followed
by a restart of the client. The address or folder comes from the user. Their processes, open
ports, profile folders and cookies are not yours to search.
