# Work coordinator

Status: implemented; designed in [#142](https://github.com/thirtytwobits/battersea/issues/142).

A run is a worker: it takes inputs, works through them and ends. The work coordinator assigns
work to runs over time and collects what they return. It decides what is due, leases it to one
run at a time and records what each run committed. It never activates a flow.

## Parts

| Part | Form |
|---|---|
| Crate | `battersea-work`, naming `battersea-model` for `Clock` and `battersea-failure` |
| Records | `Subject`, `Pass`, `Entry`, `Assignment`, `Staged`, `Digest` |
| Due policies | `trait DuePolicy`; `OnChange`, `Threshold`, `Idle`, `Any` |
| Coordinator | `Coordinator<S: Store>` |
| Store | `trait Store`; `MemoryStore` |
| Conformance | `conformance::run`, behind the `conformance` feature |

The crate holds no nodes and no storage. Kits and applications may name it.

## Records

A `Subject` is what a piece of work is about: a `SubjectId`, the `ScopeId` it belongs to and a
content `Digest`. The caller names scopes and subjects.

A `Pass` is a named kind of work with a shape:

| Shape | Unit | An assignment leases |
|---|---|---|
| `Map { batch }` | A subject | Up to `batch` due subjects of one scope |
| `Reduce { input }` | A scope | One scope |

A pass also states its due policy, its recipe, its `priority`, its `Bounds` on open assignments
(`runs` overall and `runs_per_scope`), its `lease` and its `max_attempts`. A pass without a due
policy is due only when the application makes an entry due. A reduce pass with an `input`
pass is assigned a scope only when every entry of the input pass in that scope is done, and
the scope's content digest is the digest of those entries' outputs.

An `Entry` is the state of one unit in one pass, under its `EntryKey` (`pass`, `scope`,
`unit`):

| State | Meaning |
|---|---|
| `waiting` | Due, with no output |
| `assigned` | Leased to an open assignment |
| `done` | Holds the output of a committed run |
| `stale` | Due again, holding the output it was last done with |
| `failed` | Released after the pass's `max_attempts` claims; due again only when made due |

An entry holds the content `digest` the caller last reported, what it was `done` under (the
content digest at the claim, the recipe, the output digest, the time and the `Cost`), its
`attempts` since it was last done, the `Evidence` of why it last became due and the lease it is
assigned under. An entry exists from when its unit first becomes due until the unit is removed.

An `Assignment` is the entries leased to one run: its `AssignmentId`, pass, scope, entries, the
recipe at the claim, `assigned_at` and `expires_at`. The coordinator names an assignment from
its first entry and the claim's number among those the store has granted: `PASS/SCOPE#N` for a
scope and `PASS/SCOPE/SUBJECT#N` for a subject. No two assignments of a store share an identity.
The run receives the identity as an activation value.

A `Digest` is opaque: the coordinator compares digests and never reads one. A recipe is the
digest the caller supplies for what produces a pass's outputs;
[`battersea_flow::recipe::digest`](execution.md#recipe-digest) is one. A timestamp is
milliseconds since the Unix epoch on the coordinator's clock.

## Due policies

A `DuePolicy` is pure. `evaluate(trigger, observation, standing)` returns `Evidence`: the
trigger, the decision `due` or `hold`, what was measured and the bounds applied. The trigger is
`changed`, `after_run`, `idle` or `direct`. An `Observation` is what the caller measured: a
content digest, named measures and bounds that replace a threshold's own for that evaluation.
`Standing` is what the unit was last done under and the pass's recipe.

| Policy | Due when |
|---|---|
| `OnChange` | The unit was never done, or its content digest or the pass's recipe differs from what it was done under |
| `Threshold` | A measure exceeds its bound, on any trigger but `idle` |
| `Idle` | The trigger is `idle`, and a measure exceeds a bound where the policy has bounds |
| `Any` | Any of its policies is due |

`DuePolicy::idle` is how long a scope goes without a run before its idle timer elapses; `Any`
takes the shortest of its policies'.

## Coordinator

`Coordinator::new(store, clock, passes)` refuses passes that repeat a name, a map pass with a
batch of zero and a reduce pass whose input is absent or reduces it in turn, as
`work.invalid_pass`. It reads nothing from the store: an application that opens a coordinator
over entries done under another recipe calls `recipe_changed`.

The application tells the coordinator what happened:

| Operation | Effect |
|---|---|
| `subject_changed(subject)` | Each map pass with a policy evaluates the subject with `changed` |
| `subject_removed(scope, subject)` | The subject's entry is removed from every map pass |
| `scope_removed(scope)` | The scope's entries are removed from every pass and its idle timers are disarmed |
| `run_ended(pass, scope, observation)` | The reduce pass evaluates the scope with `after_run`; the scope's idle timer is armed afresh where the policy has an idle duration and disarmed otherwise |
| `observe(pass, scope, trigger, observation)` | The reduce pass evaluates the scope with `trigger` |
| `make_due(key, digest)` | The entry is due with `direct` evidence, whatever the pass's policy |
| `recipe_changed(pass, recipe)` | The pass is under `recipe`, and each entry done under another recipe becomes stale |
| `assignment_ended(id, outcome)` | The assignment closes, `committed` or `abandoned` |

An evaluation that decides `due` creates the entry `waiting`, or makes a done entry `stale`.
An entry that is already waiting, stale or assigned is unchanged. A stale entry keeps its
output until a committed run replaces it.

`idle_elapsed()` completes when a scope's idle timer elapses on the clock, naming the pass and
the scope. The caller then measures the scope and evaluates it with `observe` and `idle`. The
coordinator holds idle timers in memory; `run_ended` arms them.

`next()` yields the next assignment, or none while the coordinator is paused, nothing is due
or no bound permits. It first releases every assignment past its expiry. It takes passes by
priority, the greater first; among passes of one priority, waiting entries before stale ones
and passes in the order given; and entries in the store's order. `expire()` releases expired
assignments without yielding.

`stage(id, staged)` holds an output digest and its cost against an open assignment, for an
entry that assignment leases. An assignment that is not open is `work.unknown_assignment`; an
entry it does not lease is `work.not_assigned`. The coordinator holds digests only: the
output itself is the application's.

`assignment_ended(id, Outcome::Committed)` makes the staged outputs done, in staging order,
and releases the assignment's other entries. `Outcome::Abandoned` releases every entry and
discards what was staged. A released entry is `waiting`, `stale` where it holds an output, or
`failed` once its claims since it was last done reach its pass's `max_attempts`. An entry
becomes stale when its run commits if, while it was leased, its pass's recipe changed or its
content digest changed and the pass's policy decides `due` on `changed`. A committed run on a
pass that a reduce pass names as its input evaluates that reduce pass for the scope. Where the
store fails, nothing changes, the assignment stays open and the application repeats the call.

`subject_removed(scope, subject)` removes the subject's entry whatever its state and whether or
not its pass has a policy, discards an output staged for it and returns the keys removed. The
application deletes the outputs it keeps for those keys. An open assignment that leases the
entry stays open and no longer names it; an assignment left without entries changes nothing when
it ends. Each reduce pass that names one of those map passes as its input is evaluated for the
scope, as after a committed run. A scope left without members is instead removed from that
reduce pass, with its idle timer, and from the passes that reduce it in turn, whether or not
each held an entry for the scope. Removing a subject that has no entry changes nothing. A
subject reported after its removal is new.

`scope_removed(scope)` removes every entry of the scope from map and reduce passes under the
same rules for state, staged outputs and leases, disarms the scope's idle timers whether or not
it holds an entry, and returns the keys removed. A reduce pass without an input has no members
whose removal would take the scope out of it, so an application that deletes a scope reports it
here. A scope reported after its removal is new: for a run that outlives the scope, the
application reports only `assignment_ended`.

Where the store fails, `subject_removed` and `scope_removed` remove no entry and disarm no
timer, and the application repeats the call for the keys. The reduce passes that keep the scope
may by then have been evaluated without the subject.

`pause()` stops `next()` yielding and loses nothing; `resume()` continues. `counts()` reports
each pass's entries by state.

## Store

`Store` is the trait an application implements over its own storage:

```rust
pub trait Store: Send + Sync {
    async fn entry(&self, key: &EntryKey) -> Result<Option<Entry>, Failure>;
    async fn entries(&self, pass: &PassName) -> Result<Vec<Entry>, Failure>;
    async fn write(&self, entry: Entry) -> Result<(), Failure>;
    async fn remove(&self, keys: &[EntryKey]) -> Result<Vec<EntryKey>, Failure>;
    async fn claim(&self, assignment: &Assignment) -> Result<bool, Failure>;
    async fn claims(&self) -> Result<u64, Failure>;
    async fn assignment(&self, id: &AssignmentId) -> Result<Option<Assignment>, Failure>;
    async fn assignments(&self) -> Result<Vec<Assignment>, Failure>;
    async fn stage(&self, id: &AssignmentId, staged: Staged) -> Result<(), Failure>;
    async fn staged(&self, id: &AssignmentId) -> Result<Vec<Staged>, Failure>;
    async fn end(&self, id: &AssignmentId, entries: Vec<Entry>) -> Result<(), Failure>;
}
```

`entries` lists a pass's entries in one stable order, the store's. `remove` is atomic: it
removes the entries under the keys and any output staged for them, takes the keys out of the
open assignments that lease them and returns the keys that held an entry, in the order given.
The order of the other entries does not change. `claim` is atomic: it leases every entry the
assignment names, opens the assignment and counts the claim, or changes nothing and returns
`false`. `claims` is that count, which never falls. `stage` holds outputs in staging order; a
later output for an entry replaces the earlier in its place. `end` is atomic: it closes the
assignment, discards its staged outputs and writes the entries given, each under its key. The
coordinator works those entries out: the assignment's, completed or released, and those of the
reduce passes that its commit changes. A store's failure reaches the coordinator's caller as
`work.store`.

The application calls `assignment_ended` with `Outcome::Committed` when its durable commit of
the run succeeds. That commit keeps an output only where the open assignment still names its
entry, since the entry's subject or scope may have been removed during the run. A failed or
cancelled run is `Outcome::Abandoned` and commits nothing.

`MemoryStore` keeps entries and open assignments in memory, in the order written.

## Conformance

`conformance::run(fresh)` plays each case against an empty store that `fresh` supplies and
returns the cases that failed, each with what it found.

| Case | Proves |
|---|---|
| `entries` | An entry reads back as written; a write replaces it in place; a pass lists its own entries in one order |
| `claim` | A claim leases every entry it names or none; an entry is leased once; open assignments are listed in the order claimed; granted claims are counted and refused ones are not |
| `stage` | Outputs are held in staging order; a later output for an entry replaces the earlier in its place |
| `end` | An ending writes every entry given, whether or not the assignment leased it or the store held it; the entries keep their order; other assignments and their staged outputs stay |
| `closed` | An ended assignment is not listed and takes no further operation |
| `remove` | Every entry under the keys goes, with its staged output and its place in the assignment that leased it; the keys that held an entry are returned in the order given; the other entries keep their order; an entry written again under a key is not the assignment's |

## Boundary

Battersea owns the records, the due policies, the coordinator and the in-memory store.
Applications keep storage, the outputs themselves, the choice of when to ask for the next
assignment and the runs that carry assignments out.

## Verification

On `MemoryStore` with a `ManualClock`:

| Clause | Distinguishing proof |
|---|---|
| Assignment | Two requests never yield the same entry; a bound of one per scope yields one assignment for that scope until it ends |
| Lease | An assignment that expires returns its entries to waiting; one that committed does not repeat |
| On change | An unchanged subject under an unchanged recipe is never due again |
| Threshold and idle | A measure one over the bound is due and one at it holds; advancing the clock past idle makes the scope due; a run before that arms the timer afresh |
| Staleness | A changed recipe marks done entries stale and keeps their outputs; they are assigned after waiting entries of the same priority |
| Reduce | A scope is due only when every member is done in the input pass and is stale after a member's output changes |
| Removal | A removed subject has no entry in any map pass and is not counted; a later recipe change never assigns it; removing a subject without an entry changes nothing |
| Removal under a lease | The assignment stays open for its other entries; an output staged for the subject is not done, and staging another is `work.not_assigned`; an output being staged is held before the removal |
| Return | A subject reported after its removal is waiting, with no output and no attempts; its next assignment has a new identity, and the run that held it before cannot stage for it or end its lease |
| Removal and reduce | A scope is stale once a member is removed, under the digest of the members left; a scope without members leaves each reduce pass over it and its idle timer never elapses |
| Scope removal | A removed scope has no entry in any pass, with or without an input, and is not counted; a later recipe change never assigns it; other scopes keep their entries; removing a scope without an entry removes nothing |
| Scope removal under a lease | The scope's assignments stay open without entries; staging for one is `work.not_assigned` and its commit completes nothing; an output being staged is held before the removal; the scope made due again is waiting, with no output and no attempts, and its next assignment has a new identity |
| Scope removal and idle | A removed scope's idle timers never elapse, in any pass and without an entry there; another scope's still does |
| Removal and failure | Whichever call of the store fails, a removal removes no entry and leaves the scope's idle timer armed; repeating it returns the keys and leaves the entries that an uninterrupted removal does |
| Pause | A paused coordinator yields nothing and loses nothing; resuming continues |
| Commit | An abandoned run's staged outputs are not done, and a stale entry it held keeps its output; a committed run's are done in order |
| Ending and failure | Whichever call of the store fails, an ending changes no entry and the assignment stays open; repeating it returns and leaves the entries that an uninterrupted ending does, stale ones and reductions included |
| Conformance | The suite passes on `MemoryStore`; a store that breaks a clause fails with the case named |
