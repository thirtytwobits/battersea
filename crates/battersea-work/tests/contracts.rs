//! The clauses of `contracts/work.md`, on the in-memory store and a manual clock.
mod support;

use battersea_model::ManualClock;
use battersea_work::{
    codes, Any, Assignment, Bounds, Coordinator, Cost, Counts, Decision, Digest, Entry, EntryKey,
    EntryState, Error, Idle, MemoryStore, Observation, OnChange, Outcome, Pass, PassName, ScopeId,
    Staged, Store, Subject, Threshold, Trigger,
};
use futures_util::FutureExt;
use std::{
    pin::pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use support::{Alteration, Altered};
use tokio::sync::Notify;

const EPOCH_MS: u64 = 1_700_000_000_000;

fn clock() -> Arc<ManualClock> {
    Arc::new(ManualClock::new(EPOCH_MS))
}

fn coordinator(clock: &Arc<ManualClock>, passes: Vec<Pass>) -> Coordinator<MemoryStore> {
    Coordinator::new(MemoryStore::default(), clock.clone(), passes).unwrap()
}

fn recipe(name: &str) -> Digest {
    Digest::of(["recipe", name])
}

fn subject(scope: &str, id: &str, content: &str) -> Subject {
    Subject {
        scope: scope.into(),
        id: id.into(),
        digest: Digest::of([content]),
    }
}

fn index() -> Pass {
    Pass::map("index", recipe("index")).due(OnChange)
}

/// The entry of the subject `id` of `scope` in the pass [`index`].
fn indexed(id: &str) -> EntryKey {
    EntryKey::subject("index", "scope", id)
}

fn digest() -> Pass {
    Pass::reduce("digest", recipe("digest"))
        .over("index")
        .due(OnChange)
}

fn staged(key: &EntryKey, output: &str) -> Staged {
    Staged {
        key: key.clone(),
        output: Digest::of([output]),
        cost: Cost::default(),
    }
}

/// Reports each of `ids` as a subject of `scope` whose content is its identifier.
async fn report<S: Store>(coordinator: &Coordinator<S>, ids: &[&str]) {
    for id in ids {
        coordinator
            .subject_changed(&subject("scope", id, id))
            .await
            .unwrap();
    }
}

async fn remove<S: Store>(coordinator: &Coordinator<S>, id: &str) -> Vec<EntryKey> {
    coordinator
        .subject_removed(&"scope".into(), &id.into())
        .await
        .unwrap()
}

async fn remove_scope<S: Store>(coordinator: &Coordinator<S>, scope: &str) -> Vec<EntryKey> {
    coordinator.scope_removed(&scope.into()).await.unwrap()
}

async fn entry(coordinator: &Coordinator<MemoryStore>, key: &EntryKey) -> Entry {
    coordinator.store().entry(key).await.unwrap().unwrap()
}

async fn next<S: Store>(coordinator: &Coordinator<S>) -> Assignment {
    coordinator.next().await.unwrap().expect("an assignment")
}

/// Stages `output` for every entry of `assignment` and ends it committed.
async fn finish<S: Store>(coordinator: &Coordinator<S>, assignment: &Assignment, output: &str) {
    for key in &assignment.entries {
        coordinator
            .stage(&assignment.id, staged(key, output))
            .await
            .unwrap();
    }
    coordinator
        .assignment_ended(&assignment.id, Outcome::Committed)
        .await
        .unwrap();
}

/// Finishes every assignment the coordinator yields until none is due.
async fn finish_all<S: Store>(coordinator: &Coordinator<S>) {
    while let Some(assignment) = coordinator.next().await.unwrap() {
        finish(coordinator, &assignment, "output").await;
    }
}

#[tokio::test]
async fn two_requests_never_yield_the_same_entry() {
    let coordinator = coordinator(&clock(), vec![index()]);
    for id in ["a", "b", "c"] {
        coordinator
            .subject_changed(&subject("scope", id, id))
            .await
            .unwrap();
    }
    let mut yielded = vec![];
    while let Some(assignment) = coordinator.next().await.unwrap() {
        yielded.extend(assignment.entries);
    }
    assert_eq!(
        yielded,
        ["a", "b", "c"].map(|id| EntryKey::subject("index", "scope", id))
    );
    assert_eq!(
        coordinator.counts().await.unwrap()[&PassName::from("index")],
        Counts {
            assigned: 3,
            ..Counts::default()
        }
    );
}

#[tokio::test]
async fn a_bound_of_one_per_scope_yields_one_assignment_for_the_scope_until_it_ends() {
    let bounded = index().bounds(Bounds {
        runs: None,
        runs_per_scope: Some(1),
    });
    let coordinator = coordinator(&clock(), vec![bounded]);
    for (scope, id) in [("first", "a"), ("first", "b"), ("second", "c")] {
        coordinator
            .subject_changed(&subject(scope, id, id))
            .await
            .unwrap();
    }
    let first = next(&coordinator).await;
    assert_eq!(first.entries, [EntryKey::subject("index", "first", "a")]);
    let second = next(&coordinator).await;
    assert_eq!(second.scope, ScopeId::from("second"));
    assert_eq!(coordinator.next().await.unwrap(), None);

    finish(&coordinator, &first, "output").await;
    let after = next(&coordinator).await;
    assert_eq!(after.entries, [EntryKey::subject("index", "first", "b")]);
    assert_eq!(coordinator.next().await.unwrap(), None);
}

#[tokio::test]
async fn a_bound_on_the_pass_holds_across_scopes() {
    let bounded = index().bounds(Bounds {
        runs: Some(1),
        runs_per_scope: None,
    });
    let coordinator = coordinator(&clock(), vec![bounded]);
    for scope in ["first", "second"] {
        coordinator
            .subject_changed(&subject(scope, "a", "a"))
            .await
            .unwrap();
    }
    let first = next(&coordinator).await;
    assert_eq!(coordinator.next().await.unwrap(), None);
    coordinator
        .assignment_ended(&first.id, Outcome::Abandoned)
        .await
        .unwrap();
    assert_eq!(next(&coordinator).await.entries, first.entries);
}

#[tokio::test]
async fn an_expired_assignment_returns_its_entries_to_waiting_and_a_committed_one_does_not_repeat()
{
    let clock = clock();
    let leased = index().lease(Duration::from_secs(60));
    let coordinator = coordinator(&clock, vec![leased]);
    let key = EntryKey::subject("index", "scope", "a");
    coordinator
        .subject_changed(&subject("scope", "a", "a"))
        .await
        .unwrap();

    let first = next(&coordinator).await;
    assert_eq!(first.id.as_str(), "index/scope/a#1");
    assert_eq!(first.expires_at, Some(EPOCH_MS + 60_000));
    clock.advance(Duration::from_secs(59));
    assert_eq!(coordinator.next().await.unwrap(), None);
    assert_eq!(entry(&coordinator, &key).await.state, EntryState::Assigned);

    clock.advance(Duration::from_secs(1));
    assert_eq!(
        coordinator.expire().await.unwrap(),
        std::slice::from_ref(&first.id)
    );
    assert_eq!(entry(&coordinator, &key).await.state, EntryState::Waiting);
    assert_eq!(coordinator.expire().await.unwrap(), []);
    let second = next(&coordinator).await;
    assert_eq!(second.id.as_str(), "index/scope/a#2");
    assert_eq!(second.entries, std::slice::from_ref(&key));
    assert_eq!(entry(&coordinator, &key).await.attempts, 2);
    let refused = coordinator
        .assignment_ended(&first.id, Outcome::Committed)
        .await
        .unwrap_err();
    assert_eq!(refused.code, codes::UNKNOWN_ASSIGNMENT);

    finish(&coordinator, &second, "output").await;
    clock.advance(Duration::from_secs(600));
    assert_eq!(coordinator.next().await.unwrap(), None);
    let done = entry(&coordinator, &key).await;
    assert_eq!((done.state, done.attempts), (EntryState::Done, 0));
}

#[tokio::test]
async fn an_entry_released_after_its_pass_s_attempts_is_failed_until_it_is_due_again() {
    let coordinator = coordinator(&clock(), vec![index().max_attempts(2)]);
    let key = EntryKey::subject("index", "scope", "a");
    coordinator
        .subject_changed(&subject("scope", "a", "a"))
        .await
        .unwrap();
    for expected in [EntryState::Waiting, EntryState::Failed] {
        let assignment = next(&coordinator).await;
        coordinator
            .assignment_ended(&assignment.id, Outcome::Abandoned)
            .await
            .unwrap();
        assert_eq!(entry(&coordinator, &key).await.state, expected);
    }
    assert_eq!(coordinator.next().await.unwrap(), None);

    coordinator.make_due(key.clone(), None).await.unwrap();
    let again = entry(&coordinator, &key).await;
    assert_eq!((again.state, again.attempts), (EntryState::Waiting, 0));
    assert_eq!(again.evidence.unwrap().trigger, Trigger::Direct);
}

#[tokio::test]
async fn an_unchanged_subject_under_an_unchanged_recipe_is_never_due_again() {
    let coordinator = coordinator(&clock(), vec![index()]);
    let key = EntryKey::subject("index", "scope", "a");
    let first = coordinator
        .subject_changed(&subject("scope", "a", "content"))
        .await
        .unwrap();
    assert_eq!(first[0].1.decision, Decision::Due);
    finish(&coordinator, &next(&coordinator).await, "output").await;

    let unchanged = coordinator
        .subject_changed(&subject("scope", "a", "content"))
        .await
        .unwrap();
    assert_eq!(unchanged[0].1.decision, Decision::Hold);
    coordinator
        .recipe_changed(&"index".into(), recipe("index"))
        .await
        .unwrap();
    assert_eq!(entry(&coordinator, &key).await.state, EntryState::Done);
    assert_eq!(coordinator.next().await.unwrap(), None);

    let changed = coordinator
        .subject_changed(&subject("scope", "a", "other content"))
        .await
        .unwrap();
    assert_eq!(changed[0].1.decision, Decision::Due);
    let stale = entry(&coordinator, &key).await;
    assert_eq!(stale.state, EntryState::Stale);
    assert_eq!(stale.evidence.unwrap().trigger, Trigger::Changed);
    assert_eq!(next(&coordinator).await.entries, [key]);
}

#[tokio::test]
async fn content_that_changes_under_a_lease_makes_the_committed_entry_stale() {
    let coordinator = coordinator(&clock(), vec![index()]);
    let key = EntryKey::subject("index", "scope", "a");
    coordinator
        .subject_changed(&subject("scope", "a", "content"))
        .await
        .unwrap();
    let assignment = next(&coordinator).await;
    coordinator
        .subject_changed(&subject("scope", "a", "other content"))
        .await
        .unwrap();
    finish(&coordinator, &assignment, "output").await;
    let committed = entry(&coordinator, &key).await;
    assert_eq!(committed.state, EntryState::Stale);
    assert_eq!(
        committed.done.unwrap().digest,
        Some(Digest::of(["content"]))
    );
}

#[tokio::test]
async fn an_abandoned_run_returns_a_stale_entry_with_the_output_it_held() {
    let coordinator = coordinator(&clock(), vec![index()]);
    report(&coordinator, &["a"]).await;
    finish(&coordinator, &next(&coordinator).await, "kept").await;
    coordinator.make_due(indexed("a"), None).await.unwrap();
    let assignment = next(&coordinator).await;
    coordinator
        .stage(&assignment.id, staged(&indexed("a"), "abandoned"))
        .await
        .unwrap();
    coordinator
        .assignment_ended(&assignment.id, Outcome::Abandoned)
        .await
        .unwrap();
    let released = entry(&coordinator, &indexed("a")).await;
    assert_eq!(
        (released.state, released.attempts, released.assigned),
        (EntryState::Stale, 1, None)
    );
    assert_eq!(released.done.unwrap().output, Digest::of(["kept"]));
}

#[tokio::test]
async fn a_recipe_that_changes_under_a_lease_makes_the_committed_entry_stale() {
    let coordinator = coordinator(&clock(), vec![index()]);
    report(&coordinator, &["a"]).await;
    let assignment = next(&coordinator).await;
    coordinator
        .recipe_changed(&"index".into(), recipe("index v2"))
        .await
        .unwrap();
    finish(&coordinator, &assignment, "output").await;
    let committed = entry(&coordinator, &indexed("a")).await;
    assert_eq!(committed.state, EntryState::Stale);
    assert_eq!(committed.done.unwrap().recipe, recipe("index"));
}

fn compact() -> Pass {
    Pass::reduce("compact", recipe("compact")).due(Any(vec![
        Arc::new(Threshold::default().over("turns", 3)),
        Arc::new(Idle::after(Duration::from_secs(60)).over("turns", 0)),
    ]))
}

#[tokio::test]
async fn a_measure_one_over_the_bound_is_due_and_one_at_it_holds() {
    let coordinator = coordinator(&clock(), vec![compact()]);
    let scope = ScopeId::from("scope");
    let key = EntryKey::scope("compact", "scope");
    let at = Observation::default().measure("turns", 3);
    let pass = PassName::from("compact");
    let held = coordinator.run_ended(&pass, &scope, &at).await.unwrap();
    assert_eq!(held.decision, Decision::Hold);
    assert_eq!(coordinator.store().entry(&key).await.unwrap(), None);

    let over = Observation::default().measure("turns", 4);
    let due = coordinator.run_ended(&pass, &scope, &over).await.unwrap();
    assert_eq!(due.decision, Decision::Due);
    let evidence = entry(&coordinator, &key).await.evidence.unwrap();
    assert_eq!(evidence.trigger, Trigger::AfterRun);
    assert_eq!(evidence.measured["turns"], 4);
    assert_eq!(evidence.bounds["turns"], 3);
    assert_eq!(next(&coordinator).await.id.as_str(), "compact/scope#1");

    // A bound the caller supplies replaces the policy's.
    let other = ScopeId::from("other");
    let raised = at.clone().bound("turns", 2);
    let evidence = coordinator
        .observe(&pass, &other, Trigger::AfterRun, &raised)
        .await
        .unwrap();
    assert_eq!(
        (evidence.decision, evidence.bounds["turns"]),
        (Decision::Due, 2)
    );
}

#[tokio::test]
async fn a_scope_is_due_once_idle_and_a_run_before_that_arms_the_timer_afresh() {
    let clock = clock();
    let coordinator = coordinator(&clock, vec![compact()]);
    let scope = ScopeId::from("scope");
    let pass = PassName::from("compact");
    let one_turn = Observation::default().measure("turns", 1);
    assert!(coordinator.idle_elapsed().now_or_never().is_none());

    coordinator
        .run_ended(&pass, &scope, &one_turn)
        .await
        .unwrap();
    {
        let mut elapsed = Box::pin(coordinator.idle_elapsed());
        assert!(elapsed.as_mut().now_or_never().is_none());
        clock.advance(Duration::from_secs(59));
        assert!(elapsed.as_mut().now_or_never().is_none());
        coordinator
            .run_ended(&pass, &scope, &one_turn)
            .await
            .unwrap();
        clock.advance(Duration::from_secs(59));
        assert!(elapsed.as_mut().now_or_never().is_none());
        clock.advance(Duration::from_secs(1));
        assert_eq!(
            elapsed.as_mut().now_or_never(),
            Some((pass.clone(), scope.clone()))
        );
    }
    assert!(coordinator.idle_elapsed().now_or_never().is_none());

    // Idle with nothing over its bound holds; with a turn it is due under both size bounds.
    let nothing = Observation::default().measure("turns", 0);
    let held = coordinator
        .observe(&pass, &scope, Trigger::Idle, &nothing)
        .await
        .unwrap();
    assert_eq!(held.decision, Decision::Hold);
    let due = coordinator
        .observe(&pass, &scope, Trigger::Idle, &one_turn)
        .await
        .unwrap();
    assert_eq!((due.trigger, due.decision), (Trigger::Idle, Decision::Due));
    assert_eq!(next(&coordinator).await.scope, scope);
}

#[tokio::test]
async fn a_changed_recipe_makes_done_entries_stale_keeps_their_outputs_and_assigns_them_last() {
    let other = Pass::map("other", recipe("other")).due(OnChange);
    let coordinator = coordinator(&clock(), vec![index(), other]);
    for id in ["a", "b"] {
        coordinator
            .subject_changed(&subject("scope", id, id))
            .await
            .unwrap();
    }
    while let Some(assignment) = coordinator.next().await.unwrap() {
        finish(&coordinator, &assignment, "output").await;
    }
    coordinator
        .subject_changed(&subject("scope", "c", "c"))
        .await
        .unwrap();

    coordinator
        .recipe_changed(&"index".into(), recipe("index v2"))
        .await
        .unwrap();
    let counts = coordinator.counts().await.unwrap();
    assert_eq!(
        counts[&PassName::from("index")],
        Counts {
            waiting: 1,
            stale: 2,
            ..Counts::default()
        }
    );
    assert_eq!(counts[&PassName::from("other")].done, 2);
    let stale = entry(&coordinator, &EntryKey::subject("index", "scope", "a")).await;
    let done = stale.done.unwrap();
    assert_eq!(done.output, Digest::of(["output"]));
    assert_eq!(done.recipe, recipe("index"));

    // The waiting entries of both passes precede the stale ones.
    let mut order = vec![];
    while let Some(assignment) = coordinator.next().await.unwrap() {
        order.push(assignment.id.to_string());
        assert_eq!(
            assignment.recipe,
            coordinator.recipe(&assignment.pass).unwrap()
        );
    }
    assert_eq!(
        order,
        [
            "index/scope/c#5",
            "other/scope/c#6",
            "index/scope/a#7",
            "index/scope/b#8"
        ]
    );
}

#[tokio::test]
async fn a_pass_of_greater_priority_is_assigned_first() {
    let urgent = Pass::map("urgent", recipe("urgent"))
        .due(OnChange)
        .priority(1);
    let coordinator = coordinator(&clock(), vec![index(), urgent]);
    coordinator
        .subject_changed(&subject("scope", "a", "a"))
        .await
        .unwrap();
    assert_eq!(next(&coordinator).await.pass, PassName::from("urgent"));
    assert_eq!(next(&coordinator).await.pass, PassName::from("index"));
}

#[tokio::test]
async fn a_scope_is_reduced_once_every_member_is_done_and_is_stale_after_an_output_changes() {
    let coordinator = coordinator(&clock(), vec![index(), digest()]);
    let reduced = EntryKey::scope("digest", "scope");
    for id in ["a", "b"] {
        coordinator
            .subject_changed(&subject("scope", id, id))
            .await
            .unwrap();
    }
    finish(&coordinator, &next(&coordinator).await, "output a").await;
    assert_eq!(coordinator.store().entry(&reduced).await.unwrap(), None);
    finish(&coordinator, &next(&coordinator).await, "output b").await;
    assert_eq!(
        entry(&coordinator, &reduced).await.state,
        EntryState::Waiting
    );

    let reduction = next(&coordinator).await;
    assert_eq!(reduction.entries, std::slice::from_ref(&reduced));
    finish(&coordinator, &reduction, "reduced").await;
    assert_eq!(coordinator.next().await.unwrap(), None);

    // A member done again with the output it had leaves the scope done.
    coordinator
        .subject_changed(&subject("scope", "a", "a revised"))
        .await
        .unwrap();
    finish(&coordinator, &next(&coordinator).await, "output a").await;
    assert_eq!(entry(&coordinator, &reduced).await.state, EntryState::Done);

    // A changed output makes the scope stale, and it waits for every member to be done.
    coordinator
        .subject_changed(&subject("scope", "a", "a revised again"))
        .await
        .unwrap();
    finish(&coordinator, &next(&coordinator).await, "another output a").await;
    let stale = entry(&coordinator, &reduced).await;
    assert_eq!(stale.state, EntryState::Stale);
    assert_eq!(stale.done.unwrap().output, Digest::of(["reduced"]));
    coordinator
        .subject_changed(&subject("scope", "b", "b revised"))
        .await
        .unwrap();
    let member = next(&coordinator).await;
    assert_eq!(member.entries, [EntryKey::subject("index", "scope", "b")]);
    assert_eq!(coordinator.next().await.unwrap(), None);
    finish(&coordinator, &member, "output b").await;
    assert_eq!(next(&coordinator).await.entries, [reduced]);
}

#[tokio::test]
async fn a_paused_coordinator_yields_nothing_and_loses_nothing() {
    let coordinator = coordinator(&clock(), vec![index()]);
    coordinator
        .subject_changed(&subject("scope", "a", "a"))
        .await
        .unwrap();
    coordinator.pause();
    assert!(coordinator.is_paused());
    assert_eq!(coordinator.next().await.unwrap(), None);
    coordinator
        .subject_changed(&subject("scope", "b", "b"))
        .await
        .unwrap();
    assert_eq!(
        coordinator.counts().await.unwrap()[&PassName::from("index")].waiting,
        2
    );

    coordinator.resume();
    let first = next(&coordinator).await;
    coordinator.pause();
    finish(&coordinator, &first, "output").await;
    assert_eq!(coordinator.next().await.unwrap(), None);
    coordinator.resume();
    assert_eq!(
        next(&coordinator).await.entries,
        [EntryKey::subject("index", "scope", "b")]
    );
}

#[tokio::test]
async fn an_abandoned_run_s_staged_outputs_are_not_done_and_a_committed_run_s_are_done_in_order() {
    let clock = clock();
    let coordinator = coordinator(&clock, vec![index().batch(3)]);
    let keys = ["a", "b", "c"].map(|id| EntryKey::subject("index", "scope", id));
    for id in ["a", "b", "c"] {
        coordinator
            .subject_changed(&subject("scope", id, id))
            .await
            .unwrap();
    }
    let staged = |key: &EntryKey, output: &str| Staged {
        key: key.clone(),
        output: Digest::of([output]),
        cost: Cost {
            input_tokens: 7,
            output_tokens: 3,
        },
    };

    let abandoned = next(&coordinator).await;
    assert_eq!(abandoned.entries, keys);
    for key in [&keys[1], &keys[0]] {
        coordinator
            .stage(&abandoned.id, staged(key, "abandoned"))
            .await
            .unwrap();
    }
    let released = coordinator
        .assignment_ended(&abandoned.id, Outcome::Abandoned)
        .await
        .unwrap();
    assert!(released
        .iter()
        .all(|entry| entry.state == EntryState::Waiting
            && entry.done.is_none()
            && entry.attempts == 1));

    clock.advance(Duration::from_secs(5));
    let committed = next(&coordinator).await;
    assert_eq!(committed.entries, keys);
    assert_eq!(
        coordinator
            .store()
            .staged(&committed.id)
            .await
            .unwrap()
            .len(),
        0
    );
    for key in [&keys[1], &keys[0]] {
        coordinator
            .stage(&committed.id, staged(key, "committed"))
            .await
            .unwrap();
    }
    clock.advance(Duration::from_secs(5));
    let ended = coordinator
        .assignment_ended(&committed.id, Outcome::Committed)
        .await
        .unwrap();
    let order: Vec<_> = ended
        .iter()
        .map(|entry| (entry.key.clone(), entry.state))
        .collect();
    assert_eq!(
        order,
        [
            (keys[1].clone(), EntryState::Done),
            (keys[0].clone(), EntryState::Done),
            (keys[2].clone(), EntryState::Waiting),
        ]
    );
    let done = ended[0].done.clone().unwrap();
    assert_eq!(done.output, Digest::of(["committed"]));
    assert_eq!(done.recipe, recipe("index"));
    assert_eq!(done.at, Some(EPOCH_MS + 10_000));
    assert_eq!(done.cost.input_tokens, 7);
}

#[tokio::test]
async fn an_output_is_staged_only_for_an_entry_its_open_assignment_leases() {
    let coordinator = coordinator(&clock(), vec![index()]);
    for id in ["a", "b"] {
        coordinator
            .subject_changed(&subject("scope", id, id))
            .await
            .unwrap();
    }
    let assignment = next(&coordinator).await;
    let elsewhere = coordinator
        .stage(&assignment.id, staged(&indexed("b"), "output"))
        .await
        .unwrap_err();
    assert_eq!(elsewhere.code, codes::NOT_ASSIGNED);
    let unknown = coordinator
        .stage(&"index/scope/a#9".into(), staged(&indexed("a"), "output"))
        .await
        .unwrap_err();
    assert_eq!(unknown.code, codes::UNKNOWN_ASSIGNMENT);
}

#[tokio::test]
async fn an_entry_is_made_due_directly_under_a_pass_without_a_policy() {
    let refine = Pass::map("refine", recipe("refine"));
    let coordinator = coordinator(&clock(), vec![refine, compact()]);
    assert_eq!(
        coordinator
            .subject_changed(&subject("scope", "a", "a"))
            .await
            .unwrap(),
        []
    );
    assert_eq!(coordinator.next().await.unwrap(), None);

    let key = EntryKey::subject("refine", "scope", "a");
    coordinator.make_due(key.clone(), None).await.unwrap();
    let assignment = next(&coordinator).await;
    assert_eq!(assignment.entries, std::slice::from_ref(&key));
    finish(&coordinator, &assignment, "revision").await;
    assert_eq!(coordinator.next().await.unwrap(), None);
    coordinator.make_due(key.clone(), None).await.unwrap();
    assert_eq!(entry(&coordinator, &key).await.state, EntryState::Stale);

    let wrong_unit = coordinator
        .make_due(EntryKey::scope("refine", "scope"), None)
        .await
        .unwrap_err();
    assert_eq!(wrong_unit.code, codes::WRONG_UNIT);
    let unknown = coordinator
        .make_due(EntryKey::scope("absent", "scope"), None)
        .await
        .unwrap_err();
    assert_eq!(unknown.code, codes::UNKNOWN_PASS);
}

#[test]
fn a_coordinator_refuses_passes_that_cannot_be_assigned() {
    let refused = |passes: Vec<Pass>| {
        Coordinator::new(MemoryStore::default(), clock(), passes)
            .err()
            .map(|error| error.code)
    };
    assert_eq!(refused(vec![index(), index()]), Some(codes::INVALID_PASS));
    assert_eq!(refused(vec![index().batch(0)]), Some(codes::INVALID_PASS));
    let over = |name: &str, input: &str| Pass::reduce(name, recipe(name)).over(input);
    assert_eq!(
        refused(vec![over("digest", "absent")]),
        Some(codes::INVALID_PASS)
    );
    assert_eq!(
        refused(vec![over("first", "second"), over("second", "first")]),
        Some(codes::INVALID_PASS)
    );
    assert_eq!(refused(vec![index(), over("digest", "index")]), None);
}

#[tokio::test]
async fn a_removed_subject_goes_from_every_map_pass_and_is_never_assigned_again() {
    // The second pass has no due policy, and its attempts are spent on the subject.
    let refine = Pass::map("refine", recipe("refine")).max_attempts(1);
    let coordinator = coordinator(&clock(), vec![index(), refine]);
    report(&coordinator, &["a", "b"]).await;
    finish_all(&coordinator).await;
    let refined = EntryKey::subject("refine", "scope", "b");
    coordinator.make_due(refined.clone(), None).await.unwrap();
    let failed = next(&coordinator).await;
    coordinator
        .assignment_ended(&failed.id, Outcome::Abandoned)
        .await
        .unwrap();
    assert_eq!(
        entry(&coordinator, &refined).await.state,
        EntryState::Failed
    );

    assert_eq!(
        remove(&coordinator, "b").await,
        [indexed("b"), refined.clone()]
    );
    for key in [indexed("b"), refined] {
        assert_eq!(coordinator.store().entry(&key).await.unwrap(), None);
    }
    let counts = coordinator.counts().await.unwrap();
    let done = Counts {
        done: 1,
        ..Counts::default()
    };
    assert_eq!(counts[&PassName::from("index")], done);
    assert_eq!(counts[&PassName::from("refine")], Counts::default());

    // A subject without an entry changes nothing.
    for absent in ["b", "never reported"] {
        assert_eq!(remove(&coordinator, absent).await, []);
    }
    assert_eq!(coordinator.counts().await.unwrap(), counts);

    coordinator
        .recipe_changed(&"index".into(), recipe("index v2"))
        .await
        .unwrap();
    let again = next(&coordinator).await;
    assert_eq!(again.entries, [indexed("a")]);
    finish(&coordinator, &again, "output").await;
    assert_eq!(coordinator.next().await.unwrap(), None);
}

#[tokio::test]
async fn removing_a_leased_subject_leaves_its_assignment_open_for_the_others() {
    let coordinator = coordinator(&clock(), vec![index().batch(2)]);
    report(&coordinator, &["a", "b"]).await;
    let assignment = next(&coordinator).await;
    for key in &assignment.entries {
        coordinator
            .stage(&assignment.id, staged(key, "output"))
            .await
            .unwrap();
    }

    assert_eq!(remove(&coordinator, "b").await, [indexed("b")]);
    let open = coordinator.assignment(&assignment.id).await.unwrap();
    assert_eq!(open.entries, [indexed("a")]);
    let refused = coordinator
        .stage(&assignment.id, staged(&indexed("b"), "output"))
        .await
        .unwrap_err();
    assert_eq!(refused.code, codes::NOT_ASSIGNED);

    let ended = coordinator
        .assignment_ended(&assignment.id, Outcome::Committed)
        .await
        .unwrap();
    let ended: Vec<_> = ended
        .iter()
        .map(|entry| (&entry.key, entry.state))
        .collect();
    assert_eq!(ended, [(&indexed("a"), EntryState::Done)]);
    assert_eq!(
        coordinator.store().entry(&indexed("b")).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_subject_reported_again_is_new_work_that_an_earlier_run_cannot_reach() {
    let coordinator = coordinator(&clock(), vec![index().batch(2)]);
    report(&coordinator, &["a", "b"]).await;
    finish_all(&coordinator).await;
    coordinator
        .recipe_changed(&"index".into(), recipe("index v2"))
        .await
        .unwrap();
    // An open assignment leases both, and each holds an output and an attempt.
    let earlier = next(&coordinator).await;
    assert_eq!(earlier.entries, [indexed("a"), indexed("b")]);

    // The assignment is named from the first of them.
    remove(&coordinator, "a").await;
    report(&coordinator, &["a"]).await;
    let again = entry(&coordinator, &indexed("a")).await;
    assert_eq!(
        (again.state, again.done, again.attempts),
        (EntryState::Waiting, None, 0)
    );
    let later = next(&coordinator).await;
    assert_eq!(later.entries, [indexed("a")]);
    assert_ne!(later.id, earlier.id);

    let refused = coordinator
        .stage(&earlier.id, staged(&indexed("a"), "earlier"))
        .await
        .unwrap_err();
    assert_eq!(refused.code, codes::NOT_ASSIGNED);
    finish(
        &coordinator,
        &coordinator.assignment(&earlier.id).await.unwrap(),
        "earlier",
    )
    .await;
    let leased = entry(&coordinator, &indexed("a")).await;
    assert_eq!(leased.state, EntryState::Assigned);
    assert_eq!(leased.assigned.unwrap().assignment, later.id);
    finish(&coordinator, &later, "later").await;
    let done = entry(&coordinator, &indexed("a")).await.done.unwrap();
    assert_eq!(done.output, Digest::of(["later"]));
}

#[tokio::test]
async fn a_subject_or_its_scope_is_removed_after_the_output_being_staged_for_it() {
    for whole_scope in [false, true] {
        let resume = Arc::new(Notify::new());
        let store = Altered::new(Alteration::PausedStage(resume.clone()));
        let coordinator = Coordinator::new(store, clock(), vec![index()]).unwrap();
        report(&coordinator, &["a"]).await;
        let assignment = next(&coordinator).await;

        let mut staging = pin!(coordinator.stage(&assignment.id, staged(&indexed("a"), "output")));
        assert!(staging.as_mut().now_or_never().is_none());
        let mut removing = pin!(async {
            match whole_scope {
                true => remove_scope(&coordinator, "scope").await,
                false => remove(&coordinator, "a").await,
            }
        });
        assert!(removing.as_mut().now_or_never().is_none());
        resume.notify_one();
        staging.await.unwrap();
        assert_eq!(removing.await, [indexed("a")]);
        let held = coordinator.store().staged(&assignment.id).await.unwrap();
        assert_eq!(held, []);
    }
}

#[tokio::test]
async fn a_reduction_is_due_without_a_removed_member() {
    let reduced = EntryKey::scope("digest", "scope");
    let without = coordinator(&clock(), vec![index(), digest()]);
    report(&without, &["a"]).await;
    finish_all(&without).await;
    let expected = entry(&without, &reduced).await.digest;

    let coordinator = coordinator(&clock(), vec![index(), digest()]);
    report(&coordinator, &["a", "b"]).await;
    finish_all(&coordinator).await;
    let done = entry(&coordinator, &reduced).await;
    assert_eq!(done.state, EntryState::Done);
    assert_ne!(done.digest, expected);
    assert_eq!(remove(&coordinator, "b").await, [indexed("b")]);
    let stale = entry(&coordinator, &reduced).await;
    assert_eq!((stale.state, stale.digest), (EntryState::Stale, expected));
    let reduction = next(&coordinator).await;
    assert_eq!(reduction.entries, std::slice::from_ref(&reduced));
    finish(&coordinator, &reduction, "reduced").await;

    // A member that is not done holds the scope back until it is removed.
    report(&coordinator, &["c", "d"]).await;
    finish(&coordinator, &next(&coordinator).await, "output c").await;
    assert_eq!(entry(&coordinator, &reduced).await.state, EntryState::Done);
    remove(&coordinator, "d").await;
    assert_eq!(next(&coordinator).await.entries, [reduced]);
}

#[tokio::test]
async fn a_scope_leaves_the_passes_that_reduce_it_with_its_last_member() {
    let clock = clock();
    let digest = Pass::reduce("digest", recipe("digest"))
        .over("index")
        .due(Any(vec![
            Arc::new(OnChange),
            Arc::new(Idle::after(Duration::from_secs(60))),
        ]));
    let outline = Pass::reduce("outline", recipe("outline"))
        .over("digest")
        .due(OnChange);
    let coordinator = coordinator(&clock, vec![index(), digest, outline]);
    report(&coordinator, &["a"]).await;
    finish_all(&coordinator).await;
    let (digest, scope) = (PassName::from("digest"), ScopeId::from("scope"));
    coordinator
        .run_ended(&digest, &scope, &Observation::default())
        .await
        .unwrap();
    let mut elapsed = pin!(coordinator.idle_elapsed());
    assert!(elapsed.as_mut().now_or_never().is_none());

    assert_eq!(
        remove(&coordinator, "a").await,
        [
            indexed("a"),
            EntryKey::scope("digest", "scope"),
            EntryKey::scope("outline", "scope")
        ]
    );
    let counts = coordinator.counts().await.unwrap();
    assert!(counts.values().all(|held| *held == Counts::default()));
    assert_eq!(coordinator.next().await.unwrap(), None);
    clock.advance(Duration::from_secs(60));
    assert!(elapsed.as_mut().now_or_never().is_none());
}

#[tokio::test]
async fn a_scope_whose_last_member_went_under_a_lease_is_not_due_when_the_run_commits() {
    let coordinator = coordinator(&clock(), vec![index(), digest()]);
    report(&coordinator, &["a"]).await;
    let assignment = next(&coordinator).await;
    remove(&coordinator, "a").await;
    let ended = coordinator
        .assignment_ended(&assignment.id, Outcome::Committed)
        .await
        .unwrap();
    assert_eq!(ended, []);
    assert_eq!(coordinator.next().await.unwrap(), None);

    // Nor does the commit undo what the application made due since.
    report(&coordinator, &["a"]).await;
    let assignment = next(&coordinator).await;
    remove(&coordinator, "a").await;
    let scope = EntryKey::scope("digest", "scope");
    coordinator.make_due(scope.clone(), None).await.unwrap();
    coordinator
        .assignment_ended(&assignment.id, Outcome::Committed)
        .await
        .unwrap();
    assert_eq!(next(&coordinator).await.entries, [scope]);
}

#[tokio::test]
async fn a_scope_leaves_a_reduction_whose_input_holds_no_entry_for_it() {
    // The pass between has no due policy, so the scope never enters it.
    let clock = clock();
    let digest = Pass::reduce("digest", recipe("digest")).over("index");
    let outline = Pass::reduce("outline", recipe("outline"))
        .over("digest")
        .due(Idle::after(Duration::from_secs(60)));
    let coordinator = coordinator(&clock, vec![index(), digest, outline]);
    report(&coordinator, &["a"]).await;
    finish_all(&coordinator).await;
    let scope = EntryKey::scope("outline", "scope");
    coordinator.make_due(scope.clone(), None).await.unwrap();
    coordinator
        .run_ended(&scope.pass, &scope.scope, &Observation::default())
        .await
        .unwrap();

    assert_eq!(remove(&coordinator, "a").await, [indexed("a"), scope]);
    assert_eq!(coordinator.next().await.unwrap(), None);
    clock.advance(Duration::from_secs(60));
    assert!(coordinator.idle_elapsed().now_or_never().is_none());
}

#[tokio::test]
async fn a_commit_lists_a_pass_only_for_a_reduction_it_may_make_due() {
    let undue = Pass::reduce("undue", recipe("undue")).over("index");
    for (passes, expected) in [
        (vec![index()], 0),
        (vec![index(), undue.clone()], 0),
        (vec![index(), undue, digest()], 1),
    ] {
        let listings = Arc::new(AtomicU64::new(0));
        let store = Altered::new(Alteration::CountedEntries(listings.clone()));
        let coordinator = Coordinator::new(store, clock(), passes).unwrap();
        report(&coordinator, &["a"]).await;
        let assignment = next(&coordinator).await;
        let before = listings.load(Ordering::Relaxed);
        finish(&coordinator, &assignment, "output").await;
        assert_eq!(listings.load(Ordering::Relaxed) - before, expected);
    }
}

#[tokio::test]
async fn a_removed_scope_goes_from_every_pass_and_is_never_assigned_again() {
    let coordinator = coordinator(&clock(), vec![index(), digest(), compact()]);
    let compacted = PassName::from("compact");
    let over = Observation::default().measure("turns", 4);
    report(&coordinator, &["a", "b"]).await;
    coordinator
        .subject_changed(&subject("other", "a", "a"))
        .await
        .unwrap();
    for scope in ["scope", "other"] {
        coordinator
            .run_ended(&compacted, &scope.into(), &over)
            .await
            .unwrap();
    }
    finish_all(&coordinator).await;
    // One member is waiting and every other entry is done.
    report(&coordinator, &["c"]).await;

    assert_eq!(
        remove_scope(&coordinator, "scope").await,
        [
            indexed("a"),
            indexed("b"),
            indexed("c"),
            EntryKey::scope("digest", "scope"),
            EntryKey::scope("compact", "scope")
        ]
    );
    let counts = coordinator.counts().await.unwrap();
    let done = Counts {
        done: 1,
        ..Counts::default()
    };
    assert_eq!(counts.len(), 3);
    assert!(counts.values().all(|held| *held == done));

    // A scope without an entry changes nothing.
    for absent in ["scope", "never reported"] {
        assert_eq!(remove_scope(&coordinator, absent).await, []);
    }
    assert_eq!(coordinator.counts().await.unwrap(), counts);

    for pass in ["index", "digest", "compact"] {
        coordinator
            .recipe_changed(&pass.into(), recipe("changed"))
            .await
            .unwrap();
    }
    let mut assigned = vec![];
    while let Some(assignment) = coordinator.next().await.unwrap() {
        finish(&coordinator, &assignment, "output").await;
        assigned.extend(assignment.entries);
    }
    assert_eq!(
        assigned,
        [
            EntryKey::subject("index", "other", "a"),
            EntryKey::scope("digest", "other"),
            EntryKey::scope("compact", "other")
        ]
    );
}

#[tokio::test]
async fn removing_a_leased_scope_leaves_its_assignments_open_without_entries() {
    let coordinator = coordinator(&clock(), vec![index().batch(2), digest(), compact()]);
    let compacted = EntryKey::scope("compact", "scope");
    report(&coordinator, &["a", "b"]).await;
    coordinator.make_due(compacted.clone(), None).await.unwrap();
    let assignments = [next(&coordinator).await, next(&coordinator).await];
    assert_eq!(assignments[0].entries, [indexed("a"), indexed("b")]);
    assert_eq!(assignments[1].entries, std::slice::from_ref(&compacted));
    for assignment in &assignments {
        for key in &assignment.entries {
            coordinator
                .stage(&assignment.id, staged(key, "output"))
                .await
                .unwrap();
        }
    }

    assert_eq!(
        remove_scope(&coordinator, "scope").await,
        [indexed("a"), indexed("b"), compacted.clone()]
    );
    // The scope is reported again while the runs that held it are open.
    coordinator.make_due(compacted.clone(), None).await.unwrap();
    for assignment in &assignments {
        let open = coordinator.assignment(&assignment.id).await.unwrap();
        assert_eq!(open.entries, []);
        let refused = coordinator
            .stage(&assignment.id, staged(&assignment.entries[0], "output"))
            .await
            .unwrap_err();
        assert_eq!(refused.code, codes::NOT_ASSIGNED);
        let ended = coordinator
            .assignment_ended(&assignment.id, Outcome::Committed)
            .await
            .unwrap();
        assert_eq!(ended, []);
    }

    let again = entry(&coordinator, &compacted).await;
    assert_eq!(
        (again.state, again.done, again.attempts),
        (EntryState::Waiting, None, 0)
    );
    let later = next(&coordinator).await;
    assert_eq!(later.entries, [compacted]);
    assert_ne!(later.id, assignments[1].id);
    assert_eq!(coordinator.next().await.unwrap(), None);
}

#[tokio::test]
async fn the_idle_timers_of_a_removed_scope_never_elapse() {
    let clock = clock();
    let digest = digest().due(Idle::after(Duration::from_secs(60)));
    let coordinator = coordinator(&clock, vec![index(), digest, compact()]);
    let one_turn = Observation::default().measure("turns", 1);
    let arm = async |pass: &str, scope: &str| {
        let held = coordinator
            .run_ended(&pass.into(), &scope.into(), &one_turn)
            .await
            .unwrap();
        assert_eq!(held.decision, Decision::Hold);
    };
    for pass in ["digest", "compact"] {
        arm(pass, "scope").await;
    }
    clock.advance(Duration::from_secs(1));
    arm("compact", "other").await;
    let mut elapsed = pin!(coordinator.idle_elapsed());
    assert!(elapsed.as_mut().now_or_never().is_none());

    // The policies held, so the scope has armed timers and no entry.
    assert_eq!(remove_scope(&coordinator, "scope").await, []);
    clock.advance(Duration::from_secs(59));
    assert!(elapsed.as_mut().now_or_never().is_none());
    clock.advance(Duration::from_secs(1));
    assert_eq!(
        elapsed.as_mut().now_or_never(),
        Some(("compact".into(), "other".into()))
    );
    assert!(coordinator.idle_elapsed().now_or_never().is_none());
}

/// Plays `operation` uninterrupted, then with each call it makes of the store failing in turn,
/// every time on a new coordinator of `passes` that `prepare` readied. `kept` compares the
/// entries before a failure with those after it, and repeating the operation gives the result
/// and the entries that the uninterrupted one gave.
async fn completes_when_repeated<P, T: std::fmt::Debug + PartialEq>(
    passes: &[Pass],
    prepare: impl AsyncFn(&Coordinator<Altered>) -> P,
    operation: impl AsyncFn(&Coordinator<Altered>, &P) -> Result<T, Error>,
    kept: impl Fn(&[Entry], &[Entry]) -> bool,
) {
    let entries = async |coordinator: &Coordinator<Altered>| {
        let mut entries = vec![];
        for pass in passes {
            entries.extend(coordinator.store().entries(&pass.name).await.unwrap());
        }
        entries
    };
    let mut uninterrupted = None;
    for failing in 0.. {
        let remaining = Arc::new(AtomicU64::new(0));
        let store = Altered::new(Alteration::FailedCall(remaining.clone()));
        let coordinator = Coordinator::new(store, clock(), passes.to_vec()).unwrap();
        let prepared = prepare(&coordinator).await;
        let before = entries(&coordinator).await;

        remaining.store(failing, Ordering::Relaxed);
        let outcome = operation(&coordinator, &prepared).await;
        let Some(expected) = &uninterrupted else {
            uninterrupted = Some((outcome.unwrap(), entries(&coordinator).await));
            continue;
        };
        let Err(failed) = outcome else {
            assert!(failing > 1);
            break;
        };
        assert_eq!(failed.code, codes::STORE);
        let after = entries(&coordinator).await;
        assert!(kept(&before, &after), "{before:?} became {after:?}");
        let repeated = operation(&coordinator, &prepared).await.unwrap();
        assert_eq!(&(repeated, entries(&coordinator).await), expected);
    }
}

#[tokio::test]
async fn a_removal_the_store_failed_removes_nothing_and_is_completed_by_repeating_it() {
    let outline = Pass::reduce("outline", recipe("outline"))
        .over("digest")
        .due(OnChange);
    let refine = Pass::map("refine", recipe("refine")).due(OnChange);
    let passes = [index(), digest(), outline, refine];
    for (whole_scope, ids) in [
        (false, &["a"][..]),
        (false, &["a", "b"]),
        (true, &["a", "b"]),
    ] {
        completes_when_repeated(
            &passes,
            async |coordinator| {
                report(coordinator, ids).await;
                finish_all(coordinator).await;
            },
            async |coordinator, ()| {
                let (scope, subject) = ("scope".into(), "a".into());
                match whole_scope {
                    true => coordinator.scope_removed(&scope).await,
                    false => coordinator.subject_removed(&scope, &subject).await,
                }
            },
            // The reductions that stay may be due already.
            |before, after| {
                let keys = |entries: &[Entry]| -> Vec<EntryKey> {
                    entries.iter().map(|entry| entry.key.clone()).collect()
                };
                keys(before) == keys(after)
            },
        )
        .await;
    }
}

#[tokio::test]
async fn an_ending_the_store_failed_changes_nothing_and_is_completed_by_repeating_it() {
    let passes = [index().batch(3), digest()];
    for outcome in [Outcome::Committed, Outcome::Abandoned] {
        for changed_under_the_lease in [None, Some("recipe"), Some("content")] {
            completes_when_repeated(
                &passes,
                async |coordinator| {
                    report(coordinator, &["a", "b"]).await;
                    let assignment = next(coordinator).await;
                    for key in &assignment.entries {
                        coordinator
                            .stage(&assignment.id, staged(key, "output"))
                            .await
                            .unwrap();
                    }
                    match changed_under_the_lease {
                        Some("recipe") => coordinator
                            .recipe_changed(&"index".into(), recipe("index v2"))
                            .await
                            .unwrap(),
                        Some(content) => {
                            coordinator
                                .subject_changed(&subject("scope", "a", content))
                                .await
                                .unwrap();
                        }
                        None => {}
                    }
                    assignment.id
                },
                async |coordinator, id| coordinator.assignment_ended(id, outcome).await,
                |before, after| before == after,
            )
            .await;
        }
    }
}

#[tokio::test]
async fn a_removal_the_store_failed_leaves_the_idle_timer_armed() {
    let clock = clock();
    let remaining = Arc::new(AtomicU64::new(0));
    let store = Altered::new(Alteration::FailedCall(remaining.clone()));
    let coordinator = Coordinator::new(store, clock.clone(), vec![compact()]).unwrap();
    let (compacted, scope) = (PassName::from("compact"), ScopeId::from("scope"));
    coordinator
        .run_ended(&compacted, &scope, &Observation::default())
        .await
        .unwrap();
    remaining.store(1, Ordering::Relaxed);
    let failed = coordinator.scope_removed(&scope).await.unwrap_err();
    assert_eq!(failed.code, codes::STORE);
    clock.advance(Duration::from_secs(60));
    assert_eq!(
        coordinator.idle_elapsed().now_or_never(),
        Some((compacted, scope))
    );
}
