# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [3.0.0](https://github.com/FC4b/axildb/compare/axil-cache-v2.1.4...axil-cache-v3.0.0) - 2026-12-26

### Added

- every crate that needs axil-core 3 goes to 3.0.0
- *(vector,core,mcp)* record which embedding model built the vector store
- *(vector,core)* embed queries and stored text on their own sides

## [2.1.4](https://github.com/FC4b/axildb/compare/axil-cache-v2.1.3...axil-cache-v2.1.4) - 2026-09-24

### Fixed

- *(cache)* evict expired then least-recently-used, never the new entry
- *(core,vector,mcp,memory)* land phase 27 codex-review hardening

## [2.1.3](https://github.com/FC4b/axildb/compare/axil-cache-v2.1.2...axil-cache-v2.1.3) - 2026-07-18

### Other

- updated the following local packages: axil-core

## [2.1.2](https://github.com/FC4b/axildb/compare/axil-cache-v2.1.1...axil-cache-v2.1.2) - 2026-07-14

### Other

- updated the following local packages: axil-core

## [2.1.1](https://github.com/FC4b/axildb/compare/axil-cache-v2.1.0...axil-cache-v2.1.1) - 2026-07-12

### Other

- *(release)* independent per-crate versioning

## [2.1.0](https://github.com/FC4b/axildb/compare/axil-cache-v2.0.1...axil-cache-v2.1.0) - 2026-07-11

### Fixed

- *(cache)* keep TTL overflow handling semver-additive
- *(cache)* overflow-safe TTL, index-root code-ref resolution, MCP parity

### Added

- Semantic answer cache Extension: `cache put` / `cache get` / `cache stats` /
  `cache clear`, plus `cache_put` / `cache_get` MCP tools. Caches
  question → answer pairs and returns a stored answer when a semantically
  similar question recurs. Code-aware invalidation drops an entry on read
  when a referenced code proxy or file has changed; TTL expiry is honored the
  same way.
