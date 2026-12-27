# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [3.0.0](https://github.com/FC4b/axildb/compare/axil-vector-v2.3.0...axil-vector-v3.0.0) - 2026-12-26

### Added

- *(core)* delete and replace many internal rows at once
- *(vector,core,mcp)* record which embedding model built the vector store
- *(bench)* re-embed a database copy under another model, same rows
- *(vector)* register granite-embedding-small-english-r2
- *(recall)* split long records into recall units per turn or fact
- *(core)* an open guard every database open runs first
- *(core)* route engine warnings through a settable diagnostic sink
- *(bench)* measure whether fallback-embedded records are hubs
- *(vector,core)* embed queries and stored text on their own sides

### Fixed

- *(core,cli)* recall keeps the vectors it makes, and maintenance runs on Windows
- *(core)* a batch is one step in the log, the vectors and the graph too
- *(vector)* pool gte-modernbert-base on [CLS], as upstream does
- *(core,vector)* print dev's new open and download lines through the sink
- *(vector)* state real model download sizes
- *(vector)* pin embedding model downloads by revision, sha256 and size
- *(vector,core)* serialize vector mutations; orphan sweeps recheck under the lock
- *(core,cli)* doctor reports orphaned vectors; heal --reindex removes them
- *(embed,recall)* cap padding per batched call; per-record chunk fallback
- *(bench)* give the hubness what-if the chunk vectors insert would build
- *(cli)* size init/install vector stores for the configured model
- *(vector)* keep every model unprompted until recall's rescoring window is fixed
- *(core)* split supersession into candidates (similarity) and a judge; stop overclaiming it
- *(hooks,vector)* hooks never write in the foreground; session state outlives the turn
- *(vector,core,cli,mcp)* never let a broken vector store go silent

### Other

- *(vector)* [**breaking**] major version for the new embedding model
- Merge branch 'integrate/recall-core' into dev
- mark granite-small experimental wherever the models are listed
- name the embedding-model key the CLI reads, and its real default
- Merge branch 'review/recall-core' into dev
- Merge branch 'dev' into feat/daemon-d3
- Merge branch 'fix/small-fixes' into dev
- *(vector)* nomic stays unprompted; its prompts still lose with the relevance window
- *(embed,recall)* batch embeddings under a memory budget; one call for query-time chunks
- Merge branch 'bench/phase-28-hubness' into step7-integration
- Merge branch 'feat/phase-28-open-cost' into step6-integration
- *(vector)* scan exactly instead of building the graph in every process
- *(open)* load the embedder and the graph on first use; skip open-time commits

## [2.3.0](https://github.com/FC4b/axildb/compare/axil-vector-v2.2.0...axil-vector-v2.3.0) - 2026-09-24

### Added

- *(core,ql,graph)* surface the two ABI-gated phase-27 follow-ups

### Fixed

- *(vector,core)* stop HNSW panics on extreme vectors, build graph lazily, purge unloadable rows
- *(core,vector,mcp,memory)* land phase 27 codex-review hardening

### Other

- *(core,vector)* delete from unopened vector spaces without loading them

## [2.2.0](https://github.com/FC4b/axildb/compare/axil-vector-v2.1.2...axil-vector-v2.2.0) - 2026-07-18

### Added

- *(vector,cli,mcp)* user-supplied vectors — store --vector, similar, named spaces

### Fixed

- *(vector,ql,ci)* keep the R&D-loop release a minor bump
- *(ci)* harden embed-smoke against HuggingFace outages

### Other

- *(cli,mcp,ql,core,vector,clients)* simplify pass over the R&D-loop features

## [2.1.2](https://github.com/FC4b/axildb/compare/axil-vector-v2.1.1...axil-vector-v2.1.2) - 2026-07-14

### Fixed

- *(vector)* attempt ORT init before diagnosing — the DLL preflight was a false-positive gate
- *(windows)* survive npm .cmd shims, ONNX DLL mismatch, and scip-python crash

## [2.1.1](https://github.com/FC4b/axildb/compare/axil-vector-v2.1.0...axil-vector-v2.1.1) - 2026-07-12

### Other

- *(release)* independent per-crate versioning

## [2.0.1](https://github.com/FC4b/axildb/compare/axil-vector-v2.0.0...axil-vector-v2.0.1) - 2026-06-30

### Fixed

- *(vector)* adaptive HNSW search ef to hold recall@10 at scale

### Other

- Merge pull request #14 from FC4b/dev

## [2.0.0](https://github.com/FC4b/axildb/compare/axil-vector-v1.2.0...axil-vector-v2.0.0) - 2026-06-30

### Fixed

- *(vector)* deterministic id tie-break in brute_force search (Phase 26 review #3)
- *(vector)* count re-add tombstones toward compaction (Phase 26 review #1)

### Other

- *(axil-vector)* de-flake incremental HNSW recall parity (Phase 26 T7 follow-up)
- *(ingest)* batch vector + dep-docs ingest to cut per-chunk fsync (Phase 26 T12)
- *(vector)* incremental HNSW backend, stop full-rebuild on store-then-recall (Phase 26 T7)
- *(axil-vector)* brute-force recall oracle for HNSW/int8/binary (Phase 26 T4)

## [1.1.1](https://github.com/FC4b/axildb/compare/axil-vector-v1.1.0...axil-vector-v1.1.1) - 2026-06-23

### Other

- release v1.1.0

## [1.1.0](https://github.com/FC4b/axildb/compare/axil-vector-v1.0.0...axil-vector-v1.1.0) - 2026-06-23

### Other

- *(release)* centralize internal deps in [workspace.dependencies]; bump 1.0.0 → 1.1.0
