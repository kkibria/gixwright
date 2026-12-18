//! Public error types for worktree transitions.

use std::fmt;
use std::path::PathBuf;

use gix::bstr::BString;

use gix::refs::FullName;

/// Result alias used by the public API.
pub type Result<T> = std::result::Result<T, TransitionError>;

/// Everything that can go wrong while planning or applying a transition.
#[derive(Debug)]
#[non_exhaustive]
pub enum TransitionError {
    /// The transition was rejected before any mutation.
    Refused(Refusal),
    /// The repository or index shape is not supported.
    Unsupported(Unsupported),
    /// The observed state changed since the plan was made.
    Stale { detail: String },
    /// Another process holds the index lock.
    Locked { path: PathBuf },
    /// A filesystem operation failed.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// Mutation began and did not complete.
    Partial(Box<PartialOutcome>),
    /// A gitoxide operation failed in a way that does not fit the categories above.
    Gix(String),
}

impl TransitionError {
    pub(crate) fn gix(context: &str, err: impl fmt::Display) -> Self {
        TransitionError::Gix(format!("{context}: {err}"))
    }

    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        TransitionError::Io {
            path: path.into(),
            source,
        }
    }
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransitionError::Refused(reason) => write!(f, "transition refused: {reason}"),
            TransitionError::Unsupported(shape) => write!(f, "unsupported: {shape}"),
            TransitionError::Stale { detail } => write!(f, "stale state: {detail}"),
            TransitionError::Locked { path } => {
                write!(f, "index is locked by another process: {}", path.display())
            }
            TransitionError::Io { path, source } => {
                write!(f, "I/O error at {}: {source}", path.display())
            }
            TransitionError::Partial(partial) => write!(f, "partial transition: {partial}"),
            TransitionError::Gix(message) => write!(f, "gitoxide error: {message}"),
        }
    }
}

impl std::error::Error for TransitionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TransitionError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<gix::Error> for TransitionError {
    fn from(value: gix::Error) -> Self {
        TransitionError::Gix(value.to_string())
    }
}

/// Why a transition was refused before mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    /// Staged or unstaged tracked changes exist anywhere in the repository.
    DirtyTrackedState,
    /// A target path collides with an untracked file or directory.
    UntrackedCollision(Vec<BString>),
    /// A target path collides with an ignored file or directory.
    IgnoredCollision(Vec<BString>),
    /// A tracked path that must change has local modifications.
    TrackedLocalChange(Vec<BString>),
    /// Two paths differ only by case on the actual filesystem.
    CaseAlias(Vec<BString>),
    /// A path component would traverse a symlink outside the worktree.
    SymlinkEscape(BString),
    /// The target index contains unmerged entries.
    ConflictedTargetIndex,
    /// The target branch does not exist.
    BranchNotFound(String),
    /// The target reference is not a local branch.
    NotALocalBranch(String),
    /// HEAD is detached or unborn for a branch switch.
    HeadNotOnBranch,
    /// An index path is absolute, contains a parent traversal or is empty.
    UnsafePath(BString),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::DirtyTrackedState => write!(
                f,
                "staged or unstaged tracked changes exist; commit or stash them first"
            ),
            Refusal::UntrackedCollision(paths) => {
                write!(f, "untracked paths would be overwritten: {paths:?}")
            }
            Refusal::IgnoredCollision(paths) => {
                write!(f, "ignored paths would be overwritten: {paths:?}")
            }
            Refusal::TrackedLocalChange(paths) => {
                write!(f, "tracked paths have local modifications: {paths:?}")
            }
            Refusal::CaseAlias(paths) => {
                write!(f, "paths differ only by case on this filesystem: {paths:?}")
            }
            Refusal::SymlinkEscape(path) => {
                write!(
                    f,
                    "path would traverse a symlink outside the worktree: {path}"
                )
            }
            Refusal::ConflictedTargetIndex => {
                write!(f, "the target index contains unmerged conflict entries")
            }
            Refusal::BranchNotFound(name) => write!(f, "branch not found: {name}"),
            Refusal::NotALocalBranch(name) => write!(f, "not a local branch: {name}"),
            Refusal::HeadNotOnBranch => {
                write!(
                    f,
                    "HEAD must be a born symbolic reference to a local branch"
                )
            }
            Refusal::UnsafePath(path) => write!(f, "unsafe index path: {path}"),
        }
    }
}

/// A repository or index shape that the implementation deliberately rejects.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unsupported {
    /// The repository has no worktree.
    BareRepository,
    /// The repository is a linked worktree.
    LinkedWorktree,
    /// The repository is a submodule worktree.
    SubmoduleRepository,
    /// The index uses the sparse directory format.
    SparseIndex,
    /// The index uses the split-index format.
    SplitIndex,
    /// The base index has unmerged entries.
    UnmergedBaseIndex,
    /// A tracked submodule entry is involved.
    SubmoduleEntry(BString),
    /// A `.gitattributes` file differs between base and target indexes.
    AttributesChanged(BString),
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unsupported::BareRepository => write!(f, "bare repositories have no worktree"),
            Unsupported::LinkedWorktree => write!(f, "linked worktrees are not supported yet"),
            Unsupported::SubmoduleRepository => {
                write!(f, "submodule worktrees are not supported yet")
            }
            Unsupported::SparseIndex => write!(f, "sparse index is not supported"),
            Unsupported::SplitIndex => write!(f, "split index is not supported"),
            Unsupported::UnmergedBaseIndex => {
                write!(f, "the base index has unmerged entries")
            }
            Unsupported::SubmoduleEntry(path) => {
                write!(f, "submodule entry is not supported: {path}")
            }
            Unsupported::AttributesChanged(path) => write!(
                f,
                "attribute changes between base and target are not supported yet: {path}"
            ),
        }
    }
}

/// State known after a mutation started but did not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialOutcome {
    /// Paths whose mutation was confirmed by observation.
    pub applied: Vec<BString>,
    /// Paths that were never attempted.
    pub pending: Vec<BString>,
    /// Paths whose mutation was attempted but could not be confirmed.
    pub uncertain: Vec<BString>,
    /// Index replacement state.
    pub index: IndexState,
    /// HEAD state from the last reliable observation.
    pub head: HeadState,
    /// Human-readable stage and cause.
    pub detail: String,
}

/// Whether the index file was replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexState {
    /// The original index is still in place.
    Unchanged,
    /// The new index was committed.
    Replaced,
    /// The index write or commit failed in a way that leaves the state unclear.
    Unknown,
}

/// HEAD state after a failure, from observation where possible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadState {
    /// HEAD was observed unchanged.
    Unchanged,
    /// HEAD was observed on the target branch.
    Switched {
        from: Option<FullName>,
        to: FullName,
    },
    /// HEAD could not be reliably observed, or changed unexpectedly.
    Unknown,
}

impl fmt::Display for PartialOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} applied, {} pending, {} uncertain, index {:?}, HEAD {:?}: {}",
            self.applied.len(),
            self.pending.len(),
            self.uncertain.len(),
            self.index,
            self.head,
            self.detail
        )
    }
}
