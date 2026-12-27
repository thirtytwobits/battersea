//! Copyright (c) Scott A Dixon
//!
//! The store: what an application implements over its own storage.
use crate::record::{Assignment, AssignmentId, Entry, EntryKey, PassName, Staged};
use async_trait::async_trait;
use battersea_failure::Failure;

/// An application's storage of entries, open assignments and staged outputs.
/// `contracts/work.md` states each operation's contract, and `conformance::run` checks an
/// implementation against it.
#[async_trait]
pub trait Store: Send + Sync {
    /// The entry under `key`.
    async fn entry(&self, key: &EntryKey) -> Result<Option<Entry>, Failure>;
    /// The entries of `pass`, in the store's order. The order is the same at every call.
    async fn entries(&self, pass: &PassName) -> Result<Vec<Entry>, Failure>;
    /// Writes `entry` under its key, replacing the entry there.
    async fn write(&self, entry: Entry) -> Result<(), Failure>;
    /// Removes the entries under `keys` in one atomic step, with any output staged for them,
    /// and takes the keys out of the open assignments that lease them. The assignments stay
    /// open, and the order of the other entries does not change. Returns the keys the store
    /// held an entry under, in the order given.
    async fn remove(&self, keys: &[EntryKey]) -> Result<Vec<EntryKey>, Failure>;

    /// Claims every entry `assignment` names with [`Entry::claim`] and holds the assignment
    /// open, in one atomic step that counts the claim. Where an entry is absent or neither
    /// waiting nor stale, nothing changes and the result is `false`.
    async fn claim(&self, assignment: &Assignment) -> Result<bool, Failure>;
    /// The claims the store has granted. The count never falls.
    async fn claims(&self) -> Result<u64, Failure>;
    /// The open assignment `id`.
    async fn assignment(&self, id: &AssignmentId) -> Result<Option<Assignment>, Failure>;
    /// The open assignments, in the order they were claimed.
    async fn assignments(&self) -> Result<Vec<Assignment>, Failure>;

    /// Holds `staged` against the open assignment `id`, after the outputs already staged. A
    /// later output for the same entry replaces the earlier one in its place.
    async fn stage(&self, id: &AssignmentId, staged: Staged) -> Result<(), Failure>;
    /// The outputs staged against the open assignment `id`, in staging order.
    async fn staged(&self, id: &AssignmentId) -> Result<Vec<Staged>, Failure>;
    /// Closes the open assignment `id`, discards its staged outputs and writes each of `entries`
    /// under its key, in one atomic step. `entries` are the assignment's entries as its ending
    /// leaves them, with the entries of other passes that the ending changes.
    async fn end(&self, id: &AssignmentId, entries: Vec<Entry>) -> Result<(), Failure>;
}

/// The failure of an operation on an assignment the store does not hold open.
pub fn not_open(id: &AssignmentId) -> Failure {
    Failure::local(
        "Assignment is not open.",
        battersea_failure::ErrorKind::InvalidRequest,
    )
    .with_context("assignment", id.to_string())
}
