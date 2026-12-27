//! Copyright (c) Scott A Dixon
//!
//! A store in memory, for tests and for hosts without storage.
use crate::{
    record::{Assignment, AssignmentId, Ending, Entry, EntryKey, PassName, Staged},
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
        let mut held = self.held();
        match held.entry_mut(&entry.key) {
            Some(existing) => *existing = entry,
            None => held.entries.push(entry),
        }
        Ok(())
    }
    async fn remove(&self, key: &EntryKey) -> Result<bool, Failure> {
        let mut held = self.held();
        let Some(position) = held.entries.iter().position(|entry| &entry.key == key) else {
            return Ok(false);
        };
        held.entries.remove(position);
        for (assignment, outputs) in &mut held.open {
            assignment.entries.retain(|leased| leased != key);
            outputs.retain(|output| &output.key != key);
        }
        Ok(true)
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
            if let Some(existing) = held.entry_mut(&entry.key) {
                *existing = entry;
            }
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
    async fn end(&self, id: &AssignmentId, ending: Ending) -> Result<Vec<Entry>, Failure> {
        let mut held = self.held();
        let position = held
            .open
            .iter()
            .position(|(assignment, _)| &assignment.id == id)
            .ok_or_else(|| not_open(id))?;
        let (assignment, outputs) = held.open.remove(position);
        let mut ended = vec![];
        if ending.committed {
            for output in &outputs {
                if let Some(entry) = held.entry_mut(&output.key) {
                    entry.complete(output, &assignment.recipe, ending.at);
                    ended.push(entry.clone());
                }
            }
        }
        for key in &assignment.entries {
            if ending.committed && outputs.iter().any(|output| &output.key == key) {
                continue;
            }
            if let Some(entry) = held.entry_mut(key) {
                entry.release(ending.max_attempts);
                ended.push(entry.clone());
            }
        }
        Ok(ended)
    }
}
