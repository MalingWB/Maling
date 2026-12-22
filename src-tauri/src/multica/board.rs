//! Workspace permission shared by remote reads, the worker and local history.
//! No task data is cached here. The caller holds the current binding lock.

use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(crate) struct BoardAccess {
    generation: u64,
    sequence: u64,
    permissions: HashMap<String, Decision>,
}

enum Decision {
    Removed,
    Read { sequence: u64, denied: bool },
}

impl BoardAccess {
    fn bind(&mut self, generation: u64) {
        if self.generation != generation {
            *self = Self {
                generation,
                ..Self::default()
            };
        }
    }

    /// Called only for a successful authoritative membership refresh. A rejoin
    /// clears removal, not a separate refusal from the task service. Absent IDs
    /// still in the desktop projection are revoked again under the same lock.
    pub(crate) fn reconcile_memberships(&mut self, generation: u64, members: &HashSet<&str>) {
        self.bind(generation);
        self.permissions.retain(|workspace, decision| {
            members.contains(workspace.as_str()) && !matches!(decision, Decision::Removed)
        });
    }

    pub(crate) fn revoke_workspace(&mut self, generation: u64, workspace: &str) {
        self.bind(generation);
        self.permissions
            .insert(workspace.to_owned(), Decision::Removed);
    }

    pub(crate) fn is_inaccessible(&self, generation: u64, workspace: &str) -> bool {
        self.generation == generation
            && matches!(
                self.permissions.get(workspace),
                Some(Decision::Removed | Decision::Read { denied: true, .. })
            )
    }

    /// A fresh board request may recheck a service refusal, never a removal.
    pub(crate) fn may_probe(&self, generation: u64, workspace: &str) -> bool {
        self.generation != generation
            || !matches!(self.permissions.get(workspace), Some(Decision::Removed))
    }

    pub(crate) fn begin(&mut self, generation: u64) -> u64 {
        self.bind(generation);
        self.sequence += 1;
        self.sequence
    }

    /// Concurrent page/option/preview reads must not cancel one another. Only
    /// conclusive responses affect access, ordered by request start, not arrival.
    /// Returns whether the effective permission changed, not just the sequence.
    pub(crate) fn observe(&mut self, workspace: &str, sequence: u64, denied: bool) -> bool {
        let previous = match self.permissions.get(workspace) {
            Some(Decision::Removed) => return false,
            Some(Decision::Read {
                sequence: newer, ..
            }) if *newer >= sequence => return false,
            Some(Decision::Read { denied, .. }) => *denied,
            None => false,
        };
        self.permissions
            .insert(workspace.to_owned(), Decision::Read { sequence, denied });
        previous != denied
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_denial_cannot_override_a_newer_success() {
        let mut access = BoardAccess::default();
        let old = access.begin(3);
        let new = access.begin(3);
        access.observe("a", new, false);
        access.observe("a", old, true);
        assert!(!access.is_inaccessible(3, "a"));
    }

    #[test]
    fn membership_removal_and_service_denial_have_distinct_recovery_paths() {
        let mut access = BoardAccess::default();
        let old = access.begin(3);
        let denied = access.begin(3);
        access.revoke_workspace(3, "a");
        access.observe("a", old, false);
        assert!(access.is_inaccessible(3, "a"));
        assert!(!access.may_probe(3, "a"));
        access.observe("b", denied, true);
        access.observe("b", old, false);
        access.reconcile_memberships(3, &HashSet::from(["a", "b"]));
        assert!(!access.is_inaccessible(3, "a"));
        assert!(access.is_inaccessible(3, "b"));
        assert!(access.may_probe(3, "b"));
        let fresh = access.begin(3);
        access.observe("b", fresh, false);
        assert!(!access.is_inaccessible(3, "b"));
    }
}
