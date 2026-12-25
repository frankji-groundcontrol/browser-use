# Architecture

This fork ships `browser-use-rs`, a Rust MCP server and browser agent
([12](12-rust-implementation.md)). The Python tree is upstream browser-use 1.0
([13](13-python-1-0-engine.md)). Pages 00–11 are historical: they describe the
Python 0.x design that the Rust port was modelled on, with source links pinned to
the last 0.x tree.

> Keep this file current when source layout or major workflows change; keep
> [`CLAUDE.md`](../../CLAUDE.md) and [`AGENTS.md`](../../AGENTS.md) as thin routers
> that link here.

## Subsystem documents

Current:

- [12 — Rust Implementation (`browser-use-rs`)](12-rust-implementation.md) — the deployed MCP server; implemented boundaries and remaining differences from Python.
- [13 — Python 1.0 engine](13-python-1-0-engine.md) — upstream's current design and this fork's policies on top of it.

Historical (Python 0.13.13):

- [00 — System Overview & Layering](00-system-overview.md)
- [01 — CDP Transport & Session Management](01-cdp-transport-and-session-manager.md)
- [02 — The bubus Event Bus & Watchdog Services](02-event-bus-and-watchdogs.md)
- [03 — DOM Perception: Three-Tree Fusion & Serialization](03-dom-perception-pipeline.md)
- [04 — Tools, Action Registry & ActionResult](04-tools-and-action-registry.md)
- [05 — Agent Orchestrator & LLM Action Loop](05-agent-control-loop.md)
- [06 — LLM Provider Abstraction & Structured Output](06-llm-provider-abstraction.md)
- [07 — MCP Server & Client Integration](07-mcp-integration.md)
- [08 — Actor: Imperative CDP Scripting Facade](08-actor-scripting-api.md)
- [09 — Configuration, Logging & Process Bootstrap](09-configuration-logging-bootstrap.md)
- [10 — Cross-Cutting Services](10-cross-cutting-services.md)
- [11 — The Beta Rust Bridge & JSON-RPC Contract](11-beta-rust-bridge.md)
