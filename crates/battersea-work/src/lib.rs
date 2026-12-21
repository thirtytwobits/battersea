//! Copyright (c) Scott A Dixon
//!
//! The work coordinator: it assigns work to runs over time and collects what they return.
//! `contracts/work.md` defines its parts.
#![forbid(unsafe_code)]

#[cfg(feature = "conformance")]
pub mod conformance;
pub mod coordinator;
pub mod memory;
pub mod pass;
pub mod policy;
pub mod record;
pub mod store;

pub use coordinator::{Coordinator, Error, Outcome};
pub use memory::MemoryStore;
pub use pass::{Bounds, Pass, Shape};
pub use policy::{
    Any, Decision, DuePolicy, Evidence, Idle, Measures, Observation, OnChange, Standing, Threshold,
    Trigger,
};
pub use record::{
    Assigned, Assignment, AssignmentId, Cost, Counts, Digest, Done, Ending, Entry, EntryKey,
    EntryState, PassName, ScopeId, Staged, Subject, SubjectId, Unit,
};
pub use store::Store;

/// The codes of the coordinator's refusals.
pub mod codes {
    /// A set of passes that repeats a name, batches nothing or reduces a pass that is absent
    /// or reduces it in turn.
    pub const INVALID_PASS: &str = "work.invalid_pass";
    /// A pass the coordinator does not hold.
    pub const UNKNOWN_PASS: &str = "work.unknown_pass";
    /// A scope given to a map pass, or a subject to a reduce pass.
    pub const WRONG_UNIT: &str = "work.wrong_unit";
    /// An assignment that is not open.
    pub const UNKNOWN_ASSIGNMENT: &str = "work.unknown_assignment";
    /// An output staged for an entry its assignment does not lease.
    pub const NOT_ASSIGNED: &str = "work.not_assigned";
    /// The store failed.
    pub const STORE: &str = "work.store";
}
