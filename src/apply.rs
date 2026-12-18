//! Internal transition application: revalidate, mutate, report honestly.

use std::fs;
use std::path::Path;

use gix::bstr::{BString, ByteSlice};
use gix::index::entry::{Flags, Stat};

use crate::error::{HeadState, IndexState, PartialOutcome, Result, TransitionError};
use crate::outcome::{HeadDisposition, TransitionOutcome};
use crate::plan::{
    DiskKind, PlannedAction, PlannedEntry, TransitionPlan, disk_fingerprint, refresh_stats,
};

#[cfg(test)]
thread_local! {
    static BEFORE_REVALIDATE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    static AFTER_REMOVALS: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    static FAIL_AFTER_REMOVALS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    #[cfg(unix)]
    static BEFORE_INDEX_COMMIT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    static CHECKOUT_OUTCOME_OVERRIDE: std::cell::RefCell<Option<gix::worktree::state::checkout::Outcome>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_checkout_outcome_override(
    outcome: Option<gix::worktree::state::checkout::Outcome>,
) {
    CHECKOUT_OUTCOME_OVERRIDE.with(|slot| *slot.borrow_mut() = outcome);
}

#[cfg(test)]
pub(crate) fn set_before_revalidate_hook(hook: Option<Box<dyn FnOnce()>>) {
    BEFORE_REVALIDATE.with(|slot| *slot.borrow_mut() = hook);
}

#[cfg(test)]
pub(crate) fn set_after_removals_hook(hook: Option<Box<dyn FnOnce()>>) {
    AFTER_REMOVALS.with(|slot| *slot.borrow_mut() = hook);
}

#[cfg(test)]
pub(crate) fn set_fail_after_removals(fail: bool) {
    FAIL_AFTER_REMOVALS.with(|slot| slot.set(fail));
}

#[cfg(all(test, unix))]
pub(crate) fn set_before_index_commit_hook(hook: Option<Box<dyn FnOnce()>>) {
    BEFORE_INDEX_COMMIT.with(|slot| *slot.borrow_mut() = hook);
}

fn partial(
    plan: &TransitionPlan,
    applied: Vec<BString>,
    pending: Vec<BString>,
    uncertain: Vec<BString>,
    index: IndexState,
    head: HeadState,
    detail: String,
) -> TransitionError {
    let _ = plan;
    TransitionError::Partial(Box::new(PartialOutcome {
        applied,
        pending,
        uncertain,
        index,
        head,
        detail,
    }))
}

fn acquire_index_lock(repo: &gix::Repository) -> Result<gix::lock::File> {
    let index_path = repo.index_path();
    gix::lock::File::acquire(
        &index_path,
        gix::lock::acquire::Fail::Immediately,
        None,
        gix::fs::SharedPermissions::Umask,
        None,
    )
    .map_err(|_| TransitionError::Locked { path: index_path })
}

fn current_head(
    repo: &gix::Repository,
) -> Result<(Option<gix::refs::FullName>, Option<gix::ObjectId>)> {
    let head = repo.head().map_err(|e| TransitionError::gix("head", e))?;
    Ok((
        head.referent_name().map(ToOwned::to_owned),
        head.id().map(|id| id.detach()),
    ))
}

fn head_state(repo: &gix::Repository, plan: &TransitionPlan) -> HeadState {
    if plan.switch_to.is_none() {
        return HeadState::Unchanged;
    }
    match current_head(repo) {
        Ok((name, _)) => {
            if name == plan.switch_to {
                HeadState::Switched {
                    from: plan.head_before.clone(),
                    to: plan.switch_to.clone().expect("checked is_some"),
                }
            } else if name == plan.head_before {
                HeadState::Unchanged
            } else {
                HeadState::Unknown
            }
        }
        Err(_) => HeadState::Unknown,
    }
}

fn update_head(repo: &gix::Repository, plan: &TransitionPlan) -> Result<HeadDisposition> {
    let Some(target) = plan.switch_to.clone() else {
        return Ok(HeadDisposition::Unchanged);
    };
    if plan.head_before.as_ref() == Some(&target) {
        return Ok(HeadDisposition::AlreadyOn { branch: target });
    }
    let head_name: gix::refs::FullName = "HEAD"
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
    // gix-ref deliberately does not write a reflog for symbolic ref updates
    // (no object ID is involved), so HEAD's reflog will not record this switch.
    // This documented limitation differs from the Git CLI.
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

fn disk_kind(meta: &fs::Metadata) -> DiskKind {
    if meta.is_dir() {
        DiskKind::Dir
    } else if meta.file_type().is_symlink() {
        DiskKind::Symlink
    } else {
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o111 != 0
        };
        #[cfg(not(unix))]
        let executable = false;
        DiskKind::File { executable }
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
    if let Some(target) = &plan.switch_to {
        let now = repo
            .find_reference(target.as_ref())
            .map_err(|e| TransitionError::gix("target branch", e))?
            .id()
            .detach();
        if plan.target_id != Some(now) {
            return Err(TransitionError::Stale {
                detail: format!(
                    "target branch moved: planned {:?}, found {now}",
                    plan.target_id
                ),
            });
        }
    }
    let workdir = repo
        .workdir()
        .ok_or(TransitionError::Unsupported(
            crate::error::Unsupported::BareRepository,
        ))?
        .to_path_buf();
    for entry in &plan.entries {
        match entry.expected_disk {
            Some(expected) => {
                let meta = match fs::symlink_metadata(&entry.native_path) {
                    Ok(meta) => meta,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return Err(TransitionError::Stale {
                            detail: format!("planned path disappeared: {}", entry.path),
                        });
                    }
                    Err(e) => return Err(TransitionError::io(&entry.native_path, e)),
                };
                let now = disk_fingerprint(&entry.native_path, disk_kind(&meta))?;
                if now != expected {
                    return Err(TransitionError::Stale {
                        detail: format!("worktree entry changed: {}", entry.path),
                    });
                }
            }
            None => {
                if fs::symlink_metadata(&entry.native_path).is_ok() {
                    return Err(TransitionError::Stale {
                        detail: format!("path appeared since planning: {}", entry.path),
                    });
                }
            }
        }
        crate::plan::check_symlink_escape(&workdir, entry.path.as_bstr())?;
    }
    Ok(())
}

fn build_partial_state(repo: &gix::Repository, plan: &TransitionPlan) -> Result<gix::index::State> {
    let mut partial = gix::index::State::new(repo.object_hash());
    for entry in plan
        .entries
        .iter()
        .filter(|e| e.action != PlannedAction::Remove)
    {
        let target = entry
            .target
            .ok_or_else(|| TransitionError::Gix("planned write without target entry".into()))?;
        partial.dangerously_push_entry(
            Stat::default(),
            target.id,
            Flags::empty(),
            target.mode,
            entry.path.as_bstr(),
        );
    }
    partial.sort_entries();
    Ok(partial)
}

fn checkout_problems(outcome: &gix::worktree::state::checkout::Outcome) -> Vec<String> {
    let mut problems = Vec::new();
    for collision in &outcome.collisions {
        problems.push(format!(
            "collision at {}: {:?}",
            collision.path, collision.error_kind
        ));
    }
    for error in &outcome.errors {
        problems.push(format!("error at {}: {}", error.path, error.error));
    }
    for path in &outcome.delayed_paths_unknown {
        problems.push(format!("delayed path never passed: {path}"));
    }
    for path in &outcome.delayed_paths_unprocessed {
        problems.push(format!("delayed path unprocessed: {path}"));
    }
    if !problems.is_empty() {
        problems.insert(
            0,
            format!(
                "files_updated={} bytes_written={}",
                outcome.files_updated, outcome.bytes_written
            ),
        );
    }
    problems
}

fn pending_after_removal(
    removals: &[&PlannedEntry],
    write_paths: &[BString],
    position: usize,
) -> Vec<BString> {
    let mut pending: Vec<BString> = removals[position + 1..]
        .iter()
        .map(|e| e.path.clone())
        .collect();
    pending.extend(write_paths.iter().cloned());
    pending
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
        let Some(target) = plan.switch_to.clone() else {
            return Ok(TransitionOutcome {
                head: HeadDisposition::Unchanged,
                applied: Vec::new(),
                preserved: plan.preserved,
            });
        };
        if plan.head_before.as_ref() == Some(&target) {
            return Ok(TransitionOutcome {
                head: HeadDisposition::AlreadyOn { branch: target },
                applied: Vec::new(),
                preserved: plan.preserved,
            });
        }
        // Identical trees still change HEAD: lock and revalidate first.
        let _lock = acquire_index_lock(repo)?;
        revalidate(repo, &plan)?;
        return match update_head(repo, &plan) {
            Ok(head) => Ok(TransitionOutcome {
                head,
                applied: Vec::new(),
                preserved: plan.preserved,
            }),
            Err(err) => {
                let head = head_state(repo, &plan);
                if matches!(head, HeadState::Unchanged) {
                    Err(err)
                } else {
                    Err(partial(
                        &plan,
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        IndexState::Unchanged,
                        head,
                        format!("HEAD update failed: {err}"),
                    ))
                }
            }
        };
    }

    // All fallible preparation happens before the first mutation.
    // Attributes are read from the worktree: attribute files are unchanged
    // between base and target (changed attributes are refused in planning),
    // and reading them avoids adding attribute entries to the checkout index
    // just for filter resolution.
    let checkout_options = repo
        .checkout_options(gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping)
        .map_err(|e| TransitionError::gix("checkout options", e))?;
    let objects = repo.objects.clone();
    let mut partial_state = build_partial_state(repo, &plan)?;
    let index_path = repo.index_path();

    let mut lock = acquire_index_lock(repo)?;
    revalidate(repo, &plan)?;

    let removals: Vec<&PlannedEntry> = plan
        .entries
        .iter()
        .filter(|e| e.action == PlannedAction::Remove)
        .collect();
    let write_paths: Vec<BString> = plan
        .entries
        .iter()
        .filter(|e| e.action != PlannedAction::Remove)
        .map(|e| e.path.clone())
        .collect();
    let mut applied: Vec<BString> = Vec::new();

    for (position, entry) in removals.iter().enumerate() {
        match fs::symlink_metadata(&entry.native_path) {
            Ok(meta) if meta.is_dir() => {
                return Err(partial(
                    &plan,
                    applied,
                    pending_after_removal(&removals, &write_paths, position),
                    vec![entry.path.clone()],
                    IndexState::Unchanged,
                    head_state(repo, &plan),
                    format!("refusing to remove directory: {}", entry.path),
                ));
            }
            Ok(_) => {
                if let Err(e) = fs::remove_file(&entry.native_path) {
                    return Err(partial(
                        &plan,
                        applied,
                        pending_after_removal(&removals, &write_paths, position),
                        vec![entry.path.clone()],
                        IndexState::Unchanged,
                        head_state(repo, &plan),
                        format!("remove {} failed: {e}", entry.path),
                    ));
                }
                applied.push(entry.path.clone());
                remove_empty_parents(&workdir, &entry.native_path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(partial(
                    &plan,
                    applied,
                    pending_after_removal(&removals, &write_paths, position),
                    vec![entry.path.clone()],
                    IndexState::Unchanged,
                    head_state(repo, &plan),
                    format!("inspect {} failed: {e}", entry.path),
                ));
            }
        }
    }

    #[cfg(test)]
    {
        AFTER_REMOVALS.with(|slot| {
            if let Some(hook) = slot.borrow_mut().take() {
                hook();
            }
        });
        if FAIL_AFTER_REMOVALS.with(|slot| slot.replace(false)) {
            return Err(partial(
                &plan,
                applied,
                Vec::new(),
                write_paths,
                IndexState::Unchanged,
                head_state(repo, &plan),
                "injected failure after removals".to_string(),
            ));
        }
    }

    let should_interrupt = std::sync::atomic::AtomicBool::new(false);
    match gix::worktree::state::checkout(
        &mut partial_state,
        &workdir,
        objects,
        &gix::progress::Discard,
        &gix::progress::Discard,
        &should_interrupt,
        checkout_options,
    ) {
        Ok(outcome) => {
            #[cfg(test)]
            let outcome = CHECKOUT_OUTCOME_OVERRIDE
                .with(|slot| slot.borrow_mut().take())
                .unwrap_or(outcome);
            let problems = checkout_problems(&outcome);
            if !problems.is_empty() {
                return Err(partial(
                    &plan,
                    applied,
                    Vec::new(),
                    write_paths,
                    IndexState::Unchanged,
                    head_state(repo, &plan),
                    format!("checkout reported problems: {}", problems.join("; ")),
                ));
            }
            applied.extend(write_paths.iter().cloned());
        }
        Err(e) => {
            return Err(partial(
                &plan,
                applied,
                Vec::new(),
                write_paths,
                IndexState::Unchanged,
                head_state(repo, &plan),
                format!("checkout failed after partial progress: {e}"),
            ));
        }
    }

    let mut target_state = plan.target_state.clone();
    if let Err(e) = refresh_stats(&workdir, &mut target_state) {
        return Err(partial(
            &plan,
            applied,
            Vec::new(),
            Vec::new(),
            IndexState::Unchanged,
            head_state(repo, &plan),
            format!("refresh index stat data: {e}"),
        ));
    }
    let file = gix::index::File::from_state(target_state, index_path);
    if let Err(e) = file.write_to(&mut lock, Default::default()) {
        return Err(partial(
            &plan,
            applied,
            Vec::new(),
            Vec::new(),
            IndexState::Unchanged,
            head_state(repo, &plan),
            format!("write index: {e}"),
        ));
    }

    #[cfg(all(test, unix))]
    BEFORE_INDEX_COMMIT.with(|slot| {
        if let Some(hook) = slot.borrow_mut().take() {
            hook();
        }
    });

    if let Err(e) = lock.commit() {
        let _instance = e.instance;
        return Err(partial(
            &plan,
            applied,
            Vec::new(),
            Vec::new(),
            IndexState::Unknown,
            head_state(repo, &plan),
            "commit index lock failed".to_string(),
        ));
    }

    match update_head(repo, &plan) {
        Ok(head) => Ok(TransitionOutcome {
            head,
            applied,
            preserved: plan.preserved,
        }),
        Err(e) => Err(partial(
            &plan,
            applied,
            Vec::new(),
            Vec::new(),
            IndexState::Replaced,
            head_state(repo, &plan),
            format!("HEAD update failed: {e}"),
        )),
    }
}
