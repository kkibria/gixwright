# Contributing

Thanks for your interest. This project is pre-1.0 and its public API is
provisional.

## Before you start

- For a bug, open an issue with a minimal reproduction (Git repository shape,
  command or API call, expected and actual state).
- For a security issue, follow [`SECURITY.md`](SECURITY.md) instead of opening
  a public issue.
- For larger changes, open an issue first so scope can be agreed.

## Development

Requirements: Rust 1.95 or newer and a Git executable for tests.

```sh
cargo build --locked
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo fmt --check
cargo doc --no-deps --locked
```

Tests create disposable repositories in the system temporary directory. To use
a specific Git executable:

```sh
GIXWRIGHT_TEST_GIT=/path/to/git cargo test --locked
```

## Guidelines

- Keep the safety contract conservative; do not weaken tests or silently
  broaden the contract.
- Add a regression test for every behavior change.
- Prefer public gitoxide APIs; do not add a Git CLI fallback to the library.
- Document platform limitations and unverified behavior instead of claiming
  support.
- Keep Windows/Linux behavior in mind; Unix-only tests must be explicitly
  gated and reported as unverified elsewhere.
- By contributing, you agree that your contribution is licensed under
  MIT OR Apache-2.0, the license of this project.
