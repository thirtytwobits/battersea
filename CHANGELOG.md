# Changelog

## Unreleased

### Breaking

- `battersea_work::Store` gains two operations. `remove` removes entries in one atomic step, each
  with its staged output and its place in the assignment that leases it, and returns the keys that
  held one. `claims` is the number of claims the store has granted. The conformance suite's
  `remove` and `claim` cases check them.
- An assignment is numbered by the store's count of claims, and `Entry::claims` is removed. A
  store that keeps entries from an earlier version starts its count at or above the greatest
  `claims` they held, so that no identity is issued twice.
- `battersea_work::Store::end` takes the entries to write as the assignment closes and returns
  nothing. The coordinator completes and releases entries, so `Ending`, `Entry::complete` and
  `Entry::release` are no longer public. The conformance suite's `end` case replaces `commit` and
  `abandon`.

### Added

- `Coordinator::subject_removed` tells the work coordinator that a subject has gone. Its entries
  are removed from every map pass, the passes that reduce its scope are evaluated without it, and
  the keys removed are returned. See [the work contract](contracts/work.md).
- `Coordinator::scope_removed` tells the work coordinator that a whole scope has gone. Its entries
  are removed from every pass, including a reduce pass without an input, its idle timers are
  disarmed and the keys removed are returned.
- Where the store fails, `subject_removed` and `scope_removed` remove nothing and may be repeated.

### Fixed

- `Coordinator::assignment_ended` changes nothing where the store fails, and may be repeated. A
  failure after the assignment closed left a reduction that was never due, or an entry done under
  a recipe or content that had changed, and repeating the call was `work.unknown_assignment`.

## 0.36.0

### Breaking

- Battersea builds on Clapham 0.12.0. Hosts that share Clapham types with Battersea must
  use the same `v0.12.0` Git tag. Await `McpConnection::close` before reaping a child.
- Every model call returns a `battersea_model::CallReport`: its origin, exchange, usage and
  timing. A chat stream carries one `EngineTextStreamEvent::Report` for each provider request
  and `MediaRenderResult` holds `report`. See
  [the call report contract](contracts/call-report.md).
- `battersea_model::Usage` is the workspace's usage record. `EngineTokenUsage` and
  `battersea_telemetry::accounting::Usage` are removed, with the `turn_index` and
  `total_tokens` fields. `Money` moves to `battersea_model`, and `Money::validate` is
  `Money::is_exact`.
- A registry-built chat adapter emits no `TokenUsage` or `ResponseOpened` event: it folds them
  into the request's report. `ResponseOpened` gains `attempts` and `status`, and the tool loop
  emits no empty usage event at a turn's start. The tool loop and the OpenAI background
  streams announce each request's timing with `RequestFinished`, which the registry reports.
- `EngineAdapter::count_text_stream_input_tokens` is `count_tokens` and returns `Usage`.
- An adapter supplies a report's exchange, usage and timing, and the `ProviderRegistry` that
  builds the adapter names the origin on its reports and failures.
- The Responses checkpoint codec is version 2: the checkpoint of a pending background response
  states when it was created, and the turn that completes it is timed from then. A version 1
  checkpoint is refused.
- `MediaRenderResult::provider_job_id` and `timing` are removed: the job is the report's
  exchange request identifier and the timing is the report's. `MediaProvenanceTiming`, its
  source and confidence enums and `MediaRenderResult::without_envelopes` are removed.
  `MediaGenerationBatchReporter::report_batch` takes a `MediaBatch`, and
  `MediaSubmission::Complete` holds its result boxed.
- `battersea_providers::media::MediaTimingRecorder` is `battersea_model::TimingRecorder`, and
  `finish_client_estimate` is `finish`.
- `PriceCatalogue::cost` takes a `CallReport` and prices it by the report's provider and
  model. `PriceCatalogue::total` totals several provider requests.
  `battersea_telemetry::usage::UsageAccumulator` is removed.
- The conversation kit's `CallStatus::usage` is `battersea_model::Usage` and `CallRecord`
  gains `reports`. The kit reads usage from the stream's `Report` events.
- `battersea_model::Reservation` is the reservation a host returns, and its estimate is a
  `Usage`. The conversation kit's `SpendEstimate` and `Reservation` are removed, and its
  `RunState::STATE_VERSION` is 3; resume refuses a run stored under an earlier version.
- `battersea_kit::Host` is what an application supplies once for every kit it mounts: `type
  Work`, `work`, `reserve` and `settle`. Each kit's `Port` extends it and declares none of
  them. A refused reservation is `kit.spend_refused`; `conversation.spend_refused` is
  removed. A node holds a reservation in the run state until the host has settled it.
- `battersea_kit::ReferenceHost` implements `Host`: `with_passes` gives its coordinator a
  kit's passes, and `set_budget`, `budget` and `ledger` are its spend. The conversation
  kit's `reference::Store` holds no ledger or budget, and `reference::passes` gives the kit's
  passes.
- The conversation kit's `reference::State` is
  `battersea_kit::reference::Shared<Store, RunState>`, built by `reference::state`.
  `State::new` takes the store and the run state, `another_run` takes a run state, and
  `State::engine` is removed.
- `examples/kits` mounts both kits on one host and runs both suites. It replaces
  `examples/kit-conversation`, and `cargo xtask check` refuses a kit it does not mount.
- `Price::ceiling` takes a reservation's estimate as `Usage`.
- The conversation kit's `Options` is `battersea_kit::Options`. `RunState::STATE_VERSION`,
  `to_versioned` and `from_versioned` are `battersea_kit::Versioned`'s, so a caller imports
  the trait.
- `Suite::register_token_types` takes `&Options`, and `Suite::register` replaces each kit's
  `conformance::register_for_suite`. Each kit's `conformance::ReferenceFixture` and
  `reference_host` are the constant `conformance::REFERENCE`. The kits' re-exports of the
  harness's `CaseFailure`, `Divergence`, `Fixture`, `Outcome`, `Played` and `Side` are removed.
- `battersea_runtime::Error` is the error the runtime, handlers and hosts raise. The
  `ExecutionError` trait, `ExecutionHost::Error`, `battersea_kit::NodeError`, `NodeResult`
  and `battersea_kit::reference::ReferenceError` are removed, and every signature that named
  `H::Error` returns `Error`. `Error::recovery_required` is `Error::interrupted`.
- A handler classifies a recoverable node failure by raising it with `Error::recoverable`.
  `ExecutionError::recoverable_node_failure` is removed: no host classifies a refusal by its
  reason. Kits raise their own codes this way.
- `battersea_runtime::Run<X>` is a host's run state. `battersea_kit::reference::ReferenceState`
  is removed, and the kit's state is at `state` where it was at `kit`.
- `ExecutionHost::registry` is required: the datatype registry automation writes convert
  through. `resolve_parameter_write`, `commit_parameter_write`,
  `controller_activation_effects`, `prepare_logic_outputs` and `logic_gate_label` have
  defaults, as do `ActivationHost::validate_activation`, `accept_activation`,
  `preflight_activation`, `complete_execution` and `retain_execution_phase`.
- A refused automation write has the runtime code `invalid_parameter_write`, and a host that
  does not evaluate logic nodes refuses them with `unsupported_host_operation`. The reference
  host's codes `invalid_parameter_write` and `no_logic_evaluator` are removed.
- The conversation kit runs compaction and refinement on the work coordinator.
  `compaction::Runner`, `compaction::evaluate`, `PolicyEvaluation`, `JobId`, `JobState`,
  `CompactionJob` and the port's `policy`, `request_compaction` and `transition` are removed.
  The host's coordinator holds `compaction::pass` and `compaction::refinement_pass`. The
  application reports a run with `compaction::after_run` and ends each assignment with
  `assignment_ended`.
- `Summary.job` is `Summary.assignment`, `Revision` gains `assignment`, the activation value
  `job` is `assignment` and `conversation.unknown_job` is `conversation.unknown_assignment`.
- The conversation kit's `conformance::Probe::seed_job` and `Snapshot.jobs` are removed. The
  suite leases entries and reads them through the host's coordinator.

### Added

- `battersea-kit-embedding` is the embedding kit: nodes that embed the texts a work
  coordinator's assignment leases, stage each vector for the application to commit and find
  the stored vectors nearest a query, over the application's texts, embedding model, spend
  and vector store. See [the embedding kit contract](contracts/kit-embedding.md).
- `ProviderRegistry::register_embedding` and `create_embedding` build an embedding adapter
  from an `EmbeddingBackendConfig`. The backend's deadline bounds each call on the host's
  clock, and each report and failure names the backend. `MockEmbeddingAdapter::provider` and
  `LocalEmbeddingAdapter::provider` are the providers' registrations.
- `PriceCatalogue::from_litellm_json` imports embedding prices beside chat prices.
- `battersea-kit` supplies what kits share, and depends on `battersea-work`: `Options`,
  `Versioned`, `schema::of`, `schema::register` and `schema::embed_extension`, `node::token`,
  `node::record`, `node::render` and `node::refused` and, for a suite, `Suite::new`,
  `Suite::register`, `Case::new`, `Reference`, `Aliases`, and `conformance::flow`,
  `with_tokens`, `lease`, `observed` and `message`. [The kit standard](contracts/kits.md)
  lists what a kit defines itself.
- `battersea_model::EmbeddingAdapter` turns a batch of texts into one vector for each, with
  the call's report, and states its model's identifier and dimension. `batch_limit` is the
  most texts one call to `embed` takes, and `count_tokens` states the tokens the model reads
  for a batch. `battersea-providers` supplies `MockEmbeddingAdapter`, which estimates a token
  for every four characters, and, behind the `local-embedding` feature,
  `LocalEmbeddingAdapter`, which runs a Model2Vec model from files the host supplies with no
  network call, counts with the model's tokeniser and yields to the host after every 64
  texts. See [the embeddings contract](contracts/embeddings.md).
- `battersea-work` assigns work to runs over time: passes with on-change, threshold and idle
  due policies, entries, leased assignments, staleness on a changed recipe or digest, and a
  `Store` trait with an in-memory store and a conformance suite. See
  [the work contract](contracts/work.md).
- `battersea_flow::recipe::digest` digests the part of a flow that decides a node's output, so
  a host can tell whether an edit invalidates what it stored. A catalogue parameter that only
  bounds resources declares `shapes_output: false`; `ConversationBuffer.retain` does.

### Documentation

- The conversation kit contract is marked implemented.

## 0.35.0

### Breaking

- Battersea builds on Clapham 0.11.0. A host that also depends on Clapham takes the `v0.11.0`
  tag; Cargo treats each Git tag as a separate `clapham` crate.

## 0.34.0

### Breaking

- Battersea builds on Clapham 0.10.1. A host that also depends on Clapham takes the `v0.10.1`
  tag; Cargo treats each Git tag as a separate `clapham` crate.

## 0.33.0

### Breaking

- A flow document of another version is reported as incompatible and refused; no step converts
  it. `upgrade_v1_document`, `upgrade_v2_document` and `document::Upgrades` are removed.
- `battersea.flow.upgrade` is removed, with `UpgradeRequest`, `FlowUpgrade`,
  `FlowHost::plan_upgrade` and `FlowHost::apply_upgrade`, the codes `stale_upgrade_revision`
  and `upgrade_revision_required`, and the scope `battersea:flows:admin`.
- `validate_execution_contract` and `requireSupportedFlowVersion` report a document of another
  version as an unsupported version, in `load_document`'s words.
- `ContentBlock` has one native and one reasoning variant, each carrying the
  `ProviderContentOrigin` of the binding that returned it: `Native { origin, payload }` and
  `Reasoning { origin, text, signature }`. `NativeV2` and `ReasoningV2` are removed, and an
  adapter emits its content with its binding's origin. A binding refuses native or reasoning
  content another binding returned.
- `upgrade_provider_content` is removed.

## 0.32.0

### Breaking

- Battersea builds on Clapham 0.9.0. A host that also depends on Clapham takes the `v0.9.0` tag;
  Cargo treats each Git tag as a separate `clapham` crate.

## 0.31.0

### Breaking

- A flow document states `output_encoding`, `plain_fragment_delimiter` and `whitespace_mode`, each
  a value of its enumeration. A document that omits one, or gives it another value, is refused.
  Flow text source states them as it states `title`. The upgrades from versions 1 and 2 state
  them for a document that omits them.
- `FlowDocument::output_encoding`, `plain_fragment_delimiter` and `whitespace_mode` are
  `OutputEncoding`, `PlainFragmentDelimiter` and `WhitespaceMode`, in Rust and in TypeScript.
  `flow_output_encoding`, `flow_whitespace_mode`, `OutputEncoding::from_param_value`,
  `WhitespaceMode::from_param_value` and the `default_flow_*` functions are removed.
- A node-definition manifest's root is a document that holds `node_definitions`. A root that is a
  list is refused, by `battersea-flow` and by `battersea-kit`.
- The editor reads a stored selection from `selectedTarget`.
- `EngineChatParameters::neutral` replaces `default_for_provider`, and `merge_chat_parameters`
  takes no provider.
- `ValidatedProviderConfiguration::bind` returns `ConfiguredProviders`, and binds every backend
  it can. A backend whose service's credential does not resolve, or whose adapter cannot be
  made, has no adapter, and `ConfiguredProviders::chat_refusal` or `media_refusal` gives the
  refusal that `bind` returned as its error.
- A backend names its service and states no address or credential of its own.
  `EngineBackendConfigFile` and `MediaBackendConfigFile` have no `endpoint` or `auth`, and the
  schema's `backend` and `mediaBackend` have neither; `configuredChatBackend`,
  `configuredMediaBackend`, `auth` and `EngineAuthConfigFile` are removed.
- An adapter is made only for a backend bound to its service. `EngineBackendConfig` and
  `MediaBackendConfig` have no `endpoint` or `auth`; `credential` holds the credential the
  binding's service resolved. `EngineAuthConfig` is removed.
- `builtin_registry`, `register_builtin_providers`, `normalize_backends`,
  `normalize_media_backends`, `make_auth`, `upgrade_legacy_providers`,
  `LegacyProviderAssignment`, `media::prepare_media_request`, `media::accepts_aspect_ratio`,
  `media::accepts_size` and `ProviderCode::UpgradeRequired` are removed. A host registers
  adapters with `register_builtin_adapters` and binds a `ProviderConfiguration`.
- A Google image request's prepared path is `/interactions`, beneath the binding's base URL.
- A Replicate output on another origin is fetched with the credential only where the binding
  lists that origin in `deliveryOrigins`.

### Added

- `ConfiguredProviders::chat_for_request` makes a new adapter of a bound chat backend for one
  request, with that request's logger and, where given, its options.
- `ValidatedProviderConfiguration::prepare_media` prepares what a declared media backend would
  submit for a request, before any credential resolves.
- A refusal of a backend's options names the option the adapter's schema refuses, as its `cause`,
  and a refusal of a backend its adapter does not offer says which of the stream mode, the
  context overflow and the context window it does not offer.

### Fixed

- A backend states `contextOverflow: error` without listing `contextOverflow` in
  `supportedChatParameters`.
- The mock adapter requires no option. It required `timeoutMs`, which it has no use for.

## 0.30.0

### Breaking

- Battersea builds on Clapham 0.8.0. A host that also depends on Clapham takes the `v0.8.0` tag;
  Cargo treats each Git tag as a separate `clapham` crate.

### Fixed

- Battersea takes `jsonschema` 0.61.

## 0.29.0

### Breaking

- Battersea builds on Clapham 0.7.0. A host that also depends on Clapham takes the `v0.7.0` tag;
  Cargo treats each Git tag as a separate `clapham` crate.

## 0.28.0

### Breaking

- `jiff::Timestamp` replaces `chrono::DateTime<Utc>`, as `chrono` is unmaintained
  (RUSTSEC-2026-0543). It is the type of `clock::utc_now`, of `MediaJob::webhook`'s `now`, of
  `MediaJobSnapshot::output_expires_at`, of `MediaTimingRecorder::now` and `record_phase`'s start,
  and of the pianola `TappedEmission`, `PortEmission` and `ToolObservation` `at` fields.
- The `openai-images` option `user` is replaced by `safetyIdentifier`, sent as
  `safety_identifier`.

### Added

- `clock::rfc3339` writes a timestamp as `chrono`'s `to_rfc3339` did, and
  `clock::optional_utc_rfc3339` serialises an optional one as `chrono`'s serde did. Media timing,
  tool-loop and conversation timestamps and `MediaJobSnapshot::output_expires_at` keep their text.

### Fixed

- The lockfile takes `url` 2.5.9 for RUSTSEC-2026-0592, `rustls` 0.23.46 for RUSTSEC-2026-0285,
  RUSTSEC-2026-0346, RUSTSEC-2026-0348 and RUSTSEC-2026-0349, `rustls-webpki` 0.103.17 for
  RUSTSEC-2026-0382 and `webpki-roots` 1.0.12 for RUSTSEC-2026-0381.
- The OpenAI adapters take async-openai 0.43.0's Responses and image types, without its client.

## 0.27.0

### Breaking

- `battersea-failure` is a new crate. `Failure` replaces `EngineAdapterRequestError` and
  `EngineAdapterErrorInfo`, and carries the reporter, origin, exchange, native detail, partial
  output and cause described in `contracts/failures.md`. `battersea-model` and `battersea-flow`
  re-export it.
- `ExecutionError` constructors take `impl Into<Failure>`, and `failure()` replaces `message()` as
  the required method. `NodeError`, `RecoverableNodeFailure` and `FlowNodeFailure` hold a `Failure`
  in place of a message; `FAILURE_MESSAGE_BYTES` is removed. The `node_failure` token and the
  TypeScript `FlowNodeFailure` carry `failure`.
- `MessageStop` carries `class: StopClass` and the provider's terminal payload as `native`;
  `StopReason` is removed. `EngineTextStreamEvent::ResponseOpened` is a new variant.
- Scheduler, execution and conversation checkpoints are version 3, and tool approval journals
  are version 2. Records of other versions are refused.
- Failure messages use fixed wording, and the `Failure` constructors take `&'static str`. A
  provider's message, a response body and a lower error's text are in native detail or the cause.
  A node, an edge, a limit or another value Battersea names is in the new `context` part, which
  `Failure::with_context` sets and `Display` prints after the message. `From<String>` for `Failure`
  is removed.
- `ExecutionHost::request_activation_cancel` takes `&'static str`. `PumpError::failure` and
  `RecoveryError::failure` give each error as a `Failure`.
- `ProviderEvent::Failure` carries a `Failure` in place of a message.
  `EngineTextStreamEvent::ToolCallCompleted` carries `failure` in place of `error_message` and
  `error_classification`.
- `ProviderConfigurationError` has a `cause` field.
- `battersea_kit::conformance::Failure` is renamed `CaseFailure`.

### Added

- `ExecutionHost::observe_failure` receives every node failure complete before the node's failure
  policy applies. `ExecutionHost::failure_disclosure` chooses `full` or `withheld` for the token,
  the checkpoint and the runtime records.
- Every adapter failure carries its operation's origin and, once response headers arrive, the
  identifiers the provider issued.
- `Failure` has a `cleanup` part: the failure of the cleanup Battersea attempted after the
  operation failed, such as a rejected remote cancellation.
- `EngineAdapter::open_text_stream` opens a stream with a report of its unfinished content
  blocks. The registry carries those blocks as partial output on any failure that ends the stream.
- A tool refusal carries Clapham's refusal as native detail, and an approval operation's refusal
  carries the tool failure in `details.failure`.
- `cargo xtask regression` runs the preflight checks and every test binary.

### Fixed

- A refusal, a truncation, a stream error and an HTTP rejection keep the provider's whole payload
  in place of a fixed sentence (issue 99).
- Credential masking covers native detail, partial output and causes.
- An OpenAI tool turn whose stream fails carries the function calls the stream had begun as
  partial output, and a durable turn carries the text the stream delivered.
- `cargo xtask check` runs test binaries and static steps concurrently, and no longer rebuilds
  `ring` when Cargo is run through xtask after being run directly.

## 0.26.0

### Breaking

- The editor draws each edge's marking: what the edge holds between its source and its target.
  `DataflowCanvas` takes `edgeMarking` in place of `edgeActivationState`; `useFlowEdgeMarking`
  and `applyFlowEdgeMarking` replace `useFlowEdgeActivity` and `resolveFlowStudioEdgeActivityEvent`.
  An edge carries `flow-studio-edge--occupied`, `--closing`, `--closed` and `--failed` in place of
  `--active` and `--fading`, and the editor keeps no timers for edges.
- `EventKind::EdgeMarking` and the runtime view's `State::Marking` are new variants.

### Added

- The scheduler publishes `flow.edge.marking` records: the deliveries queued on each edge and the
  pending or delivered close of each token edge. The runtime view keeps one `marking` record per
  activation, pinned while the activation is active.
- Input close records name their edge as `edgeId`.

### Fixed

- `FlowEditor` draws the marking of the activation it follows while that activation's flow is
  loaded; a host that serves the runtime view needs no channel of its own for edge state.
- The example editor server reports each runtime view change in delta order.

## 0.25.0

### Breaking

- Battersea builds on Clapham 0.6.0, on rmcp 3.9.0. A host that also depends on Clapham takes the
  `v0.6.0` tag; Cargo treats each Git tag as a separate `clapham` crate.

## 0.24.0

### Breaking

- Battersea builds on Clapham 0.5.2. A host that also depends on Clapham takes the `v0.5.2` tag.
  `McpConfig::clock` runs MCP deadlines on a host clock.
- `ExpiryClock` is `Clock` and adds `sleep_until`. Library code takes its time and timers from the
  host's clock: `battersea_model::clock` provides `sleep`, `timeout`, `timeout_at`,
  `deadline_after` and `utc_now`. `ManualClock` completes timers when advanced, reports pending
  timers to tests and `settled` waits until the timers an advance reached complete.
- `ProviderRegistry::create_chat` and `create_media`, chat and media factories, and
  `ValidatedProviderConfiguration::bind` take an `Arc<dyn Clock>`. Adapters run deadlines, retry
  backoff, Retry-After dates, polling and idle watchdogs on it; their HTTP clients apply no timeout
  of their own. Media adapters bound each provider request by `timeoutMs` on the clock. Pass
  `Arc::new(SystemClock)` in production.
- `MediaGenerationAdapter` and `MediaJob` provide `clock`. `with_stream_idle_watchdog`,
  `run_tool_loop`, `with_estimated_generation_progress` and `MediaTimingRecorder::start` take a
  clock.
- `ApprovedToolExecutor::new` takes a clock, and `ToolApprovalScope::deadline` is an instant of it.
- The OTLP `Exporter::new` takes a clock; `Exporter::validate` checks a configuration.
  `PianolaTap::new` takes the clock that timestamps captures.

- `Catalog::from_manifests` resolves formatter blocks across all its sources: a block named in
  a later source replaces the earlier block of that name, so a manifest holding only
  `formatter_blocks` overrides the text of the manifests before it. Definitions are never
  replaced. `parse_definition_manifests` exposes the same composition.

### Added

- `battersea-kit` supplies `Kit`, whose `check` enforces the kit name rules of
  `contracts/kits.md` and whose `model_facing_text` an application pins in a snapshot, the
  in-memory `ReferenceHost` on a `ManualClock`, and, behind the `conformance` feature, the
  differential harness that plays a kit's cases on the reference host and an application's host.
- `battersea-nodes` is the generic kit: `KIT`, and behind the `conformance` feature, the probe
  nodes and `conformance::run` that prove its handlers on an application's host. `NodeError`
  and `text` move to `battersea-kit` and are re-exported.
- `battersea-kit-conversation` is the conversation kit of `contracts/kit-conversation.md`: its
  records and token types, `Port`, `RunState`, the fifteen node handlers `register_handlers`
  installs on any port, the compaction policy, evaluator and `Runner`, the port on the
  reference host with a scripted engine, and `conformance::Probe` with the twelve cases of its
  suite. `ReferenceHost::with_completion` runs a kit's port at completion, and a refusal with a
  kit's own code is a recoverable node failure on the reference host. A conformance `Case` may
  cancel its activation, and a `Suite` names how its events compare.
- `DurableConversation` continues Anthropic Messages tool conversations after approval and
  restart. Checkpoints retain signed thinking and native tool use.
- `DurableConversation` continues Gemini `generateContent` tool conversations after approval and
  restart. Checkpoints retain thought signatures and native function-call IDs.

### Fixed

- The deserialisation schemas of the `battersea-flow` types mark the optional fields optional.
  The 33 affected fields include `FlowDocument`'s `description`, `layout` and `metadata`.
- The prompt scanner flags a raw string literal after a `schema_name`, `description`, `system`,
  `summary`, `prompt_text` or `negative_prompt` key.
- `flow.token.emit` and `flow.signal.emit` records list the edges they leave along as
  `targets: [{edgeId, targetNodeId, targetPort}]`, so the editor lights an edge on emit.
- `flow.logic.evaluate` records list `receivedInputs` in name order.

### Documentation

- `contracts/kits.md` proposes how a domain node set is packaged as a kit, with a port, a
  reference host and a conformance suite; the handbook gains **Build a kit**.
- `contracts/kit-conversation.md` proposes the conversation kit: the nodes of a chat loop, its
  port over the application's transcript, model, tools and spend, and compaction.
- Chat, compaction and refinement leave the Application row of `contracts/execution.md` for
  the conversation kit; AGENTS.md, the README and the handbook's **Integrate a host** and
  **Build a kit** name the kit at that line.

## 0.23.0

### Breaking

- The crates need Rust 1.95 or later.
- Battersea builds on Clapham 0.4.0. A host that also depends on Clapham takes the `v0.4.0` tag;
  Cargo treats each Git tag as a separate `clapham` crate.

## 0.22.0

### Breaking

- Battersea builds on Clapham 0.3.3. A host that also depends on Clapham takes the `v0.3.3` tag;
  Cargo treats each Git tag as a separate `clapham` crate.

## 0.21.0

### Breaking

- `DurableConversation::create` and `open`, and `DurableToolExecutor::create` and `open`, take
  an `Arc<dyn ExpiryClock>` that judges expiry. Pass `Arc::new(SystemClock)` for the system's
  clocks.

### Added

- `battersea-model` provides `ExpiryClock`, `SystemClock` and `ManualClock`, a clock that moves
  only when a test advances it.

### Documentation

- `RELEASING.md` holds the release procedure.

## 0.20.0

- Take [Clapham](https://github.com/thirtytwobits/clapham) v0.3.2. A host that depends on Clapham
  pins the `v0.3.2` tag; Cargo treats each Git tag as a separate `clapham` crate, so the types
  `battersea-tools` and `battersea-ops` accept come from that tag alone.
- The MCP daemons of `examples/editor-server` and `examples/ops` answer every `resources/read`
  with JSON-RPC `-32602` and the URI under `data.uri`, where they answered `-32002`. Neither
  registers a resource template.
- Public Rust APIs, `operation.schema.json` and stored formats are unchanged.

## 0.19.1

- `runtime.schema.json` no longer defines `FlowFailurePolicy`. The node state's `failure_policy`
  writes the flow contract's failure policy in place, so a host composes the published schema
  bundles into one document again. `@battersea/flow` exports `FlowFailurePolicy` from the flow
  contract alone.
- The bindings generator refuses published schema bundles that define the same name.
- Public Rust APIs and stored formats are unchanged. See PR #44.

## 0.19.0

- `@battersea/editor` accepts `react` and `react-dom` 18.3 or 19, and `react-amnesia` 0.2 or
  0.3. Its published declarations are the same under React 18 and React 19 types.
- `@dnd-kit/core` 6.3.1 declares its components with the global `JSX` namespace that React 19's
  types removed. A React 19 application type-checks those declarations only with
  `skipLibCheck`.
- Rust crates, public Rust APIs and stored formats are unchanged. See PR #42.

## 0.18.0

- Take [Clapham](https://github.com/thirtytwobits/clapham) v0.3.0, the operations contract.
  Every crate requires Rust 1.88.
- Breaking Rust API: `ToolRegistry::new` offers a selection of a Clapham composed set under the
  run's verified OAuth grant, and dispatches each call through `ComposedSet::call`. `register` and
  `Default` are removed; hosts contribute their tools as Clapham operations. Profiles are named
  selections, set with `with_profile` and narrowed with `for_profile`. `ToolRegistry::revision` is
  the selection's revision, which an approval scope's binding revision covers.
  `Tool::for_operation` presents a descriptor as Clapham's MCP server does.
- A refusal reaches the tool loop with its message and evidence. Clapham's `invalid_input`,
  `invalid_result` and `unknown_operation`, and any code spelled as a `ToolCode`, set
  `tool_code`; any other code, such as a remote `mcp_timeout`, is the classification unchanged.
  A registry result carries no host metadata, so a remote tool result's `_meta` no longer reaches
  the host.
- Remove `battersea-mcp`. Remote tools arrive as operations through Clapham's
  `clapham-mcp-client`, and `examples/mcp` runs on it. The MCP adapter contract is Clapham's.
- Add `battersea-ops`, which contributes Battersea's flow, run, approval and MCP-connection
  operations under the `battersea` namespace over the host capabilities the application
  supplies. See `contracts/operations.md`. `examples/ops` gives the same result for every
  operation through all seven of Clapham's front ends.
- `@battersea/flow` carries Clapham's `operation.schema.json` and its `Operations` types.
- `examples/editor-server` serves its flow and run operations at `/mcp` under local tokens and
  writes an endpoint record. Its CLI is Clapham's, built from the daemon's catalogue; the
  `activate`, `inspect`, `cancel`, `inspect-upgrade` and `upgrade` subcommands are removed.
- Stored formats are unchanged. Tool approval journals keep version 1, and a 0.17.0 journal reads
  back unchanged; its calls refuse to dispatch, because the registry presents a different tool
  record. See issues #31, #32 and #33, and PRs #38, #39 and #40.

## 0.17.0

- Add per-node `fail`, `emit` and `skip` policies for explicitly classified recoverable
  failures. Handled failures preserve admitted outputs and settled effects while independent
  work and later ordered fan-out destinations continue. Omission preserves `fail` behaviour.
- Add catalogue-declared, runtime-owned `node_failure` outputs with bounded payloads and
  durable identities. Cancellation, capacity refusal, journal failure and unresolved effects
  retain their control outcomes.
- Retain failure settlement and dependency skip reasons in checkpoints. Recovery validates
  each stopped node's record and preserves error delivery without repeating settled effects.
- Expose failure policies in the editor with validation, undo/redo and save/reload support,
  including port-layout edits. Attribute handled failures separately from activation outcomes.
- Breaking stored-format change: flows use document version 3 through an explicit upgrade;
  execution and scheduler checkpoints use version 2. Older flows remain inspectable; older
  checkpoints refuse resume. Reads preserve stored bytes.
- Breaking Rust API: flow nodes carry `failure_policy`, node definitions declare
  `failure_ports`, and provider events include `RecoverableFailure`. Schemas, TypeScript
  bindings and API snapshots include these contracts. See issue #6 and PR #34.

## 0.16.0

- Add `battersea-mcp`, a Model Context Protocol 2026-07-28 client over rmcp 3.6.0 with `stdio`
  and `http` transports. It discovers a server's tools within finite limits, binds the selected
  tools under aliases and runs them through the tool registry. It requires Rust 1.88; the core
  crates keep Rust 1.85. `examples/mcp` composes it in a host.
- Breaking Rust API: `EngineLocalToolResult` is an enum of `Json`, an application JSON result
  (`EngineLocalToolResult::json`), and `Content`, a `ToolContentResult` of ordered content
  blocks, structured content, an error flag and host `_meta`. `EngineAdapterRequestError` holds
  `request_id` as `Box<str>` and carries `tool_call`, the `ToolCallEvidence` of a nested tool
  call's outcome.
- Add tool approval. `ToolApprovalPolicy` and `ApprovedToolExecutor` ask the host before each
  call. `DurableToolExecutor` persists pending calls, decisions, dispatch intents and results
  through a host `ToolApprovalStore`, and resumes a call only when the host asks.
- Add durable provider conversations. `DurableConversation` checkpoints provider turns and tool
  results through a host `ConversationStore`, and resumes without regenerating a turn. Chat
  Completions supports it, and OpenAI Responses supports it with foreground streaming and with
  background polling and cancellation.
- State when each journal is no longer read: a recovery journal once
  `JournalRecord::is_terminal`; a tool-approval journal once `ToolApprovalJournal::is_settled`,
  and a conversation once `ConversationCheckpoint::is_settled`, each after its run has ended.
  See `contracts/recovery.md`, Retention.

## 0.15.1

- The scheduler runs an instrument only when a signal reaches one of its action ports. It ran
  instruments as inline nodes, which failed any activation that kept one in its flow.

## 0.15.0

- Add `battersea-tools`. `Tool` is the Model Context Protocol 2026-07-28 tool record, and a tool
  lists the agent profiles permitted to call it under `_meta`. `tools.schema.json` and the `Tools`
  types in `@battersea/flow` publish the record, and `toolProfiles` reads a tool's profiles.
- Breaking Rust API: `ToolRegistry` moves from `battersea-model` to `battersea-tools` and registers
  `Tool` records. It refuses a record it cannot offer as `ToolCode::InvalidToolDefinition`, keeps
  one profile's tools with `for_profile`, and passes each call to its executor under the tool's
  own name. A result outside the tool's declared output schema is refused as
  `ToolCode::InvalidToolResult`.
- A local tool's failure after a provider turn reports its dispatch as unknown, never as not sent.
- `NoLocalTools` refuses every call of a request offered no tools. The Chat Completions and mock
  adapters run with it when a request carries no executor.

## 0.14.0

- Bind versioned provider configurations to registered protocol adapters with explicit service identities, endpoints, authentication and capability restrictions.
- Add a separate OpenAI Chat Completions adapter with streaming, structured output and local tool execution.
- Retain accepted adapter registrations and resolved credentials; expose safe snapshots and revisions for host-owned recovery.
- Bind native continuations and media jobs to their accepted service, protocol and account scope.
- Add explicit legacy configuration and continuation conversion, plus an independent declarative-provider example.
- Mask raw, URI/form-encoded and JSON-escaped credentials in provider errors and logs.
- Deliver versioned Rust and TypeScript API documentation with release archives and GitHub Pages publication.
- Breaking Rust API: backend structs carry an optional `ProviderBinding`, API keys use `SecretString`, prepared media carries a binding revision, and content has versioned native/reasoning variants. Legacy backend parsing remains explicit.

## 0.13.0

- Breaking contract change: `ExecutionError`'s `invalid_request`, `cancelled`, `interrupted` and
  `recovery_required` take a reason code, which `reason_code` reads back. `internal` reports a
  fault and carries none.
- Declare the runtime's and generic nodes' codes in `battersea_runtime::error_codes`, listed by
  `error_codes::ALL`. `RecoveryError::code` and `PumpError::code` name journal and pump failures.
  A run that requires recovery keeps the Battersea code that named its cause.
- Breaking: `NodeError::InvalidRequest` carries a reason, read by `NodeError::reason_code`.
- Breaking: `SchedulerState::new` refuses a flow with the `FlowValidationIssue`s validation reports
  for it, with the same codes and node and edge ids. `validate_execution_contract` returns a
  `FlowValidationIssue`; another document version is `UNSUPPORTED_DOCUMENT_VERSION`.
- Breaking validity change: validation expands every node's dynamic action and signal ports and
  reports `INVALID_DYNAMIC_PORTS` for the node. A count parameter with no value or default now
  fails although no edge or alias touches the node.
- Tool admission, the tool registry and the tool loop name their refusals with a
  `battersea_model::ToolCode` in the new `EngineAdapterRequestError::tool_code` field; for
  example `ToolCode::UnofferedTool` for a call to a tool the model was not offered.

## 0.12.0

- Breaking contract change: `FlowValidationIssue` requires a `code` naming the failure.
  Consumers branch on the code; the message is for people.
- Declare Battersea's codes in `battersea_flow::issue_codes`, listed by `issue_codes::ALL`.
  Parameter-value and dynamic-port failures keep their detail in the message.
- Graph rules registered with `Registry::register_graph_validator` supply the host's own codes.
- Add `FlowValidationIssue::new`, `with_node_id` and `with_edge_id`.

## 0.11.3

- Carry the provider's own message into the failure of a refused HTTP request, for example
  `Provider HTTP request failed with status 401: invalid x-api-key`. Only the `error.message`
  field of the JSON error body is read.

## 0.11.2

- Deliver provider events larger than the transport mailbox through bounded frames.
  Tool results arrive intact and in order; partial assembly and complete borrowed
  payloads remain charged to the node retention budget. Cancellation releases both.
- Apply backpressure until the handler releases each complete provider event.

## 0.11.1

- Settle branches whose final-value input closes without a value, preserving independent completed outputs.
- Propagate successful absence through joins and sinks without invoking handlers or emitting activation signals.
- Preserve unresolved-dependency errors and checkpoint recovery across absence propagation.

## 0.11.0

- Parse and export versioned flow source with lossless graph, execution policy and editor layout round trips.
- Reject unsupported versions, ambiguous identities and malformed source with location diagnostics.
- Derive node metadata from inline manifests using the shared catalogue parser and host registry.
- Validate definition/handler identity during code-defined registration; execute parsed flows in the independent custom-node application.
- Record the trust boundary and requirements for a separately designed sandbox ABI.

## 0.10.0

- Capture versioned scheduler and host state at resumable driver boundaries, with pinned graph, catalogue, configuration and handler versions.
- Publish effect intents before driver segments and commit their results with checkpoints; retain interrupted segments for explicit resolution.
- Fence resume by revision and host ownership, preserving run identity and completed work.
- Separate host commit reconciliation from graph execution, including lost write acknowledgements.
- Preserve bounded queue accounting, closure state, temporary host resources and serialisable text buffers.
- Attribute execution observations by run, resume attempt and sequence.

## 0.9.0

- Expose remote media snapshots, single polling operations, bounded retries, cancellation and repeatable output retrieval.
- Add Replicate image/video/audio predictions with explicit model input mapping and signed, idempotent callbacks.
- Move Runway onto the shared job lifecycle with strict identity/status validation and expiry-aware, bounded output downloads.
- Preserve synchronous provider completion and application-owned asset storage.
## 0.8.0

- Preserve ordered multimodal conversations, native continuation signatures and provider capability declarations.
- Request native JSON output and validate completed results before delivery.
- Retry immutable HTTP requests only after known pre-dispatch failure or rate-limit rejection; keep ambiguous generation outcomes terminal.
- Preserve tool effects across continuation retries, bound backoff by the operation deadline, and report retry observations.
- Decode Gemini image and audio output and retain OpenAI and Anthropic continuation blocks.

## 0.7.1

- Publish typed runtime snapshots, contiguous deltas and bounded retention independently of tracing.
- Export bounded OTLP GenAI spans and metrics, with opt-in masked content capture.
- Calculate attributed costs from complete usage and versioned price catalogues; atomically reserve concurrent budgets and reconcile ambiguous charges explicitly.
- Carry provider usage, per-turn billing and watchdog metadata through the shared model.
- Bound Pianola execution capture and report lossless-capture failures.
- Drive the independent editor from the runtime view with cursor resynchronisation.

## 0.6.0

- Require an explicit upgrade to version 2 with port modes, source order and finite limits.
- Queue ordered token fan-out and control delivery with lossless admission and explicit lossy drops.
- Consume streaming deltas once and wait for successful closure before final execution.
- Drive owned provider pumps with cancellation, fair selection and retained-payload accounting.
- Support token fan-out editing and exercise durable save/reload in the independent editor.
- Author source priority, activation limits and connection capacity through shared editor controls.
- Bound provider HTTP parsing and tool payloads; backpressure asynchronous media reporters.

## 0.5.0

- Publish an unstyled React editor with document, catalogue, validation and activation ports.
- Extract graph primitives, parameter renderers, undo, diagnostics and lazy layout engines.
- Preserve application metadata and other editor namespaces when saving flows.
- Publish generic Pianola grammar, lossless capture, registered assertions and grading hooks.
- Ship an independent editor/server/CLI example and Chromium/WebKit package-consumer checks.

## 0.4.0

- Extract message contracts, open provider/tool registries and the shared tool runner.
- Add explicit provider features, typed admission errors, request deadlines and stream watchdogs.
- Preserve native tool continuation payloads, including signed reasoning.
- Add synchronous media results and cancellable remote jobs.
- Extract backend configuration/schema composition, generic node handlers and declared-root prompt scanning.
- Exercise mock chat, a registered tool and media from an independent packaged application.

## 0.3.0

- Add the public node SDK, immutable executable catalogues and host execution contract.
- Extract token queues, source ordering, signal settlement and activation scheduling.
- Add typed execution events, accepted identities and terminal outcomes.
- Convert automation values through registered parameter contracts.
- Exercise an independent custom node and lifecycle failure cases against packaged crates.

## 0.2.0

- Extract flow documents, node catalogues, ports, template contracts and graph validation.
- Register host handlers, nominal token and parameter schemas, and product validators.
- Inspect versions before graph fields; expose explicitly registered upgrade transformations.
- Preserve rendering policy and opaque editor state in canonical document round trips.
- Generate JSON Schema, TypeScript contracts and shared fixtures from Rust; export port
  compatibility through `@battersea/flow`.
- Validate an independent catalogue application against the packaged crate.

## 0.1.0

- Adopt the MIT licence for the project and distributed packages.
- Establish the Cargo and TypeScript workspaces, dependency guards and package validation.
- Establish API snapshots and the draft GitHub release workflow.
