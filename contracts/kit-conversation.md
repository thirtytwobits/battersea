# Conversation kit

Status: implemented; designed in [#69](https://github.com/thirtytwobits/battersea/issues/69). Built
to the [kit contract](kits.md).

The conversation kit is the node set of a chat loop: it takes a prompt, calls a model with the
conversation so far, records the reply and keeps the conversation within a budget. Its handlers
reach the application's transcript, model, tools and spend through `Port`. The application
keeps its sessions, its storage and its own vocabulary; the kit never names them.

## Parts

| Part | Form |
|---|---|
| Crate | `battersea-kit-conversation`, kit name `conversation` |
| Descriptor | `pub const KIT: battersea_kit::Kit` |
| Definitions | `MANIFEST` at `src/nodes.yaml`; `register_token_types(registry, &Options { extension_schema })` |
| Handlers | `register_handlers<H: Port>` |
| Port | `pub trait Port: ExecutionHost` |
| Reference host | `impl Port for battersea_kit::ReferenceHost<reference::State>` |
| Compaction | `compaction::Policy`, `compaction::pass` and `compaction::refinement_pass`, on the [work coordinator](work.md) |
| Conformance | `conformance::run`, behind the `conformance` feature |
| Example host | `examples/kit-conversation`, a transcript in files |

The kit has no editor package. Every parameter uses a built-in editor.

## Names

Handler ids are `conversation.*`, token types `conversation.*` and class names `Conversation*`.
The kit references `prompt.fragment` and `chat.raw` from the shared vocabulary.

| Class | Handler id | Kind | Behaviour |
|---|---|---|---|
| `ConversationPrompt` | `conversation.prompt` | source | Emits the activation's `prompt` value as `prompt.fragment` and as a user `conversation.turn` |
| `ConversationStaticPrompt` | `conversation.static_prompt` | source | Emits its `text` parameter as `prompt.fragment` |
| `ConversationTranscript` | `conversation.transcript.source` | source | Emits the transcript's committed turns as `conversation.turns` and renders them as `prompt.fragment` |
| `ConversationMemory` | `conversation.memory` | source | Emits the latest summary and the turns after it that fit `budget` tokens, as `conversation.turns` and rendered `prompt.fragment` |
| `ConversationChat` | `conversation.chat` | inline | Calls the model with `system`, `history` and `prompt`; streams `text` and `reasoning`; publishes `reply`, `status` and `tool_rounds` |
| `ConversationBuffer` | `conversation.buffer` | inline | Collects a `chat.raw` stream into one `prompt.fragment` within `retain` bytes |
| `ConversationSignalTap` | `conversation.tap` | inline | Passes its input through and fires `received` |
| `ConversationOutput` | `conversation.output` | sink | Delivers text to the application through the port |
| `ConversationTranscriptOutput` | `conversation.transcript.output` | sink | Stages each turn it receives for the application to commit |
| `ConversationCompactionRequest` | `conversation.compaction.request` | sink | Measures the transcript and has the coordinator evaluate its compaction |
| `ConversationCompactionParser` | `conversation.compaction.parse` | inline | Parses a compaction response into a `conversation.summary` |
| `ConversationMemoryOutput` | `conversation.memory.output` | sink | Stages a summary against its assignment and writes it as the transcript's memory |
| `ConversationRefinementSource` | `conversation.refine.source` | source | Emits the turn named by the activation's `turn` value for refinement |
| `ConversationRefinementParser` | `conversation.refine.parse` | inline | Parses a refinement response into a `conversation.revision` |
| `ConversationRefinementOutput` | `conversation.refine.output` | sink | Stages a revision against its assignment and revises the committed turn through the port |

`ConversationChat` fires `completed` when it publishes a reply and `over_budget` when the
budget check refuses dispatch. `ConversationCompactionRequest` fires `requested` or `held`.

## Types

Each record carries the application's extension at `extension`. The reference host's extension
schema is `true`.

| Token type | Record |
|---|---|
| `conversation.turn` | `Turn<X>`: `id`, `role` (`system`, `user`, `assistant`, `tool`), `content` as `battersea_model::ContentBlock` values, `created_at`, `revision`, `extension` |
| `conversation.turns` | `Vec<Turn<X>>` in transcript order |
| `conversation.summary` | `Summary<X>`: `text`, `through` (the id of the last turn it covers), `assignment`, `extension` |
| `conversation.revision` | `Revision<X>`: `turn`, `content`, `assignment`, `extension` |
| `conversation.call_status` | `CallStatus`: `outcome` (`completed`, `failed`, `cancelled`, `over_budget`), `stop_reason`, `usage` as `battersea_model::Usage`, `rounds` |
| `conversation.tool_rounds` | `Vec<ToolRound>`: each round's calls with `id`, `name`, `arguments`, `ok`, `result` and `ToolCallEvidence` |

The port assigns `id` and `created_at` when it stages a turn; a turn the kit emits before
staging has neither. `revision` counts the revisions applied to a committed turn, from zero.

Port records that are not tokens: `CallRecord` (`node`, `status`, `reports`, the reservation
it settled, `started_at`, `finished_at`). `reports` holds the [report](call-report.md) of each
provider request the call made, in order. A reservation is the `battersea_model::Reservation`
that [the call report](call-report.md) states.

## Port

```rust
pub trait Port: ExecutionHost {
    type Extension: Serialize + DeserializeOwned + Clone + Default + Send + Sync;
    type Work: battersea_work::Store;
    fn run_state(state: &mut Self::State) -> &mut RunState<Self::Extension>;
    fn clock(&self) -> Arc<dyn Clock>;

    // Transcript
    async fn turns(&self, state: &Self::State, transcript: &TranscriptId) -> Result<Vec<Turn<Self::Extension>>, Error>;
    async fn stage(&self, state: &mut Self::State, turn: Turn<Self::Extension>) -> Result<TurnId, Error>;
    async fn revise(&self, state: &mut Self::State, revision: Revision<Self::Extension>) -> Result<(), Error>;

    // Memory
    async fn memory(&self, state: &Self::State, transcript: &TranscriptId) -> Result<Memory<Self::Extension>, Error>;
    async fn write_summary(&self, state: &mut Self::State, summary: Summary<Self::Extension>) -> Result<(), Error>;

    // Calls
    fn engine(&self, state: &Self::State, node: &str) -> Result<Arc<dyn EngineAdapter>, Error>;
    fn tool_plan(&self, state: &Self::State, node: &str) -> Result<ToolPlan, Error>;
    async fn reserve(&self, state: &mut Self::State, node: &str, estimate: Usage) -> Result<Reservation, Error>;
    async fn settle(&self, state: &mut Self::State, reservation: Reservation, usage: Usage) -> Result<(), Error>;
    async fn record_call(&self, state: &mut Self::State, record: CallRecord) -> Result<(), Error>;

    // Work
    fn work(&self, state: &Self::State) -> Arc<Coordinator<Self::Work>>;

    // Output
    async fn deliver(&self, state: &mut Self::State, text: String) -> Result<(), Error>;
}
```

`Memory<X>` is the latest `Summary<X>`, if any, and the turns after it. `ToolPlan` is the
run's `EngineLocalToolDefinition`s, its `EngineLocalToolExecutor` and a round limit that caps a
chat node's `max_tool_rounds`; a plan without definitions runs the call without tools. `work`
is the coordinator that holds the kit's passes, over the application's `Store`. A record the
kit creates, such as the
prompt's turn or a parsed summary, carries `Extension::default()`; the port replaces it when it
stages, writes or applies the record. The kit's timestamps read the port's clock.

`RunState<X>` declares `STATE_VERSION`, the version of a run's serialised form: this state and
the kit's tokens the run holds. It holds the run's `transcript`, the turns the run has staged,
its call records, its reservations, its deliveries and the text its buffers hold. The
application includes it in its versioned host state, and resume refuses another version.

The port waits for no assignment and lists no memory artifacts: the application runs the
compaction flow when it chooses and reads its own records. The kit never commits a turn. Staged turns
become committed when the application's durable commit of the activation succeeds; a failed or
cancelled activation leaves them uncommitted.

## Nodes

`ConversationChat` builds one `EngineTextStreamRequest` from `system`, the `history` turns and
`prompt`, with the run's tool plan and the node's `parameters` for `EngineChatParameters`. The
round limit is `max_tool_rounds` capped by the plan and clamped to the range the adapters
accept, as `EngineChatParameters::max_tool_rounds` clamps it. It counts the request's input
tokens with `count_tokens`; an empty request measures zero without a count, and a count that
states no input tokens is `conversation.provider_failed`. A count above `budget`
refuses dispatch with the recoverable failure `conversation.over_budget`, fires `over_budget`,
records the call and publishes a `status` with that outcome. It then reserves spend, with an
estimate of the input tokens counted and the output tokens the call may write; a refused
reservation is `conversation.spend_refused`. It streams through `start_provider`: each
`TextDelta` is a `chat.raw` delta on `text`, each `ReasoningDelta` one on `reasoning`, tool
events accumulate `tool_rounds`, and the stream's final text is the assistant `reply`. Each
`Report` event is the [report](call-report.md) of one provider request. The reports' usage
together settles the reservation, and the call is recorded with its status and its reports
before the node's outputs close. `engine` returns an adapter whose stream carries those
reports, as an adapter the model registry builds does. The activation token cancels the stream; cancellation retains its control
outcome, records no call and leaves the reservation open for the application to settle. A
provider error ends the call with the failed status published and the reservation settled with
the usage reported: `conversation.tool_rounds_exhausted` where the model crate names exhausted
tool rounds, `conversation.provider_failed` otherwise. Either code carries the adapter's
[failure](failures.md) unchanged. The error's tool-call evidence, where it
carries any, is attached to the call it names in `tool_rounds`.

`ConversationMemory` fits turns newest first until adding one would exceed `budget`, measured by
the port's engine as it measures the chat request. The summary is not counted. An assistant turn
that calls tools and the turns answering its calls, in the tool or the user role, are one unit,
kept or dropped together, so the history is a request `validate_messages` accepts.

`ConversationBuffer` holds at most `retain` bytes of collected text and refuses a stream that
exceeds it with the runtime's `capacity_exhausted`; `retain` declares `shapes_output: false`.
`ConversationTranscriptOutput` stages turns in delivery order; a `conversation.turns` value stages
each turn in turn.
`ConversationCompactionRequest` measures the turns it receives with the transcript's memory and
has the coordinator evaluate the compaction pass with the `after_run` trigger, its `max_turns`
and `max_tokens` replacing the pass's bounds. It fires `requested` when the evidence is `due`
and `held` otherwise. `ConversationCompactionParser` reads the response as the summary's text,
covering the turns it was given through the last. `ConversationRefinementSource` emits the
committed turn the activation's `turn` value names, and `ConversationRefinementParser` reads
the response as that turn's revision. Each parser names the assignment in the activation's
`assignment` value, if any, and refuses a response without text as
`conversation.unparsable_response` and a turn without an id as `conversation.unknown_turn`.

`ConversationMemoryOutput` and `ConversationRefinementOutput` first stage their record's
digest against the assignment the record names, for the transcript's compaction entry or the
turn's refinement entry. An assignment that is not open, or that does not lease that entry,
is `conversation.unknown_assignment`, and nothing is written. `ConversationMemoryOutput` then
writes the summary, and `ConversationRefinementOutput` revises the turn, refusing a turn the
transcript does not hold as `conversation.unknown_turn`. A record that names no assignment is
written without staging.

The codes above are recoverable node failures: the kit and its port raise them with
`Error::recoverable`, with external effects settled, so `emit` and `skip` apply to them. Cancellation, capacity and contract violations retain their
control outcomes.

## Compaction

A transcript is a scope of the [work coordinator](work.md) and its turns are subjects. The
coordinator `Port::work` returns holds two passes:

| Pass | Shape | Due |
|---|---|---|
| `conversation.compaction` | Reduce, one run for each transcript | `Policy::due()` |
| `conversation.refinement` | Map | When the application makes a turn's entry due |

`compaction::Policy` is `max_turns`, `max_tokens` and `idle`, each optional.
`compaction::pass(policy, recipe)` and `compaction::refinement_pass(recipe)` build the passes;
the recipes are the application's. `Policy::due()` is pure. It measures `turns`, the turns
after the summary, and `tokens`, their tokens as the engine counts them. With the `after_run`
trigger it decides `due` when `turns` exceeds `max_turns` or `tokens` exceeds `max_tokens`.
With the `idle` trigger it decides `due` when the policy sets `idle` and any turn follows the
summary. Otherwise it decides `hold`. The evidence records the trigger, the measures and the
bounds applied.

`compaction::after_run(host, state, transcript)` measures the transcript's memory and tells the
coordinator a run on it ended, which evaluates with `after_run` and arms the transcript's idle
timer afresh where the policy sets `idle`. Once the coordinator's `idle_elapsed()` names the
transcript, `compaction::idle(host, state, transcript)` evaluates with `idle`.
`compaction::entry(transcript)` and `compaction::refinement(transcript, turn)` are the keys of
the entries; the application makes a turn due for refinement with the coordinator's
`make_due`.

The coordinator yields at most one compaction assignment for a transcript until the
application reports that the assignment's run ended. The application starts the compaction or
refinement flow for an assignment with the assignment's identity as the activation's
`assignment` value, and for refinement the subject as its `turn` value. It reports
`Outcome::Committed` once its durable commit of the run succeeds and `Outcome::Abandoned`
otherwise.

## Reference host

`reference::State` holds transcripts and their turns, staged turns by run, summaries, a
coordinator over `battersea_work::MemoryStore`, a spend ledger, call records, deliveries and a
scripted `EngineAdapter`. `State::with_policy` sets the compaction pass's policy. The script is a list of
responses, each a text or a tool-call batch, consumed in order; token counts are the request's
text length in words. Each response is one provider request, which the engine reports. The reference host commits a run's staged turns when its activation
completes, without durability, and refuses an unknown transcript or turn.

## Model-facing text

The manifest holds three formatter blocks: `conversation.turn` renders one turn as its role and
text, `conversation.transcript` renders turns in order, and `conversation.memory` renders the
summary followed by the turns after it. `ConversationTranscript.text` and
`ConversationMemory.context` reference them. The instructions a compaction or refinement flow
gives the model are the application's prompts, not the kit's.

## Conformance

Cases seed the transcript and script the engine through `conformance::Probe`, a trait behind
the `conformance` feature that a host implements for the suite beside `Port`:

```rust
pub trait Probe: Port {
    /// The extension the suite's seeded records carry.
    fn extension(&self) -> Self::Extension;
    /// Creates `transcript` holding `turns` committed and `summary` as its memory.
    async fn seed(&self, state: &mut Self::State, transcript: TranscriptId, turns: Vec<Turn<Self::Extension>>, summary: Option<Summary<Self::Extension>>) -> Result<(), Error>;
    /// Installs the responses the engine returns, in order.
    async fn script(&self, state: &mut Self::State, responses: Vec<ScriptedResponse>) -> Result<(), Error>;
    /// Offers `plan` to every chat node of the run.
    async fn offer_tools(&self, state: &mut Self::State, plan: ToolPlan) -> Result<(), Error>;
    /// The observable state: the transcripts' turns and summaries, the run's staged turns,
    /// call records, open reservations and deliveries.
    async fn snapshot(&self, state: &Self::State) -> Result<Snapshot<Self::Extension>, Error>;
}
```

The kit implements `PortAccess<H: Probe>` once over these operations and the port's
coordinator: a case's `Seed`, `Lease`, `Script` and `Tools` operations run before the
activation. `Lease` makes an entry due and leases it to the coordinator's next assignment.
After the activation the suite compares `snapshot`, each turn and reservation id replaced by
its order of appearance and the extensions removed, with the entries of the kit's passes and
what is staged against each of their open assignments. The reference host and the example host implement `Probe`; an application implements
it on its test host. A `ScriptedResponse` is a text, a reasoning delta, a tool-call batch or a
wait on the clock; the suite's `Tools` operation answers every call with `Echo`, which returns
the call's arguments. A case may cancel the activation at the wait after its last clock step.

| Case | Proves |
|---|---|
| `prompt` | The prompt source emits the activation value and a user turn; the static prompt emits its parameter |
| `transcript` | The transcript source emits seeded turns in order and renders them |
| `memory-budget` | Memory emits the summary and the newest turns that fit the budget; a budget that falls between a tool call and its result drops both |
| `chat-stream` | Text and reasoning deltas, the reply, the status and a settled reservation |
| `chat-tools` | One tool round through the plan's executor; `tool_rounds` carries its evidence |
| `chat-over-budget` | No dispatch, `over_budget` fires, the status says so, nothing is reserved |
| `chat-cancelled` | Cancelling the activation while the engine waits on the clock stops the stream with the cancelled outcome; no reply or status is published and the reservation stays open |
| `buffer-overflow` | A stream beyond `retain` fails the buffer with the runtime's capacity code; `chat-stream` collects one within it |
| `stage` | Turns are staged in delivery order and committed on completion |
| `compaction-request` | A transcript over the node's `max_turns` has one waiting compaction entry with the evidence; under it, `held` fires |
| `memory-output` | The summary is written, naming the activation's `assignment`, and its digest is staged against that assignment |
| `refine` | The named turn is emitted, the revision parsed, staged against the activation's `assignment` and applied, and `revision` increments |

The example host keeps transcripts in files under a directory the test owns, one file per
transcript, and runs the suite against them.

## Boundary

Battersea owns the conversation nodes and compaction over the port. Applications keep
sessions, storage and durable commits, with the story memory and media the
[execution contract](execution.md) places under Application.

## Verification

| Clause | Distinguishing proof |
|---|---|
| Names | `KIT.check` passes; a handler id, token type or class name outside `conversation` is refused |
| Turn identity | A turn emitted by the prompt source has no id; the staged turn has the id the port assigned |
| Budget | A request one token over `budget` is not dispatched; one at the budget is |
| Spend | A call is reserved with its counted input tokens and its output limit; the usage of the stream's reports settles the reservation; a refused reservation dispatches nothing |
| Reports | A call records the report of each provider request it made: one for a call without tools, one more for each tool round |
| Cancellation | Cancelling mid-stream ends the activation cancelled with no call recorded, the reservation open and no reply staged |
| Tool rounds | A scripted tool call runs through the plan's executor; the limit yields `conversation.tool_rounds_exhausted` |
| Staging | A failed activation commits nothing on the reference host; a completed one commits in order |
| Memory | The summary is not counted against `budget`; turns are fitted newest first; a tool call and its results leave together |
| Compaction | `Policy::due()` decides from the trigger and the measures alone; the coordinator yields one assignment per transcript until its run ends |
| Idle | Advancing the clock past `idle` makes a transcript under both size thresholds due; a run before that arms the timer afresh; an idle-only policy is due on no other trigger |
| Refinement | A revision increments `revision` and leaves the turn's id; an unknown turn is refused; an assignment that is not open is refused and nothing is written |
| Model-facing text | `model_facing_text` has the three blocks and the two references; changing a block changes it |
| Conformance | The suite reaches a host through `Port` and `Probe` only; it passes on the reference host and the file-backed example; a port that drops a staged turn fails with `stage` named |
