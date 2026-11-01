# Benchmarks

Axil's retrieval quality and performance, measured against standard memory
benchmarks and head-to-head with comparable systems. (Numbers are reproduced
from the in-tree harnesses; see each section for how to re-run.)

## LongMemEval (500 questions, 5 cognitive abilities)

Measured with `longmemeval-bench` on the `s` variant (500 questions × 30–40
haystack sessions each). Vector strategy uses BGE-small embeddings with HNSW
recall; FTS uses Tantivy BM25. Hit rate = at least one answer-bearing session
retrieved in top-k; recall = fraction of answer sessions retrieved.

> **Note (re-baselined 2026-06-27):** the headline 500-Q figures were re-measured
> on the current build to **Recall-QTC 93.5% / Recall-fusion 91.5%** (committed
> `benchmarks/results/qtc-500.json` / `fusion-500.json`; ±~1pp vs the prior
> 94.5% / 90.9%, measured when stores above 128 vectors used approximate HNSW
> search; search is now an exact scan below 20k vectors, so reruns reproduce). The **Recall-QTC and Recall-fusion** rows below, the
> per-category breakdowns, Comparison, and MemEfficiency sections reflect this
> run. Every row in the table is a committed 500-question run
> (`qtc-500.json`, `fusion-500.json`, `baseline-500.json`); the investigation
> notes further down are from earlier runs.

| Strategy | Variant | Questions | top-k | Hit Rate | Recall | Build | Source |
|----------|---------|-----------|-------|----------|--------|-------|--------|
| **Recall-QTC (query-time chunk)** | S (500 Qs) | 500 | 5 | **96.4%** | **93.5%** | 2026-06-27 rerun | `qtc-500.json` |
| **Recall (full pipeline)** | S (500 Qs) | 500 | 5 | **96.2%** | **91.5%** | 2026-06-27 rerun | `fusion-500.json` |
| **Vector (BGE-small)** *(historical)* | S (500 Qs) | 500 | 5 | **96.4%** | **93.6%** | initial release | `baseline-500.json` |

The vector row is from an earlier build than the other two (vector search
and fusion have changed since), so the table is not a head-to-head; no
same-build vector run is committed.

Recall strategy = `db.recall()`: the candidates the attached engines find
(the harness attaches the vector index alone unless `--engines` adds
full-text, graph or time), each ranked by one weighted sum of vector
similarity, recency, keyword overlap and the other signals. No rank lists are
fused; the reciprocal-rank term recall once carried weighed 0 by default.
Solid baseline for production agent use.

**Recall-QTC** adds a query-time chunking pass: after session-level
candidates are ranked, the text of the 20 most relevant ones (fused score
with the recency term taken out) is split into overlapping
windows, the query is scored against each window, and the session's vector
signal is replaced with the strongest chunk match (blend weight α=0.7). Avoids
the index-time-chunking trap (shared timestamps across chunks let recency
dominate); preserves session identity; runs the embedder on CUDA so the
overhead stays manageable. Exposed as `RecallConfig::qtc =
Some(QtcConfig::default())` in `axil-core` or `--strategy recall-qtc` in the
bench.

### Per-category (Recall fusion, LongMemEvalS, 500 questions, top-k=5)

| Category | N | Hit Rate | Recall |
|----------|--:|---------:|-------:|
| Knowledge update | 78 | 98.7% | 92.3% |
| Single-session assistant | 56 | 100.0% | 100.0% |
| Multi-session | 133 | 97.0% | 86.7% |
| Single-session user | 70 | 94.3% | 94.3% |
| Temporal reasoning | 133 | 95.5% | 91.9% |
| Single-session preference | 30 | 86.7% | 86.7% |

### Per-category (Recall-QTC, LongMemEvalS, 500 questions, top-k=5)

| Category | N | Hit Rate | Recall | vs. Recall (fusion) |
|----------|--:|---------:|-------:|--------------------:|
| Knowledge update | 78 | **100.0%** | **98.7%** | hit +1.3 / recall +6.4 pp |
| Single-session assistant | 56 | **100.0%** | **100.0%** | = (both at ceiling) |
| Multi-session | 133 | **99.2%** | **93.1%** | hit +2.3 / recall +6.4 pp |
| Single-session user | 70 | **95.7%** | **95.7%** | hit +1.4 / recall +1.4 pp |
| Temporal reasoning | 133 | **91.7%** | **87.9%** | hit -3.8 / recall -4.0 pp |
| Single-session preference | 30 | **90.0%** | **90.0%** | hit +3.3 / recall +3.3 pp |

QTC isn't uniformly better than fusion — it lifts `knowledge-update` and
`multi-session` (+6.4 pp recall each) but costs ~4 pp on `temporal-reasoning`,
for a net **+2.0 pp** overall recall (93.5% vs 91.5%). Both runs are the
2026-06-27 re-baseline (committed `qtc-500.json` / `fusion-500.json`).

### Comparison (LongMemEval landscape, April 2026)

Two different metrics share this benchmark — **retrieval recall@5** (did the
answer-bearing session land in the top-5? — what the no-LLM systems report) and
**end-to-end QA accuracy** (did the system answer correctly? — what the
LLM/server systems report). Recall is always the higher number, so the table is
grouped by metric. **Compare within a metric, not across.**

| System | Score | Metric | Requires LLM | Requires Server |
|--------|------:|--------|:-----------:|:--------------:|
| MemPalace | 96.6% | recall@5 | No | No |
| **Axil (Recall-QTC, 500-Q)** | **93.5%** | recall@5 | **No** | **No** |
| **Axil (Recall fusion, 500-Q)** | **91.5%** | recall@5 | **No** | **No** |
| Memvid | 85.7% | recall@5 | No | No |
| Hindsight | 91.4% | QA accuracy | Yes | Yes (PostgreSQL) |
| Mem0 | 68.4% | QA accuracy | Yes | Yes |
| Zep | 66.0% | QA accuracy | Yes | Yes |

Among no-LLM, no-server systems measured on **retrieval recall@5**, Axil is the
strongest *structured* memory — within ~3 points of MemPalace and ahead of
Memvid. MemPalace's 96.6% is a verbatim-text + ChromaDB config (its own palace
architecture, with features enabled, scores lower — 84–89%) sitting near this
dataset's ~96% retrieval ceiling. The LLM/server systems (Hindsight, Mem0, Zep)
report **end-to-end QA accuracy**, which is not directly comparable to recall@5.
Per [Vectorize's analysis](https://vectorize.io/articles/mempalace-benchmarks):
MemPalace recall@5 96.6, Hindsight QA 94.6, Zep QA 63.8, Mem0 QA 49.0.

### Investigation notes (2026-04-20): why the simple tweaks failed

1. **Ceiling check.** Querying with the concatenated `has_answer` turn text as
   the retrieval query reaches hit_rate = 96.7% / recall = 96.3% on the 150-Q
   slice — that is the upper bound on retrieval-only improvements for this
   dataset + bge-small embedder. Recall-QTC lands close (93.5% recall at 500-Q).
2. **Cross-encoder rerank (MS-MARCO MiniLM-L-6-v2)** dropped hit_rate to 85.3%
   (CPU) / 44.0% (CUDA) — domain mismatch: the reranker rewards surface-level
   topic overlap, which is exactly *not* what picks out answer-bearing sessions
   in this benchmark. (Until 2026-10-14 the harness ranked sessions after a
   rerank by mixing cross-encoder logits with fused scores; the re-measurement
   with that fixed is in Step 4b of the
   [retrieval pipeline](retrieval-pipeline.md).)
3. **Larger embedder (BGE-base, 768d)** moved recall +0.8 pp but cost hit_rate
   0.7 pp — net neutral.
4. **Index-time chunking + adaptive weights** collapsed to 18% hit_rate: chunks
   of one session share its timestamp, so max-pooling let recency pin the top-5
   to the latest sessions regardless of content.
5. **Query-time chunk picking (Recall-QTC)** fixed the bottleneck: run recall
   normally, then for the top-20 sessions chunk the full text *at query time*,
   embed each chunk, and rescore the session using the best chunk's cosine.
   Session identity is preserved, timestamps aren't shared across competing
   candidates, and the embedder already runs on CUDA — so the fine-grained
   match surfaces without recency pollution. Result: **96.4% hit / 93.5%
   recall** at 500-Q (vs fusion's 96.2% / 91.5%).

## Axil-specific memory tests (7 benchmarks, all passing)

| Test | Score | What It Measures |
|------|-------|-----------------|
| Superseding Accuracy | **100%** | 50 facts stored, 20 superseded — only latest returned |
| Entity Disambiguation | **100%** | Correct entity type resolution across 12 cases |
| Knowledge Consolidation | **100%** | 10 fragmented facts merged into coherent profile |
| Graph Inference | **100%** | Transitive traversal (A→B→C→D) + diamond patterns |
| Cross-Memory Recall | **100%** | Results from all 4 memory types (semantic, episodic, procedural, preference) |
| Recency-Weighted Recall | **100%** | Newer facts rank higher when relevance is equal |
| Token Budget Compliance | **100%** | Context retrieval respects token limits |

## MemEfficiency (Axil's unique metric)

```
MemEfficiency = score% / avg_context_tokens × 1000

Axil (QTC):  93.5% recall@5 / 950 tok  = 98.4 efficiency
Axil:        91.5% recall@5 / 950 tok  = 96.3 efficiency
MemPalace:   96.6% recall@5 / 8000 tok = 12.1 efficiency  (8× worse)
Mem0:        68.4% QA acc   / 6000 tok = 11.4 efficiency
```

**Axil (QTC) delivers 93.5% recall@5 at a small fraction of the per-query token
cost of comparable systems** — *estimate, illustrative not head-to-head:* Axil's
~950 tok/query is measured from its compact recall output, but the competitor
token budgets (8000 / 6000) are **assumed, not measured**, and the scores mix
metrics (Axil/MemPalace = recall@5, Mem0 = QA accuracy). Treat this as a
positioning aid, not a benchmark.

## Vector search latency (100k vectors, 384 dims)

Measured on a single machine with the `vector-latency-bench` crate (1,000
queries, 50-query warmup, HNSW index pre-built), re-run 2026-04-20 after the
CUDA + ONNX batch-embedding work:

| top-k | mean | p50 | p95 | p99 | qps |
|------:|-----:|----:|----:|----:|----:|
| 1 | 624 µs | 612 µs | 733 µs | 1,141 µs | 1,603 |
| 10 | 619 µs | 608 µs | 716 µs | 1,045 µs | 1,615 |
| 100 | 644 µs | 633 µs | 751 µs | 1,054 µs | 1,553 |

**Insert throughput:** 533 vec/s (100k) / 1,479 vec/s (20k). **HNSW rebuild:**
47.7 s at 100k.

Latency is flat across top-k — HNSW traversal cost dominates; larger result
windows are effectively free.

## Head-to-head: Axil vs SQLite + sqlite-vec

Same dataset (100k × 384 dims, top-k=10), same machine, measured with
`sqlite-compare-bench` (re-run 2026-04-20):

| Metric | Axil (HNSW) | sqlite-vec (brute force) |
|--------|------------:|-------------------------:|
| Search p50 | **609 µs** | 105,460 µs |
| Search p95 | **723 µs** | 108,850 µs |
| Search p99 | **922 µs** | 111,944 µs |
| QPS | **1,615** | 9 |
| Disk usage | 275 MB | **157 MB** |
| Insert throughput | 526 vec/s | **55,432 vec/s** |

**Takeaway:** Axil's HNSW index delivers ~173× faster search at 100k and stays
flat as the corpus grows; sqlite-vec's brute-force scan is O(N) — tolerable at
10k, painful at 1M. The graph pays off in a long-lived process (the MCP or HTTP
server, the worker), which builds it once and uses it above 20k vectors. A
one-shot CLI call would rebuild it every time, so it scans exactly instead, up
to 100k vectors (~50 ms at 100k; `benchmarks/results/exact-scan-2026-09-28.json`). sqlite-vec wins on insert throughput (flat storage vs graph
construction) and disk footprint. HNSW is approximate; sqlite-vec vec0 is exact
— recall-equivalence is measured separately in LongMemEval above.

## Context economics (token savings)

For the real, equal-correctness A/B test of context-token savings (with vs
without Axil on Django and Flask), see **[Context Economics](./context-economics.md)**.

## Reproduce

> **Provenance note.** The competitor/latency harnesses
> (`vector-latency-bench`, `sqlite-compare-bench`, `longmemeval-bench`,
> `locomo`) are tracked under `benchmarks/` but kept **out of the workspace**,
> so a plain `cargo bench` only runs the in-tree Criterion suites (core /
> vector / graph / fts). Run a harness with
> `cargo run --release --manifest-path benchmarks/<name>/Cargo.toml`; the
> dataset-driven ones need their dataset downloaded first. See the
> [Evaluation Log](./eval-log.md) for the methodology and the full
> reproducibility caveat. The token-savings A/B (Context Economics) **is**
> reproducible in-tree via `scripts/context-ab-*.sh`.

```bash
cargo run --release -p vector-latency-bench   # archived harness
cargo run --release -p sqlite-compare-bench   # archived harness
scripts/longmemeval-gate.sh                   # LongMemEval recall gate (needs dataset)
```

See also: [Performance](./performance.md), [Evaluation Log](./eval-log.md),
[Context Economics](./context-economics.md).
