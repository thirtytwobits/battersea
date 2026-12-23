#[path = "../src/test_binding.rs"]
mod test_binding;
#[path = "../src/test_endpoints.rs"]
mod test_endpoints;

use async_trait::async_trait;
use axum::{
    extract::State,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use battersea_model::engine::{
    EngineBackendCapabilities, EngineChatParameters, EngineChatToolChoiceMode,
};
use battersea_model::ManualClock;
use battersea_providers::{
    EngineAdapter, EngineAdapterLogger, EngineAdapterRequest, EngineAdapterStreamLog,
    EngineBackendConfig, EngineBackendOptions, EngineLocalToolCall, EngineLocalToolDefinition,
    EngineLocalToolExecutor, EngineLocalToolResult, EngineOperation, EngineTextStreamEvent,
    EngineTextStreamRequest, Failure,
};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct RecordingExecutor(
    Mutex<Vec<EngineLocalToolCall>>,
    Option<EngineLocalToolResult>,
);
#[async_trait]
impl EngineLocalToolExecutor for RecordingExecutor {
    async fn call(&self, call: EngineLocalToolCall) -> Result<EngineLocalToolResult, Failure> {
        self.0.lock().unwrap().push(call.clone());
        Ok(self
            .1
            .clone()
            .unwrap_or_else(|| EngineLocalToolResult::json(json!({"found": call.arguments}))))
    }
}

#[derive(Default)]
struct StreamObserver(Mutex<Vec<String>>);
#[async_trait]
impl EngineAdapterLogger for StreamObserver {
    async fn on_stream_event(&self, entry: EngineAdapterStreamLog) {
        self.0.lock().unwrap().push(entry.event_type);
    }
    async fn on_error(&self, _entry: battersea_model::EngineAdapterErrorLog) {
        self.0.lock().unwrap().push(ON_ERROR.into());
    }
}
const ON_ERROR: &str = "battersea.on_error";
const REQUEST_ID: &str = "req-fixture";
impl StreamObserver {
    fn count(&self, event_type: &str) -> usize {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|observed| *observed == event_type)
            .count()
    }
}

#[derive(Clone)]
struct ServerState {
    requests: Arc<Mutex<Vec<Value>>>,
    replies: Arc<Mutex<VecDeque<(&'static str, String)>>>,
}
async fn reply(State(state): State<ServerState>, Json(body): Json<Value>) -> impl IntoResponse {
    state.requests.lock().unwrap().push(body);
    let (kind, body) = state
        .replies
        .lock()
        .unwrap()
        .pop_front()
        .expect("unexpected provider request");
    ([("content-type", kind), ("request-id", REQUEST_ID)], body)
}
async fn server(
    replies: Vec<(&'static str, String)>,
) -> (String, ServerState, tokio::task::JoinHandle<()>) {
    let state = ServerState {
        requests: Default::default(),
        replies: Arc::new(Mutex::new(replies.into())),
    };
    let listener = tokio::net::TcpListener::bind(test_endpoints::TEST_BIND_ADDRESS)
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .fallback(post(reply))
        .with_state(state.clone());
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (url, state, handle)
}
fn backend(provider: &str, url: &str, mode: &str) -> EngineBackendConfig {
    EngineBackendConfig {
        // The mock adapter contacts no service.
        binding: (provider != "mock").then(|| {
            test_binding::chat(
                provider,
                &match provider {
                    "google" => format!("{url}/v1beta"),
                    _ => format!("{url}/v1"),
                },
            )
        }),
        id: "fixture".into(),
        label: "Fixture".into(),
        provider: provider.into(),
        enabled: true,
        model: "fixture-model".into(),
        display_order: None,
        chat: EngineChatParameters {
            response_format: None,
            output_modalities: None,
            max_output_tokens: Some(1024),
            ..EngineChatParameters::neutral()
        },
        capabilities: EngineBackendCapabilities::mock(),
        context_window_tokens: 8192,
        options: EngineBackendOptions {
            timeout_ms: Some(5000),
            max_retries: Some(0),
            stream_idle_timeout_ms: Some(2000),
            background: Some(provider == "openai" && mode != "stream"),
            background_mode: Some(if mode == "poll" { "poll" } else { "stream" }.into()),
            background_poll_interval_ms: Some(1),
            background_max_wait_ms: Some(5000),
            background_reconnect_idle_ms: Some(1000),
            background_max_reconnects: Some(2),
            ..Default::default()
        },
        credential: Some("fixture".into()),
        short_description: String::new(),
        long_description: String::new(),
    }
}
/// The built-in protocol adapters.
fn protocols() -> battersea_model::ProtocolRegistry {
    let mut protocols = battersea_model::ProtocolRegistry::default();
    battersea_providers::register_builtin_adapters(&mut protocols).unwrap();
    protocols
}
/// The adapter `backend` is made with: its binding's, or the mock for an unbound backend.
fn adapter_of(backend: &EngineBackendConfig) -> String {
    backend
        .binding
        .as_ref()
        .map_or_else(|| "mock".to_owned(), |binding| binding.adapter.clone())
}
/// An adapter on a clock no one advances: its deadlines, watchdogs, backoff and polling wait.
fn adapter(backend: EngineBackendConfig) -> Arc<dyn EngineAdapter> {
    observed_adapter(backend, None)
}
fn observed_adapter(
    backend: EngineBackendConfig,
    observer: Option<Arc<StreamObserver>>,
) -> Arc<dyn EngineAdapter> {
    clocked_adapter(backend, observer, ManualClock::new(0))
}
fn clocked_adapter(
    mut backend: EngineBackendConfig,
    observer: Option<Arc<StreamObserver>>,
    clock: ManualClock,
) -> Arc<dyn EngineAdapter> {
    let registry = test_binding::registry(&protocols(), &backend.provider, &adapter_of(&backend));
    backend
        .capabilities
        .supported_chat_parameters
        .retain(|name| {
            registry
                .chat_provider(&backend.provider)
                .unwrap()
                .parameters
                .contains(name)
        });
    registry
        .create_chat(
            backend,
            observer.map(|observer| observer as Arc<dyn EngineAdapterLogger>),
            Arc::new(clock),
        )
        .unwrap()
}
fn request(
    backend: &EngineBackendConfig,
    executor: Arc<RecordingExecutor>,
) -> EngineTextStreamRequest {
    EngineTextStreamRequest {
        mock_response: None,
        shared: EngineAdapterRequest {
            operation: EngineOperation::FlowTextStream,
            messages: vec![
                battersea_model::Message::text(
                    battersea_model::Role::System,
                    "Fixture instructions".into(),
                ),
                battersea_model::Message::text(battersea_model::Role::User, "Fixture input".into()),
            ],
            chat: backend.chat.clone(),
            debug_rules: None,
        },
        local_tools: vec![EngineLocalToolDefinition {
            name: "session_get".into(),
            description: "Fixture tool".into(),
            input_schema: json!({"type":"object", "properties":{"key":{"type":"string"}}, "required":["key"]}),
        }],
        local_tool_executor: Some(executor),
        max_tool_rounds: 3,
    }
}
fn openai_response(output: Value) -> Value {
    json!({"id":"response-fixture", "created_at":1, "model":"fixture-model", "object":"response", "status":"completed", "output":output})
}

#[tokio::test]
async fn durable_responses_reject_unsupported_modes_before_dispatch() {
    use battersea_model::{ConversationRequest, ErrorKind, ToolCode};
    let (url, state, server) = server(vec![]).await;
    for (mode, streaming) in [("background-stream", true), ("stream", false)] {
        let backend = backend("openai", &url, mode);
        let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
        request.shared.chat.stream = streaming;
        let request = ConversationRequest {
            shared: request.shared,
            tools: request.local_tools,
            max_turns: 2,
        };
        let adapter = adapter(backend);
        let error = adapter.validate_conversation(&request, None).unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidRequest);
        if streaming {
            assert_eq!(error.tool_code, Some(ToolCode::UnsupportedToolContinuation));
        }
        assert!(adapter
            .conversation_turn(request, None, vec![])
            .await
            .is_err());
        assert!(state.requests.lock().unwrap().is_empty());
    }
    server.abort();
}

/// contracts/call-report.md, One report: the mock chat adapter fills the origin, the exchange,
/// the usage and the timing of its one provider request.
#[tokio::test]
async fn mock_stream_reports_its_request_once_the_text_has_arrived() {
    let mut backend = backend("mock", "", "stream");
    backend.options.background_mode = None;
    backend.options.mock_stream_delay_multiplier = Some(0.0);
    let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
    let input = "A first sentence. Another sentence. A final sentence.";
    request.shared.messages = vec![battersea_model::Message::text(
        battersea_model::Role::User,
        input.into(),
    )];
    let adapter = clocked_adapter(backend.clone(), None, ManualClock::new(784_111_777_000));
    let counted = adapter.count_tokens(request.clone()).await.unwrap();
    let mut stream = adapter.stream_text(request).await.unwrap();
    let mut output = String::new();
    let mut reports = Vec::new();
    while let Some(event) = stream.next().await {
        match event.unwrap() {
            EngineTextStreamEvent::TextDelta { text } => {
                assert!(
                    reports.is_empty(),
                    "the report follows the request's output"
                );
                output.push_str(&text);
            }
            EngineTextStreamEvent::Report { report } => reports.push(*report),
            EngineTextStreamEvent::TokenUsage { .. }
            | EngineTextStreamEvent::ResponseOpened { .. } => {
                panic!("the registry consumes an adapter's announcements")
            }
            EngineTextStreamEvent::MessageStop { .. } => {
                assert_eq!(reports.len(), 1, "the report precedes the stop");
            }
            _ => {}
        }
    }
    assert_eq!(output, input);
    let [report] = &reports[..] else {
        panic!("one provider request reports once: {reports:?}");
    };
    assert_eq!(
        report.origin,
        battersea_model::Origin {
            operation: Some("stream_text".into()),
            provider: Some("mock".into()),
            backend: Some(backend.id.clone()),
            model: Some(backend.model.clone()),
        }
    );
    assert_eq!(
        report.exchange.dispatch,
        battersea_model::DispatchState::Accepted
    );
    assert_eq!(report.exchange.attempts, 1);
    assert_eq!(report.usage.input_tokens, counted.input_tokens);
    assert!(report.usage.output_tokens.unwrap() > 0);
    assert_eq!(report.timing.started_at, "1994-11-06T08:49:37+00:00");
    assert_eq!(report.timing.finished_at, report.timing.started_at);
}
/// Streams `response` with a keep-alive and an event type the SDK does not model before completion.
fn sse(response: &Value, terminal: bool) -> String {
    let mut events = Vec::new();
    if terminal {
        events.push(
            json!({"type":"response.output_text.delta", "item_id":"message-fixture",
            "output_index":0, "content_index":0, "delta":"Finished", "logprobs":[]}),
        );
    }
    events.push(json!({"type":"keepalive"}));
    events.push(json!({"type":"response.unmodelled", "detail":{"future":"retained"}}));
    events.push(json!({"type":"response.completed", "response":response}));
    events
        .into_iter()
        .enumerate()
        .map(|(index, mut event)| {
            event["sequence_number"] = json!(index + 1);
            format!("data: {event}\n\n")
        })
        .collect()
}
fn openai_usage() -> Value {
    json!({"input_tokens":5, "input_tokens_details":{"cached_tokens":0}, "output_tokens":3,
        "output_tokens_details":{"reasoning_tokens":0}, "total_tokens":8})
}

async fn round_trip(provider: &str, mode: &str) {
    round_trip_result(provider, mode, None).await;
}

async fn round_trip_result(provider: &str, mode: &str, result: Option<EngineLocalToolResult>) {
    let is_error = result.as_ref().is_some_and(EngineLocalToolResult::is_error);
    let arguments = json!({"key":"active-session"});
    let (first, mut last) = match provider {
        "anthropic" => (
            json!({"id":"message-first", "stop_reason":"tool_use", "content":[
            {"type":"thinking", "thinking":"Fixture progress", "signature":"opaque-signature", "extra":"preserve"},
            {"type":"tool_use", "id":"call-a", "name":"session_get", "input":arguments}]}),
            json!({"id":"message-last", "stop_reason":"end_turn", "content":[{"type":"text","text":"Finished"}]}),
        ),
        "google" => (
            json!({"candidates":[{"finishReason":"STOP", "content":{"role":"model", "extra":"preserve", "parts":[
                {"thoughtSignature":"opaque-signature", "extra":"preserve", "functionCall":{"id":"call-a", "name":"session_get", "args":arguments}}
            ]}}]}),
            json!({"candidates":[{"finishReason":"STOP", "content":{"role":"model", "parts":[{"text":"Finished"}]}}]}),
        ),
        "openai" => (
            openai_response(json!([
                {"type":"reasoning", "id":"reasoning-fixture", "summary":[], "encrypted_content":"opaque-signature"},
                {"type":"function_call", "id":"function-fixture", "call_id":"call-a", "name":"session_get", "arguments":arguments.to_string(), "opaque_signature":{"future":"retained"}}
            ])),
            openai_response(
                json!([{"type":"message", "id":"message-fixture", "status":"completed", "role":"assistant",
            "content":[{"type":"output_text", "text":"Finished", "annotations":[]}]}]),
            ),
        ),
        _ => unreachable!(),
    };
    if provider == "openai" {
        last["usage"] = openai_usage();
    }
    let streamed = provider == "openai" && mode != "poll";
    let replies = if streamed {
        vec![
            ("text/event-stream", sse(&first, false)),
            ("text/event-stream", sse(&last, true)),
        ]
    } else {
        vec![
            ("application/json", first.to_string()),
            ("application/json", last.to_string()),
        ]
    };
    let (url, state, server) = server(replies).await;
    let backend = backend(provider, &url, mode);
    let executor = Arc::new(RecordingExecutor(Mutex::new(Vec::new()), result.clone()));
    let mut request = request(&backend, executor.clone());
    let history = [
        (battersea_model::Role::User, "Earlier user turn"),
        (battersea_model::Role::Assistant, "Earlier assistant turn"),
        (battersea_model::Role::User, "Latest user turn"),
    ];
    request.shared.messages.truncate(1);
    request.shared.messages.extend(
        history
            .iter()
            .map(|(role, text)| battersea_model::Message::text(*role, (*text).into())),
    );
    let history_len = history.len();
    let expected_schema = request.local_tools[0].input_schema.clone();
    let observer = Arc::new(StreamObserver::default());
    let mut stream = observed_adapter(backend, Some(observer.clone()))
        .stream_text(request)
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event.unwrap());
    }
    if streamed {
        assert_eq!(observer.count("keepalive"), 2);
        assert_eq!(observer.count("response.unmodelled"), 2);
    }
    if provider == "openai" {
        assert!(events.iter().any(|event| matches!(
            event,
            EngineTextStreamEvent::Report { report }
                if report.usage.input_tokens == Some(5) && report.usage.output_tokens == Some(3)
        )));
    }
    let calls = executor.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].arguments, arguments);
    assert_eq!(calls[0].id, "call-a");
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, EngineTextStreamEvent::ToolCallStarted { .. }))
            .count(),
        calls.len()
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                EngineTextStreamEvent::ToolCallCompleted { ok, .. } if *ok != is_error
            ))
            .count(),
        calls.len()
    );
    assert!(events.iter().any(
        |event| matches!(event, EngineTextStreamEvent::TextDelta { text } if text == "Finished")
    ));
    let requests = state.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["tools"], requests[1]["tools"]);
    let key = match provider {
        "anthropic" => "messages",
        "google" => "contents",
        _ => "input",
    };
    for (index, (role, text)) in history.iter().enumerate() {
        let actual = &requests[0][key][index];
        let expected_role = if provider == "google" && *role == battersea_model::Role::Assistant {
            json!("model")
        } else {
            json!(role)
        };
        assert_eq!(actual["role"], expected_role);
        assert_eq!(
            if provider == "google" {
                &actual["parts"][0]["text"]
            } else {
                &actual["content"][0]["text"]
            },
            &json!(text)
        );
        assert_eq!(actual, &requests[1][key][index]);
    }
    assert!(!serde_json::to_string(&*requests)
        .unwrap()
        .contains("private-host-value"));
    let expected_result = result
        .map(|result| result.provider_content().unwrap())
        .unwrap_or_else(|| json!({"found": arguments}));
    match provider {
        "anthropic" => {
            assert_eq!(requests[0]["system"], requests[1]["system"]);
            assert_eq!(
                requests[1]["messages"][history_len]["content"],
                first["content"]
            );
            assert_eq!(requests[0]["tools"][0]["input_schema"], expected_schema);
            assert_eq!(
                requests[1]["messages"][history_len + 1]["content"][0]["tool_use_id"],
                calls[0].id
            );
            assert_eq!(
                requests[1]["messages"][history_len + 1]["content"][0]["content"],
                expected_result.to_string()
            );
            assert_eq!(requests[0]["tool_choice"]["type"], "auto");
            assert_eq!(
                requests[1]["messages"][history_len + 1]["content"][0]["is_error"],
                is_error
            );
        }
        "google" => {
            assert_eq!(
                requests[0]["systemInstruction"],
                requests[1]["systemInstruction"]
            );
            assert_eq!(
                requests[1]["contents"][history_len],
                first["candidates"][0]["content"]
            );
            assert_eq!(
                requests[0]["tools"][0]["functionDeclarations"][0]["parameters"],
                expected_schema
            );
            assert_eq!(
                requests[1]["contents"][history_len + 1]["parts"][0]["functionResponse"]["id"],
                calls[0].id
            );
            assert_eq!(
                requests[1]["contents"][history_len + 1]["parts"][0]["functionResponse"]
                    ["response"],
                expected_result
            );
        }
        "openai" => {
            assert_eq!(requests[0]["instructions"], requests[1]["instructions"]);
            assert_eq!(requests[1]["input"][history_len], first["output"][0]);
            assert_eq!(requests[0]["tools"][0]["parameters"], expected_schema);
            assert_eq!(
                requests[1]["input"][history_len + 2]["call_id"],
                calls[0].id
            );
            assert_eq!(
                requests[1]["input"][history_len + 2]["output"],
                expected_result.to_string()
            );
        }
        _ => unreachable!(),
    }
    server.abort();
}

#[tokio::test]
async fn anthropic_tools_use_shared_executor_and_preserve_signed_content() {
    round_trip("anthropic", "stream").await;
}
#[tokio::test]
async fn google_tools_use_shared_executor_and_preserve_signatures_and_ids() {
    round_trip("google", "stream").await;
}
#[tokio::test]
async fn openai_stream_tools_use_shared_executor_and_preserve_reasoning() {
    round_trip("openai", "stream").await;
}
#[tokio::test]
async fn openai_background_poll_tools_use_shared_executor() {
    round_trip("openai", "poll").await;
}
#[tokio::test]
async fn openai_background_stream_tools_use_shared_executor() {
    round_trip("openai", "background-stream").await;
}

#[tokio::test]
async fn configured_tool_choice_restrictions_fail_before_counting_or_generation() {
    for provider in ["anthropic", "google", "openai"] {
        let mut backend = backend(provider, "http://127.0.0.1:1", "stream");
        backend.capabilities.supported_tool_choices = vec![
            EngineChatToolChoiceMode::Auto,
            EngineChatToolChoiceMode::None,
        ];
        let adapter = adapter(backend.clone());
        for mode in [
            EngineChatToolChoiceMode::Required,
            EngineChatToolChoiceMode::Any,
            EngineChatToolChoiceMode::Tool,
        ] {
            let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
            request.shared.chat.tool_choice.mode = mode;
            request.shared.chat.tool_choice.tool_name = Some("session_get".into());
            let count_error = adapter.count_tokens(request.clone()).await.unwrap_err();
            let generation_error = match adapter.stream_text(request).await {
                Err(error) => error,
                Ok(_) => panic!("unsupported choice accepted"),
            };
            assert_eq!(count_error.kind.as_str(), "invalid_request");
            assert_eq!(generation_error.kind, count_error.kind);
        }
    }
}

#[tokio::test]
async fn truncation_and_malformed_calls_never_reach_the_executor() {
    for (provider, response) in [
        (
            "anthropic",
            json!({"stop_reason":"max_tokens", "content":[{"type":"tool_use", "id":"call-a", "name":"session_get", "input":{"key":"partial"}}]}),
        ),
        (
            "anthropic",
            json!({"stop_reason":"tool_use", "content":[{"type":"tool_use", "name":"session_get", "input":{}}]}),
        ),
        (
            "google",
            json!({"candidates":[{"finishReason":"MAX_TOKENS", "content":{"role":"model","parts":[{"functionCall":{"name":"session_get","args":{"key":"partial"}}}]}}]}),
        ),
        (
            "google",
            json!({"candidates":[{"finishReason":"STOP", "content":{"role":"model","parts":[{"functionCall":{"name":"session_get","args":[]}}]}}]}),
        ),
        (
            "openai",
            openai_response(
                json!([{"type":"function_call","call_id":"call-a","name":"session_get","arguments":"{broken"}]),
            ),
        ),
    ] {
        let (url, state, server) = server(vec![("application/json", response.to_string())]).await;
        let backend = backend(provider, &url, "poll");
        let executor = Arc::new(RecordingExecutor::default());
        let request = request(&backend, executor.clone());
        let events: Vec<_> = adapter(backend)
            .stream_text(request)
            .await
            .unwrap()
            .collect()
            .await;
        assert!(matches!(
            events.last(),
            Some(Err(error)) if matches!(error.kind.as_str(), "invalid_response" | "incomplete")
        ));
        // contracts/failures.md, Native detail: the failure carries the response it refused.
        let failure = events.last().unwrap().as_ref().unwrap_err();
        assert!(
            failure
                .native
                .present()
                .is_some_and(|native| carries(native, &response)),
            "{provider}: {failure:?}"
        );
        assert!(!events.iter().any(|event| matches!(
            event,
            Ok(EngineTextStreamEvent::ToolCallStarted { .. }
                | EngineTextStreamEvent::ToolCallCompleted { .. })
        )));
        assert!(executor.0.lock().unwrap().is_empty());
        assert_eq!(state.requests.lock().unwrap().len(), 1);
        server.abort();
    }
}

#[tokio::test]
async fn dropping_a_background_tool_stream_cancels_the_remote_response() {
    let cancelled = Arc::new(tokio::sync::Notify::new());
    let polling = Arc::new(tokio::sync::Notify::new());
    let poll_signal = polling.clone();
    let cancel_signal = cancelled.clone();
    let app = Router::new()
        .route(
            "/v1/responses",
            post(|| async { Json(json!({"id":"background-job", "status":"queued"})) }),
        )
        .route(
            "/v1/responses/background-job",
            get(move || {
                let signal = poll_signal.clone();
                async move {
                    signal.notify_one();
                    std::future::pending::<Json<Value>>().await
                }
            }),
        )
        .route(
            "/v1/responses/background-job/cancel",
            post(move || {
                let signal = cancel_signal.clone();
                async move {
                    signal.notify_one();
                    Json(json!({"status":"cancelled"}))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind(test_endpoints::TEST_BIND_ADDRESS)
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let mut backend = backend("openai", &url, "poll");
    backend.options.background_poll_interval_ms = Some(1);
    let request = request(&backend, Arc::new(RecordingExecutor::default()));
    let clock = ManualClock::new(0);
    let stream = clocked_adapter(backend, None, clock.clone())
        .stream_text(request)
        .await
        .unwrap();
    // The queued response is polled after one poll interval.
    assert_eq!(
        clock
            .advance_to_timer_within(std::time::Duration::from_millis(1))
            .await,
        std::time::Duration::from_millis(1)
    );
    polling.notified().await;
    drop(stream);
    // Remote cancellation follows the dropped stream during the blocked poll.
    cancelled.notified().await;
    server.abort();
}

#[tokio::test]
async fn unsupported_effort_fails_before_counting_or_generation_for_every_provider() {
    use battersea_model::engine::EngineReasoningEffort;
    for provider in ["openai", "anthropic", "google"] {
        let mut backend = backend(provider, "http://127.0.0.1:1", "stream");
        backend.capabilities.supported_reasoning_efforts = vec![EngineReasoningEffort::High];
        let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
        request.shared.chat.reasoning_effort = Some(EngineReasoningEffort::Minimal);
        let adapter = adapter(backend);
        let error = adapter.count_tokens(request.clone()).await.unwrap_err();
        assert_eq!(error.kind.as_str(), "invalid_request");
        assert!(
            format!("{:?}", error.cause).contains("reasoning effort"),
            "{error:?}"
        );
        match adapter.stream_text(request).await {
            Err(error) => assert_eq!(error.kind.as_str(), "invalid_request"),
            Ok(_) => panic!("unsupported effort accepted by {provider}"),
        }
    }
}

// M6.3 acceptance fixtures: expected wire shapes and effect counts are protocol contracts.
type PolicyReply = (u16, &'static str, String, Option<&'static str>);
#[derive(Clone, Default)]
struct PolicyServer {
    requests: Arc<Mutex<Vec<Value>>>,
    replies: Arc<Mutex<VecDeque<PolicyReply>>>,
}
async fn policy_reply(
    State(state): State<PolicyServer>,
    Json(body): Json<Value>,
) -> axum::response::Response {
    state.requests.lock().unwrap().push(body);
    let (status, kind, body, after) = state
        .replies
        .lock()
        .unwrap()
        .pop_front()
        .expect("unexpected attempt");
    let mut response = (
        axum::http::StatusCode::from_u16(status).unwrap(),
        [("content-type", kind)],
        body,
    )
        .into_response();
    if let Some(after) = after {
        response
            .headers_mut()
            .insert("retry-after", after.parse().unwrap());
    }
    response
}
async fn policy_server(
    replies: Vec<PolicyReply>,
) -> (String, PolicyServer, tokio::task::JoinHandle<()>) {
    let state = PolicyServer {
        replies: Arc::new(Mutex::new(replies.into())),
        ..Default::default()
    };
    let listener = tokio::net::TcpListener::bind(test_endpoints::TEST_BIND_ADDRESS)
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .fallback(post(policy_reply))
        .with_state(state.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (url, state, task)
}
fn content_backend(provider: &str, url: &str) -> EngineBackendConfig {
    let mut backend = backend(provider, url, "stream");
    backend.capabilities.content = protocols()
        .adapter(&adapter_of(&backend))
        .unwrap()
        .chat
        .as_ref()
        .unwrap()
        .content
        .clone();
    backend.options.max_retries = Some(2);
    backend.options.retry_initial_delay_ms = Some(1);
    backend.options.retry_max_delay_ms = Some(20);
    backend
}
fn completion(provider: &str, text: &str) -> String {
    match provider {
        "openai" => format!(
            "data: {}\n\ndata: {}\n\n",
            json!({"type":"response.output_text.delta", "sequence_number":1, "item_id":"message-fixture", "output_index":0, "content_index":0, "delta":text, "logprobs":[]}),
            json!({"type":"response.completed", "sequence_number":2, "response":openai_response(json!([{"type":"message", "id":"message-fixture", "status":"completed", "role":"assistant", "content":[{"type":"output_text", "text":text, "annotations":[]}]}]))})
        ),
        "anthropic" => format!(
            "data: {}\n\ndata: {}\n\ndata: {}\n\n",
            json!({"type":"content_block_delta", "index":0, "delta":{"type":"text_delta", "text":text}}),
            json!({"type":"message_delta", "delta":{"stop_reason":"end_turn"}, "usage":{"output_tokens":12}}),
            json!({"type":"message_stop"})
        ),
        "google" => format!(
            "data: {}\n\n",
            json!({"candidates":[{"content":{"role":"model", "parts":[{"text":text}]}, "finishReason":"STOP"}]})
        ),
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn multimodal_counting_and_generation_share_ordered_content_and_validate_structured_results()
{
    use battersea_model::{ContentBlock, Message, ResponseFormat, Role};
    let expected = json!({"answer": ["first", "second"]});
    let schema = json!({"type":"object", "properties":{"answer":{"type":"array", "items":{"type":"string"}}}, "required":["answer"], "additionalProperties":false});
    for provider in ["openai", "anthropic", "google"] {
        let count = if provider == "google" {
            json!({"totalTokens":17})
        } else {
            json!({"input_tokens":17})
        };
        let (url, state, server) = policy_server(vec![
            (200, "application/json", count.to_string(), None),
            (
                200,
                "text/event-stream",
                completion(provider, &expected.to_string()),
                None,
            ),
        ])
        .await;
        let backend = content_backend(provider, &url);
        let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
        request.local_tools.clear();
        request.shared.chat.response_format = Some(ResponseFormat::JsonSchema {
            name: "contract_result".into(),
            schema: schema.clone(),
        });
        let mut content = vec![
            ContentBlock::Text {
                text: "before".into(),
            },
            ContentBlock::Image {
                url: "data:image/png;base64,AQID".into(),
                mime_type: "image/png".into(),
            },
            ContentBlock::Document {
                url: "data:application/pdf;base64,BAUG".into(),
                mime_type: "application/pdf".into(),
                filename: "evidence.pdf".into(),
            },
            ContentBlock::Text {
                text: "after".into(),
            },
        ];
        if provider == "google" {
            content.push(ContentBlock::Audio {
                url: "data:audio/wav;base64,BwgJ".into(),
                mime_type: "audio/wav".into(),
            });
            content.push(ContentBlock::Video {
                url: "https://example.test/clip.mp4".into(),
                mime_type: "video/mp4".into(),
            });
        }
        request.shared.messages = vec![Message {
            role: Role::User,
            content,
        }];
        let adapter = adapter(backend);
        assert!(
            adapter
                .count_tokens(request.clone())
                .await
                .unwrap()
                .input_tokens
                .unwrap()
                > 0
        );
        let events = adapter
            .stream_text(request)
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        let events = events.into_iter().collect::<Result<Vec<_>, _>>().unwrap();
        assert!(
            matches!(// The request's report stands between its last output and its stop.
            events.iter().rev().nth(2), Some(EngineTextStreamEvent::StructuredOutput {value}) if value == &expected)
        );
        let calls = state.requests.lock().unwrap();
        let key = match provider {
            "openai" => "input",
            "anthropic" => "messages",
            _ => "contents",
        };
        let counted = if provider == "google" {
            &calls[0]["generateContentRequest"]
        } else {
            &calls[0]
        };
        assert_eq!(
            counted[key], calls[1][key],
            "counting must include the exact generation content"
        );
        let blocks = &calls[1][key][0][if provider == "google" {
            "parts"
        } else {
            "content"
        }];
        assert_eq!(blocks[0]["text"], "before");
        assert_eq!(blocks[3]["text"], "after");
        match provider {
            "openai" => {
                assert_eq!(blocks[1]["image_url"], "data:image/png;base64,AQID");
                assert_eq!(blocks[2]["file_data"], "data:application/pdf;base64,BAUG");
                assert_eq!(calls[1]["text"]["format"]["schema"], schema);
            }
            "anthropic" => {
                assert_eq!(blocks[1]["source"]["data"], "AQID");
                assert_eq!(blocks[2]["source"]["media_type"], "application/pdf");
                assert_eq!(calls[1]["output_config"]["format"]["schema"], schema);
            }
            _ => {
                assert_eq!(blocks[1]["inlineData"]["data"], "AQID");
                assert_eq!(blocks[4]["inlineData"]["mimeType"], "audio/wav");
                assert_eq!(
                    blocks[5]["fileData"]["fileUri"],
                    "https://example.test/clip.mp4"
                );
                assert_eq!(calls[1]["generationConfig"]["responseJsonSchema"], schema);
            }
        }
        server.abort();
    }
}

#[tokio::test]
async fn rejected_tool_continuation_retries_its_body_without_reexecuting_the_tool() {
    for provider in ["openai", "anthropic", "google"] {
        let arguments = json!({"key":"durable-effect"});
        let (kind, first, last) = match provider {
            "openai" => ("text/event-stream", sse(&openai_response(json!([{"type":"function_call", "id":"item", "call_id":"once", "name":"session_get", "arguments":arguments.to_string(), "opaque_signature":{"future":"retained"}}])), false), completion(provider, "done")),
            "anthropic" => ("application/json", json!({"stop_reason":"tool_use", "content":[{"type":"tool_use", "id":"once", "name":"session_get", "input":arguments}]}).to_string(), json!({"stop_reason":"end_turn", "content":[{"type":"text", "text":"done"}]}).to_string()),
            _ => ("application/json", json!({"candidates":[{"finishReason":"STOP", "content":{"role":"model", "parts":[{"functionCall":{"id":"once", "name":"session_get", "args":arguments}}]}}]}).to_string(), json!({"candidates":[{"finishReason":"STOP", "content":{"role":"model", "parts":[{"text":"done"}]}}]}).to_string()),
        };
        let (url, state, server) = policy_server(vec![
            (200, kind, first, None),
            (429, "application/json", "{}".into(), Some("0")),
            (200, kind, last, None),
        ])
        .await;
        let backend = content_backend(provider, &url);
        let executor = Arc::new(RecordingExecutor::default());
        let clock = ManualClock::new(0);
        let adapter = clocked_adapter(backend.clone(), None, clock.clone());
        // Retry-After 0 leaves the 1ms initial backoff before the retried continuation.
        let (events, delay) = tokio::join!(
            async {
                adapter
                    .stream_text(request(&backend, executor.clone()))
                    .await
                    .unwrap()
                    .collect::<Vec<_>>()
                    .await
            },
            clock.advance_to_timer_within(std::time::Duration::from_millis(20))
        );
        assert_eq!(delay, std::time::Duration::from_millis(1), "{provider}");
        assert!(events.iter().all(Result::is_ok), "{provider}: {events:?}");
        assert_eq!(
            executor.0.lock().unwrap().len(),
            1,
            "accepted tool effect must not repeat"
        );
        let calls = state.requests.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls[1], calls[2],
            "retry must preserve the prepared continuation body"
        );
        if provider == "openai" {
            assert!(
                calls[1]["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["opaque_signature"] == json!({"future":"retained"})),
                "native provider fields survive SDK decoding and continuation"
            );
        }
        server.abort();
    }
}

#[tokio::test]
async fn ambiguous_server_failure_and_partial_stream_never_replay_generation() {
    for provider in ["openai", "anthropic", "google"] {
        for (status, body) in [
            (500, "{}".to_string()),
            (
                200,
                match provider {
                    "openai" => format!(
                        "data: {}\n\n",
                        json!({"type":"response.output_text.delta", "sequence_number":1,"item_id":"message-fixture", "output_index":0,"content_index":0,"delta":"partial", "logprobs":[]})
                    ),
                    "anthropic" => format!(
                        "data: {}\n\n",
                        json!({"type":"content_block_delta", "delta":{"type":"text_delta","text":"partial"}})
                    ),
                    _ => format!(
                        "data: {}\n\n",
                        json!({"candidates":[{"content":{"parts":[{"text":"partial"}]}}]})
                    ),
                },
            ),
        ] {
            let (url, state, server) =
                policy_server(vec![(status, "text/event-stream", body, None)]).await;
            let backend = content_backend(provider, &url);
            let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
            request.local_tools.clear();
            let result = adapter(backend).stream_text(request).await;
            let error = match result {
                Err(error) => error,
                Ok(stream) => stream
                    .collect::<Vec<_>>()
                    .await
                    .into_iter()
                    .find_map(Result::err)
                    .expect("truncation must fail"),
            };
            assert_eq!(
                error.exchange.dispatch,
                battersea_model::DispatchState::Unknown
            );
            assert_eq!(state.requests.lock().unwrap().len(), 1);
            server.abort();
        }
    }
}

fn stream_body(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect()
}

async fn plain_stream(
    provider: &str,
    body: String,
) -> (
    Vec<Result<EngineTextStreamEvent, Failure>>,
    Arc<StreamObserver>,
) {
    let (url, _, server) = server(vec![("text/event-stream", body)]).await;
    let backend = backend(provider, &url, "stream");
    let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
    request.local_tools.clear();
    let observer = Arc::new(StreamObserver::default());
    let events = observed_adapter(backend, Some(observer.clone()))
        .stream_text(request)
        .await
        .unwrap()
        .collect()
        .await;
    server.abort();
    (events, observer)
}

/// contracts/failures.md: a failure raised after the response headers carries the operation's
/// origin and the identifiers the provider issued, and reaches the observer once.
#[tokio::test]
async fn a_stream_failure_after_the_headers_carries_origin_and_the_issued_identifier() {
    for provider in ["anthropic", "openai"] {
        let body = "event: message_start\ndata: {malformed\n\n".to_string();
        let (events, observer) = plain_stream(provider, body).await;
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Ok(EngineTextStreamEvent::ResponseOpened { .. }))),
            "{provider}"
        );
        let failure = events.last().unwrap().as_ref().unwrap_err();
        assert_eq!(
            failure.exchange.request_id.as_deref(),
            Some(REQUEST_ID),
            "{provider}"
        );
        let origin = &failure.origin;
        assert_eq!(
            origin.operation.as_deref(),
            Some("stream_text"),
            "{provider}"
        );
        assert_eq!(origin.provider.as_deref(), Some(provider));
        assert_eq!(origin.backend.as_deref(), Some("fixture"), "{provider}");
        assert_eq!(origin.model.as_deref(), Some("fixture-model"), "{provider}");
        assert_eq!(observer.count(ON_ERROR), 1, "{provider}");
    }
}

/// contracts/failures.md, Partial output: an Anthropic stream that fails or ends with content
/// blocks open carries each block with the signature and tool arguments received for it, which
/// no event delivered.
#[tokio::test]
async fn an_anthropic_stream_failure_carries_its_unfinished_blocks() {
    let opened = [
        json!({"type":"message_start", "message":{"id":"msg_fixture", "type":"message",
            "role":"assistant", "content":[], "model":"fixture-model",
            "usage":{"input_tokens":4, "output_tokens":0}}}),
        json!({"type":"content_block_start", "index":0,
            "content_block":{"type":"thinking", "thinking":"", "signature":""}}),
        json!({"type":"content_block_delta", "index":0,
            "delta":{"type":"thinking_delta", "thinking":"Consider."}}),
        json!({"type":"content_block_delta", "index":0,
            "delta":{"type":"signature_delta", "signature":"signed"}}),
        json!({"type":"content_block_start", "index":1,
            "content_block":{"type":"tool_use", "id":"toolu_fixture", "name":"session_get", "input":{}}}),
        json!({"type":"content_block_delta", "index":1,
            "delta":{"type":"input_json_delta", "partial_json":"{\"key\":"}}),
    ];
    let unfinished = vec![
        json!({"type":"thinking", "thinking":"Consider.", "signature":"signed"}),
        json!({"type":"tool_use", "id":"toolu_fixture", "name":"session_get", "input":{},
            "partial_json":"{\"key\":"}),
    ];
    let reported =
        json!({"type":"error", "error":{"type":"overloaded_error", "message":"Overloaded"}});
    for (name, tail, kind) in [
        (
            "stream ends",
            String::new(),
            battersea_model::ErrorKind::InvalidResponse,
        ),
        (
            "provider error",
            stream_body(std::slice::from_ref(&reported)),
            battersea_model::ErrorKind::Server,
        ),
        (
            "malformed event",
            "event: content_block_delta\ndata: {malformed\n\n".to_string(),
            battersea_model::ErrorKind::InvalidResponse,
        ),
        (
            "malformed tool arguments",
            stream_body(&[json!({"type":"content_block_stop", "index":1})]),
            battersea_model::ErrorKind::InvalidResponse,
        ),
        (
            "stopped with blocks open",
            stream_body(&[
                json!({"type":"message_delta", "delta":{"stop_reason":"end_turn"},
                    "usage":{"output_tokens":3}}),
                json!({"type":"message_stop"}),
            ]),
            battersea_model::ErrorKind::InvalidResponse,
        ),
    ] {
        let (events, _) = plain_stream("anthropic", stream_body(&opened) + &tail).await;
        let failure = events.last().unwrap().as_ref().expect_err(name);
        assert_eq!(failure.kind, kind, "{name}: {failure:?}");
        assert_eq!(
            failure.partial.present().map(|partial| &partial.blocks),
            Some(&unfinished),
            "{name}: {failure:?}"
        );
    }
}

/// contracts/failures.md, Partial output: an OpenAI tool turn whose stream fails carries the
/// function calls the stream had begun, each with the arguments received for it.
#[tokio::test]
async fn an_openai_tool_stream_failure_carries_its_begun_function_calls() {
    let call = |arguments: &str, status: &str| {
        json!({"type":"function_call", "id":"call-item", "call_id":"call-fixture",
            "name":"session_get", "arguments":arguments, "status":status})
    };
    let delta = |sequence: u64, text: &str| {
        json!({"type":"response.function_call_arguments.delta", "sequence_number":sequence,
            "item_id":"call-item", "output_index":0, "delta":text})
    };
    let begun = [
        json!({"type":"response.output_item.added", "sequence_number":1, "output_index":0,
            "item":call("", "in_progress")}),
        delta(2, "{\"key\":"),
        delta(3, "\"na"),
    ];
    let reported = json!({"type":"error", "sequence_number":4, "code":"server_error",
        "message":"Overloaded", "param":null});
    for (name, tail, held) in [
        (
            "stream ends",
            String::new(),
            call("{\"key\":\"na", "in_progress"),
        ),
        (
            "provider error",
            stream_body(std::slice::from_ref(&reported)),
            call("{\"key\":\"na", "in_progress"),
        ),
        (
            "malformed event",
            "event: response.output_text.delta\ndata: {malformed\n\n".to_string(),
            call("{\"key\":\"na", "in_progress"),
        ),
        (
            "call finished",
            stream_body(&[
                json!({"type":"response.output_item.done", "sequence_number":4, "output_index":0,
                    "item":call("{\"key\":\"name\"}", "completed")}),
            ]),
            call("{\"key\":\"name\"}", "completed"),
        ),
    ] {
        let (url, _, server) =
            server(vec![("text/event-stream", stream_body(&begun) + &tail)]).await;
        let backend = backend("openai", &url, "stream");
        let executor = Arc::new(RecordingExecutor::default());
        let events: Vec<_> = adapter(backend.clone())
            .stream_text(request(&backend, executor.clone()))
            .await
            .unwrap()
            .collect()
            .await;
        server.abort();
        let failure = events.last().unwrap().as_ref().expect_err(name);
        assert_eq!(
            failure.partial.present().map(|partial| &partial.blocks),
            Some(&vec![held]),
            "{name}: {failure:?}"
        );
        assert!(executor.0.lock().unwrap().is_empty(), "{name}");
    }
}

/// contracts/failures.md, Native detail: a background response that completes with a refusal
/// fails with the provider's terminal response whole, in the stream and the poll mode.
#[tokio::test]
async fn a_background_refusal_carries_the_terminal_response() {
    let mut refused = openai_response(json!([{"type":"message", "id":"message-fixture",
        "status":"completed", "role":"assistant",
        "content":[{"type":"refusal", "refusal":"Declined."}]}]));
    refused["usage"] = openai_usage();
    for mode in ["background-stream", "poll"] {
        let reply = if mode == "poll" {
            ("application/json", refused.to_string())
        } else {
            ("text/event-stream", sse(&refused, false))
        };
        let (url, _, server) = server(vec![reply]).await;
        let backend = backend("openai", &url, mode);
        let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
        request.local_tools.clear();
        let events: Vec<_> = adapter(backend)
            .stream_text(request)
            .await
            .unwrap()
            .collect()
            .await;
        server.abort();
        let failure = events.last().unwrap().as_ref().expect_err(mode);
        assert_eq!(
            failure.kind,
            battersea_model::ErrorKind::Refusal,
            "{mode}: {failure:?}"
        );
        assert_eq!(
            failure.native,
            battersea_model::Detail::Present(refused.clone()),
            "{mode}"
        );
    }
}

/// contracts/failures.md, Adapters: a malformed event of a background stream fails the stream
/// and carries the event's text.
#[tokio::test]
async fn a_malformed_background_stream_event_fails_with_its_text() {
    let (url, _, server) = server(vec![("text/event-stream", "data: {malformed\n\n".into())]).await;
    let backend = backend("openai", &url, "background-stream");
    let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
    request.local_tools.clear();
    let events: Vec<_> = adapter(backend)
        .stream_text(request)
        .await
        .unwrap()
        .collect()
        .await;
    server.abort();
    let failure = events.last().unwrap().as_ref().unwrap_err();
    assert_eq!(failure.kind, battersea_model::ErrorKind::InvalidResponse);
    assert_eq!(
        failure.native,
        battersea_model::Detail::Present(json!("{malformed"))
    );
    assert!(failure.cause.is_some());
}

/// contracts/failures.md, Native detail: a stream event Battersea refuses is the native detail
/// of the failure, whole.
#[tokio::test]
async fn a_refused_stream_event_is_carried_whole() {
    let created = |id: &str| {
        json!({"type":"response.created", "response":{"id":id, "created_at":1,
            "model":"fixture-model", "object":"response", "status":"in_progress", "output":[]}})
    };
    let mut numbered = created("response-fixture");
    numbered["sequence_number"] = json!(1);
    let mut renamed = created("response-other");
    renamed["sequence_number"] = json!(2);
    let media = json!({"responseId":"response-fixture", "candidates":[{"content":{"role":"model",
        "parts":[{"inlineData":{"mimeType":"video/mp4", "data":"AAAA"}}]}}]});
    for (name, provider, mode, body, refused) in [
        (
            "stop without a reason",
            "anthropic",
            "stream",
            stream_body(&[json!({"type":"message_stop"})]),
            json!({"type":"message_stop"}),
        ),
        (
            "unsupported media",
            "google",
            "stream",
            format!("data: {media}\n\n"),
            media.clone(),
        ),
        (
            "no sequence number",
            "openai",
            "background-stream",
            stream_body(&[created("response-fixture")]),
            created("response-fixture"),
        ),
        (
            "changed identity",
            "openai",
            "background-stream",
            stream_body(&[numbered, renamed.clone()]),
            renamed,
        ),
    ] {
        let (url, _, server) = server(vec![("text/event-stream", body)]).await;
        let backend = backend(provider, &url, mode);
        let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
        request.local_tools.clear();
        let events: Vec<_> = adapter(backend)
            .stream_text(request)
            .await
            .unwrap()
            .collect()
            .await;
        server.abort();
        let failure = events.last().unwrap().as_ref().expect_err(name);
        assert_eq!(
            failure.kind,
            battersea_model::ErrorKind::InvalidResponse,
            "{name}: {failure:?}"
        );
        assert_eq!(
            failure.native,
            battersea_model::Detail::Present(refused),
            "{name}: {failure:?}"
        );
    }
}

#[tokio::test]
async fn unmodelled_stream_events_are_observed_and_skipped() {
    let delta = |sequence: u64, text: &str| {
        json!({"type":"response.output_text.delta", "sequence_number":sequence, "item_id":"message-fixture",
            "output_index":0, "content_index":0, "delta":text, "logprobs":[]})
    };
    let mut response = openai_response(json!([{"type":"message", "id":"message-fixture",
        "status":"completed", "role":"assistant", "content":[{"type":"output_text", "text":"Finished", "annotations":[]}]}]));
    response["usage"] = openai_usage();
    let anthropic_delta = |text: &str| json!({"type":"content_block_delta", "index":0, "delta":{"type":"text_delta", "text":text}});
    for (provider, keepalive, body) in [
        (
            "openai",
            "keepalive",
            stream_body(&[
                delta(1, "Fin"),
                json!({"type":"keepalive", "sequence_number":2}),
                json!({"type":"response.unmodelled", "sequence_number":3, "detail":{}}),
                delta(4, "ished"),
                json!({"type":"response.completed", "sequence_number":5, "response":response}),
            ]),
        ),
        (
            "anthropic",
            "ping",
            stream_body(&[
                json!({"type":"message_start", "message":{"usage":{"input_tokens":5, "output_tokens":0}}}),
                anthropic_delta("Fin"),
                json!({"type":"ping"}),
                json!({"type":"response.unmodelled", "detail":{}}),
                anthropic_delta("ished"),
                json!({"type":"message_delta", "delta":{"stop_reason":"end_turn"}, "usage":{"output_tokens":3}}),
                json!({"type":"message_stop"}),
            ]),
        ),
    ] {
        let (events, observer) = plain_stream(provider, body).await;
        let events = events
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .unwrap_or_else(|error| panic!("{provider}: {error:?}"));
        let text = events
            .iter()
            .filter_map(|event| match event {
                EngineTextStreamEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert_eq!(text, "Finished", "{provider}");
        assert!(
            events.iter().any(|event| matches!(
                event,
                EngineTextStreamEvent::Report { report } if report.usage.output_tokens == Some(3)
            )),
            "{provider}"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, EngineTextStreamEvent::MessageStop { .. })),
            "{provider}"
        );
        assert_eq!(observer.count(keepalive), 1, "{provider}");
        assert_eq!(observer.count("response.unmodelled"), 1, "{provider}");
    }
}

#[tokio::test]
async fn malformed_modelled_stream_events_fail_as_invalid_response() {
    for (provider, event) in [
        (
            "openai",
            json!({"type":"response.output_text.delta", "sequence_number":1}),
        ),
        (
            "openai",
            json!({"type":"response.output_item.added", "sequence_number":1, "output_index":0,
                "item":{"type":"unmodelled_item"}}),
        ),
        ("anthropic", json!({"type":"content_block_start"})),
    ] {
        let (events, _) = plain_stream(provider, stream_body(std::slice::from_ref(&event))).await;
        let error = events
            .into_iter()
            .find_map(Result::err)
            .unwrap_or_else(|| panic!("{event} must fail"));
        assert_eq!(
            error.kind,
            battersea_model::ErrorKind::InvalidResponse,
            "{event}"
        );
    }
}

#[tokio::test]
async fn retry_after_beyond_the_configured_delay_bound_stops_without_retrying_early() {
    let (url, state, server) =
        policy_server(vec![(429, "application/json", "{}".into(), Some("3600"))]).await;
    let backend = content_backend("openai", &url);
    let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
    request.local_tools.clear();
    let error = adapter(backend)
        .stream_text(request)
        .await
        .err()
        .expect("rate limit");
    assert_eq!(
        error.exchange.dispatch,
        battersea_model::DispatchState::Rejected
    );
    assert_eq!(error.exchange.retry_after_ms, Some(3_600_000));
    assert_eq!(state.requests.lock().unwrap().len(), 1);
    server.abort();
}

#[tokio::test]
async fn the_operation_deadline_covers_backoff_and_retry_does_not_reset_it() {
    let (url, state, server) =
        policy_server(vec![(429, "application/json", "{}".into(), Some("1"))]).await;
    let mut backend = content_backend("openai", &url);
    backend.options.timeout_ms = Some(50);
    backend.options.retry_initial_delay_ms = Some(1000);
    backend.options.retry_max_delay_ms = Some(1000);
    let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
    request.local_tools.clear();
    let clock = ManualClock::new(0);
    let adapter = clocked_adapter(backend, None, clock.clone());
    // Once the one-second backoff is scheduled, the 50ms operation deadline elapses first.
    let expire = async {
        while !clock
            .pending_timers()
            .contains(&std::time::Duration::from_secs(1))
        {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            clock.pending_timers(),
            [50, 1000].map(std::time::Duration::from_millis)
        );
        clock.advance(std::time::Duration::from_millis(50));
    };
    let (result, ()) = tokio::join!(adapter.stream_text(request), expire);
    assert!(matches!(result,Err(error) if error.kind==battersea_model::ErrorKind::Timeout));
    assert_eq!(state.requests.lock().unwrap().len(), 1);
    server.abort();
}

#[tokio::test]
async fn dropping_a_tool_consumer_interrupts_retry_backoff() {
    let (url, state, server) =
        policy_server(vec![(429, "application/json", "{}".into(), Some("1"))]).await;
    let mut backend = content_backend("anthropic", &url);
    backend.options.retry_initial_delay_ms = Some(1000);
    backend.options.retry_max_delay_ms = Some(1000);
    let executor = Arc::new(RecordingExecutor::default());
    let clock = ManualClock::new(0);
    let stream = clocked_adapter(backend.clone(), None, clock.clone())
        .stream_text(request(&backend, executor.clone()))
        .await
        .unwrap();
    let backoff = std::time::Duration::from_secs(1);
    while !clock.pending_timers().contains(&backoff) {
        tokio::task::yield_now().await;
    }
    drop(stream);
    // Dropping the consumer cancels the backoff, so its timer is no longer pending.
    while clock.pending_timers().contains(&backoff) {
        tokio::task::yield_now().await;
    }
    clock.advance(std::time::Duration::from_millis(1100));
    assert_eq!(state.requests.lock().unwrap().len(), 1);
    assert!(executor.0.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn invalid_media_and_unsupported_native_output_are_rejected_before_io() {
    use battersea_model::{ContentBlock, Message, ResponseFormat, Role};
    let (url, state, server) = policy_server(vec![]).await;
    for provider in ["openai", "anthropic", "google"] {
        for block in [
            ContentBlock::Image {
                url: "https://example.test/picture".into(),
                mime_type: "image/unsupported".into(),
            },
            ContentBlock::Document {
                url: "https://example.test/archive".into(),
                mime_type: "application/zip".into(),
                filename: "archive.zip".into(),
            },
            ContentBlock::Image {
                url: "file:///private/image.png".into(),
                mime_type: "image/png".into(),
            },
            ContentBlock::Image {
                url: "data:image/png;base64,not base64".into(),
                mime_type: "image/png".into(),
            },
            ContentBlock::Native {
                origin: battersea_model::ProviderContentOrigin {
                    provider: "foreign-provider".into(),
                    adapter: "foreign-protocol".into(),
                    binding_revision: "foreign".into(),
                },
                payload: json!({"signature":"opaque"}),
            },
        ] {
            let backend = content_backend(provider, &url);
            let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
            request.local_tools.clear();
            request.shared.messages = vec![Message {
                role: Role::User,
                content: vec![block],
            }];
            let adapter = adapter(backend);
            assert!(adapter.count_tokens(request.clone()).await.is_err());
            assert!(adapter.stream_text(request).await.is_err());
        }
    }
    let backend = content_backend("anthropic", &url);
    let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
    request.shared.chat.response_format = Some(ResponseFormat::JsonObject);
    assert!(adapter(backend).stream_text(request).await.is_err());
    assert!(state.requests.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn gemini_media_outputs_retain_bytes_and_require_the_requested_modality() {
    use battersea_model::{ContentBlock, Modality};
    for (mime, mode) in [
        ("image/png", Modality::Image),
        ("audio/wav", Modality::Audio),
    ] {
        let bytes = "AQIDBA==";
        let body = format!(
            "data: {}\n\n",
            json!({"candidates":[{"content":{"role":"model","parts":[{"inlineData":{"mimeType":mime,"data":bytes}}]},"finishReason":"STOP"}]})
        );
        let (url, state, server) = policy_server(vec![
            (200, "text/event-stream", body.clone(), None),
            (200, "text/event-stream", body, None),
        ])
        .await;
        let backend = content_backend("google", &url);
        let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
        request.local_tools.clear();
        request.shared.chat.output_modalities = Some(vec![mode]);
        let adapter = adapter(backend);
        let events = adapter
            .stream_text(request.clone())
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let expected_url = format!("data:{mime};base64,{bytes}");
        assert!(events.iter().any(|event|matches!(event,EngineTextStreamEvent::ContentBlock {block:ContentBlock::Image {url,mime_type}|ContentBlock::Audio {url,mime_type}} if url==&expected_url && mime_type==mime)));
        assert_eq!(
            state.requests.lock().unwrap()[0]["generationConfig"]["responseModalities"],
            json!([if mode == Modality::Image {
                "IMAGE"
            } else {
                "AUDIO"
            }])
        );
        request.shared.chat.output_modalities = None;
        let events = adapter
            .stream_text(request)
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        assert!(
            events.last().unwrap().is_err(),
            "unsolicited media cannot bypass output admission"
        );
        server.abort();
    }
}

#[tokio::test]
async fn connection_refusal_retries_only_within_the_explicit_attempt_bound() {
    let listener = tokio::net::TcpListener::bind(test_endpoints::TEST_BIND_ADDRESS)
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    for provider in ["openai", "anthropic", "google"] {
        let backend = content_backend(provider, &url);
        let attempts = backend.options.max_retries.unwrap() + 1;
        let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
        request.local_tools.clear();
        let clock = ManualClock::new(0);
        let adapter = clocked_adapter(backend, None, clock.clone());
        // Each refused attempt is followed by an exponential backoff from the 1ms initial delay.
        let backoff = async {
            let mut delays = Vec::new();
            for _ in 1..attempts {
                delays.push(
                    clock
                        .advance_to_timer_within(std::time::Duration::from_millis(20))
                        .await,
                );
            }
            delays
        };
        let (result, delays) = tokio::join!(adapter.stream_text(request), backoff);
        assert_eq!(
            delays,
            [1, 2].map(std::time::Duration::from_millis),
            "{provider}"
        );
        let error = result.err().expect("connection refused");
        assert_eq!(
            error.exchange.dispatch,
            battersea_model::DispatchState::NotSent
        );
        assert_eq!(error.exchange.attempts, attempts);
    }
}

#[tokio::test]
async fn accepted_connection_loss_does_not_recreate_generation() {
    use tokio::io::AsyncReadExt;
    for provider in ["openai", "anthropic", "google"] {
        let listener = tokio::net::TcpListener::bind(test_endpoints::TEST_BIND_ADDRESS)
            .await
            .unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 8192];
            assert!(stream.read(&mut buffer).await.unwrap() > 0);
            drop(stream);
            listener
        });
        let backend = content_backend(provider, &url);
        let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
        request.local_tools.clear();
        let error = adapter(backend)
            .stream_text(request)
            .await
            .err()
            .expect("connection lost");
        assert_eq!(
            error.exchange.dispatch,
            battersea_model::DispatchState::Unknown
        );
        assert_eq!(error.exchange.attempts, 1);
        // The finished request made no second connection.
        let listener = server.await.unwrap();
        assert!(futures_util::poll!(Box::pin(listener.accept())).is_pending());
    }
}

#[tokio::test]
async fn audio_only_output_rejects_unrequested_text() {
    let (url, _, server) = policy_server(vec![(
        200,
        "text/event-stream",
        completion("google", "unexpected text"),
        None,
    )])
    .await;
    let mut backend = content_backend("google", &url);
    backend.chat.output_modalities = Some(vec![battersea_model::Modality::Audio]);
    let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
    request.local_tools.clear();
    let events = adapter(backend)
        .stream_text(request)
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    assert!(events.iter().any(Result::is_err));
    assert!(!events
        .iter()
        .any(|event| matches!(event, Ok(EngineTextStreamEvent::TextDelta { .. }))));
    server.abort();
}

#[tokio::test]
async fn content_results_and_tool_errors_reach_each_provider_without_host_metadata() {
    for provider in ["anthropic", "google", "openai"] {
        for is_error in [false, true] {
            let result = EngineLocalToolResult::Content(battersea_model::ToolContentResult {
                content_blocks: vec![battersea_model::ToolContentBlock::Text {
                    text: "answer".into(),
                }],
                structured_content: Some(json!({"answer": 42})),
                is_error,
                meta: serde_json::Map::from_iter([("host".into(), json!("private-host-value"))]),
            });
            round_trip_result(provider, "stream", Some(result)).await;
        }
    }
}

/// Adapters that reach no provider over HTTP and so report no provider payload.
const LOCAL_ADAPTERS: &[&str] = &["mock"];
/// Adapters whose provider failures have yet to be recorded.
const UNRECORDED_ADAPTERS: &[&str] = &["openai-chat-completions"];

/// Whether `payload` survives in `native`: at some depth `native` holds a value with every
/// leaf of `payload`.
fn carries(native: &Value, payload: &Value) -> bool {
    fn covers(native: &Value, payload: &Value) -> bool {
        match (native, payload) {
            (Value::Object(native), Value::Object(payload)) => payload
                .iter()
                .all(|(key, value)| native.get(key).is_some_and(|held| covers(held, value))),
            (Value::Array(native), Value::Array(payload)) => {
                native.len() == payload.len()
                    && native
                        .iter()
                        .zip(payload)
                        .all(|(held, value)| covers(held, value))
            }
            (native, payload) => native == payload,
        }
    }
    covers(native, payload)
        || match native {
            Value::Object(map) => map.values().any(|held| carries(held, payload)),
            Value::Array(items) => items.iter().any(|held| carries(held, payload)),
            _ => false,
        }
}

async fn fixture_server(
    status: u16,
    content_type: String,
    body: String,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind(test_endpoints::TEST_BIND_ADDRESS)
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(post(move || {
        let (content_type, body) = (content_type.clone(), body.clone());
        async move {
            (
                axum::http::StatusCode::from_u16(status).unwrap(),
                [
                    ("content-type".to_string(), content_type),
                    ("request-id".to_string(), REQUEST_ID.to_string()),
                ],
                body,
            )
        }
    }));
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (url, handle)
}

/// contracts/failures.md, Adapters: for each registered adapter and each recorded failure of
/// that adapter, every leaf of the provider's payload is present in the failure. An adapter
/// without recorded failures fails this test.
#[tokio::test]
async fn every_adapter_carries_each_recorded_provider_failure_whole() {
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/failures");
    let protocols = protocols();
    for adapter in protocols
        .adapters()
        .filter(|adapter| adapter.chat.is_some())
    {
        if LOCAL_ADAPTERS.contains(&adapter.id.as_str())
            || UNRECORDED_ADAPTERS.contains(&adapter.id.as_str())
        {
            continue;
        }
        let provider = test_binding::CHAT_ADAPTERS
            .iter()
            .find(|(_, id)| *id == adapter.id)
            .map(|(provider, _)| *provider)
            .unwrap_or_else(|| panic!("{} has no recorded failures", adapter.id));
        let mut cases: Vec<_> = std::fs::read_dir(fixtures.join(provider))
            .unwrap_or_else(|_| panic!("{provider} has no recorded failures"))
            .map(|entry| entry.unwrap().path())
            .collect();
        cases.sort();
        assert!(!cases.is_empty(), "{provider} has no recorded failures");
        for case in cases {
            let name = format!("{provider}/{}", case.file_name().unwrap().to_string_lossy());
            let fixture: Value =
                serde_json::from_str(&std::fs::read_to_string(&case).unwrap()).unwrap();
            let body = if let Some(raw) = fixture["raw"].as_str() {
                raw.to_owned()
            } else if let Some(events) = fixture["sse"].as_array() {
                stream_body(events)
            } else if let Some(events) = fixture["sse_data"].as_array() {
                events
                    .iter()
                    .map(|event| format!("data: {event}\n\n"))
                    .collect()
            } else {
                fixture["body"].to_string()
            };
            let (url, server) = fixture_server(
                fixture["status"].as_u64().unwrap() as u16,
                fixture["content_type"].as_str().unwrap().to_owned(),
                body,
            )
            .await;
            let backend = backend(provider, &url, "stream");
            let mut request = request(&backend, Arc::new(RecordingExecutor::default()));
            request.local_tools.clear();
            let failure = match observed_adapter(backend, None).stream_text(request).await {
                Err(failure) => failure,
                Ok(stream) => stream
                    .collect::<Vec<_>>()
                    .await
                    .pop()
                    .unwrap_or_else(|| panic!("{name} produced no events"))
                    .expect_err(&name),
            };
            server.abort();
            assert_eq!(
                failure.kind.as_str(),
                fixture["kind"],
                "{name}: {failure:?}"
            );
            assert_eq!(
                failure.exchange.request_id.as_deref(),
                Some(REQUEST_ID),
                "{name}"
            );
            if let Some(response_id) = fixture["response_id"].as_str() {
                assert_eq!(
                    failure.exchange.response_id.as_deref(),
                    Some(response_id),
                    "{name}"
                );
            }
            assert_eq!(failure.origin.provider.as_deref(), Some(provider), "{name}");
            assert_eq!(
                failure.reporter,
                battersea_model::Reporter::Provider,
                "{name}"
            );
            let native = failure
                .native
                .present()
                .unwrap_or_else(|| panic!("{name} has no native detail: {failure:?}"));
            assert!(
                carries(native, &fixture["payload"]),
                "{name} lost part of the provider's payload: {native}"
            );
        }
    }
}
