//! Copyright (c) Scott A Dixon
//!
//! The store conformance suite: the cases every [`Store`] passes.
use crate::{
    policy::Evidence,
    record::{
        Assignment, AssignmentId, Cost, Digest, Ending, Entry, EntryKey, EntryState, PassName,
        Staged,
    },
    store::Store,
};
use std::future::Future;

/// A case a store failed, with what the case found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseFailure {
    pub case: &'static str,
    pub message: String,
}
impl std::fmt::Display for CaseFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.case, self.message)
    }
}

/// The suite's cases, in the order [`run`] plays them.
pub const CASES: &[&str] = &[
    "entries", "claim", "stage", "commit", "abandon", "closed", "remove",
];

const PASS: &str = "conformance";
const SCOPE: &str = "scope";
const AT: Option<u64> = Some(1_700_000_000_000);

fn key(subject: &str) -> EntryKey {
    EntryKey::subject(PASS, SCOPE, subject)
}
fn due(subject: &str) -> Entry {
    let digest = Some(Digest::of([subject]));
    Entry::due(key(subject), digest, Evidence::direct(), AT)
}
fn assignment(id: &str, subjects: &[&str]) -> Assignment {
    Assignment {
        id: id.into(),
        pass: PASS.into(),
        scope: SCOPE.into(),
        entries: subjects.iter().map(|subject| key(subject)).collect(),
        recipe: Digest::of(["recipe"]),
        assigned_at: AT,
        expires_at: None,
    }
}
fn staged(subject: &str, output: &str) -> Staged {
    Staged {
        key: key(subject),
        output: Digest::of([output]),
        cost: Cost {
            input_tokens: 5,
            output_tokens: 2,
        },
    }
}
fn ending(committed: bool) -> Ending {
    Ending {
        committed,
        at: AT,
        max_attempts: None,
    }
}

macro_rules! check {
    ($condition:expr, $($message:tt)+) => {
        if !$condition {
            return Err(format!($($message)+));
        }
    };
}

/// Plays every case against a store `fresh` supplies empty, and returns the cases that failed.
pub async fn run<S, F, Fut>(fresh: F) -> Vec<CaseFailure>
where
    S: Store,
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
{
    let mut failures = vec![];
    for case in CASES {
        let store = fresh().await;
        let played = match *case {
            "entries" => entries(&store).await,
            "claim" => claim(&store).await,
            "stage" => stage(&store).await,
            "commit" => commit(&store).await,
            "abandon" => abandon(&store).await,
            "closed" => closed(&store).await,
            _ => remove(&store).await,
        };
        if let Err(message) = played {
            failures.push(CaseFailure { case, message });
        }
    }
    failures
}

async fn seed<S: Store>(store: &S, subjects: &[&str]) -> Result<(), String> {
    for subject in subjects {
        store.write(due(subject)).await.map_err(text)?;
    }
    Ok(())
}
/// The keys of the case's pass, in the store's order.
async fn keys<S: Store>(store: &S) -> Result<Vec<EntryKey>, String> {
    let entries = store.entries(&PASS.into()).await.map_err(text)?;
    Ok(entries.into_iter().map(|entry| entry.key).collect())
}
async fn states<S: Store>(store: &S) -> Result<Vec<EntryState>, String> {
    Ok(store
        .entries(&PASS.into())
        .await
        .map_err(text)?
        .iter()
        .map(|entry| entry.state)
        .collect())
}
fn text(failure: battersea_failure::Failure) -> String {
    failure.to_string()
}

/// An entry reads back as written, a write replaces it in place, and a pass lists its own
/// entries in one order.
async fn entries<S: Store>(store: &S) -> Result<(), String> {
    check!(
        store.entry(&key("a")).await.map_err(text)?.is_none(),
        "an empty store holds an entry"
    );
    seed(store, &["b", "a", "c"]).await?;
    let mut elsewhere = due("a");
    elsewhere.key.pass = PassName::from("another");
    store.write(elsewhere.clone()).await.map_err(text)?;
    check!(
        store.entry(&key("a")).await.map_err(text)? == Some(due("a")),
        "an entry does not read back as written"
    );
    let listed = store.entries(&PASS.into()).await.map_err(text)?;
    check!(
        listed.len() == 3 && listed.iter().all(|entry| entry.key.pass.as_str() == PASS),
        "a pass lists {} entries of 3, or another pass's",
        listed.len()
    );
    let order = keys(store).await?;
    let mut replaced = due("a");
    replaced.digest = Some(Digest::of(["replaced"]));
    store.write(replaced.clone()).await.map_err(text)?;
    let relisted = store.entries(&PASS.into()).await.map_err(text)?;
    check!(
        keys(store).await? == order,
        "replacing an entry changed the store's order"
    );
    check!(
        relisted.contains(&replaced) && !relisted.contains(&due("a")),
        "a write did not replace the entry under its key"
    );
    check!(
        store.entry(&elsewhere.key).await.map_err(text)? == Some(elsewhere),
        "a write reached another pass's entry"
    );
    Ok(())
}

/// A claim leases every entry it names or none, an entry is leased once, and the store counts
/// the claims it grants.
async fn claim<S: Store>(store: &S) -> Result<(), String> {
    seed(store, &["a", "b", "c"]).await?;
    let granted = store.claims().await.map_err(text)?;
    let first = assignment("first", &["a", "b"]);
    check!(
        store.claim(&first).await.map_err(text)?,
        "a claim of waiting entries was refused"
    );
    let claimed = store
        .entry(&key("a"))
        .await
        .map_err(text)?
        .ok_or("a claimed entry is gone")?;
    let lease = claimed
        .assigned
        .clone()
        .ok_or("a claimed entry carries no lease")?;
    check!(
        claimed.state == EntryState::Assigned
            && lease.assignment == first.id
            && lease.at == AT
            && lease.digest == claimed.digest
            && claimed.attempts == 1,
        "a claimed entry is {claimed:?}"
    );

    // An overlapping claim, and one of an absent entry, change nothing.
    for (id, subjects) in [("overlapping", ["b", "c"]), ("absent", ["c", "d"])] {
        let refused = assignment(id, &subjects);
        check!(
            !store.claim(&refused).await.map_err(text)?,
            "the {id} claim was granted"
        );
        check!(
            store.assignment(&refused.id).await.map_err(text)?.is_none(),
            "the refused {id} claim is open"
        );
    }
    check!(
        states(store).await?
            == [
                EntryState::Assigned,
                EntryState::Assigned,
                EntryState::Waiting
            ],
        "a refused claim changed an entry"
    );
    check!(
        store.claims().await.map_err(text)? == granted + 1,
        "a granted claim is not counted, or a refused one is"
    );

    let second = assignment("second", &["c"]);
    check!(
        store.claim(&second).await.map_err(text)?,
        "a claim of the entry left was refused"
    );
    check!(
        store.claims().await.map_err(text)? == granted + 2,
        "a second granted claim is not counted"
    );
    check!(
        store.assignments().await.map_err(text)? == [first.clone(), second],
        "open assignments are not listed in the order claimed"
    );
    check!(
        store.assignment(&first.id).await.map_err(text)? == Some(first),
        "an open assignment does not read back as claimed"
    );
    Ok(())
}

/// Outputs are held in staging order, and a later output for an entry replaces the earlier
/// in its place.
async fn stage<S: Store>(store: &S) -> Result<(), String> {
    seed(store, &["a", "b"]).await?;
    let open = assignment("open", &["a", "b"]);
    store.claim(&open).await.map_err(text)?;
    check!(
        store.staged(&open.id).await.map_err(text)?.is_empty(),
        "a new assignment holds staged outputs"
    );
    for output in [
        staged("b", "first"),
        staged("a", "second"),
        staged("b", "third"),
    ] {
        store.stage(&open.id, output).await.map_err(text)?;
    }
    check!(
        store.staged(&open.id).await.map_err(text)?
            == [staged("b", "third"), staged("a", "second")],
        "staged outputs are not held in staging order with the later output in place"
    );
    check!(
        states(store).await? == [EntryState::Assigned, EntryState::Assigned],
        "staging changed an entry"
    );
    Ok(())
}

/// A committed assignment completes its staged entries in staging order and releases the
/// rest.
async fn commit<S: Store>(store: &S) -> Result<(), String> {
    seed(store, &["a", "b", "c"]).await?;
    let open = assignment("open", &["a", "b", "c"]);
    store.claim(&open).await.map_err(text)?;
    for output in [staged("b", "output b"), staged("a", "output a")] {
        store.stage(&open.id, output).await.map_err(text)?;
    }
    let ended = store.end(&open.id, ending(true)).await.map_err(text)?;
    let order: Vec<_> = ended
        .iter()
        .map(|entry| (entry.key.clone(), entry.state))
        .collect();
    check!(
        order
            == [
                (key("b"), EntryState::Done),
                (key("a"), EntryState::Done),
                (key("c"), EntryState::Waiting)
            ],
        "a committed assignment ended as {order:?}"
    );
    let done = ended[0]
        .done
        .clone()
        .ok_or("a completed entry holds no output")?;
    check!(
        done.output == Digest::of(["output b"])
            && done.recipe == open.recipe
            && done.digest == ended[0].digest
            && done.at == AT
            && done.cost == staged("b", "").cost
            && ended[0].assigned.is_none()
            && ended[0].attempts == 0,
        "a completed entry is {:?}",
        ended[0]
    );
    check!(
        ended[2].assigned.is_none() && ended[2].attempts == 1,
        "a released entry is {:?}",
        ended[2]
    );
    for entry in &ended {
        check!(
            store.entry(&entry.key).await.map_err(text)?.as_ref() == Some(entry),
            "an ended entry was not written"
        );
    }
    Ok(())
}

/// An abandoned assignment completes nothing, and a released entry is waiting, stale with
/// the output it holds, or failed at its pass's attempts.
async fn abandon<S: Store>(store: &S) -> Result<(), String> {
    seed(store, &["a", "b"]).await?;
    let first = assignment("first", &["a"]);
    store.claim(&first).await.map_err(text)?;
    store
        .stage(&first.id, staged("a", "kept"))
        .await
        .map_err(text)?;
    store.end(&first.id, ending(true)).await.map_err(text)?;
    let mut stale = store
        .entry(&key("a"))
        .await
        .map_err(text)?
        .ok_or("a done entry is gone")?;
    stale.make_due(Evidence::direct(), AT);
    store.write(stale).await.map_err(text)?;

    let second = assignment("second", &["a", "b"]);
    check!(
        store.claim(&second).await.map_err(text)?,
        "a claim of a stale entry was refused"
    );
    store
        .stage(&second.id, staged("a", "abandoned"))
        .await
        .map_err(text)?;
    let ended = store.end(&second.id, ending(false)).await.map_err(text)?;
    let order: Vec<_> = ended
        .iter()
        .map(|entry| (entry.key.clone(), entry.state))
        .collect();
    check!(
        order
            == [
                (key("a"), EntryState::Stale),
                (key("b"), EntryState::Waiting)
            ],
        "an abandoned assignment ended as {order:?}"
    );
    check!(
        ended[0].done.as_ref().map(|done| &done.output) == Some(&Digest::of(["kept"])),
        "an abandoned assignment replaced the output a stale entry held"
    );

    let third = assignment("third", &["b"]);
    store.claim(&third).await.map_err(text)?;
    let limit = Ending {
        max_attempts: Some(2),
        ..ending(false)
    };
    let ended = store.end(&third.id, limit).await.map_err(text)?;
    check!(
        ended.len() == 1 && ended[0].state == EntryState::Failed && ended[0].attempts == 2,
        "an entry released at its pass's attempts is {:?}",
        ended.first()
    );
    Ok(())
}

/// An ended assignment is closed: it is not listed and takes no further operation.
async fn closed<S: Store>(store: &S) -> Result<(), String> {
    seed(store, &["a"]).await?;
    let open = assignment("open", &["a"]);
    store.claim(&open).await.map_err(text)?;
    store.end(&open.id, ending(false)).await.map_err(text)?;
    check!(
        store.assignment(&open.id).await.map_err(text)?.is_none()
            && store.assignments().await.map_err(text)?.is_empty(),
        "an ended assignment is open"
    );
    for id in [open.id.clone(), AssignmentId::from("never claimed")] {
        check!(
            store.stage(&id, staged("a", "late")).await.is_err(),
            "an output was staged against {id}, which is not open"
        );
        check!(
            store.staged(&id).await.is_err(),
            "{id}, which is not open, lists staged outputs"
        );
        check!(
            store.end(&id, ending(true)).await.is_err(),
            "{id}, which is not open, ended"
        );
    }
    check!(
        states(store).await? == [EntryState::Waiting],
        "an operation on a closed assignment changed an entry"
    );
    Ok(())
}

/// A removed entry goes with its lease and its staged output, and the rest of the store stays
/// as it was.
async fn remove<S: Store>(store: &S) -> Result<(), String> {
    check!(
        !store.remove(&key("a")).await.map_err(text)?,
        "an entry was removed from an empty store"
    );
    seed(store, &["b", "a", "c", "d"]).await?;
    let mut elsewhere = due("a");
    elsewhere.key.pass = PassName::from("another");
    store.write(elsewhere.clone()).await.map_err(text)?;
    let open = assignment("open", &["a", "b"]);
    store.claim(&open).await.map_err(text)?;
    for output in [staged("a", "output a"), staged("b", "output b")] {
        store.stage(&open.id, output).await.map_err(text)?;
    }
    let granted = store.claims().await.map_err(text)?;
    let mut order = keys(store).await?;
    order.retain(|held| held != &key("a"));

    check!(
        store.remove(&key("a")).await.map_err(text)?,
        "a leased entry was not removed"
    );
    check!(
        store.entry(&key("a")).await.map_err(text)?.is_none(),
        "a removed entry reads back"
    );
    check!(
        keys(store).await? == order,
        "removing an entry changed the order of the others"
    );
    check!(
        store.entry(&elsewhere.key).await.map_err(text)? == Some(elsewhere),
        "a removal reached another pass's entry"
    );
    let left = store.assignment(&open.id).await.map_err(text)?;
    check!(
        left == Some(assignment("open", &["b"])),
        "the assignment that leased a removed entry is {left:?}"
    );
    check!(
        store.staged(&open.id).await.map_err(text)? == [staged("b", "output b")],
        "a removal kept the entry's staged output or discarded another's"
    );
    check!(
        !store.remove(&key("a")).await.map_err(text)?,
        "an entry was removed twice"
    );

    // An entry written again under the key is not the assignment's.
    store.write(due("a")).await.map_err(text)?;
    let ended = store.end(&open.id, ending(true)).await.map_err(text)?;
    check!(
        ended.len() == 1 && ended[0].key == key("b") && ended[0].state == EntryState::Done,
        "an assignment whose entry was removed ended as {ended:?}"
    );
    check!(
        store.entry(&key("a")).await.map_err(text)? == Some(due("a")),
        "an assignment ended an entry written after its own was removed"
    );
    check!(
        store.claims().await.map_err(text)? == granted,
        "the count of claims changed without a claim"
    );
    Ok(())
}
