# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0](https://github.com/FC4b/axildb/releases/tag/axil-decide-v0.1.0) - 2026-12-26

### Added

- *(cli)* axil contradictions, and an opt-in decide feature that runs the judge
- *(core)* flag possible contradictions with a pair judge, never supersede
- *(decide)* ONNX pair-classifier runtime for the U1 judge

### Fixed

- *(decide)* the contradiction judge only runs where it was measured
- *(decide)* a failed download still succeeds if another installed the file
- *(decide)* require the measured runtime version; bound every parity logit
- *(decide)* fit checks follow the loaded runtime and the single-pair setting
- *(decide)* make download the verify-and-repair step before a load
- *(decide)* refuse a calibration fitted on different files or settings
- *(decide)* race-free model installs, hash and calibration checks on load

### Other

- *(decide)* measure where the U1 judge can run
- *(decide)* the review edge is intended use, not something that exists
- *(decide)* describe the U1 score as calibrated against U1 labels
- *(typed-decisions)* record what U1 was fitted with; label report splits
- *(decide)* describe the U1 judge as a possible-contradiction signal
- *(typed-decisions)* commit the U1 batch and session-setting checks
- *(typed-decisions)* calibrate the U1 NLI judge for the review edge
