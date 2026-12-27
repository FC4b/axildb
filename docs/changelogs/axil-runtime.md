# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [3.0.0](https://github.com/FC4b/axildb/compare/axil-runtime-v2.1.4...axil-runtime-v3.0.0) - 2026-12-26

### Added

- every crate that needs axil-core 3 goes to 3.0.0
- *(vector,core)* embed queries and stored text on their own sides

### Fixed

- *(core,runtime,scip)* every library print goes through the sink; lint it
- *(runtime)* a plugin registered into a database holds it weakly

## [2.1.4](https://github.com/FC4b/axildb/compare/axil-runtime-v2.1.3...axil-runtime-v2.1.4) - 2026-09-24

### Other

- updated the following local packages: axil-core

## [2.1.3](https://github.com/FC4b/axildb/compare/axil-runtime-v2.1.2...axil-runtime-v2.1.3) - 2026-07-18

### Other

- updated the following local packages: axil-core

## [2.1.2](https://github.com/FC4b/axildb/compare/axil-runtime-v2.1.1...axil-runtime-v2.1.2) - 2026-07-14

### Other

- updated the following local packages: axil-core

## [2.1.1](https://github.com/FC4b/axildb/compare/axil-runtime-v2.1.0...axil-runtime-v2.1.1) - 2026-07-12

### Other

- *(release)* independent per-crate versioning

## [2.0.0](https://github.com/FC4b/axildb/compare/axil-runtime-v1.2.0...axil-runtime-v2.0.0) - 2026-06-30

### Added

- *(cli)* axil ext new scaffold + single-source guest SDK (Phase 26 T10)

### Fixed

- *(wasm)* cross-platform atomic_write cache replace

## [1.1.1](https://github.com/FC4b/axildb/compare/axil-runtime-v1.1.0...axil-runtime-v1.1.1) - 2026-06-23

### Other

- release v1.1.0

## [1.1.0](https://github.com/FC4b/axildb/compare/axil-runtime-v1.0.0...axil-runtime-v1.1.0) - 2026-06-23

### Other

- *(release)* centralize internal deps in [workspace.dependencies]; bump 1.0.0 → 1.1.0
