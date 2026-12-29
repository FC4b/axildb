# Axil - CLAUDE.md

## Project Overview

**Axil** is a lightweight, embeddable cognitive memory system built in Rust, purpose-built for AI agents. Your agent learns, remembers, synthesizes, and forgets — automatically. Under the hood: vector search, knowledge graph, full-text search, and time-series queries, all in a single binary with a plugin architecture.

**Tagline:** *"Cognitive memory for AI agents. One binary. No LLM required."*

> **Storage model:** Core data lives in a single `.axil` file (redb, ACID). Plugins that need independent I/O (e.g. vector search) use companion files (`.axil.vec`) in the same directory for write-concurrency — similar to how SQLite uses WAL/SHM files. All files share a predictable naming convention and are managed as one logical database.

## Read when you need it

This file is loaded at the start of every session, so it holds only what every task
needs. Put new background in one of these files, not here.

| You need | Read |
|---|---|
| Why Axil exists, other products, the design of the layers, traits and API sketches, memory patterns | [docs/agent-guides/background.md](docs/agent-guides/background.md) |
| What a phase built, what it left out, which CI job runs which benchmark | [docs/agent-guides/phases.md](docs/agent-guides/phases.md) |
| How to add an engine, an extension, an adapter or an MCP tool; which gate and which parity test to run | [docs/agent-guides/README.md](docs/agent-guides/README.md) |
| How a feature works for its users | [docs/src/](docs/src/introduction.md) |
| Plans and open tasks | `axil boot` and `axil recall`, then the local `tasks/` folder (not in git) |

## Architecture

Three tiers sit around one core store (`redb`):

- **Engine** (Tier 1): a storage index. It implements the `Engine` trait and owns a
  `*.axil.<suffix>` companion file: vectors, graph, full text, time series.
- **Extension** (Tier 2): a capability built on Engines. It owns prefixed tables in the
  core `.axil`.
- **Adapter** (Tier 3): a surface to the outside (CLI, MCP, AxilQL). It stores nothing.

`Axil::open(path)` is the single entry: it creates and coordinates all files, which are
named after the base path (`*.axil`, `*.axil.vec`, `*.axil.graph`, `*.axil.fts/`,
`*.axil.ts`). The `AxilError::Plugin` variant and the WASM `axil:plugin` ABI keep their
names and have nothing to do with the tiers. More in
[docs/src/extending/overview.md](docs/src/extending/overview.md).

Everything works without an LLM. An LLM is an option the user turns on, never a need.

## Facts that are easily got wrong

- **Superseding only collapses restatements.** On insert, a same-table record at vector
  similarity ≥ 0.92 is marked superseded. Real updates score far lower (median ~0.77), so
  they are not caught. The model judge (`decide` feature, arm64 only) only flags
  `possibly_contradicts` for review and never supersedes.
- **Code that nothing calls** (checked 2026-09-28): int8 vector quantization, binary
  embeddings, mmap vectors, Matryoshka search. Don't claim them until they are wired and
  measured on a large store.
- **LoCoMo figures are historical**, and no CI job checks them. The LongMemEval gate skips
  with a loud warning when its dataset is missing, so a green run may have checked nothing.
- **`src/cli/daemon/` is built on Unix only**, so tests on Windows don't see it.

## Project Structure

One package, `axildb`: a library and the `axil` program. (Up to 3.0.0 it was a
workspace of 19 packages; their changelogs are in `docs/changelogs/`.)

```
axil/
├── Cargo.toml              # the package: every feature with what it's for
├── CHANGELOG.md            # written by release-plz
├── build.rs                # `axil --version`'s git describe
├── src/
│   ├── lib.rs              # the core at the root, the modules behind features
│   ├── db.rs               # Axil struct, open/build, doctor/stats/bench
│   ├── record.rs           # Record, RecordId types
│   ├── storage.rs          # redb storage backend
│   ├── query.rs            # query builder, explain, profiling
│   ├── scoring.rs, brain.rs # recall ranking, the agent brain
│   ├── plugin.rs           # Engine traits
│   ├── extension.rs, adapter.rs # Extension and Adapter contracts
│   ├── config.rs           # AxilConfig, axil.toml parsing
│   ├── …                   # entity, decay, contradiction, worker, metrics …
│   │
│   ├── vector/             # Engine: HNSW, ONNX embedding, models
│   ├── graph/              # Engine: edges, traversal, PageRank
│   ├── fts/                # Engine: tantivy wrapper
│   ├── timeseries/         # Engine: time buckets
│   │
│   ├── memory/             # Extension: 5 memory types, TTL, supersede, sessions
│   ├── indexer/            # Extension: code proxies, sections, `rerank`
│   ├── scip/               # Extension: SCIP code-graph ingest
│   ├── docs/               # Extension: dependency docs (feature `deps`)
│   ├── checkpoint/         # Extension: session checkpoints
│   ├── cache/              # Extension: semantic answer cache
│   ├── files/              # Extension: documents, their passages and tables
│   ├── workspace/          # Extension: several projects, federation
│   ├── judge/              # Extension: local NLI model (feature `decide`)
│   ├── sync/, atlas_proto/ # Atlas sync client and its wire format
│   ├── bundle/             # registry of the built-in Extensions
│   │
│   ├── mcp/                # Adapter: MCP server
│   ├── ql/                 # Adapter: AxilQL lexer, parser, compiler
│   ├── runtime/            # Adapter: WASM plugin host (feature `wasm-host`)
│   └── cli/                # the `axil` program (feature `cli`)
├── tests/                  # integration tests, each with its `#![cfg(feature)]`
│   ├── module_layers.rs    # which module may use which
│   ├── fixtures/
│   └── guests/             # WASM components the plugin-host tests load
├── benches/                # Criterion: core, vector, graph, fts, ingest, encryption
├── examples/               # usage examples and measuring tools
├── ui/                     # React web UI (Vite + React 19)
├── wit/                    # the `axil:plugin` interface
├── benchmarks/             # harnesses, packages of their own (longmemeval, locomo …)
├── fuzz/                   # cargo-fuzz target for the AxilQL parser
├── scripts/                # gates and measuring scripts
└── docs/                   # the documentation site's sources
```

## Coding Conventions

- Use `thiserror` for error types in the library
- Use `anyhow` in the program and the MCP server
- Prefer `&str` over `String` in function params
- All public APIs must have doc comments
- Use `#[cfg(feature = "...")]` for optional plugins
- A module uses only the core and what `tests/module_layers.rs` allows it
- Unit tests in the module; integration tests in `tests/`, named after the part
  they test, with a `#![cfg(feature = "...")]` for what they need
- Keep dependencies minimal — every dependency is a decision
- File extension for databases: `.axil`
- **Numbers integrity.** Every savings/compression/speed-up/reduction figure
  surfaced to a user (README, docs, CLI/MCP output) must be measured against a
  named baseline, labeled an estimate (naming its heuristic), or sourced to a
  committed benchmark. A bare number that can't be traced to one of those is a
  bug. See [Numbers integrity](docs/src/advanced/context-economics.md#numbers-integrity-policy).
- **No task/phase tags in code comments.** Don't prefix comments (or doc
  comments) with `Phase 20.2:`, `8b.19:`, task IDs, etc. Comments explain *why
  the code is the way it is* — which phase shipped it is git-history noise that
  goes stale. Write the rationale, drop the bookkeeping. (Phase numbers belong
  in `tasks/`, commit messages, and Axil memory — not the source.)
- **Oracle-scoped autonomy.** Autonomous / multi-agent implementation runs are
  for *net-new, exact-oracle* surfaces only: a new Tier-1 Engine behind its
  trait + parity tests, a new adapter behind conformance tests, a new dep-docs
  ecosystem behind lockfile fixtures, or any semantics a behavior oracle pins
  exactly. The mature recall core (`src/query.rs`,
  `scoring.rs`, and the `brain.rs` recall paths) requires human review on
  *every* change: its quality oracle is threshold-based, not exact — the per-PR
  needle gate (`scripts/needle-recall-gate.sh`, FTS-only, fails if any planted
  needle misses top-5 — recall@5 must be 1.0 — or retention < 90%) and the
  LongMemEval gate (`scripts/longmemeval-gate.sh`: a 20-question smoke at 10%
  tolerance on core-path PRs, the full run nightly failing on >2% recall
  regression; skips loudly without its dataset) *bound* regressions but do
  not *define* correctness, so a green run is necessary, never sufficient.
  Small edits to this mature code are harder for agents than net-new features
  (observed on pgrust, malisper.me) — route them through a human, not a swarm.
- **Per-task contributor mechanics** (which tier, which gate, which parity test,
  how to fuzz) live in [docs/agent-guides/](docs/agent-guides/README.md) — a thin
  pointer index, so this file stays lean.

## Licensing & Business Model

Axil is **source-available, free for noncommercial use** under the
[PolyForm Noncommercial License](LICENSE); commercial use requires a separate
commercial license. The embedded engine + all plugins + CLI + MCP server run
fully standalone. See [LICENSING.md](LICENSING.md).

**Axil Atlas** — the multi-database team/sync control plane — is a separate
**closed, commercial** product and lives in a private repo. Pricing, tiering,
and go-to-market strategy live in the private `axil-atlas` repo, not here.
