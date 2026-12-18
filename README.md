# gixwright

Safe, high-level Git **worktree transitions** built on public
[gitoxide](https://github.com/GitoxideLabs/gitoxide) APIs.

Status: pre-1.0, not yet published to crates.io. The API is provisional.

Qualified environments (CI, GitHub Actions):

- macOS 15, arm64, case-insensitive APFS.
- Ubuntu 24.04, x86_64, case-sensitive filesystem.
- Windows 2025, x86_64, case-insensitive filesystem, with the exclusions below.

## Scope

The public API has exactly two operations:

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
  `git checkout --no-overwrite-ignore`. Untracked files are never overwritten.
- Unrelated untracked and ignored content is preserved.
- `HEAD` is updated only after the worktree and index were applied. No
  automatic rollback is attempted; failure after mutation begins is reported
  as `TransitionError::Partial`. No atomic multi-file transaction is promised.
- The index is locked, observed state is revalidated, and concurrent external
  mutation is detected where observable. The library does not make concurrent
  mutation race-free.
- Attribute files are read from the unchanged worktree; attribute changes
  between base and target indexes are refused rather than applied with the
  wrong filter context.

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
- `uncertain`: paths attempted but not confirmable (for example a batch
  checkout that failed mid-way);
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

## Examples

```rust
use gixwright::{switch_branch, TransitionOptions};

let repo = gix::open("/path/to/repo")?;
let target: gix::refs::FullName = "refs/heads/topic".try_into()?;
let outcome = switch_branch(&repo, &target, &TransitionOptions::default())?;
```

```rust
use gixwright::{apply_merge_result, TransitionOptions};

let repo = gix::open("/path/to/repo")?;
// Compute the merge with gitoxide in your own code.
let merged_index = my_merge_helper(&repo)?;
let outcome = apply_merge_result(&repo, merged_index, &TransitionOptions::default())?;
```

See the rustdoc (`cargo doc --open`) for the complete contract, error and
outcome types.

## Dependencies and toolchain

- Rust 1.95 or newer.
- `gix` 0.91.0 from crates.io, resolved exactly by the committed
  `Cargo.lock`. Companion crates are resolved transitively by Cargo and
  recorded in the lockfile.
- A Git executable is required only for tests (fixtures and independent
  oracle). The library itself never invokes Git.

## Build and test

```sh
cargo build --locked
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo fmt --check
cargo doc --no-deps --locked
cargo package --locked
```

Tests use `git` from `PATH` by default. To use a specific reference Git:

```sh
GIXWRIGHT_TEST_GIT=/path/to/git cargo test
```

The test suite is self-contained: it creates disposable repositories in the
system temporary directory and requires no private repositories.

## Platform notes

- macOS and Linux run the full suite.
- Windows runs the platform-independent suite. Unix-only tests (symlink
  creation/escape, chmod-based removal and index-commit failures) are not
  compiled on Windows and are not counted as passing there. Windows symlink
  privileges and executable-bit behavior remain unverified. A Windows-specific
  backslash-traversal fixture is included and runs on Windows.
- Case-insensitive collision handling is exercised on macOS and Windows.

## Known limitations

- Symbolic `HEAD` updates do not append to HEAD's reflog: gix-ref deliberately
  does not log symbolic reference updates, unlike the Git CLI. Branch refs and
  their reflogs are untouched.
- No automatic rollback, atomicity or race-free concurrency guarantee.
- Sparse/split indexes, submodules and linked worktrees are unsupported and
  rejected.

## License

MIT OR Apache-2.0, matching gitoxide. See `LICENSE-MIT` and `LICENSE-APACHE`.
