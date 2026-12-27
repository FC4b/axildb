# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [3.0.0](https://github.com/FC4b/axildb/compare/axil-core-v2.3.0...axil-core-v3.0.0) - 2026-12-26

### Added

- *(cli)* maintain links new memories to code and packs the graph file
- *(graph)* room for 10 million edges, and a clear error past it
- *(core)* delete and replace many internal rows at once
- *(core)* [**breaking**] keep table membership in keyed tables, migrated on open
- *(vector,core,mcp)* record which embedding model built the vector store
- *(core)* [**breaking**] mark CaptureType non-exhaustive
- *(recall)* return the piece of a long record that matched
- *(recall)* embed each recall unit under its record's header
- *(recall)* split long records into recall units per turn or fact
- *(recall)* a record's event_time says where it falls in time
- *(recall)* a time span the query names filters the candidates
- *(core)* an open guard every database open runs first
- *(core)* store an auto-captured record at the importance of its kind
- *(core)* auto-capture a commit subject that names its choice
- *(core)* auto-capture a failure the agent reports in prose
- *(core)* auto-capture a standing rule into the rules table
- *(core)* auto-capture a labeled finding as context
- *(core)* find known product, tool and dependency names on insert
- *(core)* extract underscore-prefixed table and field names
- *(core)* extract git branch names
- *(core)* extract ALL_CAPS constants and environment variables
- *(core)* extract hyphenated names that are not English compounds
- *(core)* extract file names without a directory, and directories
- *(core)* extract long flags
- *(core)* extract commands, and no entity for a whole command line
- *(core,graph)* prewarm the embedder and graph backend; expose the graph's load state
- *(core)* flag possible contradictions with a pair judge, never supersede
- *(core)* route engine warnings through a settable diagnostic sink
- *(core)* add a PairJudge seam for small-model judgements
- *(core,cli,mcp)* [**breaking**] boot schema 2, one line per item in every section
- *(core,mcp)* boot v1 rows as one-liners, budget held inside every section
- *(vector,core)* embed queries and stored text on their own sides
- *(core,cli,mcp)* add axil resolve to close recorded errors

### Fixed

- *(core,cli)* recall keeps the vectors it makes, and maintenance runs on Windows
- *(scip)* a name that several files define no longer joins them
- *(core)* restore_snapshot works on Windows, and refuses before it changes
- *(core)* a batch is one step in the log, the vectors and the graph too
- *(indexer)* index upkeep stays out of the audit log and the file count
- hooks never convert or repair a database under their time limit
- *(core)* drop a stale entity-index failure marker on downgrade
- *(cli)* convert a legacy table index in the drainer, not a hook's lookup
- *(recall)* a month or year inside a path names no span
- *(daemon)* reopen the handle when the entity gazetteer's sources change
- *(worker)* read [healing] from the database's axil.toml, not the cwd's
- *(recall)* break recall's score ties newest first
- *(daemon)* lease before moving or removing database files
- *(recall)* measure graph proximity against a fixed seed set
- *(recall)* normalize graph proximity by the candidate's degree
- *(recall)* graph proximity needs an entity the query names
- *(recall)* make the ranking order deterministic
- *(recall)* keep code-index vectors out of memory recall's candidates
- *(core)* entity extraction knows the daemon command
- *(core)* restore_snapshot refuses a database another handle holds
- *(core)* GraphState and PrewarmReport are non-exhaustive
- *(core)* auto-capture a failing test beside passing suites
- *(core)* read a failed command's output for failures only
- *(core)* no auto-captured error from a mistyped command or printed text
- *(core)* type a backticked file name as a file
- *(core)* no entity for a part of a name found at the same spot
- *(core)* stop minting entities from quoted phrases
- *(core)* keep the leading dot of a dot-directory in extracted paths
- *(core,cli)* a `..` in a relative database path walks what it names
- *(core,runtime,scip)* every library print goes through the sink; lint it
- *(core,vector)* print dev's new open and download lines through the sink
- *(core)* a relative start finds the axil.toml its absolute form finds
- *(core)* boot reads its decay config beside the database
- *(core)* a code line needs declaration syntax, not end punctuation
- *(core)* hold the branch lock for the whole create and never share staging
- *(core,cli)* heal --embed-internal reports rows it could not embed
- *(core,cli)* re-embed records re-inserted while detached; inspection opens apply no notes
- *(vector,core)* serialize vector mutations; orphan sweeps recheck under the lock
- *(core)* keep English-word symbol names on code lines
- *(indexer,core,cli)* never add code-index vectors implicitly; say why
- *(core)* publish a branch only once every file is copied
- *(core,indexer)* skip only the files Axil derives from the database path
- *(core,indexer,cli)* report internal rows without vectors; embed them only on request
- *(core)* read declaration keywords only where the text is code
- *(fts,core)* wait for tantivy merges before a branch copies the index
- *(core)* note vector deletes made while the vector store is detached
- *(core,cli)* doctor reports orphaned vectors; heal --reindex removes them
- *(boot)* show at most three open errors, so decisions fit the hook budget
- *(recall)* pick the chunk-rescoring window by relevance; a fixed candidate pool
- *(embed,recall)* cap padding per batched call; per-record chunk fallback
- *(core,cli)* fill boot rows in strict priority order
- *(core)* time the first vector search in bench apart from the loop
- *(core)* catch and repair an _entities key index an older binary left stale
- *(cli)* rank flat boot decisions and errors by decayed importance
- *(core)* split supersession into candidates (similarity) and a judge; stop overclaiming it
- *(cli,core)* CLI recall weights sum to 1 and follow --alpha as documented
- *(cli,hooks,rerank,docs)* boot shows newest sessions; no blank recall hits; rerank reads real text
- *(hooks,vector)* hooks never write in the foreground; session state outlives the turn
- *(vector,core,cli,mcp)* never let a broken vector store go silent

### Other

- *(core)* counting dead records no longer decodes the whole database
- Merge branch 'feat/insert-cost' into dev
- *(bench)* rustfmt the write-cost example
- *(core)* time the table-index migration in the write-cost example
- *(core)* example timing writes against table size
- Merge branch 'integrate/recall-core' into dev
- Merge branch 'feat/daemon-d7' into dev
- Merge branch 'review/auto-capture-regex' into dev
- Merge branch 'review/recall-core' into dev
- Merge branch 'dev' into feat/daemon-d5
- Merge branch 'feat/daemon-d4' into dev
- Revert "feat(core): auto-capture a commit subject that names its choice"
- *(cli)* daemon core: paths, wire format, state, server (not wired in yet)
- Merge branch 'feat/daemon-d3' into dev
- Merge branch 'dev' into feat/daemon-d3
- Merge branch 'fix/cli-bugs' into dev
- Merge branch 'feat/tokens-mcp-entities-dedup' into dev
- Merge branch 'fix/vector-integrity' into dev
- *(decide)* describe the U1 score as calibrated against U1 labels
- *(decide)* describe the U1 judge as a possible-contradiction signal
- *(core,indexer)* [**breaking**] major versions for new fields on public structs
- *(embed,recall)* batch embeddings under a memory budget; one call for query-time chunks
- Merge branch 'feat/phase-28-boot-budget' into step7-integration
- Merge branch 'bench/phase-28-hubness' into step7-integration
- Merge branch 'feat/phase-28-entity-index-v2' into step7-integration
- *(core)* export the recall chunk sizes
- *(core)* export the fields searchable_text reads
- *(core)* index _entities by canonical key so auto_link stops scanning
- *(open)* load the embedder and the graph on first use; skip open-time commits

## [2.3.0](https://github.com/FC4b/axildb/compare/axil-core-v2.2.0...axil-core-v2.3.0) - 2026-09-24

### Added

- *(core,ql,graph)* surface the two ABI-gated phase-27 follow-ups
- *(lifecycle)* per-table lifecycle policy + wire dead healing knobs

### Fixed

- *(core)* sort every vector/FTS candidate before paging an ordered query
- *(core,cli)* report a broken axil.toml instead of silently using defaults
- *(core,mcp)* one supersede path, fail-safe lifecycle config, history-safe compaction
- *(core)* collect every traversal endpoint before an ordered sort
- *(vector,core)* stop HNSW panics on extreme vectors, build graph lazily, purge unloadable rows
- *(core,vector,mcp,memory)* land phase 27 codex-review hardening

### Other

- *(core,vector)* delete from unopened vector spaces without loading them
- *(core,memory)* Axil::vector_count for recall's index-size check

## [2.2.0](https://github.com/FC4b/axildb/compare/axil-core-v2.1.2...axil-core-v2.2.0) - 2026-07-18

### Added

- *(graph,cli,mcp)* lineage chains with per-hop metric deltas
- *(vector,cli,mcp)* user-supplied vectors — store --vector, similar, named spaces
- *(recall)* close the recall-oracle gap — adversarial needle gate, LongMemEval CI, behavior oracle

### Fixed

- *(core,cli,mcp,clients)* second review round — Opencode + Codex findings
- *(cli,mcp,ql,core)* review fixes — quote guard, parent deltas, typed group keys

### Other

- *(cli,mcp,ql,core,vector,clients)* simplify pass over the R&D-loop features

## [2.1.2](https://github.com/FC4b/axildb/compare/axil-core-v2.1.1...axil-core-v2.1.2) - 2026-07-14

### Fixed

- *(index)* raise max_file_size_kb default to 512 and warn loudly on skips

## [2.1.1](https://github.com/FC4b/axildb/compare/axil-core-v2.1.0...axil-core-v2.1.1) - 2026-07-12

### Other

- *(release)* independent per-crate versioning

## [2.1.0](https://github.com/FC4b/axildb/compare/axil-core-v2.0.1...axil-core-v2.1.0) - 2026-07-11

### Added

- *(cli)* self-verifying import report for embeddings
- *(cli)* portable memory export/import (JSONL, dedup)

### Fixed

- *(core)* honest import merge semantics

### Other

- Merge remote-tracking branch 'origin/main' into dev

## [2.0.0](https://github.com/FC4b/axildb/compare/axil-core-v1.2.0...axil-core-v2.0.0) - 2026-06-30

### Added

- *(phase-26)* complete deferred T17/T18/T15 follow-ups
- *(encryption)* wire encryption-at-rest end-to-end via process-wide cipher (T17)
- *(core)* opt-in encryption-at-rest for record bodies (Phase 26 T17)
- *(core)* pull-based recall_delta on a durable semantic event log (Phase 26 T14)
- *(core)* durable opt-in _changelog CDC tape (Phase 26 T13)
- *(core)* single-writer / read-only-reader concurrency contract (Phase 26 T11)

### Fixed

- *(review)* address Phase 26 validation review findings
- *(cdc)* monotonic _changelog cursor (Phase 26 P2 review)
- *(branch)* point-in-time-consistent branch create from live handle (Phase 26 T15)
- *(core)* error on short embed batch; clamp boot age; fix compaction doc (Phase 26 review #8/#13/#10)
- *(core)* FTS reverse-orphan detector must mirror the text-presence gate (Phase 26 review #2)
- *(core)* reverse-orphan detector + reembed heal path (Phase 26 T2)
- *(query)* deterministic RRF tie-break + ranking-stability proptest (Phase 26 T3)

### Other

- *(semver)* mark public error enums #[non_exhaustive] at the 2.0 boundary
- *(encryption)* measure encryption-at-rest overhead + document results
- *(boot)* load decay config once per boot, not per table (Phase 26 11)
- *(branch)* document the branch-create consistency model (Phase 26 T15)
- *(core)* compute importance decay lazily at read time (Phase 26 T16)
- *(ingest)* batch vector + dep-docs ingest to cut per-chunk fsync (Phase 26 T12)
- *(vector)* incremental HNSW backend, stop full-rebuild on store-then-recall (Phase 26 T7)

## [1.1.1](https://github.com/FC4b/axildb/compare/axil-core-v1.1.0...axil-core-v1.1.1) - 2026-06-23

### Other

- release v1.1.0

## [1.1.0](https://github.com/FC4b/axildb/compare/axil-core-v1.0.0...axil-core-v1.1.0) - 2026-06-23

### Added

- *(code-intel)* Phase 23 CodeGraph gap triage — MCP instructions, boot SCIP nudge, adaptive code-context budget

### Fixed

- *(code-intel)* address /octo:review findings on Phase 23

### Other

- *(code-intel)* route code-graph hint through extension_blocks; dedup budget glue
- *(brain)* de-flake pipeline_overhead_under_5ms — best-of-N timing
