//! The store conformance suite on the in-memory store, and on stores that break a clause.
#![cfg(feature = "conformance")]
mod support;

use battersea_work::{
    conformance::{run, CASES},
    MemoryStore,
};
use support::{Alteration, Altered};

#[tokio::test]
async fn the_in_memory_store_passes_every_case() {
    assert_eq!(run(|| async { MemoryStore::default() }).await, []);
}

#[tokio::test]
async fn a_store_that_breaks_a_clause_fails_with_its_case_named() {
    for (alteration, expected) in [
        (Alteration::PartialClaim, "claim"),
        (Alteration::UncountedClaim, "claim"),
        (Alteration::PartialEnding, "end"),
        (Alteration::HeldAssignment, "closed"),
        (Alteration::HeldLease, "remove"),
        (Alteration::PartialRemoval, "remove"),
    ] {
        let failures = run(|| async { Altered::new(alteration.clone()) }).await;
        let cases: Vec<_> = failures.iter().map(|failure| failure.case).collect();
        assert!(cases.contains(&expected), "{expected}: {failures:?}");
        assert!(cases.iter().all(|case| CASES.contains(case)));
    }
}
