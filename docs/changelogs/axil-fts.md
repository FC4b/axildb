# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [3.0.0](https://github.com/FC4b/axildb/compare/axil-fts-v2.1.4...axil-fts-v3.0.0) - 2026-12-26

### Added

- every crate that needs axil-core 3 goes to 3.0.0
- *(core)* delete and replace many internal rows at once

### Fixed

- *(fts)* report a held writer lock as busy, so a write waits for it
- *(recall)* make the ranking order deterministic
- *(fts,core)* wait for tantivy merges before a branch copies the index

### Other

- Merge branch 'fix/nightly-criterion-time' into dev
- *(bench)* state the latency watch's measured run times
- *(bench)* stream the latency watch's output; keep the 1,000-document size
- *(bench)* keep the nightly latency watch inside its time limit

## [2.1.4](https://github.com/FC4b/axildb/compare/axil-fts-v2.1.3...axil-fts-v2.1.4) - 2026-09-24

### Other

- updated the following local packages: axil-core

## [2.1.3](https://github.com/FC4b/axildb/compare/axil-fts-v2.1.2...axil-fts-v2.1.3) - 2026-07-18

### Other

- updated the following local packages: axil-core

## [2.1.2](https://github.com/FC4b/axildb/compare/axil-fts-v2.1.1...axil-fts-v2.1.2) - 2026-07-14

### Other

- updated the following local packages: axil-core

## [2.1.1](https://github.com/FC4b/axildb/compare/axil-fts-v2.1.0...axil-fts-v2.1.1) - 2026-07-12

### Other

- *(release)* independent per-crate versioning

## [2.0.0](https://github.com/FC4b/axildb/compare/axil-fts-v1.2.0...axil-fts-v2.0.0) - 2026-06-30

### Fixed

- *(branch)* point-in-time-consistent branch create from live handle (Phase 26 T15)
- *(core)* FTS reverse-orphan detector must mirror the text-presence gate (Phase 26 review #2)

## [1.1.1](https://github.com/FC4b/axildb/compare/axil-fts-v1.1.0...axil-fts-v1.1.1) - 2026-06-23

### Other

- release v1.1.0

## [1.1.0](https://github.com/FC4b/axildb/compare/axil-fts-v1.0.0...axil-fts-v1.1.0) - 2026-06-23

### Other

- *(release)* centralize internal deps in [workspace.dependencies]; bump 1.0.0 → 1.1.0
