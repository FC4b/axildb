# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [3.0.0](https://github.com/FC4b/axildb/compare/axil-scip-v2.1.4...axil-scip-v3.0.0) - 2026-12-26

### Added

- *(hooks)* before an edit, memories about the function being edited
- *(scip)* link the names in memories to the code they mean
- *(graph)* room for 10 million edges, and a clear error past it
- *(scip)* [**breaking**] an ingest makes the code graph match the index

### Fixed

- *(scip)* rare layouts that named the wrong function for an edit
- *(hooks,scip)* the second review of the lookups before an edit
- *(hooks,scip)* what a review found in the new lookups
- *(scip)* a name that several files define no longer joins them
- *(scip)* document-local symbols and shared names in older graphs
- *(scip)* an index that does not fit changes nothing at all
- *(indexer)* index upkeep stays out of the audit log and the file count
- *(recall)* find the right file and its nearest symbols
- *(scip)* [**breaking**] only a function, method or macro is called
- *(scip)* keep document-local symbols out of the code graph
- *(core,runtime,scip)* every library print goes through the sink; lint it

### Other

- *(scip)* how long reads take, and why the edge format stays
- *(scip)* measure what the code graph's edges point at

## [2.1.4](https://github.com/FC4b/axildb/compare/axil-scip-v2.1.3...axil-scip-v2.1.4) - 2026-09-24

### Other

- updated the following local packages: axil-core, axil-graph

## [2.1.3](https://github.com/FC4b/axildb/compare/axil-scip-v2.1.2...axil-scip-v2.1.3) - 2026-07-18

### Other

- updated the following local packages: axil-core, axil-graph

## [2.1.2](https://github.com/FC4b/axildb/compare/axil-scip-v2.1.1...axil-scip-v2.1.2) - 2026-07-14

### Other

- updated the following local packages: axil-core, axil-graph

## [2.1.1](https://github.com/FC4b/axildb/compare/axil-scip-v2.1.0...axil-scip-v2.1.1) - 2026-07-12

### Other

- *(release)* independent per-crate versioning

## [1.1.1](https://github.com/FC4b/axildb/compare/axil-scip-v1.1.0...axil-scip-v1.1.1) - 2026-06-23

### Other

- release v1.1.0

## [1.1.0](https://github.com/FC4b/axildb/compare/axil-scip-v1.0.0...axil-scip-v1.1.0) - 2026-06-23

### Other

- *(release)* centralize internal deps in [workspace.dependencies]; bump 1.0.0 → 1.1.0
