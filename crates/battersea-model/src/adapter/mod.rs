//! Copyright (c) Scott A Dixon
//!
//! Defines the provider-neutral text-generation adapter contracts used by the
//! engine core. Concrete provider modules implement these traits while the core
//! consumes the shared configuration, request, response, and logging shapes here.

pub mod error;
pub mod output;
pub mod payload;
pub use output::{terminal_failure, StopClass};
mod continuation;
pub mod tool_loop;
pub use continuation::*;

pub use crate::engine::EngineToolExecutionMode;
use crate::engine::{EngineBackendCapabilities, EngineChatParameters};
use async_trait::async_trait;
use futures_util::stream::BoxStream;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

use self::error::Failure;

/// Error for a chat-backend value that configuration must supply. The
/// adapters carry no hardcoded transport, auth, or endpoint defaults: if
/// configuration does not provide the value, the request cannot proceed.
pub fn missing_backend_option(provider: &str, field: &str) -> Failure {
    Failure::new(
        provider,
        "Backend configuration lacks a required field.",
        "invalid_request",
    )
    .with_context("field", field)
}

/// Identifies the high-level engine operation a backend request is serving.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum EngineOperation {
    FlowTextStream,
}

impl EngineOperation {
    /// Returns the stable operation label written into diagnostics and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FlowTextStream => "flow-text-stream",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MockToolCallSpec {
    /// Tool to call. Accepts the canonical rpc name (`example.lookup`) or
    /// the provider-facing name (`example_lookup`); the consumer
    /// normalises by replacing `.` with `_`.
    pub name: String,
    /// JSON arguments object passed to the tool. A missing value is
    /// treated as `{}`. Must satisfy the tool's input schema or the
    /// call errors (which a test can also assert on).
    #[serde(default)]
    pub arguments: Value,
    /// Tool-loop round this call belongs to (1-based). All round-N
    /// calls are issued and their results folded back before round
    /// N+1 runs, exercising multi-round tool use.
    #[serde(default = "default_mock_tool_round")]
    pub round: u32,
}

fn default_mock_tool_round() -> u32 {
    1
}

/// A refusal the mock backend returns in place of a response, as a provider
/// adapter reports one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MockFailureSpec {
    /// The adapter classification: `auth`, `rate_limit`, `server`, `request`,
    /// `transport` or `invalid_response`.
    pub classification: String,
    pub message: String,
    /// Emit this many response chunks before failing. Omitted means a
    /// pre-stream refusal.
    #[serde(default, rename = "afterChunks")]
    pub after_chunks: Option<u32>,
}

/// Stores optional backend-level tuning knobs shared across adapter implementations.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct EngineBackendOptions {
    #[serde(rename = "timeoutMs")]
    pub timeout_ms: Option<u64>,
    #[serde(rename = "maxRetries")]
    pub max_retries: Option<u32>,
    #[serde(rename = "retryInitialDelayMs")]
    pub retry_initial_delay_ms: Option<u64>,
    #[serde(rename = "retryMaxDelayMs")]
    pub retry_max_delay_ms: Option<u64>,
    /// Maximum time to wait for the *next* streamed event before treating the
    /// provider stream as stalled and aborting it with an error. This is the
    /// watchdog that prevents a silent, unbounded hang (and the money burn
    /// that comes with a model reasoning against a dead stream). Idle-based:
    /// the clock resets on every event, so a slow-but-live stream keeps going;
    /// only a genuine stall trips it. Required for streaming chat backends —
    /// authored in `engine.yaml`, never hidden as a constant in the engine.
    #[serde(rename = "streamIdleTimeoutMs")]
    pub stream_idle_timeout_ms: Option<u64>,
    /// When true, run generations through OpenAI's background mode: the
    /// request is created with `background: true` and polled to
    /// completion rather than streamed. Required for the "pro" reasoning
    /// models, which reason silently for minutes — longer than any
    /// streaming idle window or the per-request HTTP timeout. The idle
    /// watchdog covers the complete request, including tool turns.
    pub background: Option<bool>,
    /// How a background response is consumed: `"stream"` (create with
    /// `stream: true` and consume the SSE feed, reconnecting from the
    /// `sequence_number` cursor across drops — live tokens) or `"poll"`
    /// (create then poll to completion — no live tokens). Only used when
    /// `background` is true.
    #[serde(rename = "backgroundMode")]
    pub background_mode: Option<String>,
    /// Idle gap on a background SSE stream that triggers a reconnect from
    /// the last cursor. Only used in `backgroundMode: "stream"`.
    #[serde(rename = "backgroundReconnectIdleMs")]
    pub background_reconnect_idle_ms: Option<u64>,
    /// Maximum reconnect attempts before aborting a background stream
    /// (money-safety). Only used in `backgroundMode: "stream"`.
    #[serde(rename = "backgroundMaxReconnects")]
    pub background_max_reconnects: Option<u32>,
    /// How often to poll a background response for completion. Only used
    /// when `background` is true and `backgroundMode` is `"poll"`.
    #[serde(rename = "backgroundPollIntervalMs")]
    pub background_poll_interval_ms: Option<u64>,
    /// Hard ceiling on total time spent polling a background response
    /// before giving up and aborting (money-safety bound). Only used
    /// when `background` is true.
    #[serde(rename = "backgroundMaxWaitMs")]
    pub background_max_wait_ms: Option<u64>,
    pub transport: Option<String>,
    #[serde(rename = "mockResponseTargetChars")]
    pub mock_response_target_chars: Option<u32>,
    #[serde(rename = "mockStreamDelayMultiplier")]
    pub mock_stream_delay_multiplier: Option<f64>,
    /// Test-only: when set on a `mock` backend, the inline mock streaming
    /// path emits these strings as `EngineTextStreamEvent::ReasoningDelta`
    /// events in order, before the visible response chunks. Provides a
    /// deterministic path to exercise the reasoning / thinking surface
    /// (graph port + controller output) end-to-end without relying on a
    /// live reasoning-capable provider.
    #[serde(rename = "mockStreamingReasoningChunks")]
    pub mock_streaming_reasoning_chunks: Option<Vec<String>>,
    /// Test-only: when set on a `mock` backend, the inline mock path
    /// replays these tool calls (in `round` order) through the real
    /// local-tool executor whenever the activated flow offers tools.
    /// Provides a deterministic path to exercise tool-using flows
    /// end-to-end without a live model.
    #[serde(rename = "mockToolCalls")]
    pub mock_tool_calls: Option<Vec<MockToolCallSpec>>,
    /// Test-only: when set on a `mock` backend, every request is refused with
    /// this failure before anything streams. Provides a deterministic path to
    /// exercise a failed send end-to-end without a live provider.
    #[serde(rename = "mockFailure")]
    pub mock_failure: Option<MockFailureSpec>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl EngineBackendOptions {
    /// Resolves the effective request timeout in milliseconds, falling back when unset.
    pub fn timeout_ms(&self, fallback: u64) -> u64 {
        self.timeout_ms.unwrap_or(fallback)
    }

    /// Resolves the effective retry budget for outbound requests, falling back when unset.
    pub fn max_retries(&self, fallback: u32) -> u32 {
        self.max_retries.unwrap_or(fallback)
    }

    /// Resolves the target character count used by mock streaming responses.
    ///
    /// Zero and missing values are treated as unusable and therefore fall back to `None`.
    pub fn mock_response_target_chars(&self) -> Option<usize> {
        self.mock_response_target_chars
            .filter(|value| *value > 0)
            .map(|value| value as usize)
    }

    /// Resolves the multiplier applied to mock per-chunk delays.
    ///
    /// Missing or non-finite values fall back to `1.0`, while negative finite values clamp to `0.0`.
    pub fn mock_stream_delay_multiplier(&self) -> f64 {
        self.mock_stream_delay_multiplier
            .filter(|value| value.is_finite())
            .map(|value| value.max(0.0))
            .unwrap_or(1.0)
    }

    /// Returns the configured mock reasoning chunks, filtering out empty
    /// strings so callers can treat a returned `Some` as "actually has
    /// reasoning to emit."
    pub fn mock_streaming_reasoning_chunks(&self) -> Option<Vec<String>> {
        let chunks = self.mock_streaming_reasoning_chunks.as_ref()?;
        let filtered: Vec<String> = chunks
            .iter()
            .filter(|chunk| !chunk.is_empty())
            .cloned()
            .collect();
        if filtered.is_empty() {
            None
        } else {
            Some(filtered)
        }
    }

    /// Returns the configured mock tool-call script, dropping entries
    /// with a blank name so callers can treat a returned `Some` as
    /// "actually has tool calls to replay."
    pub fn mock_tool_calls(&self) -> Option<Vec<MockToolCallSpec>> {
        let specs = self.mock_tool_calls.as_ref()?;
        let filtered: Vec<MockToolCallSpec> = specs
            .iter()
            .filter(|spec| !spec.name.trim().is_empty())
            .cloned()
            .collect();
        if filtered.is_empty() {
            None
        } else {
            Some(filtered)
        }
    }
}

/// Represents one configured text-generation backend from the runtime config.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EngineBackendConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<crate::ProviderBinding>,
    pub id: String,
    pub provider: String,
    pub label: String,
    pub enabled: bool,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_order: Option<u32>,
    pub chat: EngineChatParameters,
    pub capabilities: EngineBackendCapabilities,
    pub context_window_tokens: u64,
    pub options: EngineBackendOptions,
    /// The credential the binding's service resolved for the backend.
    #[serde(skip_serializing, default)]
    pub credential: Option<crate::SecretString>,
    /// Single-line summary, ≤100 characters, surfaced in compact UI
    /// affordances (model picker rows, status labels). Authored on
    /// the concrete backend; family bases do NOT contribute.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub short_description: String,
    /// Multi-line markdown description. The engine assembles this
    /// from every family/mixin in the merge chain plus the concrete
    /// backend's section, joined by blank lines, so common context
    /// (provider envelope, family defaults) appears once and authors
    /// only retype concrete-model context per backend.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub long_description: String,
}

/// Carries request-scoped context so adapter logs can be attributed to a backend.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EngineAdapterDebugContext {
    pub provider: String,
    pub backend: String,
    pub model: String,
    pub sdk: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
}

/// Summarises an outbound request in a form suitable for structured logging.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EngineAdapterRequestLog {
    pub context: EngineAdapterDebugContext,
    pub operation: EngineOperation,
    pub detail: EngineAdapterRequestDetail,
}

/// Records provider-specific request details without forcing the core to parse raw APIs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EngineAdapterRequestDetail {
    pub stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    pub temperature: f64,
    pub instructions_chars: usize,
    pub user_content_chars: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules: Option<Value>,
}

/// Summarises a successful provider response for diagnostics.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EngineAdapterResponseLog {
    pub context: EngineAdapterDebugContext,
    pub operation: EngineOperation,
    pub status: u16,
    pub detail: EngineAdapterResponseDetail,
}

/// Records provider-specific response details in a stable logging shape.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EngineAdapterResponseDetail {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_chars: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub streaming: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
}

/// Captures an incremental streaming event emitted by a backend.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EngineAdapterStreamLog {
    pub context: EngineAdapterDebugContext,
    pub operation: EngineOperation,
    pub event_type: String,
    pub detail: Value,
}

/// Captures a failed provider request with its failure.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EngineAdapterErrorLog {
    pub context: EngineAdapterDebugContext,
    pub operation: EngineOperation,
    pub detail: Failure,
}

/// One retry of a prepared HTTP request; it never represents a tool-loop restart.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EngineAdapterRetryLog {
    pub provider: String,
    pub backend: String,
    pub attempt: u32,
    pub delay_ms: u64,
    pub dispatch: error::DispatchState,
    pub status_code: Option<u16>,
    pub request_id: Option<String>,
    pub resume: bool,
}

/// Receives adapter telemetry without constraining the concrete logging backend.
// async-trait adds must_use to boxed futures, which already carry it.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait EngineAdapterLogger: Send + Sync {
    async fn on_retry(&self, _entry: EngineAdapterRetryLog) {}
    async fn on_request(&self, _entry: EngineAdapterRequestLog) {}
    async fn on_response(&self, _entry: EngineAdapterResponseLog) {}
    async fn on_stream_event(&self, _entry: EngineAdapterStreamLog) {}
    async fn on_error(&self, _entry: EngineAdapterErrorLog) {}
}

/// A conversation after application-owned prompt assembly.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EngineAdapterRequest {
    pub operation: EngineOperation,
    pub messages: Vec<crate::Message>,
    pub chat: EngineChatParameters,
    pub debug_rules: Option<Value>,
}

/// Describes one engine-local function tool exposed during an orchestrated tool loop.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EngineLocalToolDefinition {
    pub name: String,
    /// Natural-language description forwarded to the provider as the
    /// function tool's `description`. This is the model's primary
    /// signal for whether and how to call the tool. Applications supply it.
    pub description: String,
    pub input_schema: Value,
}

/// Represents one provider-requested local tool invocation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EngineLocalToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

mod tool_result;
pub use tool_result::*;

// async-trait adds must_use to boxed futures, which already carry it.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait EngineLocalToolExecutor: Send + Sync {
    async fn call(&self, call: EngineLocalToolCall) -> Result<EngineLocalToolResult, Failure>;
}

/// The executor of a request offered no tools: it refuses every call as
/// [`ToolCode::UnregisteredTool`](crate::ToolCode::UnregisteredTool).
pub struct NoLocalTools;

// async-trait adds must_use to boxed futures, which already carry it.
#[allow(clippy::double_must_use)]
#[async_trait]
impl EngineLocalToolExecutor for NoLocalTools {
    async fn call(&self, _call: EngineLocalToolCall) -> Result<EngineLocalToolResult, Failure> {
        Err(Failure::new(
            "tools",
            "Tool is not registered.",
            error::ErrorKind::InvalidRequest,
        )
        .with_tool_code(crate::ToolCode::UnregisteredTool))
    }
}

/// Takes the content blocks a provider stream has opened and not closed, each with what the
/// stream received for the block.
pub type UnfinishedBlocks = Arc<dyn Fn() -> Vec<Value> + Send + Sync>;

/// A text stream and the report of the content blocks the stream holds open.
pub struct OpenedTextStream {
    pub stream: EngineTextStream,
    pub unfinished: Option<UnfinishedBlocks>,
}

/// Represents a backend request that expects a streaming text response.
pub type MockResponseRenderer = dyn Fn(&str) -> String + Send + Sync;

#[derive(Clone)]
pub struct EngineTextStreamRequest {
    /// Optional host-supplied response formatter for deterministic mock runs.
    pub mock_response: Option<Arc<MockResponseRenderer>>,
    pub shared: EngineAdapterRequest,
    pub local_tools: Vec<EngineLocalToolDefinition>,
    pub local_tool_executor: Option<Arc<dyn EngineLocalToolExecutor>>,
    pub max_tool_rounds: usize,
}

/// Provider-neutral event emitted by streaming text backends.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EngineTextStreamEvent {
    MessageStart {
        turn_index: u32,
    },
    MessageStop {
        class: StopClass,
        /// The provider's terminal payload; null where Battersea composed the event.
        #[serde(default, skip_serializing_if = "Value::is_null")]
        native: Value,
    },
    /// A provider response opened, or named a fact of its exchange. An adapter built by the
    /// registry consumes this event, in a stream and in a completed turn's events. It carries
    /// the identifiers on any later failure of that provider request, and every fact in the
    /// request's [`CallReport`](crate::CallReport). An absent fact leaves the one already
    /// known in place.
    ResponseOpened {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        response_id: Option<String>,
        /// The attempts the request took to open the response.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempts: Option<u32>,
        /// The HTTP status of the response.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<u16>,
    },
    /// The provider request in progress finished, with the timing measured where the request
    /// was made. An adapter that produces its events ahead of their consumer announces the
    /// timing, since the consumer's reads do not tell when the request ran. An adapter built
    /// by the registry consumes this event and reports the timing in the request's
    /// [`CallReport`](crate::CallReport).
    RequestFinished {
        timing: crate::Timing,
    },
    ContentBlock {
        block: crate::ContentBlock,
    },
    StructuredOutput {
        value: Value,
    },
    TextDelta {
        text: String,
    },
    /// Streaming chain-of-thought / "thinking" summary deltas. Emitted by
    /// providers that expose a reasoning channel (OpenAI o-series via the
    /// Responses API's `reasoning_summary_text.*` events, Anthropic with
    /// extended thinking via `thinking_delta` content blocks). Models that
    /// do not surface reasoning never emit this variant.
    ReasoningDelta {
        text: String,
    },
    /// A locally-executed (engine-managed) tool round has begun. Emitted
    /// alongside the existing `local_tool_call_started` logger event so
    /// host UIs can surface `Calling tool: <name>` while the adapter
    /// awaits the executor and the model's continuation. `arguments`
    /// carries the JSON the model handed to the tool — the chronicle
    /// captures it so replays and audits see the exact invocation.
    ToolCallStarted {
        id: String,
        name: String,
        arguments: Value,
        started_at: String,
    },
    /// The tool call has finished. `ok` reports tool success, including tool-reported errors.
    /// `result` is its provider projection; `tool_result` retains admitted host content.
    /// `failure` is the failure of a call that produced no result, whole.
    /// `tool_call` records the tool's outcome independently from the provider request.
    ToolCallCompleted {
        id: String,
        name: String,
        ok: bool,
        #[serde(default)]
        result: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<Failure>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_result: Option<Box<EngineLocalToolResult>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_call: Option<error::ToolCallEvidence>,
        finished_at: String,
    },
    /// The usage the provider request in progress has reported so far: each figure stands
    /// until a later event of the request restates it. An adapter built by the registry
    /// consumes this event, in a stream and in a completed turn's events, and reports the
    /// request's usage in its [`CallReport`](crate::CallReport).
    TokenUsage {
        usage: crate::Usage,
    },
    /// One provider request ended. An adapter built by the registry emits the report after
    /// the request's last output and before its tool calls run or its `MessageStop`. A
    /// request that fails after it began reports before its failure, with the failure's
    /// origin and exchange.
    Report {
        report: Box<crate::CallReport>,
    },
}

/// The usage a completed turn's events state, and the events without it. An adapter compares
/// a retained turn with the events its response implies through this split, so a turn the
/// registry reported and the adapter's own events agree.
pub fn split_usage(events: &[EngineTextStreamEvent]) -> (crate::Usage, Vec<EngineTextStreamEvent>) {
    let mut usage = crate::Usage::default();
    let mut rest = Vec::with_capacity(events.len());
    for event in events {
        match event {
            EngineTextStreamEvent::TokenUsage { usage: stated } => usage.update(stated.clone()),
            EngineTextStreamEvent::Report { report } => usage.update(report.usage.clone()),
            EngineTextStreamEvent::ResponseOpened { .. }
            | EngineTextStreamEvent::RequestFinished { .. } => {}
            event => rest.push(event.clone()),
        }
    }
    (usage, rest)
}

/// Streams text and usage events from a provider while surfacing transport and provider failures.
pub type EngineTextStream = BoxStream<'static, Result<EngineTextStreamEvent, Failure>>;

pub(crate) fn retain_tool_evidence(
    retained: &mut Option<error::ToolCallEvidence>,
    event: &EngineTextStreamEvent,
) {
    match event {
        EngineTextStreamEvent::ToolCallStarted { id, name, .. } => {
            *retained = Some(error::ToolCallEvidence {
                call_id: id.clone(),
                tool_name: name.clone(),
                outcome: error::ToolCallOutcome::Uncertain,
                request_id: None,
            });
        }
        EngineTextStreamEvent::ToolCallCompleted {
            id,
            name,
            ok,
            tool_result,
            tool_call,
            ..
        } => {
            *retained = Some(
                tool_call
                    .clone()
                    .unwrap_or_else(|| error::ToolCallEvidence {
                        call_id: id.clone(),
                        tool_name: name.clone(),
                        outcome: if *ok || tool_result.is_some() {
                            error::ToolCallOutcome::Completed
                        } else {
                            error::ToolCallOutcome::Uncertain
                        },
                        request_id: None,
                    }),
            );
        }
        EngineTextStreamEvent::MessageStop { .. } => *retained = None,
        _ => (),
    }
}

/// Ends a stream with one timeout error when no event arrives within `idle` on `clock`.
/// Every event restarts the idle deadline. The timeout retains the latest observed tool
/// evidence and drops the underlying stream.
pub fn with_stream_idle_watchdog(
    stream: EngineTextStream,
    idle: std::time::Duration,
    provider: impl Into<String>,
    clock: Arc<dyn crate::Clock>,
) -> EngineTextStream {
    use futures_util::StreamExt as _;
    Box::pin(futures_util::stream::unfold(
        Some((stream, provider.into(), None)),
        move |state| {
            let clock = clock.clone();
            async move {
                let (mut stream, provider, mut tool_call) = state?;
                match crate::clock::timeout(clock.as_ref(), idle, stream.next()).await {
                    Ok(Some(event)) => {
                        if let Ok(event) = &event {
                            retain_tool_evidence(&mut tool_call, event);
                        }
                        Some((event, Some((stream, provider, tool_call))))
                    }
                    Ok(None) => None,
                    Err(_) => {
                        let mut error = Failure::new(
                            provider,
                            "Provider stream idle deadline exceeded.",
                            error::ErrorKind::Timeout,
                        )
                        .with_idle_watchdog(idle.as_millis().min(u64::MAX as u128) as u64);
                        error.tool_call = tool_call.map(Box::new);
                        Some((Err(error), None))
                    }
                }
            }
        },
    ))
}

/// Ends a stream with one timeout error when `deadline` passes on `clock`. The timeout retains
/// the latest observed tool evidence and drops the underlying stream.
pub(crate) fn with_stream_deadline(
    stream: EngineTextStream,
    deadline: tokio::time::Instant,
    provider: impl Into<String>,
    clock: Arc<dyn crate::Clock>,
) -> EngineTextStream {
    use futures_util::StreamExt as _;
    Box::pin(futures_util::stream::unfold(
        Some((stream, provider.into(), None)),
        move |state| {
            let clock = clock.clone();
            async move {
                let (mut stream, provider, mut tool_call) = state?;
                match crate::clock::timeout_at(clock.as_ref(), deadline, stream.next()).await {
                    Ok(Some(event)) => {
                        if let Ok(event) = &event {
                            retain_tool_evidence(&mut tool_call, event);
                        }
                        Some((event, Some((stream, provider, tool_call))))
                    }
                    Ok(None) => None,
                    Err(_) => {
                        let mut error = Failure::new(
                            provider,
                            "Request deadline exceeded.",
                            error::ErrorKind::Timeout,
                        );
                        error.tool_call = tool_call.map(Box::new);
                        Some((Err(error), None))
                    }
                }
            }
        },
    ))
}

/// Maps a canonical engine tool name to the portable function-name alphabet.
pub fn local_tool_name(name: &str) -> String {
    name.replace('.', "_")
}

pub fn validate_chat_request(
    backend: &EngineBackendConfig,
    request: &EngineTextStreamRequest,
) -> Result<(), Failure> {
    crate::validate_messages(
        &backend.provider,
        &backend.capabilities.content,
        &request.shared.messages,
    )?;
    if let Some(binding) = &backend.binding {
        if !binding.chat_streaming.contains(&request.shared.chat.stream)
            || !binding
                .context_overflow
                .contains(&request.shared.chat.context_overflow)
        {
            return Err(Failure::new(
                &backend.provider,
                "Unsupported streaming or context overflow mode.",
                error::ErrorKind::InvalidRequest,
            ));
        }
        backend
            .capabilities
            .validate_declared_chat_parameters(&request.shared.chat)
            .map_err(|message| {
                Failure::new(
                    &backend.provider,
                    "Backend does not declare a requested chat parameter.",
                    error::ErrorKind::InvalidRequest,
                )
                .caused_by_text(message)
            })?;
    }
    if !request.shared.chat.stream
        && !backend
            .binding
            .as_ref()
            .is_some_and(|b| b.chat_streaming.contains(&false))
    {
        return Err(Failure::new(
            &backend.provider,
            "This request path requires streaming mode.",
            error::ErrorKind::InvalidRequest,
        ));
    }
    if request.max_tool_rounds == 0 || request.max_tool_rounds > 32 {
        return Err(Failure::new(
            &backend.provider,
            "Tool rounds must be between 1 and 32.",
            error::ErrorKind::InvalidRequest,
        )
        .with_tool_code(crate::ToolCode::InvalidToolRounds));
    }
    let mut names = std::collections::HashSet::new();
    for tool in &request.local_tools {
        if tool.name.trim().is_empty() || !names.insert(local_tool_name(&tool.name)) {
            return Err(Failure::new(
                &backend.provider,
                "Duplicate tool names after provider normalization.",
                error::ErrorKind::InvalidRequest,
            )
            .with_tool_code(crate::ToolCode::DuplicateTool));
        }
        jsonschema::validator_for(&tool.input_schema).map_err(|error| {
            Failure::new(
                &backend.provider,
                "Invalid tool schema.",
                error::ErrorKind::InvalidRequest,
            )
            .caused_by_text(error.to_string())
            .with_tool_code(crate::ToolCode::InvalidToolSchema)
        })?;
    }
    backend
        .capabilities
        .validate_chat_parameters(&request.shared.chat)
        .map_err(|message| {
            Failure::new(
                &backend.provider,
                "Backend does not support a requested chat parameter.",
                "invalid_request",
            )
            .caused_by_text(message)
        })?;
    if let Some(name) = request.shared.chat.tool_choice.tool_name.as_deref() {
        if request.shared.chat.tool_choice.mode == crate::engine::EngineChatToolChoiceMode::Tool
            && !request
                .local_tools
                .iter()
                .any(|tool| local_tool_name(&tool.name) == local_tool_name(name))
        {
            return Err(Failure::new(
                &backend.provider,
                "Named tool is not offered.",
                "invalid_request",
            )
            .with_context("tool", name)
            .with_tool_code(crate::ToolCode::UnofferedToolChoice));
        }
    }
    Ok(())
}

/// Defines the behaviour every text-generation backend must implement.
// async-trait adds must_use to boxed futures, which already carry it.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait EngineAdapter: Send + Sync {
    /// Validate a durable request and codec state without provider I/O.
    fn validate_conversation(
        &self,
        _request: &ConversationRequest,
        _state: Option<&Value>,
    ) -> Result<ConversationBinding, Failure> {
        Err(continuation::unsupported())
    }

    /// Validate a completed turn against its predecessor, ordered results and adapter-owned evidence.
    /// Calls and output events must agree with the retained provider response.
    /// Called before publication and when reopening retained turns, without provider I/O.
    fn validate_conversation_turn(
        &self,
        _request: &ConversationRequest,
        _previous: Option<&Value>,
        _results: &[ConversationToolResult],
        _turn: &ConversationTurn,
    ) -> Result<ConversationBinding, Failure> {
        Err(continuation::unsupported())
    }

    /// Generate one turn. The caller persists its dispatch intent before invoking this method.
    async fn conversation_turn(
        &self,
        _request: ConversationRequest,
        _state: Option<Value>,
        _results: Vec<ConversationToolResult>,
    ) -> Result<ConversationTurn, Failure> {
        Err(continuation::unsupported())
    }

    /// Validate step evidence without I/O, including the retained remote identity for poll/cancel.
    fn validate_conversation_step(
        &self,
        request: &ConversationRequest,
        previous: Option<&Value>,
        results: &[ConversationToolResult],
        command: &ConversationCommand,
        step: &ConversationStep,
    ) -> Result<ConversationBinding, Failure> {
        match (command, step) {
            (ConversationCommand::Start, ConversationStep::Completed { turn }) => {
                self.validate_conversation_turn(request, previous, results, turn)
            }
            _ => Err(continuation::unsupported()),
        }
    }

    /// Perform one provider operation. Poll is read-only and Cancel must be idempotent.
    /// The caller publishes the returned evidence before exposing it or invoking another operation.
    async fn conversation_step(
        &self,
        request: ConversationRequest,
        previous: Option<Value>,
        results: Vec<ConversationToolResult>,
        command: ConversationCommand,
    ) -> Result<ConversationStep, Failure> {
        match command {
            ConversationCommand::Start => self
                .conversation_turn(request, previous, results)
                .await
                .map(|turn| ConversationStep::Completed { turn }),
            _ => Err(continuation::unsupported()),
        }
    }

    fn describe_debug_context(&self) -> EngineAdapterDebugContext;

    /// What the model reads for `request` in one call to
    /// [`stream_text`](Self::stream_text): the count the provider gives, or the adapter's
    /// estimate where the provider has none to ask. A caller reads it to budget a call
    /// before making it.
    async fn count_tokens(&self, request: EngineTextStreamRequest)
        -> Result<crate::Usage, Failure>;

    async fn stream_text(
        &self,
        request: EngineTextStreamRequest,
    ) -> Result<EngineTextStream, Failure>;

    /// Opens the stream of [`EngineAdapter::stream_text`] with a report of its unfinished
    /// content blocks. An adapter built by the registry carries the reported blocks as partial
    /// output on a failure that ends the stream, whichever component raises the failure.
    async fn open_text_stream(
        &self,
        request: EngineTextStreamRequest,
    ) -> Result<OpenedTextStream, Failure> {
        Ok(OpenedTextStream {
            stream: self.stream_text(request).await?,
            unfinished: None,
        })
    }
}

/// Emits one structured request log entry when a logger is configured and otherwise does nothing.
pub async fn emit_request(
    logger: Option<&Arc<dyn EngineAdapterLogger>>,
    context: &EngineAdapterDebugContext,
    request: &EngineAdapterRequest,
    schema_name: Option<&str>,
    body: Option<Value>,
) {
    if let Some(logger) = logger {
        logger
            .on_request(EngineAdapterRequestLog {
                context: context.clone(),
                operation: request.operation,
                detail: EngineAdapterRequestDetail {
                    stream: matches!(request.operation, EngineOperation::FlowTextStream),
                    schema_name: schema_name.map(ToOwned::to_owned),
                    max_output_tokens: request.chat.max_output_tokens,
                    temperature: request.chat.temperature,
                    instructions_chars: request.text_for_role(crate::Role::System).chars().count(),
                    user_content_chars: request.text_for_role(crate::Role::User).chars().count(),
                    body,
                    rules: request.debug_rules.clone(),
                },
            })
            .await;
    }
}

/// Emits one structured response log entry when a logger is configured and otherwise does nothing.
pub async fn emit_response(
    logger: Option<&Arc<dyn EngineAdapterLogger>>,
    context: &EngineAdapterDebugContext,
    operation: EngineOperation,
    status: u16,
    detail: EngineAdapterResponseDetail,
) {
    if let Some(logger) = logger {
        logger
            .on_response(EngineAdapterResponseLog {
                context: context.clone(),
                operation,
                status,
                detail,
            })
            .await;
    }
}

/// Emits one structured stream-event log entry when a logger is configured and otherwise does nothing.
pub async fn emit_stream_event(
    logger: Option<&Arc<dyn EngineAdapterLogger>>,
    context: &EngineAdapterDebugContext,
    operation: EngineOperation,
    event_type: impl Into<String>,
    detail: Value,
) {
    if let Some(logger) = logger {
        logger
            .on_stream_event(EngineAdapterStreamLog {
                context: context.clone(),
                operation,
                event_type: event_type.into(),
                detail,
            })
            .await;
    }
}

/// Emits one structured error log entry when a logger is configured and otherwise does nothing.
pub async fn emit_error(
    logger: Option<&Arc<dyn EngineAdapterLogger>>,
    context: &EngineAdapterDebugContext,
    operation: EngineOperation,
    error: &Failure,
) {
    if let Some(logger) = logger {
        logger
            .on_error(EngineAdapterErrorLog {
                context: context.clone(),
                operation,
                detail: error.clone(),
            })
            .await;
    }
}

impl EngineAdapterRequest {
    pub fn text_for_role(&self, role: crate::Role) -> String {
        self.messages
            .iter()
            .filter(|message| message.role == role)
            .map(crate::Message::text_content)
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::error::Failure;
    use async_trait::async_trait;
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct RecordingLogger {
        requests: Mutex<Vec<EngineAdapterRequestLog>>,
        responses: Mutex<Vec<EngineAdapterResponseLog>>,
        stream_events: Mutex<Vec<EngineAdapterStreamLog>>,
        errors: Mutex<Vec<EngineAdapterErrorLog>>,
    }

    #[async_trait]
    impl EngineAdapterLogger for RecordingLogger {
        async fn on_request(&self, entry: EngineAdapterRequestLog) {
            self.requests.lock().expect("lock requests").push(entry);
        }

        async fn on_response(&self, entry: EngineAdapterResponseLog) {
            self.responses.lock().expect("lock responses").push(entry);
        }

        async fn on_stream_event(&self, entry: EngineAdapterStreamLog) {
            self.stream_events
                .lock()
                .expect("lock stream events")
                .push(entry);
        }

        async fn on_error(&self, entry: EngineAdapterErrorLog) {
            self.errors.lock().expect("lock errors").push(entry);
        }
    }

    fn sample_context() -> EngineAdapterDebugContext {
        EngineAdapterDebugContext {
            provider: "openai".to_string(),
            backend: "backend-1".to_string(),
            model: "synthetic-chat-model".to_string(),
            sdk: "async-openai".to_string(),
            base_url: Some("https://api.example.test/v1".to_string()),
            timeout_ms: Some(1234),
            max_retries: Some(2),
        }
    }

    fn sample_request() -> EngineAdapterRequest {
        EngineAdapterRequest {
            operation: EngineOperation::FlowTextStream,
            messages: vec![
                crate::Message::text(crate::Role::System, "System prompt".to_string()),
                crate::Message::text(crate::Role::User, "User request".to_string()),
            ],
            chat: {
                let mut chat = EngineChatParameters::neutral();
                chat.temperature = 0.7;
                chat.max_output_tokens = Some(256);
                chat
            },
            debug_rules: Some(json!({"mode":"strict"})),
        }
    }

    #[test]
    fn engine_operation_as_str_uses_stable_kebab_case_labels() {
        assert_eq!(EngineOperation::FlowTextStream.as_str(), "flow-text-stream");
    }

    #[test]
    fn backend_option_helpers_honour_valid_values_and_fallbacks() {
        let configured = EngineBackendOptions {
            timeout_ms: Some(9000),
            max_retries: Some(4),
            retry_initial_delay_ms: Some(1),
            retry_max_delay_ms: Some(20),
            stream_idle_timeout_ms: Some(180_000),
            background: None,
            background_mode: None,
            background_reconnect_idle_ms: None,
            background_max_reconnects: None,
            background_poll_interval_ms: None,
            background_max_wait_ms: None,
            transport: None,
            mock_response_target_chars: Some(120),
            mock_stream_delay_multiplier: Some(1.5),
            mock_streaming_reasoning_chunks: None,
            mock_tool_calls: None,
            mock_failure: None,
            extra: BTreeMap::new(),
        };
        let defaults = EngineBackendOptions::default();
        let zero_chars = EngineBackendOptions {
            mock_response_target_chars: Some(0),
            ..EngineBackendOptions::default()
        };
        let negative_delay = EngineBackendOptions {
            mock_stream_delay_multiplier: Some(-2.0),
            ..EngineBackendOptions::default()
        };
        let non_finite_delay = EngineBackendOptions {
            mock_stream_delay_multiplier: Some(f64::NAN),
            ..EngineBackendOptions::default()
        };

        assert_eq!(configured.timeout_ms(1000), 9000);
        assert_eq!(configured.max_retries(1), 4);
        assert_eq!(configured.mock_response_target_chars(), Some(120));
        assert_eq!(configured.mock_stream_delay_multiplier(), 1.5);

        assert_eq!(defaults.timeout_ms(1000), 1000);
        assert_eq!(defaults.max_retries(1), 1);
        assert_eq!(defaults.mock_response_target_chars(), None);
        assert_eq!(defaults.mock_stream_delay_multiplier(), 1.0);
        assert_eq!(zero_chars.mock_response_target_chars(), None);
        assert_eq!(negative_delay.mock_stream_delay_multiplier(), 0.0);
        assert_eq!(non_finite_delay.mock_stream_delay_multiplier(), 1.0);
        let openai_chat = EngineChatParameters::neutral();
        assert_eq!(
            openai_chat.tool_execution,
            EngineToolExecutionMode::EngineOrchestrated,
            "engine-orchestrated is the only supported mode now that MCP has been removed"
        );
        assert_eq!(openai_chat.max_output_tokens, None);
        let mock_chat = EngineChatParameters::neutral();
        assert_eq!(
            mock_chat.tool_execution,
            EngineToolExecutionMode::EngineOrchestrated
        );
        assert_eq!(mock_chat.max_output_tokens, None);
        assert_eq!(mock_chat.max_tool_rounds(), 8);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn emit_helpers_are_noops_without_a_logger() {
        let context = sample_context();
        let request = sample_request();
        let error = Failure::new("openai", "broken", "request");

        emit_request(
            None,
            &context,
            &request,
            Some("schema"),
            Some(json!({"ok":true})),
        )
        .await;
        emit_response(
            None,
            &context,
            request.operation,
            200,
            EngineAdapterResponseDetail {
                ok: true,
                request_id: Some("req-1".to_string()),
                response_id: Some("resp-1".to_string()),
                output_chars: Some(12),
                usage: Some(json!({"tokens": 12})),
                streaming: Some(false),
                stop_reason: Some("stop".to_string()),
            },
        )
        .await;
        emit_stream_event(
            None,
            &context,
            request.operation,
            "response.delta",
            json!({"delta":"hi"}),
        )
        .await;
        emit_error(None, &context, request.operation, &error).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn emit_helpers_preserve_structured_payload_shapes_with_logger() {
        let context = sample_context();
        let request = sample_request();
        let concrete = Arc::new(RecordingLogger::default());
        let logger: Arc<dyn EngineAdapterLogger> = concrete.clone();
        let error = Failure::new("openai", "bad request", "request")
            .with_status_code(400)
            .with_request_id(Some("req-42".to_string()));

        emit_request(
            Some(&logger),
            &context,
            &request,
            Some("story_schema"),
            Some(json!({"model":"logged-model"})),
        )
        .await;
        emit_response(
            Some(&logger),
            &context,
            request.operation,
            200,
            EngineAdapterResponseDetail {
                ok: true,
                request_id: Some("req-42".to_string()),
                response_id: Some("resp-99".to_string()),
                output_chars: Some(18),
                usage: Some(json!({"input_tokens": 7})),
                streaming: Some(true),
                stop_reason: Some("end_turn".to_string()),
            },
        )
        .await;
        emit_stream_event(
            Some(&logger),
            &context,
            request.operation,
            "response.output_text.delta",
            json!({"delta":"hello"}),
        )
        .await;
        emit_error(Some(&logger), &context, request.operation, &error).await;

        let requests = concrete.requests.lock().expect("lock requests");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].context, context);
        assert_eq!(requests[0].operation, EngineOperation::FlowTextStream);
        assert!(requests[0].detail.stream);
        assert_eq!(
            requests[0].detail.schema_name.as_deref(),
            Some("story_schema")
        );
        assert_eq!(requests[0].detail.max_output_tokens, Some(256));
        assert_eq!(
            requests[0].detail.instructions_chars,
            "System prompt".chars().count()
        );
        assert_eq!(
            requests[0].detail.user_content_chars,
            "User request".chars().count()
        );
        assert_eq!(
            requests[0].detail.body,
            Some(json!({"model":"logged-model"}))
        );
        assert_eq!(requests[0].detail.rules, Some(json!({"mode":"strict"})));
        drop(requests);

        let responses = concrete.responses.lock().expect("lock responses");
        assert_eq!(responses.len(), 1);
        assert_eq!(responses[0].status, 200);
        assert_eq!(responses[0].detail.response_id.as_deref(), Some("resp-99"));
        assert_eq!(responses[0].detail.output_chars, Some(18));
        assert_eq!(responses[0].detail.stop_reason.as_deref(), Some("end_turn"));
        drop(responses);

        let events = concrete.stream_events.lock().expect("lock events");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "response.output_text.delta");
        assert_eq!(events[0].detail, json!({"delta":"hello"}));
        drop(events);

        let errors = concrete.errors.lock().expect("lock errors");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].detail.message, "bad request");
        assert_eq!(errors[0].detail.exchange.status, Some(400));
        assert_eq!(
            errors[0].detail.exchange.request_id.as_deref(),
            Some("req-42")
        );
        assert_eq!(errors[0].detail.kind.as_str(), "request");
    }
}
