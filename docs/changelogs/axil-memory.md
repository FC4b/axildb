# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [3.0.0](https://github.com/FC4b/axildb/compare/axil-memory-v2.2.0...axil-memory-v3.0.0) - 2026-12-26

### Added

- every crate that needs axil-core 3 goes to 3.0.0
- *(vector,core,mcp)* record which embedding model built the vector store
- *(vector,core)* embed queries and stored text on their own sides

## [2.2.0](https://github.com/FC4b/axildb/compare/axil-memory-v2.1.3...axil-memory-v2.2.0) - 2026-09-24

### Added

- *(lifecycle)* per-table lifecycle policy + wire dead healing knobs

### Fixed

- *(memory)* keep writes, superseding and links inside an agent's scope
- *(core,vector,mcp,memory)* land phase 27 codex-review hardening

### Other

- *(core,memory)* Axil::vector_count for recall's index-size check
- *(memory)* supersede through core's shared mark_superseded path

## [2.1.3](https://github.com/FC4b/axildb/compare/axil-memory-v2.1.2...axil-memory-v2.1.3) - 2026-07-18

### Other

- updated the following local packages: axil-core

## [2.1.2](https://github.com/FC4b/axildb/compare/axil-memory-v2.1.1...axil-memory-v2.1.2) - 2026-07-14

### Other

- updated the following local packages: axil-core

## [2.1.1](https://github.com/FC4b/axildb/compare/axil-memory-v2.1.0...axil-memory-v2.1.1) - 2026-07-12

### Other

- *(release)* independent per-crate versioning

## [1.1.1](https://github.com/FC4b/axildb/compare/axil-memory-v1.1.0...axil-memory-v1.1.1) - 2026-06-23

### Other

- release v1.1.0

## [1.1.0](https://github.com/FC4b/axildb/compare/axil-memory-v1.0.0...axil-memory-v1.1.0) - 2026-06-23

### Other

- *(release)* centralize internal deps in [workspace.dependencies]; bump 1.0.0 → 1.1.0
