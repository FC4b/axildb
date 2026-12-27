# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [3.0.0](https://github.com/FC4b/axildb/compare/axil-graph-v2.1.4...axil-graph-v3.0.0) - 2026-12-26

### Added

- every crate that needs axil-core 3 goes to 3.0.0
- *(graph)* room for 10 million edges, and a clear error past it
- *(core)* delete and replace many internal rows at once
- *(core,graph)* prewarm the embedder and graph backend; expose the graph's load state
- *(core)* route engine warnings through a settable diagnostic sink
- *(graph)* compact the graph file in `axil compact` when most of it is free

### Fixed

- *(core)* a batch is one step in the log, the vectors and the graph too
- *(graph)* check adjacency once per open, catch up cheaply, skip empty commits

### Other

- *(graph)* say that a hook's first graph read may write
- *(graph)* on-disk adjacency so per-node ops skip the full edge load
- *(open)* load the embedder and the graph on first use; skip open-time commits

## [2.1.4](https://github.com/FC4b/axildb/compare/axil-graph-v2.1.3...axil-graph-v2.1.4) - 2026-09-24

### Fixed

- *(core,vector,mcp,memory)* land phase 27 codex-review hardening

## [2.1.3](https://github.com/FC4b/axildb/compare/axil-graph-v2.1.2...axil-graph-v2.1.3) - 2026-07-18

### Other

- updated the following local packages: axil-core

## [2.1.2](https://github.com/FC4b/axildb/compare/axil-graph-v2.1.1...axil-graph-v2.1.2) - 2026-07-14

### Other

- updated the following local packages: axil-core

## [2.1.1](https://github.com/FC4b/axildb/compare/axil-graph-v2.1.0...axil-graph-v2.1.1) - 2026-07-12

### Other

- *(release)* independent per-crate versioning

## [1.1.1](https://github.com/FC4b/axildb/compare/axil-graph-v1.1.0...axil-graph-v1.1.1) - 2026-06-23

### Other

- release v1.1.0

## [1.1.0](https://github.com/FC4b/axildb/compare/axil-graph-v1.0.0...axil-graph-v1.1.0) - 2026-06-23

### Other

- *(release)* centralize internal deps in [workspace.dependencies]; bump 1.0.0 → 1.1.0
