//! # gixwright
//!
//! Safe, high-level Git worktree transitions built on public
//! [gitoxide](https://github.com/GitoxideLabs/gitoxide) APIs.
//!
//! The initial public API has exactly two operations:
//!
//! - [`switch_branch`] moves the worktree, index and finally HEAD to another
//!   local branch.
//! - [`apply_merge_result`] applies an already-computed target index (for
//!   example the index of a merge result) to the worktree and index while
//!   leaving HEAD unchanged.
//!
//! Merge computation is deliberately outside this library: callers compute a
//! merge with gitoxide and pass the resulting index here.
//!
//! ## Safety contract
//!
//! The implementation is intentionally more conservative than the Git CLI:
//!
//! - Any staged or unstaged tracked change refuses the transition.
//! - Collisions with untracked or ignored files are refused by default.
//! - [`CollisionPolicy::OverwriteIgnored`] opts into overwriting ignored files
//!   only, matching Git's default `checkout` behavior for that narrow case;
//!   [`CollisionPolicy::Refuse`] corresponds to
//!   `git checkout --no-overwrite-ignore`.
//! - Unrelated untracked and ignored content is preserved.
//! - No automatic rollback is attempted; a failure after mutation begins is
//!   reported as [`TransitionError::Partial`].
//! - Switching updates the symbolic `HEAD` but not HEAD's reflog, because
//!   gix-ref does not log symbolic reference updates; the Git CLI does.
//!
//! Only macOS arm64 has been verified. Linux and Windows are design targets,
//! not supported platforms yet.

mod apply;
mod error;
mod options;
mod outcome;
mod plan;
#[cfg(test)]
mod tests;

pub use error::{
    HeadState, IndexState, PartialOutcome, Refusal, Result, TransitionError, Unsupported,
};
pub use options::{CollisionPolicy, TransitionOptions};
pub use outcome::{HeadDisposition, TransitionOutcome};

/// Switch the worktree, index and HEAD to `target`, a local branch.
///
/// Preconditions: the repository has a main worktree, a non-sparse and
/// non-split index with no unmerged entries, HEAD is a born symbolic reference
/// to a local branch, and the worktree has no staged or unstaged tracked
/// changes. Untracked and ignored files may exist; they are preserved unless a
/// target path collides with them, in which case the configured
/// [`CollisionPolicy`] decides.
///
/// HEAD is updated only after the worktree and index were applied. On failure
/// after mutation begins, a [`TransitionError::Partial`] reports the known
/// state; no rollback is attempted.
pub fn switch_branch(
    repo: &gix::Repository,
    target: &gix::refs::FullName,
    options: &TransitionOptions,
) -> Result<TransitionOutcome> {
    if !matches!(
        target.as_ref().category(),
        Some(gix::refs::Category::LocalBranch)
    ) {
        return Err(TransitionError::Refused(Refusal::NotALocalBranch(
            target.to_string(),
        )));
    }
    let reference = repo.find_reference(target.as_ref()).map_err(|err| {
        if err.is_not_found() {
            TransitionError::Refused(Refusal::BranchNotFound(target.to_string()))
        } else {
            TransitionError::gix("find target branch", err)
        }
    })?;
    let commit_id = reference.id().detach();
    let commit = repo
        .find_commit(commit_id)
        .map_err(|e| TransitionError::gix("find target commit", e))?;
    let tree_id = commit
        .tree_id()
        .map_err(|e| TransitionError::gix("target tree", e))?
        .detach();
    let index_file = repo
        .index_from_tree(&tree_id)
        .map_err(|e| TransitionError::gix("index from target tree", e))?;
    let target_state = index_file.into_parts().0;
    let plan = plan::plan(plan::PlanRequest {
        repo,
        target_state,
        switch_to: Some(target.clone()),
        target_id: Some(commit_id),
        options: *options,
    })?;
    apply::apply(repo, plan)
}

/// Apply an already-computed target index to the worktree and index without
/// moving HEAD.
///
/// The target index must not contain unmerged entries; conflicted merges are
/// refused before mutation. The same admission and safety rules as
/// [`switch_branch`] apply.
pub fn apply_merge_result(
    repo: &gix::Repository,
    target_index: gix::index::State,
    options: &TransitionOptions,
) -> Result<TransitionOutcome> {
    let plan = plan::plan(plan::PlanRequest {
        repo,
        target_state: target_index,
        switch_to: None,
        target_id: None,
        options: *options,
    })?;
    apply::apply(repo, plan)
}
