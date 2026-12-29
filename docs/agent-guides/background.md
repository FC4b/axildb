# Background: why Axil is built the way it is

Read this when you need it: positioning against other products, the design of the
layers, sketches of the traits and the API, the memory patterns. It was part of the
root [`CLAUDE.md`](../../CLAUDE.md), which every agent loads at the start of every
session, so it moved here.

The code is right where it differs from a sketch below. The guides for users are in
[`docs/src/`](../src/introduction.md).

## Why This Exists

Current AI agent memory solutions have gaps:
- **Memvid**: Closest match (Rust, single-file, local embeddings) but NO knowledge graph, NO entity extraction, NO memory types, NO consolidation/inference. Smart doc store, not structured memory.
- **SurrealDB/Spectron**: Heavy (~50MB), BSL license, Spectron still unreleased as of April 2026
- **Hindsight**: Best benchmark scores (91.4% LongMemEval) but requires PostgreSQL + LLM, ~200MB+
- **HelixDB**: Rust + graph + vector but server-first (not embeddable), AGPL license, no plugin architecture
- **Mem0**: Python middleware requiring LLM + 3 external databases just to store a memory (51.6k stars)
- **Letta/MemGPT**: Full agent runtime, replaces your stack instead of plugging in
- **Zep/Graphiti**: Temporal KG, but requires Neo4j, Community Edition deprecated

Axil fills the gap: one Rust binary, cognitive memory with structured agent cognition (graph + 5 memory types + auto-importance + decay + beliefs + inference), no LLM required.

## Competitive Position

### Direct Competitors
- **Memvid** (Rust, 13.7k stars, Apache 2.0) — single-file .mv2, BM25+vector, multi-modal. Closest architecturally but NO graph, NO entity extraction, NO memory types, NO knowledge consolidation. Smart doc store, not structured memory.
- **HelixDB** (YC-backed, Rust, graph+vector) — server-first, not embeddable, AGPL, no plugin arch
- **SurrealDB/Spectron** (Rust, multi-model) — heavy (~50MB), BSL license, Spectron still unreleased as of April 2026
- **Hindsight** (by Vectorize.io, MIT) — 4-strategy parallel retrieval, 91.4% LongMemEval. But requires PostgreSQL + LLM.
- **CortexaDB** (Rust, embedded, AI memory) — early stage, limited features

### Memory Layer Competitors
- **Mem0** (Python, 51.6k stars) — requires LLM + external DBs, not a database itself
- **Zep/Graphiti** — temporal knowledge graph, strongest bi-temporal. Community Edition deprecated.
- **Letta** — full agent runtime, not a memory layer
- **Cognee** — open-source KG + vector, entity extraction built-in
- **Redis Iris / agent-memory-server** — Redis's 2026 "context engine." *Iris* (launched 2026-05-18) is a cloud bundle of four managed services on Redis Cloud — LangCache (semantic LLM-response cache), Agent Memory (two-tier session + long-term, LLM-based extraction/summarization/promotion), Context Retriever (entity schema → auto-generated MCP tools with row-level security), RDI (CDC from relational DBs) — on top of Redis Search; REST + Python/JS SDKs, reported <250ms P95 and ~$1.5/1M input-token preview pricing (reported/claimed, as of July 2026), cloud account + service keys required. The OSS **agent-memory-server** (Apache 2.0, ~290 stars, v0.15.x) is the self-hosted Agent Memory: Python 3.12 + Docker + Redis Stack (RediSearch) + `uv` + separate background workers, and it REQUIRES an LLM (via LiteLLM — OpenAI/Anthropic/Ollama/etc.) for automatic extraction, topic/entity recognition, and summarization — without one it degrades to manual CRUD. Two-tier memory + semantic/keyword/hybrid search, but NO decay/active forgetting, NO belief system, NO graph inference (RedisGraph was EOL'd in 2023), NO code-awareness (no code graph, no dep docs).

### Axil's Unique Position
No existing solution combines: embeddable, Rust-native, plugin-based, knowledge graph + 5 memory types + entity extraction + inference, CLI-first, token-optimized, no LLM required, source-available (free for noncommercial use).

| Feature | Axil | Memvid | HelixDB | SurrealDB | Mem0 | Hindsight | Redis Iris |
|---------|------|--------|---------|-----------|------|-----------|------------|
| Embeddable (no server) | ✅ | ✅ (.mv2) | ❌ | Optional | ❌ | ❌ (PG) | ❌ (cloud) |
| Knowledge graph | ✅ | ❌ | ✅ | ✅ | ❌ | ✅ | ❌ |
| 5 memory types | ✅ | ❌ | ❌ | Advertised | ❌ | Partial | ❌ (2-tier) |
| Entity extraction | ✅ | ❌ | ❌ | Advertised | ✅ (Pro) | ✅ | ✅ (via LLM) |
| Knowledge consolidation | ✅ | ❌ | ❌ | Advertised | ❌ | ✅ | Via LLM |
| Graph inference | ✅ | ❌ | ❌ | Advertised | ❌ | ❌ | ❌ |
| Built-in local embedding | ✅ (BGE) | ✅ (BGE) | ✅ | ❌ | Via LLM | Via LLM | ❌ (cloud) |
| Token optimization | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Query explanation | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Built-in diagnostics | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Relevance feedback | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Auto-linking (no LLM) | ✅ | ❌ | ❌ | Via LLM | ❌ | Via LLM | Via LLM |
| Memory consolidation (no LLM) | ✅ | ❌ | ❌ | Via LLM | ❌ | Via LLM | Via LLM |
| Auto-importance scoring | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Memory decay (active forgetting) | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Belief system | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Context-aware push | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Auto-capture | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Requires LLM | ❌ | ❌ | ❌ | ❌ | ✅ | ✅ | ✅ (extraction) |
| License | PolyForm NC | Apache 2.0 | AGPL-3.0 | BSL 1.1 | Apache 2.0 | MIT | Cloud / Apache 2.0 (OSS server) |
| Binary size target | ~5-10MB | ~10-20MB | ~50MB+ | ~50MB | N/A | ~200MB+ | N/A (Python service) |

## Architecture

> **Glossary (Phase 17):** Axil has three extensibility tiers — **Engine** (Tier 1, storage substrate; implements the `Engine` trait, owns a `*.axil.<suffix>` companion file), **Extension** (Tier 2, capability built on Engines; owns prefixed tables in the core `.axil`), **Adapter** (Tier 3, protocol surface to the outside world; no storage). Code and docs agree: the Tier-1 trait is `Engine`; the `AxilError::Plugin` error variant and the WASM `axil:plugin` ABI are unrelated and keep their names. See [docs/src/extending/overview.md](../src/extending/overview.md) for the full taxonomy.

```
┌─────────────────────────────────────────┐
│        Adapter Layer (Tier 3)           │
│  • cli — CLI + Skills (primary)         │
│  • mcp — MCP server (stdio)             │
│  • ql  — AxilQL query language          │
│  • Embedded Rust lib (direct API)       │
│  • HTTP API (future)                    │
├─────────────────────────────────────────┤
│      Extension Layer (Tier 2)           │
│  • docs — dependency-doc memory         │
│  • scip — code-graph ingest             │
│  • memory / indexer / checkpoint /      │
│    cache / workspace — capabilities     │
│  Owns prefixed tables in core .axil.    │
├─────────────────────────────────────────┤
│      LLM Intelligence (optional)        │
│  Path A: CLI + Skill — agent is the LLM │
│  Path B: LlmProvider trait — app gives  │
│          Axil an LLM callback           │
│  Path 0: No LLM — algorithmic (80%)    │
├─────────────────────────────────────────┤
│      Master Coordinator (Axil)          │
│  • Single entry: Axil::open(path)       │
│  • Owns all Engine storage lifecycle    │
│  • Routes mutations to all Engines      │
│  • Scoring: vector + graph + recency +  │
│    keyword + feedback → ranked recall   │
├─────────────────────────────────────────┤
│         Engine Layer (Tier 1)           │
│         (Plugin trait surface)          │
│  • VectorEngine (HNSW) → *.axil.vec    │
│  • TextEmbedder (ONNX)  → model files  │
│  • GraphEngine (edges)  → *.axil.graph │
│  • FtsEngine (FTS)   → *.axil.fts/  │
│  • TimeSeriesEngine     → *.axil.ts    │
├─────────────────────────────────────────┤
│         Core Storage                    │
│  • redb (embedded, ACID) → *.axil      │
│  • Records = typed docs with IDs        │
│  • Edges are records linking records    │
└─────────────────────────────────────────┘
```

> **File layout:** Each database is a set of companion files derived from the base path:
> `*.axil` (core), `*.axil.vec` (vectors), `*.axil.graph` (graph), `*.axil.fts/` (FTS).
> `Axil::open()` is the master that creates and coordinates all of them.

## Intelligence Design

Axil gets smarter without requiring an LLM. Two paths for adding LLM intelligence when desired:

### Path A: CLI + Skill (primary — for Claude Code and agent frameworks)

The agent IS the LLM. It orchestrates the pipeline via CLI commands. Axil stays dumb and fast.

```
/axil-store "Fixed auth timeout bug"
  → Claude extracts entities: ["auth", "timeout", "login_flow"]
  → axil insert ./memory.axil sessions '{"summary": "...", "entities": [...]}'
  → axil embed ./memory.axil $ID summary
  → axil relate ./memory.axil $ID "mentions" $AUTH_ENTITY_ID
```

### Path B: LlmProvider trait (for Rust library users without an agent)

```rust
let db = Axil::open("./memory.axil")
    .with_vector(384)
    .with_llm(Box::new(HttpLlm::new(endpoint, api_key, model)))
    .build()?;
// Axil calls LLM internally for entity extraction, consolidation
```

### Intelligence levels (all work without LLM)

| Level | Feature | LLM boost |
|-------|---------|-----------|
| 1 | Semantic search (vector similarity) | Not needed |
| 2 | Auto-routing (vector + time + graph in one query) | Not needed |
| 3 | Context-aware recall (recency + project + graph boost) | Not needed |
| 4 | Auto-linking (entity extraction, co-occurrence) | Pattern-based → LLM-enhanced |
| 5 | Memory consolidation (contradiction detection, superseding) | Template-based → LLM summaries |
| 6 | Query explanation (`explain`, `--profile`, bottleneck detection) | Not needed |
| 7 | Relevance feedback (learn from usage patterns) | Not needed |
| 8 | Auto-importance scoring (entity density, structural markers) | Not needed |
| 9 | Memory decay (time-based forgetting with half-life) | Not needed |
| 10 | Belief system (agent's high-level understanding) | Not needed |
| 11 | Context-aware push (proactive memory surfacing) | Not needed |
| 12 | Auto-capture (extract knowledge from actions) | Not needed |

## Tech Stack

- **Language**: Rust (2021 edition)
- **Core Storage**: `redb` (embedded, ACID, pure Rust). Core data in `.axil`, plugin data in companion files (`.axil.vec` etc.)
- **Vector Search**: `instant-distance` or `usearch` (HNSW)
- **Embeddings**: `ort` (ONNX Runtime) with bge-small-en-v1.5 (default), bge-base-en-v1.5, nomic-embed-text-v1.5 (configurable)
- **Full-Text Search**: `tantivy`
- **Serialization**: `serde` + `serde_json`
- **Graph**: Custom implementation (edges as records)
- **MCP Server**: `rmcp` or custom JSON-RPC over stdio
- **CLI**: `clap`
- **Async**: `tokio`
- **Observability**: `opentelemetry` + `opentelemetry-otlp` (optional `otel` feature, gRPC/tonic)
- **Benchmarks**: `criterion` (per-plugin + combined suite)

## Plugin System Design

Compile-time plugins via Cargo features (v1), WASM runtime plugins (future):

```toml
[features]
default = ["core"]
core = ["redb", "serde", "serde_json"]
vector = ["instant-distance", "ort"]
graph = []  # built-in, enabled via feature flag
fts = ["tantivy"]
otel = ["opentelemetry", "opentelemetry-otlp"]  # optional, zero overhead when disabled
full = ["vector", "graph", "fts"]
```

## Core Traits

```rust
pub trait Engine: Send + Sync {
    fn name(&self) -> &str;
    fn capabilities(&self) -> Vec<Capability>;
    fn on_record_insert(&self, record: &Record) -> Result<()>;
    fn on_record_delete(&self, id: &RecordId) -> Result<()>;
}

pub trait VectorIndex: Engine {
    fn add(&self, id: RecordId, vector: &[f32]) -> Result<()>;
    fn search(&self, query: &[f32], top_k: usize) -> Result<Vec<(RecordId, f32)>>;
}

pub trait TextEmbedder: Send + Sync {
    fn embed(&self, text: &str) -> Result<Vec<f32>>;       // stored text / peer comparison
    fn embed_query(&self, text: &str) -> Result<Vec<f32>>; // search query; defaults to embed
}

pub trait GraphIndex: Engine {
    fn relate(&self, from: RecordId, edge_type: &str, to: RecordId, props: Value) -> Result<RecordId>;
    fn traverse(&self, start: RecordId, path: &[TraversalStep]) -> Result<Vec<Record>>;
    fn neighbors(&self, id: RecordId, edge_type: Option<&str>, direction: Direction) -> Result<Vec<Record>>;
}

pub trait SearchIndex: Engine {
    fn index_text(&self, id: RecordId, field: &str, text: &str) -> Result<()>;
    fn search_text(&self, query: &str, limit: usize) -> Result<Vec<(RecordId, f32)>>;
}
```

> **Note:** `TextEmbedder` is separate from `VectorIndex` so ANN-only plugins don't need to implement embedding, and embedding can be configured independently (local ONNX vs external API).

## Target API (Rust Embedded)

```rust
use axil::{Axil, Record};

// Single entry point — Axil creates all plugin storage internally
let db = Axil::open("./memory.axil")
    .with_vector(384)           // creates *.axil.vec
    .with_graph()               // creates *.axil.graph
    .with_fts()                 // creates *.axil.fts/
    .build()?;

// Store
let session = db.insert("session", json!({
    "summary": "Fixed auth timeout bug",
    "project": "my-app",
    "created_at": "2026-03-31T10:00:00Z",
}))?;

// Embed
db.embed_field(&session, "summary")?;

// Graph
db.relate(&session, "modified", &file_id)?;

// Combined query
let results = db.query()
    .similar_to("auth error", 5)
    .traverse("->modified->file")
    .where_field("created_at", ">", "2026-03-24T00:00:00Z")
    .exec()?;
```

## MCP Server Tools (for Claude Code integration)

```json
{
  "tools": [
    {
      "name": "recall",
      "description": "Semantic search + graph + time-based recall of past context",
      "params": { "query": "string", "top_k": "int", "time_range": "string?" }
    },
    {
      "name": "store",
      "description": "Store a session/decision/pattern with auto-embedding",
      "params": { "table": "string", "data": "object", "embed_fields": "string[]?" }
    },
    {
      "name": "link",
      "description": "Create a graph relationship between two records",
      "params": { "from": "string", "edge_type": "string", "to": "string", "props": "object?" }
    },
    {
      "name": "search",
      "description": "Full-text search across all indexed fields",
      "params": { "query": "string", "limit": "int?" }
    },
    {
      "name": "query_history",
      "description": "Time-based query of past sessions and decisions",
      "params": { "after": "datetime?", "before": "datetime?", "project": "string?" }
    }
  ]
}
```

## Agent Memory Patterns (Built-in)

Unlike raw databases, Axil includes agent-specific memory patterns:

### TTL / Expiry
Records can have a `valid_until` timestamp. Expired records are excluded from queries by default.

### Memory Superseding
On insert, a same-table record at vector similarity ≥ 0.92 is treated as a near-duplicate and marked superseded, linked via graph edge `->supersedes->`. That collapses restatements; it does **not** catch real updates, which score far lower (median ~0.77 under bge-small on labeled update pairs). `axil detect-conflicts <id>` nominates candidates down to cosine 0.65 (`Axil::supersede_candidates`) and applies a rule-based judge (shared entities + asymmetric negation) that is precise but catches only ~1–10% of real updates. An opt-in model judge (`decide` Cargo feature plus `[decide] review = true`; U1 NLI cross-encoder in `src/judge/`, arm64 only: it refuses to run on x86-64, where its scores differ) scores the same candidates in the `axil worker run` pass and only flags possible contradictions as `possibly_contradicts` edges for review (`axil contradictions`, one count line in boot); it never supersedes, and never loads in a hook or `axil store`.

### Recency-Weighted Recall
The `recall()` function combines vector similarity with recency scoring, so newer memories rank higher when relevance is equal.

### Session Lifecycle
```
Session starts → agent calls recall() for context
Working...     → agent calls store() for decisions/patterns
Session ends   → agent calls store() with session summary + auto-embed
```

## References

- redb: https://github.com/cberner/redb
- instant-distance: https://github.com/InstantDomain/instant-distance
- tantivy: https://github.com/quickwit-oss/tantivy
- ort (ONNX Runtime): https://github.com/pykeio/ort
- MCP spec: https://modelcontextprotocol.io
- SurrealKV (alternative storage): https://github.com/surrealdb/surrealkv
- HelixDB (competitor): https://github.com/HelixDB/helix-db
- Mem0 (competitor): https://github.com/mem0ai/mem0
- Engram (competitor): https://github.com/Gentleman-Programming/engram
