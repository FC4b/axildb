# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [3.0.0](https://github.com/FC4b/axildb/compare/axil-checkpoint-v2.1.4...axil-checkpoint-v3.0.0) - 2026-12-26

### Added

- every crate that needs axil-core 3 goes to 3.0.0
- *(mcp)* serve a core tool profile by default; --tools full for the rest

### Fixed

- *(checkpoint)* name the files a hook recorded when none is stored
- *(checkpoint)* always replay the latest checkpoint, with its age
- *(checkpoint)* keep a checkpoint when its own session closes

## [2.1.4](https://github.com/FC4b/axildb/compare/axil-checkpoint-v2.1.3...axil-checkpoint-v2.1.4) - 2026-09-24

### Other

- updated the following local packages: axil-core

## [2.1.3](https://github.com/FC4b/axildb/compare/axil-checkpoint-v2.1.2...axil-checkpoint-v2.1.3) - 2026-07-18

### Other

- updated the following local packages: axil-core

## [2.1.2](https://github.com/FC4b/axildb/compare/axil-checkpoint-v2.1.1...axil-checkpoint-v2.1.2) - 2026-07-14

### Other

- updated the following local packages: axil-core

## [2.1.1](https://github.com/FC4b/axildb/compare/axil-checkpoint-v2.1.0...axil-checkpoint-v2.1.1) - 2026-07-12

### Other

- *(release)* independent per-crate versioning

## [2.1.0](https://github.com/FC4b/axildb/compare/axil-checkpoint-v2.0.1...axil-checkpoint-v2.1.0) - 2026-07-11

### Added

- *(checkpoint)* bound snapshot retention on the write path

## [1.1.1](https://github.com/FC4b/axildb/compare/axil-checkpoint-v1.1.0...axil-checkpoint-v1.1.1) - 2026-06-23

### Other

- release v1.1.0

## [1.1.0](https://github.com/FC4b/axildb/compare/axil-checkpoint-v1.0.0...axil-checkpoint-v1.1.0) - 2026-06-23

### Other

- *(release)* centralize internal deps in [workspace.dependencies]; bump 1.0.0 → 1.1.0
