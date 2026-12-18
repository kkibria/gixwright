//! Internal unit tests with deterministic fault injection.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use gix::bstr::ByteSlice;

use crate::{HeadState, IndexState, TransitionError, TransitionOptions, switch_branch};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git_exe() -> PathBuf {
    std::env::var_os("GIXWRIGHT_TEST_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("git"))
}

fn git(repo: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(git_exe())
        .current_dir(repo)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_DATE", "2005-04-07T22:13:13 +0000")
        .env("GIT_COMMITTER_DATE", "2005-04-07T22:13:13 +0000")
        .env("LANG", "C")
        .output()
        .expect("run git")
}

fn ok(repo: &Path, home: &Path, args: &[&str]) -> String {
    let out = git(repo, home, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn fixture(label: &str) -> (Temp, PathBuf, PathBuf) {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root =
        std::env::temp_dir().join(format!("gixwright-unit-{label}-{}-{n}", std::process::id()));
    let home = root.join("home");
    fs::create_dir_all(&home).expect("home");
    fs::write(home.join(".gitconfig"), b"").expect("global config");
    let repo = root.join("repo");
    fs::create_dir_all(&repo).expect("repo");
    ok(&repo, &home, &["init", "-q", "-b", "main"]);
    ok(&repo, &home, &["config", "user.name", "Unit Test"]);
    ok(&repo, &home, &["config", "user.email", "unit@example.com"]);
    (Temp(root), repo, home)
}

fn write(repo: &Path, rel: &str, content: &[u8]) {
    let path = repo.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent");
    }
    fs::write(path, content).expect("write");
}

fn commit(repo: &Path, home: &Path, message: &str) {
    ok(repo, home, &["add", "-A"]);
    ok(repo, home, &["commit", "-q", "-m", message]);
}

fn topic() -> gix::refs::FullName {
    "refs/heads/topic".try_into().expect("valid name")
}

/// Standard fixture: main has `a.txt`; topic deletes it and adds `b.txt`.
fn standard(label: &str) -> (Temp, PathBuf, PathBuf) {
    let (tmp, repo, home) = fixture(label);
    write(&repo, "a.txt", b"a\n");
    commit(&repo, &home, "base");
    ok(&repo, &home, &["checkout", "-q", "-b", "topic"]);
    fs::remove_file(repo.join("a.txt")).expect("remove a");
    write(&repo, "b.txt", b"b\n");
    commit(&repo, &home, "topic");
    ok(&repo, &home, &["checkout", "-q", "main"]);
    (tmp, repo, home)
}

fn open(repo: &Path) -> gix::Repository {
    gix::open(repo).expect("open repository")
}

#[test]
fn stale_state_detected_after_plan() {
    let (_tmp, repo_path, home) = standard("stale");
    let repo = open(&repo_path);
    let hook_repo = repo_path.clone();
    let hook_home = home.clone();
    crate::apply::set_before_revalidate_hook(Some(Box::new(move || {
        let out = git(
            &hook_repo,
            &hook_home,
            &["commit", "-q", "--allow-empty", "-m", "drift"],
        );
        assert!(out.status.success(), "hook commit");
    })));
    let err = switch_branch(&repo, &topic(), &TransitionOptions::default())
        .expect_err("must detect stale state");
    assert!(matches!(err, TransitionError::Stale { .. }), "got {err:?}");
    assert_eq!(
        fs::read_to_string(repo_path.join("a.txt")).expect("a still there"),
        "a\n"
    );
}

#[test]
fn injected_failure_after_removals_is_partial() {
    let (_tmp, repo_path, _home) = standard("partial");
    let repo = open(&repo_path);
    crate::apply::set_fail_after_removals(true);
    let err = switch_branch(&repo, &topic(), &TransitionOptions::default())
        .expect_err("injected failure");
    match err {
        TransitionError::Partial(partial) => {
            assert!(
                partial
                    .applied
                    .iter()
                    .any(|p| p.as_bstr() == b"a.txt".as_bstr()),
                "removal must be recorded: {partial:?}"
            );
            assert_eq!(partial.head, HeadState::Unchanged);
            assert_eq!(partial.index, IndexState::Unchanged);
        }
        other => panic!("expected partial, got {other:?}"),
    }
    assert!(!repo_path.join("a.txt").exists(), "removal persisted");
    assert!(!repo_path.join("b.txt").exists(), "write not reached");
    assert!(!repo_path.join(".git/index.lock").exists(), "no lock leak");
}

#[test]
fn empty_switch_revalidates_before_head_update() {
    let (_tmp, repo_path, home) = fixture("empty-switch");
    write(&repo_path, "a.txt", b"a\n");
    commit(&repo_path, &home, "base");
    ok(&repo_path, &home, &["branch", "topic"]);
    let repo = open(&repo_path);
    let hook_repo = repo_path.clone();
    let hook_home = home.clone();
    crate::apply::set_before_revalidate_hook(Some(Box::new(move || {
        let out = git(
            &hook_repo,
            &hook_home,
            &["commit", "-q", "--allow-empty", "-m", "drift"],
        );
        assert!(out.status.success());
    })));
    let err = switch_branch(&repo, &topic(), &TransitionOptions::default())
        .expect_err("empty switch must still revalidate");
    assert!(matches!(err, TransitionError::Stale { .. }), "got {err:?}");
    assert_eq!(
        ok(&repo_path, &home, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "main"
    );
}

#[test]
fn target_branch_movement_detected() {
    let (_tmp, repo_path, home) = fixture("target-moved");
    write(&repo_path, "a.txt", b"a\n");
    commit(&repo_path, &home, "base");
    ok(&repo_path, &home, &["branch", "topic"]);
    let repo = open(&repo_path);
    let hook_repo = repo_path.clone();
    let hook_home = home.clone();
    crate::apply::set_before_revalidate_hook(Some(Box::new(move || {
        let tree = ok(&hook_repo, &hook_home, &["rev-parse", "HEAD^{tree}"]);
        let parent = ok(&hook_repo, &hook_home, &["rev-parse", "HEAD"]);
        let moved = ok(
            &hook_repo,
            &hook_home,
            &[
                "commit-tree",
                tree.trim(),
                "-p",
                parent.trim(),
                "-m",
                "moved",
            ],
        );
        ok(
            &hook_repo,
            &hook_home,
            &["update-ref", "refs/heads/topic", moved.trim()],
        );
    })));
    let err = switch_branch(&repo, &topic(), &TransitionOptions::default())
        .expect_err("target movement must be detected");
    assert!(matches!(err, TransitionError::Stale { .. }), "got {err:?}");
}

#[test]
fn newly_appearing_path_detected() {
    let (_tmp, repo_path, home) = fixture("appeared");
    write(&repo_path, "a.txt", b"a\n");
    commit(&repo_path, &home, "base");
    ok(&repo_path, &home, &["checkout", "-q", "-b", "topic"]);
    write(&repo_path, "new.txt", b"new\n");
    commit(&repo_path, &home, "topic");
    ok(&repo_path, &home, &["checkout", "-q", "main"]);
    let repo = open(&repo_path);
    let hook_repo = repo_path.clone();
    crate::apply::set_before_revalidate_hook(Some(Box::new(move || {
        fs::write(hook_repo.join("new.txt"), b"appeared\n").expect("appear");
    })));
    let err = switch_branch(&repo, &topic(), &TransitionOptions::default())
        .expect_err("appearing path must be detected");
    assert!(matches!(err, TransitionError::Stale { .. }), "got {err:?}");
}

#[test]
fn directory_content_change_detected() {
    let (_tmp, repo_path, home) = fixture("dir-change");
    write(&repo_path, "d/old.txt", b"old\n");
    commit(&repo_path, &home, "base");
    ok(&repo_path, &home, &["checkout", "-q", "-b", "topic"]);
    fs::remove_file(repo_path.join("d/old.txt")).expect("remove");
    fs::remove_dir(repo_path.join("d")).expect("remove empty dir");
    write(&repo_path, "d", b"now a file\n");
    commit(&repo_path, &home, "topic");
    ok(&repo_path, &home, &["checkout", "-q", "main"]);
    let repo = open(&repo_path);
    let hook_repo = repo_path.clone();
    crate::apply::set_before_revalidate_hook(Some(Box::new(move || {
        fs::write(hook_repo.join("d/extra.txt"), b"extra\n").expect("extra");
    })));
    let err = switch_branch(&repo, &topic(), &TransitionOptions::default())
        .expect_err("directory content change must be detected");
    assert!(matches!(err, TransitionError::Stale { .. }), "got {err:?}");
    assert_eq!(fs::read(repo_path.join("d/extra.txt")).unwrap(), b"extra\n");
}

#[test]
fn ancestor_symlink_substitution_detected() {
    let (_tmp, repo_path, home) = fixture("symlink-race");
    let outside = repo_path.parent().unwrap().join("outside");
    fs::create_dir_all(&outside).expect("outside");
    write(&repo_path, "README.md", b"base\n");
    commit(&repo_path, &home, "base");
    ok(&repo_path, &home, &["checkout", "-q", "-b", "topic"]);
    write(&repo_path, "linkdir/file.txt", b"through\n");
    commit(&repo_path, &home, "topic");
    ok(&repo_path, &home, &["checkout", "-q", "main"]);
    let repo = open(&repo_path);
    let hook_repo = repo_path.clone();
    let hook_outside = outside.clone();
    crate::apply::set_before_revalidate_hook(Some(Box::new(move || {
        #[cfg(unix)]
        std::os::unix::fs::symlink(&hook_outside, hook_repo.join("linkdir")).expect("symlink");
    })));
    let err = switch_branch(&repo, &topic(), &TransitionOptions::default())
        .expect_err("symlink substitution must be detected");
    assert!(
        matches!(
            err,
            TransitionError::Refused(crate::Refusal::SymlinkEscape(_))
                | TransitionError::Stale { .. }
        ),
        "got {err:?}"
    );
    assert!(!outside.join("file.txt").exists());
}

#[test]
fn removal_failure_midway_is_partial() {
    let (_tmp, repo_path, home) = fixture("removal-failure");
    write(&repo_path, "one/a.txt", b"a\n");
    write(&repo_path, "two/b.txt", b"b\n");
    commit(&repo_path, &home, "base");
    ok(&repo_path, &home, &["checkout", "-q", "-b", "topic"]);
    ok(&repo_path, &home, &["rm", "-q", "one/a.txt", "two/b.txt"]);
    ok(&repo_path, &home, &["commit", "-q", "-m", "delete both"]);
    ok(&repo_path, &home, &["checkout", "-q", "main"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(repo_path.join("two"), fs::Permissions::from_mode(0o555))
            .expect("chmod");
    }
    let repo = open(&repo_path);
    let result = switch_branch(&repo, &topic(), &TransitionOptions::default());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(repo_path.join("two"), fs::Permissions::from_mode(0o755))
            .expect("restore");
        let err = result.expect_err("removal must fail");
        match err {
            TransitionError::Partial(partial) => {
                assert!(
                    partial
                        .applied
                        .iter()
                        .any(|p| p.as_bstr() == b"one/a.txt".as_bstr())
                );
                assert!(
                    partial
                        .uncertain
                        .iter()
                        .any(|p| p.as_bstr() == b"two/b.txt".as_bstr())
                );
                assert_eq!(partial.index, IndexState::Unchanged);
                assert_eq!(partial.head, HeadState::Unchanged);
            }
            other => panic!("expected partial, got {other:?}"),
        }
        assert!(!repo_path.join("one/a.txt").exists());
        assert!(repo_path.join("two/b.txt").exists());
        assert!(!repo_path.join(".git/index.lock").exists());
    }
}

#[test]
fn checkout_partial_failure_marks_writes_uncertain() {
    let (_tmp, repo_path, home) = fixture("checkout-partial");
    write(&repo_path, "README.md", b"base\n");
    commit(&repo_path, &home, "base");
    ok(&repo_path, &home, &["checkout", "-q", "-b", "topic"]);
    write(&repo_path, "aa.txt", b"aa\n");
    write(&repo_path, "zz.txt", b"zz\n");
    commit(&repo_path, &home, "topic");
    ok(&repo_path, &home, &["checkout", "-q", "main"]);
    let repo = open(&repo_path);
    let hook_repo = repo_path.clone();
    crate::apply::set_after_removals_hook(Some(Box::new(move || {
        fs::create_dir_all(hook_repo.join("zz.txt")).expect("dir");
        fs::write(hook_repo.join("zz.txt/blocker"), b"block\n").expect("blocker");
    })));
    let err = switch_branch(&repo, &topic(), &TransitionOptions::default())
        .expect_err("checkout must not complete");
    match err {
        TransitionError::Partial(partial) => {
            assert!(
                partial
                    .uncertain
                    .iter()
                    .any(|p| p.as_bstr() == b"zz.txt".as_bstr()),
                "batch writes must be uncertain: {partial:?}"
            );
            assert_eq!(partial.index, IndexState::Unchanged);
            assert_eq!(partial.head, HeadState::Unchanged);
        }
        other => panic!("expected partial, got {other:?}"),
    }
    assert!(repo_path.join("aa.txt").exists(), "earlier write happened");
    assert!(!repo_path.join(".git/index.lock").exists());
}

#[test]
fn index_commit_failure_reports_unknown_index() {
    let (_tmp, repo_path, _home) = standard("index-commit");
    let repo = open(&repo_path);
    let hook_repo = repo_path.clone();
    crate::apply::set_before_index_commit_hook(Some(Box::new(move || {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(hook_repo.join(".git"), fs::Permissions::from_mode(0o555))
                .expect("chmod .git");
        }
    })));
    let err = switch_branch(&repo, &topic(), &TransitionOptions::default())
        .expect_err("index commit must fail");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(repo_path.join(".git"), fs::Permissions::from_mode(0o755))
            .expect("restore .git");
        match err {
            TransitionError::Partial(partial) => {
                assert_eq!(partial.index, IndexState::Unknown);
                assert_eq!(partial.head, HeadState::Unchanged);
                assert!(
                    partial
                        .applied
                        .iter()
                        .any(|p| p.as_bstr() == b"b.txt".as_bstr())
                );
            }
            other => panic!("expected partial, got {other:?}"),
        }
        let _ = fs::remove_file(repo_path.join(".git/index.lock"));
    }
}
