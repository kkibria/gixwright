# gixwright

Safe, high-level Git **worktree transitions** built on public
[gitoxide](https://github.com/GitoxideLabs/gitoxide) APIs.

Status: M4 research implementation. Not published. The API is provisional and
pre-1.0. Only macOS arm64 has been verified; Linux and Windows are design
targets, not supported platforms yet.

## Scope

The initial public API has exactly two operations:

- `switch_branch`: move the worktree, index and finally `HEAD` to another
  local branch.
- `apply_merge_result`: apply an already-computed target index (for example
  the index of a merge result) to the worktree and index while leaving `HEAD`
  unchanged.

Merge computation is deliberately outside this library: compute a merge with
gitoxide and pass its resulting index to `apply_merge_result`.

Non-goals: a Git CLI clone, an application workflow engine, a generic backend
abstraction, a plugin system, a new object database, staging/status/identity
convenience APIs, or a replacement for gitoxide.

## Safety contract

This library is intentionally more conservative than the Git CLI:

- Any staged or unstaged tracked change refuses the transition, even on
  unaffected paths.
- Collisions with untracked or ignored files are refused by default.
- `CollisionPolicy::OverwriteIgnored` opts into overwriting ignored files only,
  matching Git's default `checkout` behavior for that narrow case.
  `CollisionPolicy::Refuse` corresponds to
  `git checkout --no-overwrite-ignore`.
- Unrelated untracked and ignored content is preserved.
- The transition refuses unmerged target indexes, bare repositories, linked
  worktrees, submodule worktrees, sparse or split indexes, an unmerged base
  index and submodule entries.
- Attribute changes between base and target indexes are refused until a
  target-index-driven filter stack is implemented.
- `HEAD` is updated only after the worktree and index were applied. No
  automatic rollback is attempted; failure after mutation begins is reported
  as `TransitionError::Partial`.
- Attribute files are read from the unchanged worktree; attribute changes
  between base and target indexes are refused rather than applied with the
  wrong filter context.
- Switching branches updates the symbolic `HEAD` but does not append to HEAD's
  reflog: gix-ref deliberately does not log symbolic reference updates. The
  Git CLI does write that reflog entry. Branch refs and their reflogs are not
  touched.

## Interpreting errors

| Error | Meaning |
|---|---|
| `Refused` | Pre-mutation rejection: dirty tracked state, untracked/ignored collision, case alias, symlink escape, conflicted target index, missing/non-local branch, detached/unborn HEAD, unsafe path. |
| `Unsupported` | Repository or index shape outside the supported contract (bare, linked worktree, submodule, sparse/split index, unmerged base, submodule entry, changed attributes). |
| `Stale` | HEAD, target branch, index or a planned worktree path changed between planning and the locked revalidation. |
| `Locked` | Another process owns the index lock. The foreign lock is preserved. |
| `Io` | Filesystem error before mutation. |
| `Partial` | Mutation began but did not complete. See the fields below. |
| `Gix` | A gitoxide operation failed before mutation. |

`PartialOutcome` separates:

- `applied`: mutations confirmed to have completed;
- `pending`: paths never attempted;
- `uncertain`: paths attempted but not confirmable (for example a batch checkout
  that failed mid-way);
- `index`: `Unchanged`, `Replaced` or `Unknown`;
- `head`: `Unchanged`, `Switched` or `Unknown`, from observation where possible;
- `detail`: stage and underlying diagnostics.

## Caller responsibilities

- Serialize access: the library detects observable drift and uses the index
  lock, but does not make concurrent mutation race-free.
- Resolve any reported partial state; the library never repairs or rolls back.
- Provide an explicit identity if the environment has none; the library does
  not synthesize one.
- Choose an overwrite policy deliberately; the safe default is stricter than
  the Git CLI.

## Supported repository shapes

Supported: a non-bare main worktree with a non-sparse, non-split index and no
unmerged base entries.

Rejected with typed errors: bare repositories, linked worktrees, submodule
worktrees, sparse indexes, split indexes, unmerged base indexes, submodule
entries and changed `.gitattributes`.

## API sketch

```rust
use gixwright::{switch_branch, apply_merge_result, TransitionOptions};

let repo = gix::open("/path/to/repo")?;
let target: gix::refs::FullName = "refs/heads/topic".try_into()?;
let outcome = switch_branch(&repo, &target, &TransitionOptions::default())?;
```

See the rustdoc (`cargo doc --open`) for the complete contract, error and
outcome types.

## Dependencies

`gix` is the released crates.io version `0.91.0`, resolved exactly by the
committed `Cargo.lock`. The M0-M5 research used gitoxide Git revision
`bd8a4b3fd87366a568a13618bbfe0459b5259428`; M6 qualified the released crate
for the APIs this library uses. Companion crates are resolved transitively by
Cargo and recorded in the lockfile.

## Build and test

Requires Rust 1.95 or newer and a Git executable for test fixtures/oracles.
The library itself never invokes Git.

```sh
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo doc --no-deps
```

Tests use `git` from `PATH` by default. To use a specific reference Git:

```sh
GIXWRIGHT_TEST_GIT=/path/to/git cargo test
```

The test suite is self-contained: it creates disposable repositories in the
system temporary directory and requires no private repositories.

## Platform notes

- macOS arm64: verified (case-insensitive APFS collisions are detected or
  refused; executable bits and symlinks are tested).
- Linux: design-only.
- Windows: design-only (executable bits, symlink privileges, reserved names,
  path length and replacement semantics are unverified).

## License

MIT OR Apache-2.0, matching gitoxide. See `LICENSE-MIT` and `LICENSE-APACHE`.
