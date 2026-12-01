//! State enums for every entity. Stored as TEXT in SQLite; `as_str`/`parse` are the only codec.
//! Valid transitions are declared here as data so `tine-state` can enforce them and tests
//! can enumerate every edge.

use serde::{Deserialize, Serialize};

macro_rules! str_enum {
    ($name:ident { $($v:ident),* $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name { $($v),* }
        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$v),*];
            pub fn as_str(self) -> &'static str { match self { $($name::$v => stringify!($v)),* } }
            pub fn parse(s: &str) -> Option<Self> { match s { $(stringify!($v) => Some($name::$v),)* _ => None } }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.pad(self.as_str()) }
        }
    };
}

str_enum!(RepoState {
    Registering,
    Active
});
str_enum!(BaseState {
    Pending,
    Cloning,
    Preparing,
    Warming,
    Sealing,
    Ready,
    Retired,
    Deleting,
    Failed
});
str_enum!(ForkState {
    Pending,
    Cloning,
    Branching,
    Scrubbing,
    Hooking,
    Ready,
    Broken,
    Failed,
    Deleting,
    Trashed
});
str_enum!(OpState {
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Abandoned
});

// Detail carried by a fork state. Only certain (state, detail) pairs are valid,
// see [`ForkState::valid_detail`]; the DB enforces the same with a CHECK.
str_enum!(ForkDetail {
    None,
    HooksOk,
    HooksSkipped,
    HooksFailed,
    FolderDamaged,
    BaseMissing,
    Interrupted,
    FolderMissing,
});

// Base source used to build it.
str_enum!(BaseSource { Worktree, Pristine });

impl BaseState {
    pub fn is_live(self) -> bool {
        !matches!(self, BaseState::Failed | BaseState::Deleting)
    }
    pub fn is_intermediate(self) -> bool {
        matches!(
            self,
            BaseState::Pending
                | BaseState::Cloning
                | BaseState::Preparing
                | BaseState::Warming
                | BaseState::Sealing
                | BaseState::Deleting
        )
    }
    pub fn next_allowed(self) -> &'static [BaseState] {
        use BaseState::*;
        match self {
            Pending => &[Cloning, Failed],
            Cloning => &[Preparing, Failed],
            Preparing => &[Warming, Failed],
            Warming => &[Sealing, Failed],
            Sealing => &[Ready, Failed],
            Ready => &[Retired, Deleting],
            Retired => &[Ready, Deleting],
            Failed => &[Deleting],
            Deleting => &[],
        }
    }
}

impl ForkState {
    pub fn is_intermediate(self) -> bool {
        matches!(
            self,
            ForkState::Pending
                | ForkState::Cloning
                | ForkState::Branching
                | ForkState::Scrubbing
                | ForkState::Hooking
                | ForkState::Deleting
                | ForkState::Trashed
        )
    }
    pub fn next_allowed(self) -> &'static [ForkState] {
        use ForkState::*;
        match self {
            Pending => &[Cloning, Failed],
            Cloning => &[Branching, Failed],
            Branching => &[Scrubbing, Failed, Broken],
            Scrubbing => &[Hooking, Ready, Broken],
            Hooking => &[Ready, Broken],
            Ready => &[Deleting, Broken, Scrubbing],
            Broken => &[Deleting, Scrubbing],
            Failed => &[Deleting, Pending],
            Deleting => &[Trashed],
            Trashed => &[],
        }
    }
    pub fn valid_detail(self) -> &'static [ForkDetail] {
        use ForkDetail as D;
        match self {
            ForkState::Ready => &[D::HooksOk, D::HooksSkipped],
            ForkState::Broken => &[D::HooksFailed, D::FolderDamaged, D::BaseMissing],
            ForkState::Failed => &[D::Interrupted, D::FolderMissing, D::None],
            _ => &[D::None],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        for s in ForkState::ALL {
            assert_eq!(ForkState::parse(s.as_str()), Some(*s));
            assert!(!s.valid_detail().is_empty());
        }
        for s in BaseState::ALL {
            assert_eq!(BaseState::parse(s.as_str()), Some(*s));
        }
    }
    #[test]
    fn every_fork_state_reaches_terminal() {
        // From any state there's a path to Trashed (deletion always possible eventually).
        for s in ForkState::ALL {
            let mut seen = vec![*s];
            let mut i = 0;
            while i < seen.len() {
                for n in seen[i].next_allowed() {
                    if !seen.contains(n) {
                        seen.push(*n);
                    }
                }
                i += 1;
            }
            assert!(
                seen.contains(&ForkState::Trashed),
                "{s} cannot reach Trashed"
            );
        }
    }
}
