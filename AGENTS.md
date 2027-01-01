<!-- AXIL:BEGIN -->
# Axil Agent Memory

This repo uses Axil as persistent agent memory at `/Users/sek/Documents/GitHub/axil-project/axildb/.axil/memory.axil`.

`axil` in the shell is this project's memory and code index. Use it where it saves a search or a guess, not before everything else.

- Where is it in the code? `axil code-search "<name or question>" --top-k 5`, then read only those places. One search is enough, Axil's or your own.
- Why is it so, what broke before, what is still open? `axil recall "<topic>" --top-k 5`; `axil get <id>` opens a record.
- In another project? `axil projects` lists them; add `--project <name>`.
- Lines marked `source="axil"` are records and places that may fit.

Store only what the next session would have to find out again: a decision, a fixed bug, a trap. No answers, no small edits, and not how the user likes to work. One fact per record:

```bash
axil store decisions '{"summary":"…","reason":"…","files":["…"]}'
axil store errors '{"error":"…","root_cause":"…","fix":"…"}'
axil store context '{"type":"gotcha","summary":"…"}'
axil checkpoint '{"state":"…","next_steps":["…"]}'   # work that goes on later
axil resolve <error-id>   # one from before that is fixed now
```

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

