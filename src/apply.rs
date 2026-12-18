//! Internal transition application: revalidate, mutate, report.

use std::fs;
use std::path::Path;

use gix::bstr::{BString, ByteSlice};
use gix::index::entry::{Flags, Stat};
use gix::refs::FullName;

use crate::error::{PartialOutcome, Result, TransitionError};
use crate::outcome::{HeadDisposition, TransitionOutcome};
use crate::plan::{PlannedAction, PlannedEntry, TransitionPlan, refresh_stats};

#[cfg(test)]
thread_local! {
    static BEFORE_REVALIDATE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    static FAIL_AFTER_REMOVALS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn set_before_revalidate_hook(hook: Option<Box<dyn FnOnce()>>) {
    BEFORE_REVALIDATE.with(|slot| *slot.borrow_mut() = hook);
}

#[cfg(test)]
pub(crate) fn set_fail_after_removals(fail: bool) {
    FAIL_AFTER_REMOVALS.with(|slot| slot.set(fail));
}

fn partial(
    plan: &TransitionPlan,
    applied: &[BString],
    head: HeadDisposition,
    detail: String,
) -> TransitionError {
    let applied_set: std::collections::BTreeSet<&BString> = applied.iter().collect();
    let pending = plan
        .entries
        .iter()
        .map(|e| e.path.clone())
        .filter(|p| !applied_set.contains(p))
        .collect();
    TransitionError::Partial(PartialOutcome {
        applied: applied.to_vec(),
        pending,
        head,
        detail,
    })
}

fn current_head(repo: &gix::Repository) -> Result<(Option<FullName>, Option<gix::ObjectId>)> {
    let head = repo.head().map_err(|e| TransitionError::gix("head", e))?;
    Ok((
        head.referent_name().map(ToOwned::to_owned),
        head.id().map(|id| id.detach()),
    ))
}

fn update_head(repo: &gix::Repository, plan: &TransitionPlan) -> Result<HeadDisposition> {
    let Some(target) = plan.switch_to.clone() else {
        return Ok(HeadDisposition::Unchanged);
    };
    if plan.head_before.as_ref() == Some(&target) {
        return Ok(HeadDisposition::AlreadyOn { branch: target });
    }
    let head_name: FullName = "HEAD"
        .try_into()
        .map_err(|e| TransitionError::gix("HEAD name", e))?;
    let expected = match &plan.head_before {
        Some(branch) => gix::refs::transaction::PreviousValue::MustExistAndMatch(
            gix::refs::Target::Symbolic(branch.clone()),
        ),
        None => gix::refs::transaction::PreviousValue::Any,
    };
    let message = format!(
        "checkout: moving from {} to {}",
        plan.head_before
            .as_ref()
            .map(|b| b.shorten().to_string())
            .unwrap_or_else(|| "HEAD".to_string()),
        target.shorten()
    );
    let edit = gix::refs::transaction::RefEdit::update(
        head_name,
        gix::refs::Target::Symbolic(target.clone()),
        expected,
        message,
    );
    repo.edit_references([edit])
        .map_err(|e| TransitionError::gix("update HEAD", e))?;
    Ok(HeadDisposition::Switched {
        from: plan.head_before.clone(),
        to: target,
    })
}

fn remove_empty_parents(workdir: &Path, path: &Path) {
    let mut parent = path.parent();
    while let Some(dir) = parent {
        if dir == workdir || !dir.starts_with(workdir) {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        parent = dir.parent();
    }
}

fn revalidate(repo: &gix::Repository, plan: &TransitionPlan) -> Result<()> {
    let index_path = repo.index_path();
    let current = gix::index::File::at(&index_path, repo.object_hash(), false, Default::default())
        .map_err(|e| TransitionError::gix("re-read index", e))?;
    let checksum = current.checksum();
    if checksum != plan.base_checksum {
        return Err(TransitionError::Stale {
            detail: format!(
                "index changed: planned {:?}, found {:?}",
                plan.base_checksum, checksum
            ),
        });
    }
    let (head, head_id) = current_head(repo)?;
    if head != plan.head_before || head_id != plan.head_id_before {
        return Err(TransitionError::Stale {
            detail: format!(
                "HEAD changed: planned {head_before:?}/{head_id_before:?}, found {head:?}/{head_id:?}",
                head_before = plan.head_before,
                head_id_before = plan.head_id_before
            ),
        });
    }
    for entry in &plan.entries {
        if let Some(expected) = entry.expected_disk {
            let abs = repo
                .workdir()
                .ok_or_else(|| TransitionError::Gix("no worktree".into()))?
                .join(gix::path::from_bstr(&entry.path)?);
            let meta = match fs::symlink_metadata(&abs) {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(TransitionError::Stale {
                        detail: format!("planned path disappeared: {}", entry.path),
                    });
                }
                Err(e) => return Err(TransitionError::io(&abs, e)),
            };
            let kind = if meta.is_dir() {
                crate::plan::DiskKind::Dir
            } else if meta.file_type().is_symlink() {
                crate::plan::DiskKind::Symlink
            } else {
                crate::plan::DiskKind::File {
                    executable: {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            meta.permissions().mode() & 0o111 != 0
                        }
                        #[cfg(not(unix))]
                        {
                            false
                        }
                    },
                }
            };
            let now = crate::plan::disk_fingerprint(&abs, kind)?;
            if now != expected {
                return Err(TransitionError::Stale {
                    detail: format!("worktree entry changed: {}", entry.path),
                });
            }
        }
    }
    Ok(())
}

pub(crate) fn apply(repo: &gix::Repository, plan: TransitionPlan) -> Result<TransitionOutcome> {
    let workdir = repo
        .workdir()
        .ok_or(TransitionError::Unsupported(
            crate::error::Unsupported::BareRepository,
        ))?
        .to_path_buf();

    #[cfg(test)]
    BEFORE_REVALIDATE.with(|slot| {
        if let Some(hook) = slot.borrow_mut().take() {
            hook();
        }
    });

    if plan.entries.is_empty() {
        let head = update_head(repo, &plan)?;
        return Ok(TransitionOutcome {
            head,
            applied: Vec::new(),
            preserved: plan.preserved,
        });
    }

    let index_path = repo.index_path();
    let mut lock = gix::lock::File::acquire(
        &index_path,
        gix::lock::acquire::Fail::Immediately,
        None,
        gix::fs::SharedPermissions::Umask,
        None,
    )
    .map_err(|_| TransitionError::Locked {
        path: index_path.clone(),
    })?;

    if let Err(err) = revalidate(repo, &plan) {
        drop(lock);
        return Err(err);
    }

    let mut applied: Vec<BString> = Vec::new();

    // 1. Removals first, so file/directory transitions have room.
    for entry in plan
        .entries
        .iter()
        .filter(|e| e.action == PlannedAction::Remove)
    {
        let abs = workdir.join(gix::path::from_bstr(&entry.path)?);
        match fs::symlink_metadata(&abs) {
            Ok(meta) if meta.is_dir() => {
                drop(lock);
                return Err(partial(
                    &plan,
                    &applied,
                    HeadDisposition::Unchanged,
                    format!(
                        "refusing to remove directory during file removal: {}",
                        entry.path
                    ),
                ));
            }
            Ok(_) => {
                if let Err(e) = fs::remove_file(&abs) {
                    drop(lock);
                    return Err(partial(
                        &plan,
                        &applied,
                        HeadDisposition::Unchanged,
                        format!("remove {}: {e}", entry.path),
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                drop(lock);
                return Err(TransitionError::io(&abs, e));
            }
        }
        applied.push(entry.path.clone());
        remove_empty_parents(&workdir, &abs);
    }

    #[cfg(test)]
    if FAIL_AFTER_REMOVALS.with(|slot| slot.replace(false)) {
        drop(lock);
        return Err(partial(
            &plan,
            &applied,
            HeadDisposition::Unchanged,
            "injected failure after removals".to_string(),
        ));
    }

    // 2. Writes through the gix checkout primitive on a partial index that
    //    contains only the entries that actually change.
    let writes: Vec<&PlannedEntry> = plan
        .entries
        .iter()
        .filter(|e| e.action != PlannedAction::Remove)
        .collect();
    if !writes.is_empty() {
        let mut partial_state = gix::index::State::new(repo.object_hash());
        for entry in &writes {
            let target = entry
                .target
                .ok_or_else(|| TransitionError::Gix("missing target entry".into()))?;
            partial_state.dangerously_push_entry(
                Stat::default(),
                target.id,
                Flags::empty(),
                target.mode,
                entry.path.as_bstr(),
            );
        }
        // Attribute lookups driven by id-mapping need the attribute files in the
        // index used for checkout, even when they are unchanged.
        for entry in plan.target_state.entries() {
            let path = entry.path(&plan.target_state);
            if path == b".gitattributes".as_bstr() || path.ends_with(b"/.gitattributes") {
                partial_state.dangerously_push_entry(
                    Stat::default(),
                    entry.id,
                    Flags::empty(),
                    entry.mode,
                    path,
                );
            }
        }
        partial_state.sort_entries();
        let options = match repo
            .checkout_options(gix::worktree::stack::state::attributes::Source::IdMapping)
        {
            Ok(options) => options,
            Err(e) => {
                drop(lock);
                return Err(TransitionError::gix("checkout options", e));
            }
        };
        if let Err(e) = gix::worktree::state::checkout(
            &mut partial_state,
            &workdir,
            repo.objects.clone(),
            &gix::progress::Discard,
            &gix::progress::Discard,
            &|| false,
            options,
        ) {
            drop(lock);
            return Err(partial(
                &plan,
                &applied,
                HeadDisposition::Unchanged,
                format!("checkout of target entries failed: {e}"),
            ));
        }
        for entry in &writes {
            applied.push(entry.path.clone());
        }
    }

    // 3. Write the final index.
    let mut target_state = plan.target_state.clone();
    if let Err(e) = refresh_stats(&workdir, &mut target_state) {
        drop(lock);
        return Err(partial(
            &plan,
            &applied,
            HeadDisposition::Unchanged,
            format!("refresh index stat data: {e}"),
        ));
    }
    let file = gix::index::File::from_state(target_state, index_path);
    if let Err(e) = file.write_to(&mut lock, Default::default()) {
        drop(lock);
        return Err(partial(
            &plan,
            &applied,
            HeadDisposition::Unchanged,
            format!("write index: {e}"),
        ));
    }
    if let Err(e) = lock.commit() {
        let _instance = e.instance;
        return Err(partial(
            &plan,
            &applied,
            HeadDisposition::Unchanged,
            "commit index lock failed".to_string(),
        ));
    }

    // 4. HEAD last, only for branch switching.
    match update_head(repo, &plan) {
        Ok(head) => Ok(TransitionOutcome {
            head,
            applied,
            preserved: plan.preserved,
        }),
        Err(e) => Err(partial(
            &plan,
            &applied,
            HeadDisposition::Unchanged,
            format!("index and worktree applied but HEAD update failed: {e}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::{TransitionOptions, switch_branch};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn git(repo: &Path, home: &Path, args: &[&str]) -> Output {
        Command::new("git")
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

    fn ok(repo: &Path, home: &Path, args: &[&str]) {
        let out = git(repo, home, args);
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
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
        fs::write(repo.join("a.txt"), b"a\n").expect("a");
        ok(&repo, &home, &["add", "a.txt"]);
        ok(&repo, &home, &["commit", "-q", "-m", "base"]);
        ok(&repo, &home, &["checkout", "-q", "-b", "topic"]);
        fs::remove_file(repo.join("a.txt")).expect("remove a");
        fs::write(repo.join("b.txt"), b"b\n").expect("b");
        ok(&repo, &home, &["add", "-A"]);
        ok(&repo, &home, &["commit", "-q", "-m", "topic"]);
        ok(&repo, &home, &["checkout", "-q", "main"]);
        (Temp(root), repo, home)
    }

    fn topic() -> gix::refs::FullName {
        "refs/heads/topic".try_into().expect("valid name")
    }

    #[test]
    fn stale_state_detected_after_plan() {
        let (_tmp, repo_path, home) = fixture("stale");
        let repo = gix::open(&repo_path).expect("open");
        let hook_repo = repo_path.clone();
        let hook_home = home.clone();
        set_before_revalidate_hook(Some(Box::new(move || {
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
        let (_tmp, repo_path, _home) = fixture("partial");
        let repo = gix::open(&repo_path).expect("open");
        set_fail_after_removals(true);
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
                assert_eq!(partial.head, HeadDisposition::Unchanged);
            }
            other => panic!("expected partial, got {other:?}"),
        }
        assert!(!repo_path.join("a.txt").exists(), "removal persisted");
        assert!(!repo_path.join("b.txt").exists(), "write not reached");
        assert!(!repo_path.join(".git/index.lock").exists(), "no lock leak");
    }
}
