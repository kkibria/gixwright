//! Caller-controlled policy for worktree transitions.

/// What to do when a target path collides with an untracked or ignored file.
///
/// The default is deliberately safer than Git's CLI default: `Refuse`
/// corresponds to `git checkout --no-overwrite-ignore`, while
/// `OverwriteIgnored` corresponds to Git's default `checkout` behavior for
/// ignored files only. Untracked files are never overwritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CollisionPolicy {
    /// Never overwrite untracked or ignored files.
    #[default]
    Refuse,
    /// Overwrite ignored files, matching Git's default checkout behavior.
    OverwriteIgnored,
}

/// Options for [`switch_branch`](crate::switch_branch) and
/// [`apply_merge_result`](crate::apply_merge_result).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TransitionOptions {
    /// Collision policy. Defaults to [`CollisionPolicy::Refuse`].
    pub collisions: CollisionPolicy,
}

impl TransitionOptions {
    /// Create options with the given collision policy.
    pub fn new(collisions: CollisionPolicy) -> Self {
        Self { collisions }
    }

    /// Set the collision policy.
    pub fn with_collisions(mut self, collisions: CollisionPolicy) -> Self {
        self.collisions = collisions;
        self
    }
}
