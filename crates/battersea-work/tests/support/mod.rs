//! Copyright (c) Scott A Dixon
//! The in-memory store with one operation altered.
#![allow(dead_code)]
use async_trait::async_trait;
use battersea_failure::{ErrorKind, Failure};
use battersea_work::{
    Assignment, AssignmentId, Entry, EntryKey, MemoryStore, PassName, Staged, Store,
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
    /// An ending writes only the entries the store holds already.
    PartialEnding,
    /// An assignment that ended is still open.
    HeldAssignment,
    /// An open assignment still names an entry that was removed.
    HeldLease,
    /// Only the first of the entries to remove is removed.
    PartialRemoval,
    /// Staging waits for the signal before it holds the output.
    PausedStage(Arc<Notify>),
    /// Each listing of a pass's entries is counted.
    CountedEntries(Arc<AtomicU64>),
    /// The call of this number from now fails and changes nothing. Zero fails none.
    FailedCall(Arc<AtomicU64>),
}
impl Altered {
    pub fn new(alteration: Alteration) -> Self {
        Self {
            store: MemoryStore::default(),
            alteration,
            removed: Mutex::default(),
        }
    }
    /// Counts a call, and refuses the one that is to fail.
    fn call(&self) -> Result<(), Failure> {
        let Alteration::FailedCall(remaining) = &self.alteration else {
            return Ok(());
        };
        let counted = remaining.load(Ordering::Relaxed);
        remaining.store(counted.saturating_sub(1), Ordering::Relaxed);
        match counted {
            1 => Err(Failure::local("Store failed.", ErrorKind::InvalidRequest)),
            _ => Ok(()),
        }
    }
}

#[async_trait]
impl Store for Altered {
    async fn entry(&self, key: &EntryKey) -> Result<Option<Entry>, Failure> {
        self.call()?;
        self.store.entry(key).await
    }
    async fn entries(&self, pass: &PassName) -> Result<Vec<Entry>, Failure> {
        self.call()?;
        if let Alteration::CountedEntries(listings) = &self.alteration {
            listings.fetch_add(1, Ordering::Relaxed);
        }
        self.store.entries(pass).await
    }
    async fn write(&self, entry: Entry) -> Result<(), Failure> {
        self.call()?;
        self.store.write(entry).await
    }
    async fn remove(&self, keys: &[EntryKey]) -> Result<Vec<EntryKey>, Failure> {
        self.call()?;
        self.removed.lock().unwrap().extend_from_slice(keys);
        match self.alteration {
            Alteration::PartialRemoval => self.store.remove(&keys[..keys.len().min(1)]).await,
            _ => self.store.remove(keys).await,
        }
    }
    async fn claims(&self) -> Result<u64, Failure> {
        self.call()?;
        match self.alteration {
            Alteration::UncountedClaim => Ok(0),
            _ => self.store.claims().await,
        }
    }
    async fn claim(&self, assignment: &Assignment) -> Result<bool, Failure> {
        self.call()?;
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
        self.call()?;
        let mut open = self.store.assignment(id).await?;
        if let (Alteration::HeldLease, Some(open)) = (&self.alteration, &mut open) {
            open.entries.extend(self.removed.lock().unwrap().clone());
        }
        Ok(open)
    }
    async fn assignments(&self) -> Result<Vec<Assignment>, Failure> {
        self.call()?;
        self.store.assignments().await
    }
    async fn stage(&self, id: &AssignmentId, staged: Staged) -> Result<(), Failure> {
        self.call()?;
        if let Alteration::PausedStage(resume) = &self.alteration {
            resume.notified().await;
        }
        self.store.stage(id, staged).await
    }
    async fn staged(&self, id: &AssignmentId) -> Result<Vec<Staged>, Failure> {
        self.call()?;
        self.store.staged(id).await
    }
    async fn end(&self, id: &AssignmentId, mut entries: Vec<Entry>) -> Result<(), Failure> {
        self.call()?;
        match self.alteration {
            Alteration::PartialEnding => {
                let mut held = vec![];
                for entry in entries {
                    if self.store.entry(&entry.key).await?.is_some() {
                        held.push(entry);
                    }
                }
                entries = held;
            }
            Alteration::HeldAssignment => {
                for entry in entries {
                    self.store.write(entry).await?;
                }
                return Ok(());
            }
            _ => {}
        }
        self.store.end(id, entries).await
    }
}
