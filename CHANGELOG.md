# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/) with the usual pre-1.0 caveats.

## [Unreleased]

## [0.1.0] - not yet released

### Added

- `switch_branch` and `apply_merge_result` worktree transitions built on
  gitoxide.
- Structured failure reporting that distinguishes confirmed, pending and
  uncertain worktree changes, index replacement state and observed HEAD state.
- Collision policies: refuse by default; explicit ignored-file overwrite.
- Admission checks for unsupported repository/index shapes and changed
  attributes.

### Safety

- Index locking, stale-state revalidation, symlink containment, case-alias
  detection and HEAD-last switching.
- No Git executable dependency in the library.
- No automatic rollback, atomicity or race-free concurrency claim.

### Known limitations

- Symbolic HEAD updates do not write HEAD's reflog.
- Unix-only tests are not compiled on Windows; Windows symlink and
  executable-bit behavior remains unverified.
- Sparse/split indexes, submodules and linked worktrees are rejected.
