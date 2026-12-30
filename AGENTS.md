<!-- AXIL:BEGIN -->
# Axil Agent Memory

This repo uses Axil as persistent agent memory at `/Users/sek/Documents/GitHub/axil-project/axildb/.axil/memory.axil`.

**Axil** is this project's memory and code index (`.axil/memory.axil`, found on its own). Call it in the shell where it saves you a search or a guess. It isn't a step to take before everything else.

- **Where is it in the code?** `axil code-search "<name or question>" --top-k 5` gives file, line and name; then read only those places. One search is enough, Axil's or your own.
- **Why is it so, what broke before, what is still open?** `axil recall "<topic>" --top-k 5`
- **Is it in another project of the user's?** `axil projects` lists those with Axil; `--project <name>` behind a search or recall asks one.
- Lines marked `source="axil"` and Axil's text at the session start are records that may fit. `axil get <id>` opens one.

### What to store

Only what the next session would have to find out again: a decision with its reason, a bug with its cause and fix, a trap. Answering a question needs no record, and neither does a small edit.

```bash
axil store decisions '{"summary":"…","reason":"…","files":["…"]}'
axil store errors '{"error":"…","root_cause":"…","fix":"…"}'
axil store context '{"type":"gotcha","summary":"…"}'
axil resolve <error-id> --by <id>   # an open error that is fixed now
axil checkpoint '{"state":"…","next_steps":["…"]}'   # work that goes on later
```

One fact per record; the table names its kind, not its topic. If it happened on another day, add `"event_time":"2026-03-12"`. Notes on how the user likes you to work go in your own memory, not in Axil.

To go on with earlier work, `axil boot` shows where the last session stopped, if its text isn't in front of you already.
<!-- AXIL:END -->


## Contributing to Axil — Task → Guide

> This section is outside the Axil-managed block above, so `axil install` won't
> regenerate it. For per-task contributor mechanics (which tier, which gate,
> which parity test), see [`docs/agent-guides/`](docs/agent-guides/README.md) —
> a thin pointer index that keeps this always-loaded file lean.

| If you are… | Start here |
|---|---|
| Adding a storage index / capability / protocol surface | [Three-tier overview](docs/src/extending/overview.md) → Engine / Extension / Adapter |
| Adding or changing an MCP tool | [MCP reference](docs/src/agents/mcp.md) + the parity test (`tests/mcp_parity.rs`) |
| Surfacing any savings / speed / % number | [Numbers integrity policy](docs/src/advanced/context-economics.md#numbers-integrity-policy) |
| Touching recall ranking or quality | [Agent guides → verification gates](docs/agent-guides/README.md#verification-gates-run-the-one-your-change-touches) |
| Fuzzing the untrusted parse surface | [`fuzz/`](fuzz/) — `cargo +nightly fuzz run ql_parse` |

