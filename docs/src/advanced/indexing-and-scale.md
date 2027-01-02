# Indexing & Scale

This page covers how Axil keeps its indexes fresh when code changes,
what the measured times look like, where the comfortable scaling ceiling
sits, and how to push past it on large codebases (100k LOC → 1M+ LOC).

Numbers here come from the Phase 13b A/B benchmarks and Phase 8b performance
work, not extrapolation. Where a number is extrapolated, it is labelled.

## Three indexes, three cadences

Axil maintains three independent indexes over your project. Each has its
own drift-detection and refresh strategy:

| Index | Trigger | Granularity | Background? |
|-------|---------|-------------|-------------|
| Source code (`_idx_code_proxies`, FTS, vectors) | `axil index` | Per-file size and time, then content hash | Manual |
| SCIP code-graph (`_entities`, edges) | `axil scip refresh --if-stale` | `.scip` file mtime/size | Yes (via brain hook) |
| Dep docs (`_dep_docs`) | `axil deps refresh --if-stale` | Per-dep manifest hash | Yes (via brain hook) |

### Source-code index

`axil index` runs **incremental by default**. The pipeline:

1. Walk the project respecting `.gitignore` and `.axilignore`, without
   installed packages, build output and minified files
   ([what is left out](#what-is-left-out))
2. For each file: compare size and time of change against those stored in
   `_idx_files`. One that has both isn't even opened, unless the run that stored them
   began within two seconds of the change. Another one is read and hashed,
   and compared against the stored `content_hash`. Unchanged files do
   **zero** downstream work — no parse, no embed, no FTS update
   ([src/indexer/indexer.rs](../../../src/indexer/indexer.rs)).
   `axil index --full` reads every file
3. For each changed file: re-parse, then run the proxy pipeline through
   `ProxyDedupCache` — a symbol whose `proxy_text` AND nav metadata are
   identical to the stored version skips the (expensive) ONNX embed +
   FTS index calls. After a pure line shift only the row is written again
   ([src/indexer/indexer.rs](../../../src/indexer/indexer.rs)). Rows and edges
   are written many at once
4. Detect deleted files; prune their proxies + reverse refs
5. Store the words of every place, one row per file (`_idx_words`), for
   [search by words](../cli/code-search.md#asking-a-question). Of a file that didn't
   change they stay as they are
6. Make the vectors of what is new, after everything else is stored

The vectors take nearly all of the time of a first index
([measured](#the-first-index-of-a-project)), and only search by meaning needs them.
So they come last, and the database is free while the model runs:

- The code hints beside a prompt and `axil code-search` work as soon as the rest is
  stored. Until the last vector is there, `code-search` goes by words alone
- About every ten seconds the vectors made so far are stored. A run that is stopped
  loses only what it made since. The next `axil index` goes on with the rest, and so
  does the brain hook, once per session
- `axil index` ends when all vectors are made. With
  `axil install --bootstrap` they follow in the background. The log is
  `.axil/index-vectors.log`
- `axil index-stats` shows how many are still to come (`vectors_waiting`)

Force a full rebuild with `axil index --full`. Use this after schema
changes, embedding model swaps, or if the hash table itself gets out of
sync.

#### What is left out

- What `.gitignore` or `.axilignore` name, also in a folder that isn't a git
  repository. Only the files at or below the project's folder count, not those of
  a repository around it
- Hidden files and folders
- `node_modules`, `bower_components`, `site-packages` and `__pycache__`, at any
  depth
- Folders that a tool filled, when there is a sign of it. Without the sign the
  folder is taken as your own code:

  | Folder | Sign |
  |---|---|
  | `target` | a `CACHEDIR.TAG` in it (Cargo), or a `pom.xml` beside it |
  | `dist` | the `package.json` beside it names it as what the package delivers (`main`, `exports`, `files` …) |
  | `build` | a `CMakeCache.txt` in it, or a `build.gradle` or `build.gradle.kts` beside it |
  | `vendor` | a `modules.txt` (Go) or `autoload.php` (PHP) in it |
  | `venv`, `env`, `virtualenv` | a `pyvenv.cfg` in it |
  | `coverage` | an `lcov-report` or `lcov.info` in it |

- Minified code: `*.min.js`, `*.min.mjs`, `*.min.cjs`

After an update from a version that indexed such files, the next `axil index`
removes them.

**There is no file-watcher yet** for source code — you have to invoke
`axil index` (a pre-commit hook or editor save hook is the usual pattern).
The other two indexes have background refresh; source code doesn't.

### SCIP code-graph

`axil scip refresh --if-stale --in-background --quiet` runs from the
brain hook when a session starts. Mechanics:

- Lockfile at `.axil/scip-refresh.lock` so concurrent agents don't
  collide. The run holds a lock of the operating system on it, which goes with the
  process: a build keeps it however long it takes. One that was killed is in the
  way for five minutes from its start at most
- An indexer can take gigabytes of memory, so projects take turns: a build in the
  background waits while another project of the same user is being indexed (the lock
  is `~/.axil/indexer.lock`), and it runs at low priority. One by hand doesn't wait
- An indexer writes to `.axil/scip-unfinished/`. The index gets its name only when
  it is complete and in the graph, so a run that is cut off leaves nothing that
  passes for a fresh index
- An indexer gets one hour. After a failure the next sessions leave that project
  alone for a day, and after a timeout for `--max-age-days` if that is longer.
  `axil scip status`
  shows the error, and `axil scip refresh` by hand tries at once and has no limit
- Child runs under `nohup` so it survives the parent shell exiting
- Size+mtime stabilization gate prevents ingesting a half-written
  `.scip` file
- `--max-age-days N` controls staleness threshold (default 14 days)
- Auto-detects language from repo markers (Cargo.toml, package.json,
  pyproject.toml, go.mod, pom.xml) and runs the right indexer
  (`scip-rust`, `scip-typescript`, `scip-python`, `scip-go`,
  `scip-java`)

Net effect: SCIP refresh is opportunistic and never blocks the agent.
First tool call kicks it off; results are available by the second or
third call.

### Dep-doc index

The PostToolUse brain hook queues `axil deps refresh --if-stale` (run by
its detached drainer) whenever the agent edits a manifest or lockfile (Cargo.toml,
package.json, pyproject.toml, go.mod, pom.xml, plus their lockfiles).

Drift is gated on a content-hash of the manifest stored in
`_dep_manifests`. Only deps whose pinned version actually changed
re-ingest. A version bump archives the old version's chunks
(`archived: true`) rather than deleting — preserving migration history.

## Measured times

### The first index of a project

On a Windows 11 PC with 8 threads for the model, one project at a time, on a fresh
copy of its files (2 January 2027):

| Project | Files | Before: code found after | Now: code found by its words after | Now: all vectors made after |
|---------|------:|------:|------:|------:|
| flask | 26 | 8 to 9 s | 0.5 to 1 s | 6 to 9 s |
| Django | 987 | 90 to 93 s | 9 to 10 s | 69 to 72 s |
| sympy 1.2 | 723 | 176 s | 7 to 10 s | 176 s |

"Before" is version 4.11.0 or 4.12.0, which made the vectors during the run: until it
ended, nothing was found. Lookups during the run make it longer: with one every quarter
of a second, Django took 94 to 116 s and sympy 176 to 231 s in all. Each of those lookups
found code, half of them within 0.1 s (flask) to 0.9 s (sympy), the slowest after 1.8 s.

With the vector engine off (`[engines] disabled = ["vec"]`), version 4.11.0 took 0.4 s,
2.7 s and 3.0 s for them, so the model was 95 to 98 % of the time.

### Very large projects

Home Assistant and VS Code on the same PC, with the vector engine off. Version 4.13.0 and
the one after it took turns (2 January 2027):

| | Home Assistant: 4.13.0 | now | VS Code: 4.13.0 | now |
|---|--:|--:|--:|--:|
| First index, on a fresh copy of the files | 156 s | 35 s | 93 s | 34 s |
| First index, files in memory | 16 s | 14 s | 14 s | 15 s |
| Run after one file changed | 13 to 18 s | 4 to 6 s | 8 s | 3 s |
| Run without a change | 3 to 5 s | 0.5 to 0.6 s | 2 s | 0.3 s |
| `axil boot`, at each session start | 2.0 s | 0.6 to 0.9 s | 1.4 s | 0.3 to 0.4 s |
| [Code at a prompt](../cli/code-search.md#code-hints-at-a-prompt) | none | after 0.7 to 0.8 s | none | after 0.4 s |

Home Assistant has 26,635 files with 4.9 million lines, which make 179,611 entries in the
index. VS Code has 12,021 files, 3.3 million lines and 182,926 entries. A first index was
measured once per version, the rest two to four times.

Most of a first index is waiting for the files: Windows needs some milliseconds to open one
that isn't in memory. Several threads do that now. Version 4.13.0 also read all files again on
every later run, which took 173 s and 110 s when they weren't in memory.

The databases are 1.3 and 1.7 GB in size. How long the vectors take in projects like these
isn't measured.

### Older measurements

A/B-measured on real hardware (Phase 13b.10 + 13b.12 benchmarks):

| Workload | Time | Notes |
|----------|-----:|-------|
| Full index, Axil dogfood (233 files, 895 symbols, **no embedder**) | **25 s** | 13b.12 |
| Full index, synthetic (1000 files, 10k symbols, no embedder) | **127 s** | 13b.10 |
| Incremental index, synthetic corpus, **no changes** | **507 ms** | 13b.10 |
| Full index, synthetic (~11k proxies, **WITH embedder**, CPU ONNX) | **~20 min** | 13b.12 |
| Single memory `store` (auto-sync proxies + refs) | **67 ms** | 13b.10 |
| `db.recall` p95, 11k proxies, FTS+vector+graph+ts active | **1 ms** | 13b.12, in-process |
| `db.recall` p95, 3.4k proxies + graph walk | **17 ms** | 13b.12 |
| CLI invocation overhead | **+50 ms** | per invocation |

The headline trade-off: **ONNX embedding dominates indexing cost**. The
same 11k-proxy corpus is **25 s without an embedder vs ~20 min with**.

The honest follow-up: for *code* recall specifically, the embedder
didn't add much quality on the Axil dogfood — FTS + SCIP graph alone
gave 20% top-1 hit-rate vs 0% baseline (Phase 13b.12). That's why the
project itself runs without an embedder configured for code.

## The comfortable scaling ceiling

Without vectors for the code, [180,000 entries and millions of
lines](#very-large-projects) are fine. With them, going by the older measurements, the
comfortable zone is **~50k proxies / ~500k LOC**:

- Incremental stays sub-second on no-change runs
- Full rebuild under 2 min without embedder, ~30 min with
- Query p95 stays in single-digit ms

Past that, ONNX embedding wall-clock grows super-linearly on CPU. HNSW
*search* stays log-time, but HNSW *build* slows past ~100k vectors.

## Handling 1M LOC

The table assumes ~150k-300k proxies, for dense code. The two [very large
projects](#very-large-projects) have 36k and 56k for a million lines, with their JSON and
documentation counted. Linear extrapolation from the 11k-proxy numbers:

| Path | Estimate (extrapolated) |
|------|------------------------:|
| Full index, CPU embedder, no quantization | ~8-10 hours |
| Full index, int8 + batch embed + write buffer | ~1-2 hours |
| Full index, GPU embedder | tens of minutes |
| Incremental, ~5% files changed | ~30-60 s |
| Query p95 (HNSW log-scale) | ~5-10 ms |

These are not measured — the largest corpus measured with an embedder has 11k
proxies. Use as planning ballpark, not promise. Without an embedder the first index of two
projects with 3.3 and 4.9 million lines took [about 35 s](#very-large-projects).

### Playbook for large codebases

**1. Skip the embedder for code.** Configure your code DB with
`with_fts()` and `with_graph()` but no `with_vector()`. You lose
semantic-paraphrase matching ("auth bug" → "login failure") but you
keep:

- Symbol-exact lookup (FTS code tokenizer preserves identifiers)
- Structural queries via proxies (file/symbol/section)
- SCIP graph traversal (calls/refs/impls)
- All the multi-signal scoring except the vector signal

This is what Axil itself does. It's the single biggest scale win.

**2. If you do want embeddings, use int8.** `bge-small-en-v1.5-int8` is
~3× faster than fp32 with minimal quality loss (Phase 8b.5). Set in
`axil.toml`:

```toml
[database]
embedding_model = "bge-small-en-v1.5-int8"
```

**3. Enable deferred indexing.** `WriteBuffer` batches up to 1000
records / 10MB before flushing to Engines — 3-5× faster bulk ingestion
(Phase 8b.11). `insert_batch()` uses it by default; single inserts
still index immediately to preserve interactive responsiveness.

**4. Batch embedding.** Multiple texts per ONNX inference call (Phase
8b.3) cuts per-call overhead substantially. Use the batch insert path
for bulk loads.

**5. An `.axilignore` for code of others.** Large repositories often hold
generated code and copies of other projects. Installed packages and build
output are [left out already](#what-is-left-out); name the rest. Same syntax as
`.gitignore`:

```
# .axilignore
third_party/
**/generated/
**/*.pb.go
fixtures/
```

The walker already respects `.gitignore` automatically, so `.axilignore`
is for things you want to commit but skip indexing.

**6. Vector store size.** Every process that opens the database loads all
vectors into memory and builds the search graph on first search; memory-mapped
vectors are not wired in yet. Keep the vector store to what recall needs.

**7. Run SCIP refresh in the background.** Already the default via the
brain hook. Don't make the agent wait for fresh SCIP.

**8. Don't run gte-modernbert on CPU.** 8192-context attention is O(n²);
Phase 15 measured **12+ hours for 50 questions** on CPU. Either run on
GPU or stick with BGE-small.

**9. Periodic `axil heal` / `axil compact`.** redb fragments over many
writes. The auto-compact threshold defaults to 1000 deletes; raise or
lower in `axil.toml`:

```toml
[healing]
auto_compact_threshold = 1000
```

**10. Memory branching.** Phase 5d added branch primitives. For a
monorepo where cross-workspace recall isn't useful, give each workspace
its own `.axil` file rather than fighting one giant index.

## Gotchas to know

- **HNSW build time** grows super-linearly past ~100k vectors. *Search*
  stays log-time; *adds* are fine; full *rebuild* is what hurts.
  Mitigation: incremental adds, not rebuilds. Schema/model changes
  force a rebuild — plan for the wall-clock.
- **Size of the database** without vectors: 1.3 and 1.7 GB for the two [very large
  projects](#very-large-projects). Snapshots and backups get proportionally slower.
- **No source-code file-watcher yet.** SCIP and dep-docs have hooks;
  the source indexer doesn't. Wire `axil index` to a pre-commit hook
  or editor save action.
- **`axil index --full` clears the index tables before re-parsing.**
  Nothing else can read the database until the code is stored again, which takes
  seconds. While the vectors are made, it can.
- **The 20-min/11k-proxy embedder number is on Mac CPU.** A GPU or a
  smaller model collapses it. We just haven't measured those points.

## What's documented vs. measured vs. extrapolated

Honesty matters here.

- **Measured**: everything in the "Measured times" table, plus all
  three-index mechanics. Source: Phase 13b.10 + 13b.12 + Phase 8b
  benchmark sessions.
- **Documented but not benchmarked end-to-end**: 1M LOC numbers, GPU
  embedding times, int8 + batch + write-buffer combined wall-clock.
  These come from linear extrapolation and the per-feature gain claims
  in Phase 8b.
- **Known gap**: no measurement with an embedder past 11k proxies. If you push Axil to
  100k+ proxies with one, please share numbers — they should land in the
  [Evaluation Log](./eval-log.md).

## See also

- [Retrieval Pipeline](./retrieval-pipeline.md) — how the indexes are queried
- [Performance](./performance.md) — Phase 8b optimizations in detail
- [Evaluation Log](./eval-log.md) — version-over-version benchmark history
- [Storage Model](../concepts/storage.md) — the `.axil` file and companion-file layout
- [Engines (Storage Plugins)](../concepts/plugins.md) — which engines to enable/disable for code-only workloads
