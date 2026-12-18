mod support;

use std::fs;

use gixwright::{
    CollisionPolicy, HeadDisposition, Refusal, TransitionError, TransitionOptions,
    apply_merge_result, switch_branch,
};
use support::{Fx, copy_tree, full_name, index_state, observe};

fn options() -> TransitionOptions {
    TransitionOptions::default()
}

#[test]
fn clean_switch_matches_git_oracle() {
    let fx = Fx::new("clean-switch");
    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, "README.md", b"base\n", "base");
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&base, "topic.txt", b"topic\n", "topic");
    fx.ok(&base, &["checkout", "-q", "main"]);

    let oracle = fx.path("oracle");
    copy_tree(&base, &oracle);
    let subject = fx.path("subject");
    copy_tree(&base, &subject);

    fx.ok(&oracle, &["checkout", "-q", "topic"]);
    let repo = gix::open(&subject).expect("open");
    let outcome = switch_branch(&repo, &full_name("refs/heads/topic"), &options()).expect("switch");
    assert!(matches!(outcome.head, HeadDisposition::Switched { .. }));
    assert_eq!(observe(&fx, &subject), observe(&fx, &oracle));
    assert!(!subject.join(".git/index.lock").exists());
}

#[test]
fn untracked_collision_refused_and_preserved() {
    let fx = Fx::new("untracked-collision");
    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, "README.md", b"base\n", "base");
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&base, "f.txt", b"branch\n", "topic");
    fx.ok(&base, &["checkout", "-q", "main"]);
    fs::write(base.join("f.txt"), b"local untracked\n").expect("local file");

    let oracle = fx.path("oracle");
    copy_tree(&base, &oracle);
    let subject = fx.path("subject");
    copy_tree(&base, &subject);
    let oracle_before = observe(&fx, &oracle);
    let subject_before = observe(&fx, &subject);

    let (git_ok, _, _) = fx.probe(&oracle, &["checkout", "topic"]);
    assert!(!git_ok, "Git must refuse the collision");
    assert_eq!(
        observe(&fx, &oracle),
        oracle_before,
        "Git must preserve state"
    );

    let repo = gix::open(&subject).expect("open");
    let err =
        switch_branch(&repo, &full_name("refs/heads/topic"), &options()).expect_err("must refuse");
    assert!(
        matches!(
            err,
            TransitionError::Refused(Refusal::UntrackedCollision(_))
        ),
        "unexpected error: {err:?}"
    );
    assert_eq!(
        observe(&fx, &subject),
        subject_before,
        "library must preserve state"
    );
    assert!(!subject.join(".git/index.lock").exists());
}

#[test]
fn ignored_collision_policy_matches_git_variants() {
    let fx = Fx::new("ignored-collision");
    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, ".gitignore", b"ignored.txt\n", "ignore rule");
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    fs::write(base.join("ignored.txt"), b"branch ignored\n").expect("branch ignored");
    fx.ok(&base, &["add", "-f", "ignored.txt"]);
    fx.ok(&base, &["commit", "-q", "-m", "topic"]);
    fx.ok(&base, &["checkout", "-q", "main"]);
    fs::write(base.join("ignored.txt"), b"local ignored\n").expect("local ignored");

    let oracle_default = fx.path("oracle-default");
    copy_tree(&base, &oracle_default);
    let oracle_no = fx.path("oracle-no");
    copy_tree(&base, &oracle_no);
    let subject_refuse = fx.path("subject-refuse");
    copy_tree(&base, &subject_refuse);
    let subject_overwrite = fx.path("subject-overwrite");
    copy_tree(&base, &subject_overwrite);
    let subject_before = observe(&fx, &subject_refuse);
    let oracle_no_before = observe(&fx, &oracle_no);

    fx.ok(&oracle_default, &["checkout", "-q", "topic"]);
    let (no_ok, _, _) = fx.probe(&oracle_no, &["checkout", "--no-overwrite-ignore", "topic"]);
    assert!(!no_ok, "Git --no-overwrite-ignore must refuse");
    assert_eq!(observe(&fx, &oracle_no), oracle_no_before);

    let repo = gix::open(&subject_refuse).expect("open");
    let err = switch_branch(&repo, &full_name("refs/heads/topic"), &options())
        .expect_err("default policy must refuse");
    assert!(matches!(
        err,
        TransitionError::Refused(Refusal::IgnoredCollision(_))
    ));
    assert_eq!(observe(&fx, &subject_refuse), subject_before);

    let repo = gix::open(&subject_overwrite).expect("open");
    switch_branch(
        &repo,
        &full_name("refs/heads/topic"),
        &TransitionOptions::new(CollisionPolicy::OverwriteIgnored),
    )
    .expect("explicit ignored overwrite");
    assert_eq!(
        observe(&fx, &subject_overwrite),
        observe(&fx, &oracle_default)
    );
}

#[test]
fn unrelated_untracked_and_ignored_content_preserved() {
    let fx = Fx::new("preserve");
    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, ".gitignore", b"cache/\n", "ignore");
    fx.commit_file(&base, "a.txt", b"a\n", "a");
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&base, "b.txt", b"b\n", "b");
    fx.ok(&base, &["checkout", "-q", "main"]);
    fs::create_dir_all(base.join("cache/nested")).expect("cache dir");
    fs::write(base.join("cache/nested/x.bin"), b"ignored\n").expect("ignored");
    fs::write(base.join("notes.txt"), b"untracked\n").expect("untracked");

    let oracle = fx.path("oracle");
    copy_tree(&base, &oracle);
    let subject = fx.path("subject");
    copy_tree(&base, &subject);
    fx.ok(&oracle, &["checkout", "-q", "topic"]);
    let repo = gix::open(&subject).expect("open");
    switch_branch(&repo, &full_name("refs/heads/topic"), &options()).expect("switch");
    assert_eq!(observe(&fx, &subject), observe(&fx, &oracle));
    assert_eq!(fs::read(subject.join("notes.txt")).unwrap(), b"untracked\n");
    assert_eq!(
        fs::read(subject.join("cache/nested/x.bin")).unwrap(),
        b"ignored\n"
    );
}

#[test]
fn tracked_deletion_applied_on_switch() {
    let fx = Fx::new("deletion");
    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, "old.txt", b"old\n", "old");
    fx.commit_file(&base, "keep.txt", b"keep\n", "keep");
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    fx.ok(&base, &["rm", "-q", "old.txt"]);
    fx.ok(&base, &["commit", "-q", "-m", "delete"]);
    fx.ok(&base, &["checkout", "-q", "main"]);

    let oracle = fx.path("oracle");
    copy_tree(&base, &oracle);
    let subject = fx.path("subject");
    copy_tree(&base, &subject);
    fx.ok(&oracle, &["checkout", "-q", "topic"]);
    let repo = gix::open(&subject).expect("open");
    switch_branch(&repo, &full_name("refs/heads/topic"), &options()).expect("switch");
    assert_eq!(observe(&fx, &subject), observe(&fx, &oracle));
    assert!(!subject.join("old.txt").exists());
}

#[test]
fn file_directory_transitions() {
    let fx = Fx::new("transitions");
    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, "swap", b"file\n", "file");
    fx.commit_file(&base, "other/inner.txt", b"inner\n", "dir");
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    fs::remove_file(base.join("swap")).expect("remove swap");
    fx.commit_file(&base, "swap/inner.txt", b"now dir\n", "file to dir");
    fs::remove_dir_all(base.join("other")).expect("remove dir");
    fx.commit_file(&base, "other", b"now file\n", "dir to file");
    fx.ok(&base, &["checkout", "-q", "main"]);

    let oracle = fx.path("oracle");
    copy_tree(&base, &oracle);
    let subject = fx.path("subject");
    copy_tree(&base, &subject);
    fx.ok(&oracle, &["checkout", "-q", "topic"]);
    let repo = gix::open(&subject).expect("open");
    switch_branch(&repo, &full_name("refs/heads/topic"), &options()).expect("switch");
    assert_eq!(observe(&fx, &subject), observe(&fx, &oracle));
}

#[cfg(unix)]
#[test]
fn symlink_creation_does_not_traverse_external_target() {
    let fx = Fx::new("symlink");
    let outside = fx.path("outside");
    fs::create_dir_all(&outside).expect("outside");
    fs::write(outside.join("sentinel"), b"outside\n").expect("sentinel");

    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, "README.md", b"base\n", "base");
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    #[cfg(unix)]
    std::os::unix::fs::symlink("../outside", base.join("link")).expect("symlink");
    fx.ok(&base, &["add", "link"]);
    fx.ok(&base, &["commit", "-q", "-m", "symlink"]);
    fx.ok(&base, &["checkout", "-q", "main"]);

    let subject = fx.path("subject");
    copy_tree(&base, &subject);
    let repo = gix::open(&subject).expect("open");
    switch_branch(&repo, &full_name("refs/heads/topic"), &options()).expect("switch");
    assert_eq!(
        fs::read_link(subject.join("link")).expect("link exists"),
        std::path::PathBuf::from("../outside")
    );
    assert_eq!(fs::read(outside.join("sentinel")).unwrap(), b"outside\n");
}

#[cfg(unix)]
#[test]
fn symlink_escape_refused() {
    let fx = Fx::new("symlink-escape");
    let outside = fx.path("outside");
    fs::create_dir_all(&outside).expect("outside");

    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, "README.md", b"base\n", "base");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, base.join("linkdir")).expect("symlink");
    fx.ok(&base, &["add", "linkdir"]);
    fx.ok(&base, &["commit", "-q", "-m", "tracked symlink"]);
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    fx.ok(&base, &["rm", "-q", "linkdir"]);
    fx.commit_file(
        &base,
        "linkdir/file.txt",
        b"through link\n",
        "target under dir",
    );
    fx.ok(&base, &["checkout", "-q", "main"]);
    let before = observe(&fx, &base);

    let repo = gix::open(&base).expect("open");
    let err =
        switch_branch(&repo, &full_name("refs/heads/topic"), &options()).expect_err("must refuse");
    assert!(
        matches!(err, TransitionError::Refused(Refusal::SymlinkEscape(_))),
        "unexpected: {err:?}"
    );
    assert_eq!(observe(&fx, &base), before);
    assert!(!outside.join("file.txt").exists());
}

#[test]
fn dirty_tracked_state_refused() {
    let fx = Fx::new("dirty");
    let repo_path = fx.path("repo");
    fx.init(&repo_path, "main");
    fx.commit_file(&repo_path, "a.txt", b"a\n", "a");
    fx.ok(&repo_path, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&repo_path, "b.txt", b"b\n", "b");
    fx.ok(&repo_path, &["checkout", "-q", "main"]);
    fs::write(repo_path.join("a.txt"), b"modified\n").expect("modify");
    let before = observe(&fx, &repo_path);
    let repo = gix::open(&repo_path).expect("open");
    let err =
        switch_branch(&repo, &full_name("refs/heads/topic"), &options()).expect_err("must refuse");
    assert!(matches!(
        err,
        TransitionError::Refused(Refusal::DirtyTrackedState)
    ));
    assert_eq!(observe(&fx, &repo_path), before);
}

#[test]
fn unsupported_shapes_detected() {
    let fx = Fx::new("unsupported");
    let seed = fx.path("seed");
    fx.init(&seed, "main");
    fx.commit_file(&seed, "a.txt", b"a\n", "a");
    let bare = fx.path("bare.git");
    fx.ok(
        &fx.root.0,
        &[
            "clone",
            "--bare",
            "-q",
            seed.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    let repo = gix::open(&bare).expect("open bare");
    let err = switch_branch(&repo, &full_name("refs/heads/main"), &options())
        .expect_err("bare must be unsupported");
    assert!(matches!(
        err,
        TransitionError::Unsupported(gixwright::Unsupported::BareRepository)
    ));

    let main = fx.path("main");
    fx.init(&main, "main");
    fx.commit_file(&main, "a.txt", b"a\n", "a");
    let linked = fx.path("linked");
    fx.ok(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "linked",
            linked.to_str().unwrap(),
        ],
    );
    let repo = gix::open(&linked).expect("open linked");
    let err = switch_branch(&repo, &full_name("refs/heads/main"), &options())
        .expect_err("linked worktree must be unsupported");
    assert!(matches!(
        err,
        TransitionError::Unsupported(gixwright::Unsupported::LinkedWorktree)
    ));
}

#[test]
fn noop_switch_does_not_write_reflog() {
    let fx = Fx::new("noop");
    let repo_path = fx.path("repo");
    fx.init(&repo_path, "main");
    fx.commit_file(&repo_path, "a.txt", b"a\n", "a");
    let reflog = fs::read(repo_path.join(".git/logs/HEAD")).expect("reflog");
    let before = observe(&fx, &repo_path);
    let repo = gix::open(&repo_path).expect("open");
    let outcome = switch_branch(&repo, &full_name("refs/heads/main"), &options()).expect("noop");
    assert!(matches!(outcome.head, HeadDisposition::AlreadyOn { .. }));
    assert_eq!(fs::read(repo_path.join(".git/logs/HEAD")).unwrap(), reflog);
    assert_eq!(observe(&fx, &repo_path), before);
}

#[cfg(unix)]
#[test]
fn executable_mode_applied() {
    let fx = Fx::new("mode");
    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, "x.sh", b"#!/bin/sh\n", "base");
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(base.join("x.sh")).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(base.join("x.sh"), perms).unwrap();
    }
    fx.ok(&base, &["add", "x.sh"]);
    fx.ok(&base, &["commit", "-q", "-m", "exec"]);
    fx.ok(&base, &["checkout", "-q", "main"]);

    let oracle = fx.path("oracle");
    copy_tree(&base, &oracle);
    let subject = fx.path("subject");
    copy_tree(&base, &subject);
    fx.ok(&oracle, &["checkout", "-q", "topic"]);
    let repo = gix::open(&subject).expect("open");
    switch_branch(&repo, &full_name("refs/heads/topic"), &options()).expect("switch");
    assert_eq!(observe(&fx, &subject), observe(&fx, &oracle));
}

#[test]
fn attributes_conversion_matches_git() {
    let fx = Fx::new("attributes");
    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(
        &base,
        ".gitattributes",
        b"*.txt text eol=crlf\n",
        "attributes",
    );
    fx.commit_file(
        &base,
        "sub/.gitattributes",
        b"*.dat text eol=crlf\n",
        "nested attributes",
    );
    fx.commit_file(&base, "data.txt", b"one\ntwo\n", "data");
    fx.commit_file(&base, "sub/nested.dat", b"one\ntwo\n", "nested data");
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&base, "data.txt", b"one\ntwo\nthree\n", "change");
    fx.commit_file(
        &base,
        "sub/nested.dat",
        b"one\ntwo\nthree\n",
        "nested change",
    );
    fx.ok(&base, &["checkout", "-q", "main"]);

    let oracle = fx.path("oracle");
    copy_tree(&base, &oracle);
    let subject = fx.path("subject");
    copy_tree(&base, &subject);
    fx.ok(&oracle, &["checkout", "-q", "topic"]);
    let repo = gix::open(&subject).expect("open");
    switch_branch(&repo, &full_name("refs/heads/topic"), &options()).expect("switch");
    assert_eq!(observe(&fx, &subject), observe(&fx, &oracle));
    let bytes = fs::read(subject.join("data.txt")).unwrap();
    assert!(
        bytes.windows(2).any(|w| w == b"\r\n"),
        "expected CRLF conversion"
    );
    let nested = fs::read(subject.join("sub/nested.dat")).unwrap();
    assert!(
        nested.windows(2).any(|w| w == b"\r\n"),
        "expected nested CRLF conversion"
    );
}

#[test]
fn apply_merge_result_matches_squash_oracle() {
    let fx = Fx::new("merge-apply");
    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, "a.txt", b"base a\n", "a");
    fx.commit_file(&base, "b.txt", b"base b\n", "b");
    fx.commit_file(&base, "keep.txt", b"keep\n", "keep");
    fx.ok(&base, &["checkout", "-q", "-b", "deployment"]);
    fx.commit_file(&base, "a.txt", b"deployed a\n", "modify a");
    fx.ok(&base, &["rm", "-q", "b.txt"]);
    fx.commit_file(&base, "c.txt", b"new c\n", "delete b add c");
    fx.ok(&base, &["checkout", "-q", "main"]);

    let oracle = fx.path("oracle");
    copy_tree(&base, &oracle);
    let subject = fx.path("subject");
    copy_tree(&base, &subject);

    fx.ok(&oracle, &["merge", "--squash", "deployment"]);
    let target_state = index_state(&oracle);

    let repo = gix::open(&subject).expect("open");
    let outcome = apply_merge_result(&repo, target_state, &options()).expect("apply");
    assert!(matches!(outcome.head, HeadDisposition::Unchanged));
    assert_eq!(observe(&fx, &subject), observe(&fx, &oracle));
    assert!(!subject.join("b.txt").exists());
    assert!(subject.join("c.txt").exists());

    let (_, staged, _) = fx.probe(&subject, &["diff", "--cached", "--name-status"]);
    assert!(staged.contains("a.txt"), "staged diff: {staged}");
    assert!(staged.contains("b.txt"), "staged diff: {staged}");
    assert!(staged.contains("c.txt"), "staged diff: {staged}");
}

#[test]
fn case_alias_refused() {
    let fx = Fx::new("case-alias");
    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, "base.txt", b"base\n", "base");
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&base, "readme.md", b"lower\n", "lower");
    fx.ok(&base, &["checkout", "-q", "main"]);

    let subject = fx.path("subject");
    copy_tree(&base, &subject);
    fs::write(subject.join("README.md"), b"untracked upper\n").expect("alias");
    let before = observe(&fx, &subject);
    let repo = gix::open(&subject).expect("open");
    let err =
        switch_branch(&repo, &full_name("refs/heads/topic"), &options()).expect_err("must refuse");
    assert!(
        matches!(err, TransitionError::Refused(Refusal::CaseAlias(_))),
        "unexpected: {err:?}"
    );
    assert_eq!(observe(&fx, &subject), before);
}

#[test]
fn conflicted_target_index_refused() {
    let fx = Fx::new("conflict-target");
    let conflict = fx.path("conflict");
    fx.init(&conflict, "main");
    fx.commit_file(&conflict, "x.txt", b"base\n", "base");
    fx.ok(&conflict, &["checkout", "-q", "-b", "left"]);
    fx.commit_file(&conflict, "x.txt", b"left\n", "left");
    fx.ok(&conflict, &["checkout", "-q", "main"]);
    fx.ok(&conflict, &["checkout", "-q", "-b", "right"]);
    fx.commit_file(&conflict, "x.txt", b"right\n", "right");
    let (merge_ok, _, _) = fx.probe(&conflict, &["merge", "left"]);
    assert!(!merge_ok, "merge must conflict");
    let target_state = index_state(&conflict);

    let subject = fx.path("subject");
    fx.init(&subject, "main");
    fx.commit_file(&subject, "a.txt", b"a\n", "a");
    let before = observe(&fx, &subject);
    let repo = gix::open(&subject).expect("open");
    let err = apply_merge_result(&repo, target_state, &options())
        .expect_err("must refuse conflicted target");
    assert!(matches!(
        err,
        TransitionError::Refused(Refusal::ConflictedTargetIndex)
    ));
    assert_eq!(observe(&fx, &subject), before);
}

#[test]
fn head_update_failure_reported_as_partial() {
    let fx = Fx::new("head-failure");
    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, "old.txt", b"old\n", "old");
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    fx.ok(&base, &["rm", "-q", "old.txt"]);
    fx.commit_file(&base, "new.txt", b"new\n", "delete old add new");
    fx.ok(&base, &["checkout", "-q", "main"]);

    let subject = fx.path("subject");
    copy_tree(&base, &subject);
    fs::write(subject.join(".git/HEAD.lock"), b"held\n").expect("HEAD lock");
    let repo = gix::open(&subject).expect("open");
    let err = switch_branch(&repo, &full_name("refs/heads/topic"), &options())
        .expect_err("HEAD update must fail");
    assert!(
        matches!(err, TransitionError::Partial(_)),
        "unexpected: {err:?}"
    );
    assert!(!subject.join("old.txt").exists(), "removal applied");
    assert!(subject.join("new.txt").exists(), "write applied");
    let head = fx.ok(&subject, &["symbolic-ref", "--short", "HEAD"]);
    assert_eq!(head.trim(), "main", "HEAD must be unchanged");
    fs::remove_file(subject.join(".git/HEAD.lock")).expect("remove lock");
    assert!(!subject.join(".git/index.lock").exists());
}

#[cfg(unix)]
#[test]
fn write_failure_reported_as_partial() {
    let fx = Fx::new("write-failure");
    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, "README.md", b"base\n", "base");
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&base, "blocked/x.txt", b"blocked\n", "blocked path");
    fx.ok(&base, &["checkout", "-q", "main"]);
    fs::create_dir_all(base.join("blocked")).expect("blocked dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(base.join("blocked"), fs::Permissions::from_mode(0o555))
            .expect("chmod");
    }

    let repo = gix::open(&base).expect("open");
    let result = switch_branch(&repo, &full_name("refs/heads/topic"), &options());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(base.join("blocked"), fs::Permissions::from_mode(0o755))
            .expect("restore");
        let err = result.expect_err("write must fail");
        assert!(
            matches!(err, TransitionError::Partial(_)),
            "unexpected: {err:?}"
        );
        assert_eq!(
            fx.ok(&base, &["symbolic-ref", "--short", "HEAD"]).trim(),
            "main"
        );
        assert!(!base.join(".git/index.lock").exists());
    }
}

#[test]
fn index_lock_contention_reports_locked_and_preserves_lock() {
    let fx = Fx::new("index-lock");
    let repo_path = fx.path("repo");
    fx.init(&repo_path, "main");
    fx.commit_file(&repo_path, "a.txt", b"a\n", "a");
    fx.ok(&repo_path, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&repo_path, "b.txt", b"b\n", "b");
    fx.ok(&repo_path, &["checkout", "-q", "main"]);
    let before = observe(&fx, &repo_path);
    fs::write(repo_path.join(".git/index.lock"), b"other owner\n").expect("lock");
    let repo = gix::open(&repo_path).expect("open");
    let err = switch_branch(&repo, &full_name("refs/heads/topic"), &options())
        .expect_err("must report lock");
    assert!(
        matches!(err, TransitionError::Locked { .. }),
        "unexpected: {err:?}"
    );
    assert!(
        repo_path.join(".git/index.lock").exists(),
        "other lock preserved"
    );
    fs::remove_file(repo_path.join(".git/index.lock")).expect("remove own test lock");
    assert_eq!(observe(&fx, &repo_path), before);
}

#[test]
fn staged_change_refused() {
    let fx = Fx::new("staged");
    let repo_path = fx.path("repo");
    fx.init(&repo_path, "main");
    fx.commit_file(&repo_path, "a.txt", b"a\n", "a");
    fx.ok(&repo_path, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&repo_path, "b.txt", b"b\n", "b");
    fx.ok(&repo_path, &["checkout", "-q", "main"]);
    fs::write(repo_path.join("a.txt"), b"staged change\n").expect("write");
    fx.ok(&repo_path, &["add", "a.txt"]);
    let before = observe(&fx, &repo_path);
    let repo = gix::open(&repo_path).expect("open");
    let err = switch_branch(&repo, &full_name("refs/heads/topic"), &options())
        .expect_err("must refuse staged changes");
    assert!(matches!(
        err,
        TransitionError::Refused(Refusal::DirtyTrackedState)
    ));
    assert_eq!(observe(&fx, &repo_path), before);
}

#[test]
fn tracked_path_is_not_blocked_by_ignore_pattern() {
    let fx = Fx::new("tracked-ignored");
    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, ".gitignore", b"f.txt\n", "ignore rule");
    fs::write(base.join("f.txt"), b"tracked base\n").expect("f");
    fx.ok(&base, &["add", "-f", "f.txt"]);
    fx.ok(&base, &["commit", "-q", "-m", "track ignored path"]);
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&base, "f.txt", b"tracked topic\n", "modify tracked");
    fx.ok(&base, &["checkout", "-q", "main"]);

    let oracle = fx.path("oracle");
    copy_tree(&base, &oracle);
    let subject = fx.path("subject");
    copy_tree(&base, &subject);
    fx.ok(&oracle, &["checkout", "-q", "topic"]);
    let repo = gix::open(&subject).expect("open");
    switch_branch(&repo, &full_name("refs/heads/topic"), &options())
        .expect("tracked path may change");
    assert_eq!(observe(&fx, &subject), observe(&fx, &oracle));
    assert_eq!(fs::read(subject.join("f.txt")).unwrap(), b"tracked topic\n");
}

#[test]
fn nested_untracked_directory_at_target_file_refused() {
    let fx = Fx::new("nested-untracked");
    let base = fx.path("base");
    fx.init(&base, "main");
    fx.commit_file(&base, "README.md", b"base\n", "base");
    fx.ok(&base, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&base, "d", b"target file\n", "file d");
    fx.ok(&base, &["checkout", "-q", "main"]);
    fs::create_dir_all(base.join("d")).expect("dir d");
    fs::write(base.join("d/nested.txt"), b"untracked\n").expect("nested");
    let before = observe(&fx, &base);
    let repo = gix::open(&base).expect("open");
    let err =
        switch_branch(&repo, &full_name("refs/heads/topic"), &options()).expect_err("must refuse");
    assert!(
        matches!(
            err,
            TransitionError::Refused(Refusal::UntrackedCollision(_))
        ),
        "unexpected: {err:?}"
    );
    assert_eq!(observe(&fx, &base), before);
}

#[test]
fn unmerged_base_index_unsupported() {
    let fx = Fx::new("unmerged-base");
    let conflict = fx.path("conflict");
    fx.init(&conflict, "main");
    fx.commit_file(&conflict, "x.txt", b"base\n", "base");
    fx.ok(&conflict, &["checkout", "-q", "-b", "left"]);
    fx.commit_file(&conflict, "x.txt", b"left\n", "left");
    fx.ok(&conflict, &["checkout", "-q", "main"]);
    fx.ok(&conflict, &["checkout", "-q", "-b", "right"]);
    fx.commit_file(&conflict, "x.txt", b"right\n", "right");
    let (merge_ok, _, _) = fx.probe(&conflict, &["merge", "left"]);
    assert!(!merge_ok);
    let repo = gix::open(&conflict).expect("open");
    let err = switch_branch(&repo, &full_name("refs/heads/left"), &options())
        .expect_err("must be unsupported");
    assert!(matches!(
        err,
        TransitionError::Unsupported(gixwright::Unsupported::UnmergedBaseIndex)
    ));
}

#[test]
fn split_index_unsupported() {
    let fx = Fx::new("split-index");
    let repo_path = fx.path("repo");
    fx.init(&repo_path, "main");
    fx.commit_file(&repo_path, "a.txt", b"a\n", "a");
    fx.ok(&repo_path, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&repo_path, "b.txt", b"b\n", "b");
    fx.ok(&repo_path, &["checkout", "-q", "main"]);
    fx.ok(&repo_path, &["update-index", "--split-index"]);
    let repo = gix::open(&repo_path).expect("open");
    let err = switch_branch(&repo, &full_name("refs/heads/topic"), &options())
        .expect_err("must be unsupported");
    assert!(
        matches!(
            err,
            TransitionError::Unsupported(gixwright::Unsupported::SplitIndex)
        ),
        "unexpected: {err:?}"
    );
}

#[test]
fn sparse_index_unsupported() {
    let fx = Fx::new("sparse-index");
    let repo_path = fx.path("repo");
    fx.init(&repo_path, "main");
    std::fs::create_dir_all(repo_path.join("sub")).expect("sub");
    std::fs::create_dir_all(repo_path.join("other")).expect("other");
    fx.commit_file(&repo_path, "sub/a.txt", b"a\n", "a");
    fx.commit_file(&repo_path, "other/b.txt", b"b\n", "b");
    fx.ok(&repo_path, &["sparse-checkout", "init", "--cone"]);
    fx.ok(&repo_path, &["config", "index.sparse", "true"]);
    fx.ok(&repo_path, &["sparse-checkout", "set", "sub"]);
    fx.ok(&repo_path, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&repo_path, "sub/c.txt", b"c\n", "c");
    fx.ok(&repo_path, &["checkout", "-q", "main"]);
    let repo = gix::open(&repo_path).expect("open");
    let err = switch_branch(&repo, &full_name("refs/heads/topic"), &options())
        .expect_err("must be unsupported");
    assert!(
        matches!(
            err,
            TransitionError::Unsupported(gixwright::Unsupported::SparseIndex)
        ),
        "unexpected: {err:?}"
    );
}

#[test]
fn submodule_entry_unsupported() {
    let fx = Fx::new("submodule-entry");
    let sub = fx.path("subrepo");
    fx.init(&sub, "main");
    fx.commit_file(&sub, "s.txt", b"s\n", "s");

    let repo_path = fx.path("super");
    fx.init(&repo_path, "main");
    fx.commit_file(&repo_path, "README.md", b"base\n", "base");
    fx.ok(
        &repo_path,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            sub.to_str().unwrap(),
            "sub",
        ],
    );
    fx.ok(&repo_path, &["commit", "-q", "-m", "add submodule"]);
    fx.ok(&repo_path, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&repo_path, "topic.txt", b"t\n", "topic");
    fx.ok(&repo_path, &["checkout", "-q", "main"]);

    let repo = gix::open(&repo_path).expect("open");
    let err = switch_branch(&repo, &full_name("refs/heads/topic"), &options())
        .expect_err("must be unsupported");
    assert!(
        matches!(
            err,
            TransitionError::Unsupported(gixwright::Unsupported::SubmoduleEntry(_))
        ),
        "unexpected: {err:?}"
    );
}

#[test]
fn attribute_change_between_indexes_refused() {
    let fx = Fx::new("attribute-change");
    let repo_path = fx.path("repo");
    fx.init(&repo_path, "main");
    fx.commit_file(&repo_path, ".gitattributes", b"*.txt text\n", "attributes");
    fx.commit_file(&repo_path, "a.txt", b"a\n", "a");
    fx.ok(&repo_path, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(
        &repo_path,
        ".gitattributes",
        b"*.txt -text\n",
        "change attributes",
    );
    fx.ok(&repo_path, &["checkout", "-q", "main"]);
    let before = observe(&fx, &repo_path);
    let repo = gix::open(&repo_path).expect("open");
    let err = switch_branch(&repo, &full_name("refs/heads/topic"), &options())
        .expect_err("must be unsupported");
    assert!(
        matches!(
            err,
            TransitionError::Unsupported(gixwright::Unsupported::AttributesChanged(_))
        ),
        "unexpected: {err:?}"
    );
    assert_eq!(observe(&fx, &repo_path), before);
}

#[test]
fn unchanged_attribute_files_not_rewritten() {
    use std::fs::FileTimes;
    use std::time::{Duration, SystemTime};

    let fx = Fx::new("attributes-preserve");
    let repo_path = fx.path("repo");
    fx.init(&repo_path, "main");
    fx.commit_file(
        &repo_path,
        ".gitattributes",
        b"*.txt text\n",
        "root attributes",
    );
    fx.commit_file(
        &repo_path,
        "sub/.gitattributes",
        b"*.dat text\n",
        "nested attributes",
    );
    fx.commit_file(&repo_path, "a.txt", b"a\n", "a");
    fx.ok(&repo_path, &["checkout", "-q", "-b", "topic"]);
    fx.commit_file(&repo_path, "a.txt", b"changed\n", "change");
    fx.ok(&repo_path, &["checkout", "-q", "main"]);

    let stamp = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    for rel in [".gitattributes", "sub/.gitattributes"] {
        let file = fs::OpenOptions::new()
            .write(true)
            .open(repo_path.join(rel))
            .expect("open attribute file");
        file.set_times(FileTimes::new().set_modified(stamp))
            .expect("set mtime");
    }
    let before: Vec<SystemTime> = [".gitattributes", "sub/.gitattributes"]
        .iter()
        .map(|rel| {
            fs::metadata(repo_path.join(rel))
                .unwrap()
                .modified()
                .unwrap()
        })
        .collect();

    let repo = gix::open(&repo_path).expect("open");
    switch_branch(&repo, &full_name("refs/heads/topic"), &options()).expect("switch");

    let after: Vec<SystemTime> = [".gitattributes", "sub/.gitattributes"]
        .iter()
        .map(|rel| {
            fs::metadata(repo_path.join(rel))
                .unwrap()
                .modified()
                .unwrap()
        })
        .collect();
    assert_eq!(
        before, after,
        "unchanged attribute files must not be rewritten"
    );
    assert_eq!(
        fs::read(repo_path.join(".gitattributes")).unwrap(),
        b"*.txt text\n"
    );
    assert_eq!(
        fs::read(repo_path.join("sub/.gitattributes")).unwrap(),
        b"*.dat text\n"
    );
}

#[test]
fn identical_tree_switch_updates_head() {
    let fx = Fx::new("identical-tree");
    let repo_path = fx.path("repo");
    fx.init(&repo_path, "main");
    fx.commit_file(&repo_path, "a.txt", b"a\n", "base");
    fx.ok(&repo_path, &["branch", "topic"]);
    let index_before = fs::read(repo_path.join(".git/index")).expect("index");
    let reflog_before = fs::read(repo_path.join(".git/logs/HEAD")).expect("reflog");
    let repo = gix::open(&repo_path).expect("open");
    switch_branch(&repo, &full_name("refs/heads/topic"), &options()).expect("switch");
    assert_eq!(
        fx.ok(&repo_path, &["symbolic-ref", "--short", "HEAD"])
            .trim(),
        "topic"
    );
    assert_eq!(
        fs::read(repo_path.join(".git/index")).expect("index"),
        index_before
    );
    // Documented limitation: gix-ref deliberately does not write a reflog for
    // symbolic ref updates, so HEAD's reflog is unchanged.
    assert_eq!(
        fs::read(repo_path.join(".git/logs/HEAD")).expect("reflog"),
        reflog_before
    );
}

#[test]
fn missing_and_non_local_branches_refused() {
    let fx = Fx::new("branch-refusals");
    let repo_path = fx.path("repo");
    fx.init(&repo_path, "main");
    fx.commit_file(&repo_path, "a.txt", b"a\n", "base");
    fx.ok(&repo_path, &["update-ref", "refs/remotes/origin/x", "HEAD"]);
    let repo = gix::open(&repo_path).expect("open");

    let err = switch_branch(&repo, &full_name("refs/heads/nope"), &options())
        .expect_err("missing branch");
    assert!(
        matches!(err, TransitionError::Refused(Refusal::BranchNotFound(_))),
        "got {err:?}"
    );

    let err = switch_branch(&repo, &full_name("refs/remotes/origin/x"), &options())
        .expect_err("remote branch");
    assert!(
        matches!(err, TransitionError::Refused(Refusal::NotALocalBranch(_))),
        "got {err:?}"
    );
}

#[test]
fn unborn_head_refused() {
    let fx = Fx::new("unborn");
    let repo_path = fx.path("repo");
    fx.init(&repo_path, "main");
    fx.commit_file(&repo_path, "a.txt", b"a\n", "base");
    fx.ok(&repo_path, &["checkout", "-q", "--orphan", "orphan"]);
    let repo = gix::open(&repo_path).expect("open");
    let err =
        switch_branch(&repo, &full_name("refs/heads/main"), &options()).expect_err("unborn HEAD");
    assert!(
        matches!(err, TransitionError::Refused(Refusal::HeadNotOnBranch)),
        "got {err:?}"
    );
}
