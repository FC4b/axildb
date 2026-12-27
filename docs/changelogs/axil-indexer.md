# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [3.0.0](https://github.com/FC4b/axildb/compare/axil-indexer-v2.2.2...axil-indexer-v3.0.0) - 2026-12-26

### Added

- *(scip)* [**breaking**] an ingest makes the code graph match the index
- *(rerank)* blend the cross-encoder at weight 0.3 by default
- *(recall)* a time span the query names filters the candidates
- *(indexer)* blend the cross-encoder score with the incoming score
- *(indexer,cli)* tag fallback summaries low-confidence; boot skips them
- *(bench)* a harder recall eval — LongMemEval beyond hit rate, and a dogfood eval on the CLI path

### Fixed

- *(core,cli)* recall keeps the vectors it makes, and maintenance runs on Windows
- *(scip)* a name that several files define no longer joins them
- *(indexer)* index upkeep stays out of the audit log and the file count
- *(recall)* find the right file and its nearest symbols
- *(indexer)* a file keeps its row when it is indexed again
- *(recall)* make the ranking order deterministic
- *(recall)* keep code-index vectors out of memory recall's candidates
- *(indexer)* keep the recorded root and skipped files current
- *(indexer)* drop the invented tokens_saved_vs_raw figure from analytics
- *(indexer,core,cli)* never add code-index vectors implicitly; say why
- *(core,indexer)* skip only the files Axil derives from the database path
- *(cli,indexer)* report files left out for size on every path that scans
- *(cli,indexer)* never walk an unmarked or home directory for freshness
- *(core,indexer,cli)* report internal rows without vectors; embed them only on request
- *(cli,indexer)* [**breaking**] keep the freshness scan out of the database's files
- *(ask)* route through recall; time narrows the window instead of replacing relevance
- *(cli,hooks,rerank,docs)* boot shows newest sessions; no blank recall hits; rerank reads real text

### Other

- Merge branch 'review/recall-core' into dev
- Merge branch 'fix/cli-bugs' into dev
- Merge branch 'fix/small-fixes' into dev
- *(core,indexer)* [**breaking**] major versions for new fields on public structs
- Merge branch 'feat/phase-28-boot-budget' into step7-integration
- one-shot hook latency baseline and freshness-scan timing

## [2.2.2](https://github.com/FC4b/axildb/compare/axil-indexer-v2.2.1...axil-indexer-v2.2.2) - 2026-09-24

### Other

- updated the following local packages: axil-core

## [2.2.1](https://github.com/FC4b/axildb/compare/axil-indexer-v2.2.0...axil-indexer-v2.2.1) - 2026-07-18

### Other

- updated the following local packages: axil-core

## [2.2.0](https://github.com/FC4b/axildb/compare/axil-indexer-v2.1.1...axil-indexer-v2.2.0) - 2026-07-14

### Added

- *(index)* method-level Python symbols — Class.method proxies

### Fixed

- *(index)* the index root is the ignore boundary — stop inheriting parent-repo gitignore
- *(index)* raise max_file_size_kb default to 512 and warn loudly on skips

## [2.1.1](https://github.com/FC4b/axildb/compare/axil-indexer-v2.1.0...axil-indexer-v2.1.1) - 2026-07-12

### Other

- *(release)* independent per-crate versioning

## [2.0.0](https://github.com/FC4b/axildb/compare/axil-indexer-v1.2.0...axil-indexer-v2.0.0) - 2026-06-30

### Fixed

- *(query)* deterministic RRF tie-break + ranking-stability proptest (Phase 26 T3)

## [1.1.1](https://github.com/FC4b/axildb/compare/axil-indexer-v1.1.0...axil-indexer-v1.1.1) - 2026-06-23

### Other

- release v1.1.0

## [1.1.0](https://github.com/FC4b/axildb/compare/axil-indexer-v1.0.0...axil-indexer-v1.1.0) - 2026-06-23

### Added

- *(code-intel)* Phase 23 CodeGraph gap triage — MCP instructions, boot SCIP nudge, adaptive code-context budget

### Fixed

- *(code-intel)* address /octo:review findings on Phase 23

### Other

- *(release)* centralize internal deps in [workspace.dependencies]; bump 1.0.0 → 1.1.0
- *(numbers-integrity)* correct unsourced/contradictory benchmark claims
- *(code-intel)* route code-graph hint through extension_blocks; dedup budget glue
- recall-quality CI gate, numbers-integrity policy, AGENTS.md drift guard
