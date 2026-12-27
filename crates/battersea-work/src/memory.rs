//! Copyright (c) Scott A Dixon
//!
//! A store in memory, for tests and for hosts without storage.
use crate::{
    record::{Assignment, AssignmentId, Entry, EntryKey, PassName, Staged},
    store::{not_open, Store},
};
use async_trait::async_trait;
use battersea_failure::Failure;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// A [`Store`] in memory. Its order is the order entries were first written.
#[derive(Debug, Default)]
pub struct MemoryStore {
    held: Mutex<Held>,
}
#[derive(Debug, Default)]
struct Held {
    entries: Vec<Entry>,
    open: Vec<(Assignment, Vec<Staged>)>,
    claims: u64,
}
impl Held {
    fn entry_mut(&mut self, key: &EntryKey) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|entry| &entry.key == key)
    }
    fn write(&mut self, entry: Entry) {
        match self.entry_mut(&entry.key) {
            Some(existing) => *existing = entry,
            None => self.entries.push(entry),
        }
    }
}
impl MemoryStore {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl Store for MemoryStore {
    async fn entry(&self, key: &EntryKey) -> Result<Option<Entry>, Failure> {
        Ok(self.held().entry_mut(key).cloned())
    }
    async fn entries(&self, pass: &PassName) -> Result<Vec<Entry>, Failure> {
        Ok(self
            .held()
            .entries
            .iter()
            .filter(|entry| &entry.key.pass == pass)
            .cloned()
            .collect())
    }
    async fn write(&self, entry: Entry) -> Result<(), Failure> {
        self.held().write(entry);
        Ok(())
    }
    async fn remove(&self, keys: &[EntryKey]) -> Result<Vec<EntryKey>, Failure> {
        let mut held = self.held();
        let mut removed = keys.to_vec();
        removed.retain(|key| held.entry_mut(key).is_some());
        held.entries.retain(|entry| !removed.contains(&entry.key));
        for (assignment, outputs) in &mut held.open {
            assignment
                .entries
                .retain(|leased| !removed.contains(leased));
            outputs.retain(|output| !removed.contains(&output.key));
        }
        Ok(removed)
    }
    async fn claim(&self, assignment: &Assignment) -> Result<bool, Failure> {
        let mut held = self.held();
        let mut claimed = Vec::with_capacity(assignment.entries.len());
        for key in &assignment.entries {
            let Some(mut entry) = held.entry_mut(key).cloned() else {
                return Ok(false);
            };
            if !entry.claim(&assignment.id, assignment.assigned_at) {
                return Ok(false);
            }
            claimed.push(entry);
        }
        for entry in claimed {
            held.write(entry);
        }
        held.open.push((assignment.clone(), vec![]));
        held.claims += 1;
        Ok(true)
    }
    async fn claims(&self) -> Result<u64, Failure> {
        Ok(self.held().claims)
    }
    async fn assignment(&self, id: &AssignmentId) -> Result<Option<Assignment>, Failure> {
        Ok(self
            .held()
            .open
            .iter()
            .find(|(assignment, _)| &assignment.id == id)
            .map(|(assignment, _)| assignment.clone()))
    }
    async fn assignments(&self) -> Result<Vec<Assignment>, Failure> {
        Ok(self
            .held()
            .open
            .iter()
            .map(|(assignment, _)| assignment.clone())
            .collect())
    }
    async fn stage(&self, id: &AssignmentId, staged: Staged) -> Result<(), Failure> {
        let mut held = self.held();
        let (_, outputs) = held
            .open
            .iter_mut()
            .find(|(assignment, _)| &assignment.id == id)
            .ok_or_else(|| not_open(id))?;
        match outputs.iter_mut().find(|output| output.key == staged.key) {
            Some(output) => *output = staged,
            None => outputs.push(staged),
        }
        Ok(())
    }
    async fn staged(&self, id: &AssignmentId) -> Result<Vec<Staged>, Failure> {
        self.held()
            .open
            .iter()
            .find(|(assignment, _)| &assignment.id == id)
            .map(|(_, outputs)| outputs.clone())
            .ok_or_else(|| not_open(id))
    }
    async fn end(&self, id: &AssignmentId, entries: Vec<Entry>) -> Result<(), Failure> {
        let mut held = self.held();
        let position = held
            .open
            .iter()
            .position(|(assignment, _)| &assignment.id == id)
            .ok_or_else(|| not_open(id))?;
        held.open.remove(position);
        for entry in entries {
            held.write(entry);
        }
        Ok(())
    }
}
