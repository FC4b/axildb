# What each phase built

Read this when you work on a part and want to know what is there, what was left out
on purpose, and what isn't wired. It was part of the root
[`CLAUDE.md`](../../CLAUDE.md). Phase numbers belong here, in `tasks/` and in commit
messages, never in code comments.

## Development Phases

All core phases are complete. (Detailed phase specs live in Axil memory + the
local, gitignored `tasks/` dir — they are not shipped in the public repo.)

### Phase 1: Core + Document Store ✅
### Phase 2: Vector Search ✅
### Phase 2b: Master Coordinator ✅
### Phase 3: Graph ✅
### Phase 4: FTS + MCP ✅
- Tantivy FTS with field scoping, fuzzy search, snippets, code tokenizer, field boosting
- MCP server (stdio): recall, store, link, search, query_history, get, list, delete

### Phase 5: Agent Memory Patterns ✅
- TTL/expiry (`src/memory/ttl.rs`), memory superseding (near-duplicates at similarity ≥0.92 + graph edges; update detection is rule-based and rarely fires, see Memory Superseding above)
- Recency-weighted recall (per-memory-type alpha blending), session lifecycle (start/log/end → episodic)

### Phase 5b: Diagnostics & Observability ✅
### Phase 5c: Self-Healing ✅ (mostly)
- Auto-compact, vector rebuild, health-report, heal, snapshot, trends, config
- Deferred: FTS auto-commit on idle, health-report --save/--compare, embedding drift detector

### Phase 5d: Active Memory ✅ (mostly)
- Entity extraction, disambiguation/resolve, connection strength, entity profiles, graph inference
- Background worker (`axil worker run/status`), pattern detection, memory branching (create/list/delete/diff)
- Deferred: branch switch/merge, multi-agent shared memory (basic `--agent` tagging works)

### Phase 5e: Intelligent Database ✅
### Phase 5f: LLM Provider Interface ✅
- `LlmProvider` trait + `HttpLlm` (OpenAI-compatible), LLM-enhanced entity extraction & consolidation
- Cost tracking, rate limiting, graceful fallback to algorithmic. CLI: `axil llm test/config/usage`

### Phase 6: Polish + Scale ✅ (mostly)
- Combined query engine (RRF fusion), batch insert, Criterion benchmarks, API polish
- LoCoMo benchmark (99% hit rate, 94.4% recall — *historical; see note below*),
  LongMemEval benchmark, A/B testing framework
- Deferred: examples (vector_search, graph_queries, agent_memory), documentation site. (CI/CD shipped post-1.0: `.github/workflows/ci.yml` build/test/recall-quality gate + `release-plz.yml` auto-publish.)

> **Benchmark harnesses are tracked and in-tree.** The LoCoMo /
> LongMemEval / SQLite-compare / vector-latency / criterion-suite harnesses
> live under `benchmarks/` with their sources committed (`git ls-files
> benchmarks/`); only generated `data/`, `target/`, and `out/` are gitignored.
> They are packages of their own (so that `cargo check` stays fast/clean), not removed — run one with
> `cargo run --release --manifest-path benchmarks/<name>/Cargo.toml`.
> What CI runs (`.github/workflows/`):
> - **Every PR (`ci.yml`):** the `sqlite-compare` speedup floor
>   (`scripts/sqlite-compare-gate.sh`, ≥3× at n=25,000) and the needle-recall
>   gate (`scripts/needle-recall-gate.sh`, FTS-only), beside the build, test,
>   embed-smoke and semver jobs.
> - **Nightly (`nightly-bench.yml`):** `scripts/bench-check.sh` (Criterion
>   `core`/`vector`/`graph`/`fts`, >5% latency regression, warn-only), the HNSW
>   recall oracle at N=20,000, an AxilQL parser fuzz run, and `cargo check` of
>   every workspace-excluded harness (build-only coverage: nothing runs them).
> - **Dataset-gated, skip-loud — LongMemEval only** (`longmemeval.yml` +
>   `scripts/longmemeval-gate.sh`): a 20-question smoke on PRs that touch the
>   recall core, the full 500-question run nightly. The dataset is out-of-tree;
>   without it the gate emits a loud `::warning` skip (a green run never means
>   it verified anything). It compares against
>   `benchmarks/longmemeval/baseline.jsonl` (a copy of
>   `benchmarks/results/qtc-500.json`, which backs the 96.3% Recall-QTC
>   figure) or the per-configuration file in `benchmarks/longmemeval/baselines/`.
> - **Local only, no CI gate:** LoCoMo (run its harness with its dataset) and
>   the code-recall gate (`scripts/code-recall-gate.sh`, which needs the
>   embedding model).

### Phase 7c: Web UI ✅
- React 19 + Vite 6 + rust-embed. Database explorer with graph/vector viz, query console.

### Phase 7d: AxilQL ✅
### Phase 8a: Performance ✅
### Phase 8b: AI Agent Performance Optimizations ✅
- 8b.1–8b.21 shipped: cascaded filtering, adaptive RRF, batch embedding, activation scoring,
  temporal edges, tiered memory, PageRank recall, deferred indexing, negation detection,
  snapshots, hook capture, entity extraction, token-budgeted recall, multi-agent, boot
  context, and the int8-quantized embedding *model* (`bge-small-int8`).
- **Code present but not wired into any open or search path** (verified 2026-09-28, no
  callers): int8 vector quantization (`src/vector/quantize.rs`), binary embeddings
  (`binary.rs`), mmap vectors (`mmap.rs`; the store is loaded into memory on open), and
  Matryoshka search (`HnswIndex::search_mrl`). Don't claim them until they are wired and
  benchmarked on a large store.

### Phase 9: Ship — Remaining Work
- Testing gaps, examples, feature polish, benchmarks. (CI/CD now shipped — `.github/workflows/ci.yml` + `release-plz.yml`.)

### Phase 10: Cognitive Memory ✅
- Auto-importance scoring on every insert (entity density, structural markers, complexity)
- Memory decay with configurable half-life (default 90 days), access-based reinforcement
- Memory pressure: Hot/Warm/Cold/Archived tiers, auto-archive below threshold
- Auto-capture: detect errors and decisions from text, store automatically
- Cognitive query: importance-weighted recall with `--min-importance` filter
- Belief system: `axil believe/doubt/beliefs`, auto-generate from high-importance facts
- Context-aware push: `axil boot --files/--entities/--error`, `axil recall-for-file`

### Phase 13: Code-Aware Memory (SCIP) ✅
- Canonical entity identity: `_entities.canonical_id` + scoped `_entity_aliases`, idempotent `Axil::open` migration
- Code-symbol extractor (Rust/Python/TS/Go/Java regex) with `lang_hint` so cross-language `login` stays distinct
- `src/scip/` parses SCIP protobuf via `prost`; emits `defined_in`/`references`/`implements`/`type_of` (direct) and `calls`/`imports` (heuristic) edges with `confidence` label
- Provisional entity upgrade: regex-extracted `provisional:<sha>` rows rewritten to SCIP canonical id on unambiguous match; ambiguous cases stay provisional (no silent merge)
- `axil ingest-scip <path> [--dry-run | --partial | --watch]` with size+mtime stabilization gate. An ingest makes the graph match the index: every edge carries `scip_source` (`<language>:<dir>`), what earlier indexes of the same project left is removed, other projects' edges and memory links stay (`src/scip/reconcile.rs`); `--partial` only adds. A version bump renames entity rows in place.
- `axil scip refresh [--language <lang>] [--if-stale --max-age-days N] [--in-background] [--skip-ingest]` — detects every `(language, project dir)` pair via a bounded subfolder walk (`src/cli/scip_detect.rs`, depth ≤ 4, `node_modules`/`target`/dot-dirs/gitignored dirs skipped), runs each indexer (rust-analyzer / scip-typescript / scip-python / scip-go / scip-java) from its own project dir, and ingests all outputs in one sweep — a polyglot monorepo (`frontend/package.json` + `backend/pyproject.toml`, no root marker) is fully covered. Single-project repos write `.axil/index.scip`; polyglot repos write per-project `.axil/index-<lang>-<dir>-<hash>.scip` (hash defeats lossy-slug sibling collisions; legacy single file retired only after a full-coverage sweep). Missing indexer binaries skip that project with an install hint (non-actionable for the `--if-stale` fast path, hard error with explicit `--language`); `--if-stale` is checked per project; an indexer writes to `.axil/scip-unfinished/` and its index gets its name only after the ingest (`src/cli/scip_build.rs`), so a run that fails or is killed never passes for a fresh index. Brain hook calls `--if-stale --in-background --quiet` on first PreToolUse so refresh is opportunistic and never blocks the agent (lock at `.axil/scip-refresh.lock`, child runs under `nohup` so it survives parent shell exit).
- `axil scip status` — reports detected `(language, project dir)` pairs with each project's expected output file and age, indexer presence on PATH, existing `.scip` files with age/symbol counts, and per-language install hints.
- `axil doctor` SCIP detection block: reports indexer/symbols/age; suggests installer (scip-rust, scip-python, scip-typescript, scip-go, scip-java) when index missing on code repo, and points at `axil scip refresh` as the one-liner
- `axil recall-for-entity` (BFS over call/ref/impl/type edges + `--trace-graph`) and Pass 4 on `recall-for-file` — surfaces memories about callers/callees when agent edits a symbol

### Phase 13b: Structural Code Recall ✅
- `_idx_code_proxies` table: structure-aware proxy records (file/symbol/section) with stable `proxy_id`, breadcrumb, signature, line range, optional SCIP `canonical_id`
- `axil code-search` / `code-context` / `explain-code-hit` + MCP parity (`code_search`, `code_context`)
- Pointer-attached memories: `axil store --code-ref <proxy_id|canonical_id|path:line>` resolves to `code_refs[]`; recall surfaces memories whose refs match returned proxies
- Markdown heading splitter + TOML/JSON/YAML section splitters share `axildb::indexer::{split_sections, split_toml_sections, split_json_sections, split_yaml_sections}`
- Graph composition: `same_file` and `tests` edges between proxies; `--trace-graph` walks SCIP call/ref/impl edges from proxy hits via canonical_id bridge
- SCIP P0/P1: backfill provisional proxies via `_scip_aliases` (file-scoped), precise `line_end` from SCIP Definition `enclosing_range` stored on `_entities.def_line_*`
- `axil code-recall-bench` + `scripts/code-recall-gate.sh` regression gate (`tests/fixtures/code-recall/`); P0 quality measured (45% ctx-token reduction on Axil dogfood, top-3 file/symbol 0%→20%, p95 19ms→15ms)
- 13b.10 perf hardening: `ProxyDedupCache` skips re-embed on unchanged proxies (refreshes nav-only drift via `db.update`), one-shot `_entities` map kills O(symbols×entities), per-recall boost iterates fused entries instead of full proxy table, `_idx_code_refs` reverse index replaces N+1 walk over memory tables (auto-synced from `Axil::insert`/`update`/`delete` in `axildb::code_refs`)

### Phase 16: Dependency Doc Memory ✅ (P0 — 5 ecosystems)
- `src/docs/` behind the `deps` Cargo feature (in `default`/`full`; excluded from minimal `core` builds — a true opt-out plugin)
- Version-pinned library docs in memory: detect manifests → resolve exact lockfile versions → extract docs from the on-disk dependency copy → chunk + embed + FTS into `_dep_docs`. `axil dep-docs "<query>"` returns version-correct docs with zero network calls.
- Three tables: `_dep_manifests` (drift state), `_deps` (resolved dependencies), `_dep_docs` (doc chunks, embedded + FTS-indexed)
- Five ecosystems — Cargo, npm, Python, Go, Java. Lockfiles parsed: `Cargo.lock`; `package-lock.json` / `yarn.lock` (v1 + Berry) / `pnpm-lock.yaml`; `uv.lock` / `poetry.lock` / `Pipfile.lock`. Go and Java pin versions inline in `go.mod` / `pom.xml`.
- Local extraction (Path 0, default): Rust from `~/.cargo/registry/src/...`, npm from `node_modules/`, Python from site-packages `*.dist-info`, Go from the module cache, Java from `~/.m2`; `CARGO_HOME` honored
- Drift detection: content-hashed manifest + lockfile in `_dep_manifests`; `axil deps refresh --if-stale` re-ingests only changed deps. The PostToolUse brain-hook queues `deps refresh --if-stale` for its detached drainer on any manifest/lockfile edit; `axil boot` has a `dep_docs_freshness` block; `recall-for-file` surfaces dep docs for a file's imports.
- Version history (P0.4): a version bump archives the old version's chunks (`archived: true` — kept for migration questions) and marks the old `_deps` row `superseded` + linked to the replacement; a dropped dependency is swept to `removed`. `axil dep-docs` hides archived chunks unless `--include-superseded`.
- Changelog memory (P1.b): on a version bump the dependency's `CHANGELOG.md` is read from its on-disk copy and stored as `migration`-tagged `_dep_docs` chunks (Cargo/npm/Go) — the agent can recall "what changed when we bumped X"; `DepDocHit.doc_kind` labels the hit
- Doc diffing (P1.c): a bump also stores a `doc_kind: "doc_diff"` chunk — the section-level added/removed/changed delta between the old and new docs, the *observed* change set (catches what authors omit from a changelog)
- Transitive deps (P1.a): `deps sync/refresh --transitive` ingests the transitive deps the project's own source actually imports — `imports::scan_project_imports` walks `.rs`/`.js`-family source and gates the lockfile closure against it (Cargo/npm); ingested as `kind: "transitive"`
- Web fallback: Path A — `axil deps ingest` accepts agent-fetched text (stdin/file, no feature flag); Path B — `web.rs` HTTP fetcher behind the default-off `web-docs` feature (npm registry; offline-first posture)
- CLI: `axil deps {list,sync,refresh,ingest,status}` + `axil dep-docs`; MCP parity: `dep_docs` + `deps_status` tools
- Deferred: `documents` graph edges (memory↔dep-doc chunks, no consumer yet); a dep-docs-specific CI gate (the repo now has CI — `.github/workflows/ci.yml` runs build/test/recall-quality on every PR — but it does not exercise dep-docs). Only P1 epic still open: 16.P1.d workspace-shared dep-doc cache (blocked on Phase 14, multi-project workspace).

### Phase 18: Session Checkpoint ✅
- `src/checkpoint/` (Tier-2 Extension behind the `checkpoint` Cargo feature, in `default`/`full`). Templated on `DocsExtension`.
- **Structured checkpoint record** replaces the free-text `context:session_summary` pattern. Fields: `goal`, `state`, `next_steps[]`, `open_questions[]`, `references[]` (typed pointers `{kind, ref, note?}`), optional `summary` headline. Stored in `_checkpoint_records` (prefix `_checkpoint_`) with a `session_checkpoint_for` graph edge to `_sessions`.
- **Two write modes:** `axil checkpoint '<json|->'` writes a mid-session snapshot (kind `snapshot`, owning session keeps running, auto-creates an active session when none exists); `--final` stamps kind `final`. MCP parity via `checkpoint` + `checkpoint_show` tools.
- **Implicit replay on boot:** Phase 17's `Extension::boot_block` is now actually wired — `axildb::collect_extension_blocks(&db)` feeds both the `BootContext::CurrentScope.extension_blocks` map (v1 schema) and the default CLI flat-JSON boot path. `boot_to_narrative` renders contributed blocks at the top of `axil boot`, before rules/sessions/decisions. `CheckpointExtension::boot_block` emits "## Resume Here" — `references[]` of `kind: record` are resolved live so superseded decisions show current state, not stale snapshots.
- **Adapter fallback:** when no explicit checkpoint is stored, `derive_checkpoint_from_session` synthesizes one from the latest session's `summary`, `decisions_made`, `files_touched` plus unresolved errors, tagged `_(source: derived — no explicit checkpoint stored)_` so the agent knows the difference.
- New `/axil-checkpoint` skill (Matt Pocock /handoff principles adapted to Axil's persistent model: compact, reference don't duplicate, redact, tailor to focus). Both project CLAUDE.md templates updated to point the post-task store pattern at `axil checkpoint`.
- Tests: 26 in `src/checkpoint/` (types + write + derive + render + extension); 3 new in `src/boot.rs` (extension_blocks wiring); extension_audit picks up CheckpointExtension automatically (3/3 green).
