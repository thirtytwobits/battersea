//! The store conformance suite on the in-memory store, and on stores that break a clause.
#![cfg(feature = "conformance")]
use async_trait::async_trait;
use battersea_failure::Failure;
use battersea_work::{
    conformance::{run, CASES},
    Assignment, AssignmentId, Ending, Entry, EntryKey, MemoryStore, PassName, Staged, Store,
};

#[tokio::test]
async fn the_in_memory_store_passes_every_case() {
    assert_eq!(run(|| async { MemoryStore::default() }).await, []);
}

/// A store that breaks one clause of the contract over the in-memory store.
struct Broken {
    store: MemoryStore,
    fault: Fault,
}
#[derive(Clone, Copy)]
enum Fault {
    /// A claim leases the entries it can and reports the claim granted.
    PartialClaim,
    /// A committed assignment completes its entries in the assignment's order.
    UnorderedCommit,
    /// An abandoned assignment keeps its entries leased.
    HeldRelease,
}

#[async_trait]
impl Store for Broken {
    async fn entry(&self, key: &EntryKey) -> Result<Option<Entry>, Failure> {
        self.store.entry(key).await
    }
    async fn entries(&self, pass: &PassName) -> Result<Vec<Entry>, Failure> {
        self.store.entries(pass).await
    }
    async fn write(&self, entry: Entry) -> Result<(), Failure> {
        self.store.write(entry).await
    }
    async fn claim(&self, assignment: &Assignment) -> Result<bool, Failure> {
        if !matches!(self.fault, Fault::PartialClaim) {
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
        self.store.assignment(id).await
    }
    async fn assignments(&self) -> Result<Vec<Assignment>, Failure> {
        self.store.assignments().await
    }
    async fn stage(&self, id: &AssignmentId, staged: Staged) -> Result<(), Failure> {
        self.store.stage(id, staged).await
    }
    async fn staged(&self, id: &AssignmentId) -> Result<Vec<Staged>, Failure> {
        self.store.staged(id).await
    }
    async fn end(&self, id: &AssignmentId, ending: Ending) -> Result<Vec<Entry>, Failure> {
        let leased = self.store.assignment(id).await?;
        let mut ended = self.store.end(id, ending).await?;
        match self.fault {
            Fault::UnorderedCommit => ended.sort_by(|left, right| left.key.cmp(&right.key)),
            Fault::HeldRelease if !ending.committed => {
                for entry in &mut ended {
                    entry.state = battersea_work::EntryState::Assigned;
                    entry.assigned = leased.as_ref().map(|assignment| battersea_work::Assigned {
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

#[tokio::test]
async fn a_store_that_breaks_a_clause_fails_with_its_case_named() {
    for (fault, expected) in [
        (Fault::PartialClaim, "claim"),
        (Fault::UnorderedCommit, "commit"),
        (Fault::HeldRelease, "abandon"),
    ] {
        let failures = run(|| async {
            Broken {
                store: MemoryStore::default(),
                fault,
            }
        })
        .await;
        let cases: Vec<_> = failures.iter().map(|failure| failure.case).collect();
        assert!(cases.contains(&expected), "{expected}: {failures:?}");
        assert!(cases.iter().all(|case| CASES.contains(case)));
    }
}
