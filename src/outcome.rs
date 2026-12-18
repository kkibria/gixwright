//! Successful transition results.

use gix::bstr::BString;
use gix::refs::FullName;

/// What happened to HEAD.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HeadDisposition {
    /// HEAD was not part of the operation (merge result application).
    Unchanged,
    /// The requested branch was already checked out; nothing was written.
    AlreadyOn { branch: FullName },
    /// HEAD was moved to the target branch as the final mutation.
    Switched {
        from: Option<FullName>,
        to: FullName,
    },
}

/// A completed transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransitionOutcome {
    /// HEAD disposition.
    pub head: HeadDisposition,
    /// Paths created, updated or removed, in application order.
    pub applied: Vec<BString>,
    /// Paths left untouched because they were unrelated to the transition.
    pub preserved: Vec<BString>,
}
