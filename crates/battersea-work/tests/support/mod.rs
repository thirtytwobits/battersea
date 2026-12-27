//! Copyright (c) Scott A Dixon
//! The in-memory store with one operation altered.
#![allow(dead_code)]
use async_trait::async_trait;
use battersea_failure::Failure;
use battersea_work::{
    Assigned, Assignment, AssignmentId, Ending, Entry, EntryKey, EntryState, MemoryStore, PassName,
    Staged, Store,
};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use tokio::sync::Notify;

pub struct Altered {
    store: MemoryStore,
    alteration: Alteration,
    removed: Mutex<Vec<EntryKey>>,
}
#[derive(Clone)]
pub enum Alteration {
    /// A claim leases the entries it can and reports the claim granted.
    PartialClaim,
    /// A granted claim is not counted.
    UncountedClaim,
    /// A committed assignment completes its entries in the assignment's order.
    UnorderedCommit,
    /// An abandoned assignment keeps its entries leased.
    HeldRelease,
    /// An open assignment still names an entry that was removed.
    HeldLease,
    /// Staging waits for the signal before it holds the output.
    PausedStage(Arc<Notify>),
    /// Each listing of a pass's entries is counted.
    CountedEntries(Arc<AtomicU64>),
}
impl Altered {
    pub fn new(alteration: Alteration) -> Self {
        Self {
            store: MemoryStore::default(),
            alteration,
            removed: Mutex::default(),
        }
    }
}

#[async_trait]
impl Store for Altered {
    async fn entry(&self, key: &EntryKey) -> Result<Option<Entry>, Failure> {
        self.store.entry(key).await
    }
    async fn entries(&self, pass: &PassName) -> Result<Vec<Entry>, Failure> {
        if let Alteration::CountedEntries(listings) = &self.alteration {
            listings.fetch_add(1, Ordering::Relaxed);
        }
        self.store.entries(pass).await
    }
    async fn write(&self, entry: Entry) -> Result<(), Failure> {
        self.store.write(entry).await
    }
    async fn remove(&self, key: &EntryKey) -> Result<bool, Failure> {
        self.removed.lock().unwrap().push(key.clone());
        self.store.remove(key).await
    }
    async fn claims(&self) -> Result<u64, Failure> {
        match self.alteration {
            Alteration::UncountedClaim => Ok(0),
            _ => self.store.claims().await,
        }
    }
    async fn claim(&self, assignment: &Assignment) -> Result<bool, Failure> {
        if !matches!(self.alteration, Alteration::PartialClaim) {
            return self.store.claim(assignment).await;
        }
        for key in &assignment.entries {
            if let Some(mut entry) = self.store.entry(key).await? {
                entry.claim(&assignment.id, assignment.assigned_at);
                self.store.write(entry).await?;
            }
        }
        Ok(true)
    }
    async fn assignment(&self, id: &AssignmentId) -> Result<Option<Assignment>, Failure> {
        let mut open = self.store.assignment(id).await?;
        if let (Alteration::HeldLease, Some(open)) = (&self.alteration, &mut open) {
            open.entries.extend(self.removed.lock().unwrap().clone());
        }
        Ok(open)
    }
    async fn assignments(&self) -> Result<Vec<Assignment>, Failure> {
        self.store.assignments().await
    }
    async fn stage(&self, id: &AssignmentId, staged: Staged) -> Result<(), Failure> {
        if let Alteration::PausedStage(resume) = &self.alteration {
            resume.notified().await;
        }
        self.store.stage(id, staged).await
    }
    async fn staged(&self, id: &AssignmentId) -> Result<Vec<Staged>, Failure> {
        self.store.staged(id).await
    }
    async fn end(&self, id: &AssignmentId, ending: Ending) -> Result<Vec<Entry>, Failure> {
        let leased = self.store.assignment(id).await?;
        let mut ended = self.store.end(id, ending).await?;
        match self.alteration {
            Alteration::UnorderedCommit => ended.sort_by(|left, right| left.key.cmp(&right.key)),
            Alteration::HeldRelease if !ending.committed => {
                for entry in &mut ended {
                    entry.state = EntryState::Assigned;
                    entry.assigned = leased.as_ref().map(|assignment| Assigned {
                        assignment: assignment.id.clone(),
                        at: assignment.assigned_at,
                        digest: entry.digest.clone(),
                    });
                    self.store.write(entry.clone()).await?;
                }
            }
            _ => {}
        }
        Ok(ended)
    }
}
