use async_trait::async_trait;
use axum::{
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Uri},
    response::Response,
    routing::post,
    Router,
};
use battersea_config::*;
use battersea_model::{engine::*, media::*, *};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    fmt::Write,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
struct Wire {
    replies: Arc<Mutex<VecDeque<(u16, String, String)>>>,
    requests: Arc<Mutex<Vec<(String, HeaderMap, Value)>>>,
}
async fn handle(State(wire): State<Wire>, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    wire.requests.lock().unwrap().push((
        uri.to_string(),
        headers,
        serde_json::from_slice(&body).unwrap_or(Value::Null),
    ));
    let (status, content_type, body) = wire
        .replies
        .lock()
        .unwrap()
        .pop_front()
        .expect("unexpected provider I/O");
    Response::builder()
        .status(status)
        .header("content-type", content_type)
        .header("request-id", REQUEST_ID)
        .body(Body::from(body))
        .unwrap()
}
const REQUEST_ID: &str = "req-fixture";
async fn server(
    replies: Vec<(u16, String, String)>,
) -> (String, Wire, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/proxy/v1/", listener.local_addr().unwrap());
    let wire = Wire {
        replies: Arc::new(Mutex::new(replies.into())),
        requests: Default::default(),
    };
    let app = Router::new()
        .fallback(post(handle).get(handle).delete(handle))
        .with_state(wire.clone());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, wire, task)
}
fn reply(value: Value) -> (u16, String, String) {
    (200, "application/json".into(), value.to_string())
}
fn sse(events: Vec<Value>, done: bool) -> (u16, String, String) {
    let mut body = String::new();
    for event in events {
        writeln!(body, "data: {event}\n").unwrap();
    }
    if done {
        body.push_str("data: [DONE]\n\n");
    }
    (200, "text/event-stream".into(), body)
}
fn protocols() -> ProtocolRegistry {
    let mut r = ProtocolRegistry::default();
    battersea_providers::register_builtin_adapters(&mut r).unwrap();
    r
}
fn configuration(protocol: &str, url: &str) -> ProviderConfiguration {
    let registry = protocols();
    let descriptor = registry.adapter(protocol).unwrap().chat.as_ref().unwrap();
    let mut file = parse_provider_configuration(include_str!("../providers.yaml")).unwrap();
    file.backends.remove("research-chat");
    file.providers.remove("research");
    let binding = file
        .providers
        .get_mut("office")
        .unwrap()
        .chat
        .as_mut()
        .unwrap();
    binding.adapter = protocol.into();
    binding.base_url = url.into();
    binding.auth = Authentication::Bearer {
        credential: CredentialReference::Host("office-key".into()),
    };
    if protocol == "anthropic-messages" {
        binding
            .headers
            .insert("anthropic-version".into(), "2023-06-01".into());
    }
    let backend = file.backends.get_mut("office-chat").unwrap();
    backend.capabilities.content = descriptor.content.clone();
    backend.capabilities.supported_chat_parameters = descriptor.parameters.clone();
    backend.capabilities.supported_tool_choices = vec![
        EngineChatToolChoiceMode::Auto,
        EngineChatToolChoiceMode::None,
        EngineChatToolChoiceMode::Required,
        EngineChatToolChoiceMode::Any,
        EngineChatToolChoiceMode::Tool,
    ];
    backend.options = Some(EngineBackendOptions {
        timeout_ms: Some(3000),
        max_retries: Some(0),
        stream_idle_timeout_ms: Some(1000),
        ..Default::default()
    });
    file
}
struct Secrets {
    calls: AtomicUsize,
}
impl Secrets {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
}
impl CredentialResolver for Secrets {
    fn resolve(
        &self,
        reference: &CredentialReference,
    ) -> Result<ResolvedCredential, ProviderConfigurationError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (CredentialReference::Host(name) | CredentialReference::Env(name)) = reference;
        Ok(ResolvedCredential {
            value: format!("secret-{name}").into(),
            scope_revision: format!("account-{name}-1"),
        })
    }
}
fn request(config: &ProviderConfiguration) -> EngineTextStreamRequest {
    EngineTextStreamRequest {
        shared: EngineAdapterRequest {
            operation: EngineOperation::FlowTextStream,
            messages: vec![Message::text(Role::User, "Hello".into())],
            chat: resolve_chat_parameters(
                config.backends["office-chat"].properties.clone().unwrap(),
            )
            .unwrap(),
            debug_rules: None,
        },
        local_tools: vec![],
        local_tool_executor: None,
        max_tool_rounds: 3,
        mock_response: None,
    }
}
async fn events(
    adapter: &Arc<dyn EngineAdapter>,
    request: EngineTextStreamRequest,
) -> Result<Vec<EngineTextStreamEvent>, Failure> {
    let mut stream = adapter.stream_text(request).await?;
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event?);
    }
    Ok(events)
}
/// Collects a stream while completing each scheduled timer of at most `window`, for retry
/// backoff. `window` must stay below the remaining time of every watchdog and deadline the test
/// does not exercise.
async fn events_advancing(
    adapter: &Arc<dyn EngineAdapter>,
    request: EngineTextStreamRequest,
    clock: &battersea_model::ManualClock,
    window: std::time::Duration,
) -> Result<Vec<EngineTextStreamEvent>, Failure> {
    let collect = events(adapter, request);
    tokio::pin!(collect);
    loop {
        tokio::select! {
            biased;
            result = &mut collect => return result,
            _ = clock.advance_to_timer_within(window) => {}
        }
    }
}
fn completion(text: &str) -> Value {
    json!({"choices":[{"message":{"role":"assistant","content":text},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":4,"total_tokens":7}})
}
fn streamed_completion(text: &str) -> (u16, String, String) {
    sse(
        vec![
            json!({"choices":[{"index":0,"delta":{"role":"assistant","content":text},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":3,"completion_tokens":4,"total_tokens":7}}),
        ],
        true,
    )
}

#[tokio::test]
async fn builtins_count_and_stream_through_prefixed_service_bindings() {
    for protocol in [
        "openai-responses",
        "anthropic-messages",
        "google-generate-content",
    ] {
        let text = "{\"ok\":true}";
        let count = if protocol == "google-generate-content" {
            json!({"totalTokens":3})
        } else {
            json!({"input_tokens":3})
        };
        let stream = match protocol {
            "openai-responses" => sse(
                vec![
                    json!({"type":"response.output_text.delta","sequence_number":1,"item_id":"message-1","output_index":0,"content_index":0,"delta":text,"logprobs":[]}),
                    json!({"type":"response.completed","sequence_number":2,"response":{"id":"response-1","created_at":1,"model":"example","object":"response","status":"completed","output":[{"type":"message","id":"message-1","status":"completed","role":"assistant","content":[{"type":"output_text","text":text,"annotations":[]}]}]}}),
                ],
                false,
            ),
            "anthropic-messages" => sse(
                vec![
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
                    json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}),
                    json!({"type":"message_stop"}),
                ],
                false,
            ),
            _ => sse(
                vec![
                    json!({"candidates":[{"content":{"role":"model","parts":[{"text":text}]},"finishReason":"STOP"}]}),
                ],
                false,
            ),
        };
        let (url, wire, task) = server(vec![reply(count), stream]).await;
        let mut config = configuration(protocol, &url);
        config
            .providers
            .get_mut("office")
            .unwrap()
            .chat
            .as_mut()
            .unwrap()
            .auth = Authentication::Header {
            header: "x-service-key".into(),
            credential: CredentialReference::Host("office-key".into()),
        };
        config
            .backends
            .get_mut("office-chat")
            .unwrap()
            .properties
            .as_mut()
            .unwrap()
            .response_format = Some(ResponseFormat::JsonSchema {
            name: "answer".into(),
            schema: json!({"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"],"additionalProperties":false}),
        });
        let secrets = Secrets::new();
        let configured = config
            .validate(&protocols())
            .unwrap()
            .bind(&secrets, None, clock());
        let adapter = configured.chat("office-chat").unwrap();
        assert_eq!(adapter.describe_debug_context().provider, "office");
        assert_eq!(
            adapter.count_tokens(request(&config)).await.unwrap(),
            battersea_model::Usage::input(3)
        );
        let output = events(adapter, request(&config)).await.unwrap();
        assert!(output
            .iter()
            .any(|e| matches!(e,EngineTextStreamEvent::TextDelta { text:t } if t==text)));
        let calls = wire.requests.lock().unwrap();
        assert_eq!(calls.len(), 2);
        for (path, headers, _) in calls.iter() {
            assert!(path.starts_with("/proxy/v1/"), "{path}");
            assert_eq!(headers["x-service-key"], "secret-office-key");
            assert!(!headers.contains_key("authorization"));
            assert!(!path.contains("secret"));
        }
        let suffix = match protocol {
            "openai-responses" => "responses/input_tokens",
            "anthropic-messages" => "messages/count_tokens",
            _ => "models/example:countTokens",
        };
        assert!(calls[0].0.ends_with(suffix), "{}", calls[0].0);
        assert_eq!(secrets.calls.load(Ordering::SeqCst), 1);
        task.abort();
    }
}

#[tokio::test]
async fn services_sharing_an_adapter_keep_authentication_continuation_and_revisions_separate() {
    let (url, wire, task) = server(vec![
        reply(completion("one")),
        reply(completion("two")),
        reply(completion("continued")),
    ])
    .await;
    let mut config = configuration("openai-chat-completions", &url);
    config
        .backends
        .get_mut("office-chat")
        .unwrap()
        .properties
        .as_mut()
        .unwrap()
        .stream = Some(false);
    let mut second = config.providers["office"].clone();
    second.chat.as_mut().unwrap().auth = Authentication::Query {
        parameter: "key".into(),
        credential: CredentialReference::Host("research-key".into()),
    };
    config.providers.insert("research".into(), second);
    let mut second = config.backends["office-chat"].clone();
    second.provider = "research".into();
    config.backends.insert("research-chat".into(), second);
    let secrets = Secrets::new();
    let configured = config
        .validate(&protocols())
        .unwrap()
        .bind(&secrets, None, clock());
    let output = events(configured.chat("office-chat").unwrap(), request(&config))
        .await
        .unwrap();
    let native = output
        .into_iter()
        .find_map(|e| {
            if let EngineTextStreamEvent::ContentBlock {
                block: block @ ContentBlock::Native { .. },
            } = e
            {
                Some(block)
            } else {
                None
            }
        })
        .unwrap();
    let mut continuation = request(&config);
    continuation.shared.messages.push(Message {
        role: Role::Assistant,
        content: vec![native.clone()],
    });
    let error = events(
        configured.chat("research-chat").unwrap(),
        continuation.clone(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.origin.provider.as_deref(), Some("research"));
    assert_eq!(error.exchange.dispatch, DispatchState::NotSent);
    events(configured.chat("research-chat").unwrap(), request(&config))
        .await
        .unwrap();
    events(
        configured.chat("office-chat").unwrap(),
        continuation.clone(),
    )
    .await
    .unwrap();
    {
        let calls = wire.requests.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].1["authorization"], "Bearer secret-office-key");
        assert!(calls[1].0.contains("key=secret-research-key"));
        assert!(!calls[1].1.contains_key("authorization"));
        assert_eq!(calls[2].2["messages"][1]["content"], "one");
    }
    assert!(!configured.snapshot().to_string().contains("secret-"));
    assert!(configured.verify_revision("another-config").is_err());
    config
        .providers
        .get_mut("office")
        .unwrap()
        .chat
        .as_mut()
        .unwrap()
        .base_url = format!("{url}different/");
    let changed = config
        .validate(&protocols())
        .unwrap()
        .bind(&secrets, None, clock());
    assert_ne!(configured.revision(), changed.revision());
    assert!(events(changed.chat("office-chat").unwrap(), continuation)
        .await
        .is_err());
    task.abort();
}

#[tokio::test]
async fn completions_streams_validated_structured_output_and_refuses_counting_without_io() {
    let (url, wire, task) = server(vec![
        streamed_completion("{\"ok\":true}"),
        streamed_completion("not json"),
    ])
    .await;
    let mut config = configuration("openai-chat-completions", &url);
    config
        .backends
        .get_mut("office-chat")
        .unwrap()
        .properties
        .as_mut()
        .unwrap()
        .response_format = Some(ResponseFormat::JsonObject);
    let configured = config
        .validate(&protocols())
        .unwrap()
        .bind(&Secrets::new(), None, clock());
    let adapter = configured.chat("office-chat").unwrap();
    assert!(adapter.count_tokens(request(&config)).await.is_err());
    assert!(wire.requests.lock().unwrap().is_empty());
    events(adapter, request(&config)).await.unwrap();
    assert!(events(adapter, request(&config)).await.is_err());
    for (_, _, body) in wire.requests.lock().unwrap().iter() {
        assert_eq!(body["response_format"]["type"], "json_object");
        assert_eq!(body["stream_options"]["include_usage"], true);
    }
    task.abort();
}

#[tokio::test]
async fn completions_reject_unsupported_image_formats_before_dispatch() {
    let (url, wire, task) = server(vec![]).await;
    let config = configuration("openai-chat-completions", &url);
    let configured = config
        .validate(&protocols())
        .unwrap()
        .bind(&Secrets::new(), None, clock());
    let adapter = configured.chat("office-chat").unwrap();
    for mime in ["image/svg+xml", "image/heic", "image/bmp"] {
        for url in [
            "https://images.example/input".into(),
            format!("data:{mime};base64,aW1hZ2U="),
        ] {
            let mut req = request(&config);
            req.shared.messages[0].content.push(ContentBlock::Image {
                url,
                mime_type: mime.into(),
            });
            let error = events(adapter, req).await.unwrap_err();
            assert_eq!(error.kind, ErrorKind::InvalidRequest);
            assert_eq!(error.exchange.dispatch, DispatchState::NotSent);
        }
    }
    assert!(wire.requests.lock().unwrap().is_empty());

    for mime in ["image/png", "image/jpeg", "image/webp", "image/gif"] {
        for image_url in [
            "https://images.example/input".into(),
            format!("data:{mime};base64,aW1hZ2U="),
        ] {
            wire.replies
                .lock()
                .unwrap()
                .push_back(streamed_completion("ok"));
            let mut req = request(&config);
            req.shared.messages[0].content.push(ContentBlock::Image {
                url: image_url.clone(),
                mime_type: mime.into(),
            });
            events(adapter, req).await.unwrap();
            assert_eq!(
                wire.requests.lock().unwrap().last().unwrap().2["messages"][0]["content"][1]
                    ["image_url"]["url"],
                image_url
            );
        }
    }
    assert_eq!(wire.requests.lock().unwrap().len(), 8);
    task.abort();
}

struct Echo(Arc<AtomicUsize>);
#[async_trait]
impl EngineLocalToolExecutor for Echo {
    async fn call(&self, call: EngineLocalToolCall) -> Result<EngineLocalToolResult, Failure> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(EngineLocalToolResult::Json {
            content: call.arguments,
        })
    }
}
/// A tool that fails with the binding's credential in its account and its cause.
struct Leaking;
#[async_trait]
impl EngineLocalToolExecutor for Leaking {
    async fn call(&self, _: EngineLocalToolCall) -> Result<EngineLocalToolResult, Failure> {
        Err(Failure::new("host", "Tool failed.", ErrorKind::Server)
            .with_native(Reporter::Tool, json!({"echo": "secret-office-key"}))
            .caused_by_text("denied for secret-office-key"))
    }
}
/// contracts/failures.md, Credentials: a tool's failure is masked in the tool-completion event
/// as it is in the stream's error.
#[tokio::test]
async fn a_tool_failure_is_masked_in_its_completion_event_and_in_the_stream_error() {
    let first = json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"call-1","type":"function","function":{"name":"echo","arguments":"{\"value\":3}"}}]}}]});
    let (url, _, task) = server(vec![reply(first)]).await;
    let mut config = configuration("openai-chat-completions", &url);
    let backend = config.backends.get_mut("office-chat").unwrap();
    backend.properties.as_mut().unwrap().stream = Some(false);
    let configured = config
        .validate(&protocols())
        .unwrap()
        .bind(&Secrets::new(), None, clock());
    let mut req = request(&config);
    req.local_tools = vec![EngineLocalToolDefinition {
        name: "echo".into(),
        description: "Echo".into(),
        input_schema: json!({"type":"object"}),
    }];
    req.local_tool_executor = Some(Arc::new(Leaking));
    let items: Vec<_> = configured
        .chat("office-chat")
        .unwrap()
        .stream_text(req)
        .await
        .unwrap()
        .collect()
        .await;
    task.abort();
    let in_event = items
        .iter()
        .find_map(|item| match item {
            Ok(EngineTextStreamEvent::ToolCallCompleted { failure, .. }) => failure.clone(),
            _ => None,
        })
        .expect("the tool's failure is in its completion event");
    let returned = items.last().unwrap().as_ref().unwrap_err();
    for failure in [&in_event, returned] {
        let text = serde_json::to_string(failure).unwrap();
        assert!(!text.contains("secret-office-key"), "{text}");
        assert!(failure.native.present().is_some());
        assert!(failure.cause.is_some());
    }
}

/// contracts/failures.md, Partial output: a streamed completion that is truncated, whose tool
/// arguments are malformed or whose finish reason disagrees with its tool calls fails with its
/// terminal chunk and the tool calls it had begun.
#[tokio::test]
async fn a_completion_stream_with_an_unusable_ending_carries_its_begun_tool_calls() {
    for (finish, kind) in [
        ("length", ErrorKind::Incomplete),
        ("tool_calls", ErrorKind::InvalidResponse),
        ("stop", ErrorKind::InvalidResponse),
    ] {
        let terminal = json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]});
        let (url, _, task) = server(vec![sse(
            vec![
                json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[
                    {"index":0,"id":"call-1","type":"function",
                        "function":{"name":"echo","arguments":"{\"value\":"}}]},"finish_reason":null}]}),
                terminal.clone(),
            ],
            true,
        )])
        .await;
        let config = configuration("openai-chat-completions", &url);
        let configured =
            config
                .validate(&protocols())
                .unwrap()
                .bind(&Secrets::new(), None, clock());
        let mut req = request(&config);
        req.local_tools = vec![EngineLocalToolDefinition {
            name: "echo".into(),
            description: "Echo".into(),
            input_schema: json!({"type":"object"}),
        }];
        let failure = events(configured.chat("office-chat").unwrap(), req)
            .await
            .unwrap_err();
        task.abort();
        assert_eq!(failure.kind, kind, "{finish}: {failure:?}");
        assert_eq!(failure.native, Detail::Present(terminal), "{finish}");
        assert_eq!(
            failure.partial.present().map(|partial| &partial.blocks),
            Some(&vec![json!({"id":"call-1","type":"function",
                "function":{"name":"echo","arguments":"{\"value\":"}})]),
            "{finish}"
        );
    }
}

/// contracts/failures.md, Native detail: a streamed completion the provider filters fails with
/// the chunk that named the finish reason, whole.
#[tokio::test]
async fn a_filtered_completion_stream_carries_its_terminal_chunk() {
    let terminal = json!({"choices":[{"index":0,"delta":{},"finish_reason":"content_filter",
        "content_filter_results":{"hate":{"filtered":true,"severity":"high"}}}]});
    let (url, _, task) = server(vec![sse(
        vec![
            json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"Partial"},"finish_reason":null}]}),
            terminal.clone(),
        ],
        true,
    )])
    .await;
    let config = configuration("openai-chat-completions", &url);
    let configured = config
        .validate(&protocols())
        .unwrap()
        .bind(&Secrets::new(), None, clock());
    let failure = events(configured.chat("office-chat").unwrap(), request(&config))
        .await
        .unwrap_err();
    task.abort();
    assert_eq!(failure.kind, ErrorKind::Refusal, "{failure:?}");
    assert_eq!(failure.native, Detail::Present(terminal));
}

/// contracts/failures.md, Identity: a durable turn that fails after its response arrives carries
/// both issued identifiers, whether the adapter refuses the response or Battersea's output
/// validation does.
#[tokio::test]
async fn a_durable_turn_failure_after_the_response_carries_the_issued_identifiers() {
    let responses = |output: Value| {
        sse(
            vec![
                json!({"type":"response.completed", "sequence_number":1, "response":{
                "id":"response-fixture", "created_at":1, "model":"fixture", "object":"response",
                "status":"completed", "output":output}}),
            ],
            false,
        )
    };
    let wire_reply = |protocol: &str, accepted: bool| match protocol {
        "anthropic-messages" => reply(json!({
            "id":"response-fixture", "type":"message", "role":"assistant",
            "content":[{"type":"text", "text":"not JSON"}],
            "stop_reason": if accepted { "end_turn" } else { "max_tokens" },
            "usage":{"input_tokens":1, "output_tokens":1}})),
        "google-generate-content" => reply(json!({
            "responseId":"response-fixture", "candidates":[{
                "content":{"role":"model", "parts":[{"text":"not JSON"}]},
                "finishReason": if accepted { "STOP" } else { "MAX_TOKENS" }}]})),
        "openai-responses" if accepted => responses(json!([{
            "type":"message", "id":"message-fixture", "status":"completed", "role":"assistant",
            "content":[{"type":"output_text", "text":"not JSON", "annotations":[]}]}])),
        "openai-responses" => responses(json!([])),
        "openai-chat-completions" => reply(json!({
            "id":"response-fixture", "choices":[{
                "message":{"role":"assistant", "content":"not JSON"},
                "finish_reason": if accepted { "stop" } else { "length" }}]})),
        _ => unreachable!(),
    };
    for protocol in [
        "anthropic-messages",
        "google-generate-content",
        "openai-responses",
        "openai-chat-completions",
    ] {
        for accepted in [true, false] {
            let name = format!("{protocol}, accepted by the adapter: {accepted}");
            let (url, _, task) = server(vec![wire_reply(protocol, accepted)]).await;
            let mut config = configuration(protocol, &url);
            if protocol == "openai-chat-completions" {
                let backend = config.backends.get_mut("office-chat").unwrap();
                backend.properties.as_mut().unwrap().stream = Some(false);
            }
            let configured =
                config
                    .validate(&protocols())
                    .unwrap()
                    .bind(&Secrets::new(), None, clock());
            let mut shared = request(&config).shared;
            shared.chat.response_format = Some(ResponseFormat::JsonSchema {
                name: "result".into(),
                schema: json!({"type":"object"}),
            });
            let failure = configured
                .chat("office-chat")
                .unwrap()
                .conversation_turn(
                    ConversationRequest {
                        shared,
                        tools: vec![],
                        max_turns: 2,
                    },
                    None,
                    vec![],
                )
                .await
                .err()
                .unwrap_or_else(|| panic!("{name}: the turn passed"));
            task.abort();
            let exchange = &failure.exchange;
            assert_eq!(
                exchange.request_id.as_deref(),
                Some(REQUEST_ID),
                "{name}: {failure:?}"
            );
            assert_eq!(
                exchange.response_id.as_deref(),
                Some("response-fixture"),
                "{name}: {failure:?}"
            );
            assert_eq!(
                failure.origin.operation.as_deref(),
                Some("conversation_turn"),
                "{name}"
            );
        }
    }
}

/// contracts/failures.md, Partial output: a durable Responses turn whose stream fails carries the
/// text the stream delivered before the failure.
#[tokio::test]
async fn a_failed_durable_stream_carries_the_text_it_delivered() {
    let reported = json!({"type":"error", "sequence_number":2, "code":"server_error",
        "message":"Overloaded", "param":null});
    let (url, _, task) = server(vec![sse(
        vec![
            json!({"type":"response.output_text.delta", "sequence_number":1,
                "item_id":"message-fixture", "output_index":0, "content_index":0,
                "delta":"Partial", "logprobs":[]}),
            reported.clone(),
        ],
        false,
    )])
    .await;
    let config = configuration("openai-responses", &url);
    let configured = config
        .validate(&protocols())
        .unwrap()
        .bind(&Secrets::new(), None, clock());
    let failure = configured
        .chat("office-chat")
        .unwrap()
        .conversation_turn(
            ConversationRequest {
                shared: request(&config).shared,
                tools: vec![],
                max_turns: 2,
            },
            None,
            vec![],
        )
        .await
        .err()
        .expect("the turn fails");
    task.abort();
    assert_eq!(failure.native, Detail::Present(reported), "{failure:?}");
    assert_eq!(
        failure
            .partial
            .present()
            .map(|partial| partial.text.as_str()),
        Some("Partial"),
        "{failure:?}"
    );
}

/// contracts/failures.md, Native detail: a durable turn the provider truncates or refuses fails
/// with the kind `incomplete` or `refusal` and the provider's response whole.
#[tokio::test]
async fn a_truncated_or_refused_durable_turn_fails_with_its_kind_and_the_response() {
    let responses = |kind: &str, response: Value| {
        (
            sse(
                vec![json!({"type":kind, "sequence_number":1, "response":response})],
                false,
            ),
            response,
        )
    };
    let body = |value: Value| (reply(value.clone()), value);
    let wire = |protocol: &str, refused: bool| match protocol {
        "anthropic-messages" => body(json!({
            "id":"response-fixture", "type":"message", "role":"assistant",
            "content":[{"type":"text", "text":"Partial"}],
            "stop_reason": if refused { "refusal" } else { "max_tokens" },
            "stop_details":{"category":"fixture"},
            "usage":{"input_tokens":1, "output_tokens":1}})),
        "google-generate-content" => body(json!({
            "responseId":"response-fixture", "candidates":[{
                "content":{"role":"model", "parts":[{"text":"Partial"}]},
                "finishReason": if refused { "SAFETY" } else { "MAX_TOKENS" },
                "safetyRatings":[{"category":"fixture"}]}]})),
        "openai-responses" if refused => responses(
            "response.completed",
            json!({"id":"response-fixture", "created_at":1, "model":"fixture",
                "object":"response", "status":"completed", "output":[{
                    "type":"message", "id":"message-fixture", "status":"completed",
                    "role":"assistant",
                    "content":[{"type":"refusal", "refusal":"Declined."}]}]}),
        ),
        "openai-responses" => responses(
            "response.incomplete",
            json!({"id":"response-fixture", "created_at":1, "model":"fixture",
                "object":"response", "status":"incomplete",
                "incomplete_details":{"reason":"max_output_tokens"}, "output":[]}),
        ),
        "openai-chat-completions" => body(json!({
            "id":"response-fixture", "system_fingerprint":"fixture", "choices":[{
                "message":{"role":"assistant", "content":"Partial"},
                "finish_reason": if refused { "content_filter" } else { "length" }}]})),
        _ => unreachable!(),
    };
    for protocol in [
        "anthropic-messages",
        "google-generate-content",
        "openai-responses",
        "openai-chat-completions",
    ] {
        for refused in [false, true] {
            let name = format!("{protocol}, refused: {refused}");
            let (reply, response) = wire(protocol, refused);
            let (url, _, task) = server(vec![reply]).await;
            let mut config = configuration(protocol, &url);
            if protocol == "openai-chat-completions" {
                let backend = config.backends.get_mut("office-chat").unwrap();
                backend.properties.as_mut().unwrap().stream = Some(false);
            }
            let configured =
                config
                    .validate(&protocols())
                    .unwrap()
                    .bind(&Secrets::new(), None, clock());
            let failure = configured
                .chat("office-chat")
                .unwrap()
                .conversation_turn(
                    ConversationRequest {
                        shared: request(&config).shared,
                        tools: vec![],
                        max_turns: 2,
                    },
                    None,
                    vec![],
                )
                .await
                .err()
                .unwrap_or_else(|| panic!("{name}: the turn passed"));
            task.abort();
            assert_eq!(
                failure.kind,
                if refused {
                    ErrorKind::Refusal
                } else {
                    ErrorKind::Incomplete
                },
                "{name}: {failure:?}"
            );
            assert_eq!(failure.native, Detail::Present(response), "{name}");
        }
    }
}

/// contracts/failures.md, Native detail and Partial output: a streamed completion that fails
/// carries the event Battersea was handling and the tool calls the stream had begun; a stream
/// that ends early carries the begun tool calls; a refusal has the kind `refusal`.
#[tokio::test]
async fn a_failed_completion_stream_carries_its_event_and_begun_tool_calls() {
    let begun = json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[
        {"index":0,"id":"call-1","type":"function",
            "function":{"name":"echo","arguments":"{\"value\":"}}]},"finish_reason":null}]});
    let held = vec![json!({"id":"call-1","type":"function",
        "function":{"name":"echo","arguments":"{\"value\":"}})];
    let unsupported =
        json!({"choices":[{"index":0,"delta":{"audio":{"id":"a"}},"finish_reason":null}]});
    let refusal =
        json!({"choices":[{"index":0,"delta":{"refusal":"Declined."},"finish_reason":null}]});
    for (name, last, kind, native) in [
        (
            "unsupported delta",
            Some(unsupported.clone()),
            ErrorKind::InvalidResponse,
            Detail::Present(unsupported),
        ),
        (
            "refusal",
            Some(refusal.clone()),
            ErrorKind::Refusal,
            Detail::Present(refusal),
        ),
        (
            "stream ends",
            None,
            ErrorKind::InvalidResponse,
            Detail::Absent,
        ),
    ] {
        let mut wire = vec![begun.clone()];
        wire.extend(last);
        let (url, _, task) = server(vec![sse(wire, false)]).await;
        let config = configuration("openai-chat-completions", &url);
        let configured =
            config
                .validate(&protocols())
                .unwrap()
                .bind(&Secrets::new(), None, clock());
        let mut req = request(&config);
        req.local_tools = vec![EngineLocalToolDefinition {
            name: "echo".into(),
            description: "Echo".into(),
            input_schema: json!({"type":"object"}),
        }];
        let failure = events(configured.chat("office-chat").unwrap(), req)
            .await
            .expect_err(name);
        task.abort();
        assert_eq!(failure.kind, kind, "{name}: {failure:?}");
        assert_eq!(failure.native, native, "{name}");
        assert_eq!(
            failure.partial.present().map(|partial| &partial.blocks),
            Some(&held),
            "{name}: {failure:?}"
        );
    }
}

/// contracts/failures.md, Identity: a background step that fails after its response arrives
/// carries both issued identifiers, on the start, poll and cancel commands.
#[tokio::test]
async fn a_background_step_failure_after_the_response_carries_the_issued_identifiers() {
    let response = |id: &str, status: &str, output: Value| {
        reply(
            json!({"id":id, "created_at":1, "model":"fixture", "object":"response",
            "background":true, "status":status, "output":output}),
        )
    };
    let (url, _, task) = server(vec![
        response("response-fixture", "failed", json!([])),
        response("response-fixture", "queued", json!([])),
        response(
            "response-fixture",
            "completed",
            json!([{"type":"message", "id":"message-fixture", "status":"completed",
                "role":"assistant",
                "content":[{"type":"output_text", "text":"not JSON", "annotations":[]}]}]),
        ),
        response("response-other", "cancelled", json!([])),
    ])
    .await;
    let mut config = configuration("openai-responses", &url);
    let backend = config.backends.get_mut("office-chat").unwrap();
    backend.properties.as_mut().unwrap().stream = Some(false);
    let options = backend.options.as_mut().unwrap();
    options.background = Some(true);
    options.background_mode = Some("poll".into());
    options.background_poll_interval_ms = Some(200);
    options.background_max_wait_ms = Some(3000);
    let polling = battersea_model::ManualClock::new(0);
    let configured = config.validate(&protocols()).unwrap().bind(
        &Secrets::new(),
        None,
        Arc::new(polling.clone()),
    );
    let adapter = configured.chat("office-chat").unwrap();
    let mut shared = request(&config).shared;
    shared.chat.response_format = Some(ResponseFormat::JsonSchema {
        name: "result".into(),
        schema: json!({"type":"object"}),
    });
    let request = ConversationRequest {
        shared,
        tools: vec![],
        max_turns: 2,
    };
    let step = |command| adapter.conversation_step(request.clone(), None, vec![], command);
    let identified = |name: &str, failure: Failure, response_id: &str| {
        let exchange = &failure.exchange;
        assert_eq!(
            exchange.request_id.as_deref(),
            Some(REQUEST_ID),
            "{name}: {failure:?}"
        );
        assert_eq!(
            exchange.response_id.as_deref(),
            Some(response_id),
            "{name}: {failure:?}"
        );
        assert_eq!(
            failure.origin.operation.as_deref(),
            Some("conversation_step"),
            "{name}"
        );
    };

    // The provider reports the started response as failed.
    let failure = step(ConversationCommand::Start).await.err().unwrap();
    assert_eq!(failure.message, "OpenAI background response failed.");
    identified("start", failure, "response-fixture");

    let ConversationStep::Pending { state } = step(ConversationCommand::Start).await.unwrap()
    else {
        panic!("the queued response is pending")
    };

    // The polled response completes with text that is not the requested JSON; the poll is sent
    // after one 200ms interval.
    let interval = std::time::Duration::from_millis(200);
    let (polled, remaining) = tokio::join!(
        step(ConversationCommand::Poll {
            state: state.clone()
        }),
        polling.advance_to_timer_within(interval)
    );
    assert_eq!(remaining, interval);
    let failure = polled.err().unwrap();
    assert_eq!(failure.message, "Malformed structured output.");
    identified("poll", failure, "response-fixture");

    // The cancellation answers for another response.
    let failure = step(ConversationCommand::Cancel { state })
        .await
        .err()
        .unwrap();
    assert_eq!(failure.message, "Background response identity changed.");
    identified("cancel", failure, "response-other");
    task.abort();
}

/// contracts/call-report.md, Chat: a durable turn that a background response completes is
/// timed from the step that created the response to the step that retrieved it complete.
#[tokio::test]
async fn a_background_turn_is_timed_from_its_creation_to_the_poll_that_completes_it() {
    let response = |status: &str, output: Value| {
        reply(
            json!({"id":"response-fixture", "created_at":1, "model":"fixture",
            "object":"response", "background":true, "status":status, "output":output}),
        )
    };
    let (url, _, task) = server(vec![
        response("queued", json!([])),
        response(
            "completed",
            json!([{"type":"message", "id":"message-fixture", "status":"completed",
                "role":"assistant",
                "content":[{"type":"output_text", "text":"done", "annotations":[]}]}]),
        ),
    ])
    .await;
    let mut config = configuration("openai-responses", &url);
    let backend = config.backends.get_mut("office-chat").unwrap();
    backend.properties.as_mut().unwrap().stream = Some(false);
    let options = backend.options.as_mut().unwrap();
    options.background = Some(true);
    options.background_mode = Some("poll".into());
    options.background_poll_interval_ms = Some(200);
    options.background_max_wait_ms = Some(3000);
    let clock = battersea_model::ManualClock::new(0);
    let configured =
        config
            .validate(&protocols())
            .unwrap()
            .bind(&Secrets::new(), None, Arc::new(clock.clone()));
    let adapter = configured.chat("office-chat").unwrap();
    let request = ConversationRequest {
        shared: request(&config).shared,
        tools: vec![],
        max_turns: 2,
    };
    let step = |command| adapter.conversation_step(request.clone(), None, vec![], command);

    let ConversationStep::Pending { state } = step(ConversationCommand::Start).await.unwrap()
    else {
        panic!("the queued response is pending")
    };
    // The application polls 59.8s after it created the response, and the poll waits one
    // 200ms interval before it retrieves the response complete.
    clock.advance(std::time::Duration::from_millis(59_800));
    let interval = std::time::Duration::from_millis(200);
    let (polled, remaining) = tokio::join!(
        step(ConversationCommand::Poll { state }),
        clock.advance_to_timer_within(interval)
    );
    assert_eq!(remaining, interval);
    let ConversationStep::Completed { turn } = polled.unwrap() else {
        panic!("the completed response is a turn")
    };
    let reports: Vec<_> = turn
        .events
        .iter()
        .filter_map(|event| match event {
            EngineTextStreamEvent::Report { report } => Some(report),
            _ => None,
        })
        .collect();
    let [report] = &reports[..] else {
        panic!("the turn holds one report: {:?}", turn.events);
    };
    assert_eq!(report.timing.started_at, "1970-01-01T00:00:00+00:00");
    assert_eq!(report.timing.finished_at, "1970-01-01T00:01:00+00:00");
    assert_eq!(report.timing.elapsed_ms, 60_000);
    // The adapter saw the response only by polling, so it claims no model processing time.
    assert_eq!(report.timing.model_processing_ms, None);
    assert_eq!(
        report.exchange.response_id.as_deref(),
        Some("response-fixture")
    );
    assert!(!turn
        .events
        .iter()
        .any(|event| matches!(event, EngineTextStreamEvent::RequestFinished { .. })));
    task.abort();
}

#[tokio::test]
async fn completions_retries_immutable_turns_and_executes_tools_once() {
    let first = json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"call-1","type":"function","function":{"name":"echo","arguments":"{\"value\":3}"}}]}}]});
    let (url, wire, task) = server(vec![
        (429, "application/json".into(), "{}".into()),
        reply(first),
        reply(completion("done")),
    ])
    .await;
    let mut config = configuration("openai-chat-completions", &url);
    let backend = config.backends.get_mut("office-chat").unwrap();
    backend.properties.as_mut().unwrap().stream = Some(false);
    let options = backend.options.as_mut().unwrap();
    options.max_retries = Some(1);
    options.retry_initial_delay_ms = Some(1);
    options.retry_max_delay_ms = Some(20);
    let backoff = battersea_model::ManualClock::new(0);
    let configured = config.validate(&protocols()).unwrap().bind(
        &Secrets::new(),
        None,
        Arc::new(backoff.clone()),
    );
    let count = Arc::new(AtomicUsize::new(0));
    let mut req = request(&config);
    req.local_tools = vec![EngineLocalToolDefinition {
        name: "echo".into(),
        description: "Echo".into(),
        input_schema: json!({"type":"object","properties":{"value":{"type":"integer"}},"required":["value"]}),
    }];
    req.local_tool_executor = Some(Arc::new(Echo(count.clone())));
    let window = std::time::Duration::from_millis(20);
    events_advancing(
        configured.chat("office-chat").unwrap(),
        req,
        &backoff,
        window,
    )
    .await
    .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let calls = wire.requests.lock().unwrap();
    assert_eq!(calls[0].2, calls[1].2);
    assert_eq!(calls[2].2["messages"][2]["tool_call_id"], "call-1");
    task.abort();
}

#[test]
fn invalid_declarations_fail_before_credentials_or_factories() {
    let protocols = protocols();
    let baseline = configuration("openai-responses", "http://127.0.0.1:1/prefix/v1/");
    type InvalidDeclaration = (ProviderCode, Box<dyn Fn(&mut ProviderConfiguration)>);
    let cases: Vec<InvalidDeclaration> = vec![
        (
            ProviderCode::UnknownAdapter,
            Box::new(|c| {
                c.providers
                    .get_mut("office")
                    .unwrap()
                    .chat
                    .as_mut()
                    .unwrap()
                    .adapter = "missing".into()
            }),
        ),
        (
            ProviderCode::InvalidEndpoint,
            Box::new(|c| {
                c.providers
                    .get_mut("office")
                    .unwrap()
                    .chat
                    .as_mut()
                    .unwrap()
                    .base_url = "https://key:secret@example.com/v1".into()
            }),
        ),
        (
            ProviderCode::UnsupportedCapability,
            Box::new(|c| {
                c.backends
                    .get_mut("office-chat")
                    .unwrap()
                    .capabilities
                    .supported_chat_parameters
                    .push("unknownParameter".into())
            }),
        ),
        (
            ProviderCode::InvalidOptions,
            Box::new(|c| {
                c.backends
                    .get_mut("office-chat")
                    .unwrap()
                    .options
                    .as_mut()
                    .unwrap()
                    .extra
                    .insert("unknownOption".into(), Value::Null);
            }),
        ),
        (
            ProviderCode::UnsupportedVersion,
            Box::new(|c| c.version = 999),
        ),
    ];
    for (code, change) in cases {
        let mut config = baseline.clone();
        change(&mut config);
        let error = config.validate(&protocols).err().unwrap();
        assert_eq!(error.code, code);
        assert!(!error.to_string().contains("secret"));
    }
    assert!(
        parse_provider_configuration("version: 1\nproviders:\n  same: {}\n  same: {}\n").is_err()
    );
    assert!(parse_provider_configuration("version: 1\nproviders:\n  ' ': {}\n").is_err());
}

#[test]
fn a_backend_states_no_address_or_credential_of_its_own() {
    let declared = include_str!("../providers.yaml");
    assert!(parse_provider_configuration(declared).is_ok());
    for stated in [
        "    endpoint: https://chat.example/v1/responses\n",
        "    auth: {type: bearer, apiKeyEnv: OFFICE_API_KEY}\n",
    ] {
        let with_field =
            declared.replacen("  office-chat:\n", &format!("  office-chat:\n{stated}"), 1);
        assert_ne!(with_field, declared, "the example declares office-chat");
        assert!(
            parse_provider_configuration(&with_field).is_err(),
            "{stated:?} on a backend is refused"
        );
    }
}

fn media_configuration(protocol: &str, url: &str) -> ProviderConfiguration {
    let protocols = protocols();
    let descriptor = protocols.adapter(protocol).unwrap().media.as_ref().unwrap();
    let mut config = configuration("mock", url);
    let mut binding = config.providers["office"].chat.clone().unwrap();
    binding.adapter = protocol.into();
    binding.auth = Authentication::Query {
        parameter: "token".into(),
        credential: CredentialReference::Host("media".into()),
    };
    if protocol == "runway-tasks" {
        binding
            .headers
            .insert("x-runway-version".into(), "2024-11-06".into());
    }
    config.providers.get_mut("office").unwrap().media = Some(binding);
    let options = match protocol {
        "openai-images" => {
            json!({"timeoutMs":3000,"defaultCount":1,"partialImages":0,"quality":"high","outputFormat":"png"})
        }
        "google-interactions" => {
            json!({"timeoutMs":3000,"defaultMimeType":"image/png","imageSize":"2K"})
        }
        "runway-tasks" => {
            json!({"timeoutMs":3000,"pollIntervalMs":1,"maxPollRetryCount":0,"maxPromptChars":1000,"defaultAspectRatio":"1024:1024"})
        }
        _ => {
            json!({"timeoutMs":3000,"pollIntervalMs":1,"maxPollRetryCount":0,"inputFields":{"prompt":"prompt"}})
        }
    };
    config.media_backends.insert("office-image".into(), serde_json::from_value(json!({
        "provider":"office","model":"owner/model","capability":"image-generation","options":options,
        "capabilities":{"supportedMediaParameters":descriptor.parameters,"aspectRatioOptions":[],"sizeOptions":[],"supportsPartialImageStreaming":false,"estimatedGenerationSeconds":1}
    })).unwrap());
    config
}

#[test]
fn media_output_byte_limit_is_validated_before_credentials_and_factories() {
    let builtins = protocols();
    let limit = battersea_model::adapter::payload::PROVIDER_PAYLOAD_BYTES as u64;
    for protocol in ["runway-tasks", "replicate-predictions"] {
        let constructions = Arc::new(AtomicUsize::new(0));
        let mut registry = ProtocolRegistry::default();
        for id in ["mock", protocol] {
            let mut descriptor = builtins.adapter(id).unwrap().as_ref().clone();
            if id == "mock" {
                let original = descriptor.chat.as_ref().unwrap().factory.clone();
                let count = constructions.clone();
                descriptor.chat.as_mut().unwrap().factory =
                    Arc::new(move |backend, logger, clock| {
                        count.fetch_add(1, Ordering::SeqCst);
                        original(backend, logger, clock)
                    });
            } else {
                let original = descriptor.media.as_ref().unwrap().factory.clone();
                let count = constructions.clone();
                descriptor.media.as_mut().unwrap().factory = Arc::new(move |backend, clock| {
                    count.fetch_add(1, Ordering::SeqCst);
                    original(backend, clock)
                });
            }
            registry.register(descriptor).unwrap();
        }
        let secrets = Secrets::new();
        let mut config = media_configuration(protocol, "https://media.example/v1/");
        for bytes in [0, limit + 1, u64::MAX] {
            config
                .media_backends
                .get_mut("office-image")
                .unwrap()
                .options
                .as_mut()
                .unwrap()
                .extra
                .insert("maxOutputBytes".into(), json!(bytes));
            let result = config
                .validate(&registry)
                .map(|valid| valid.bind(&secrets, None, clock()));
            let error = result.err().unwrap();
            assert_eq!(error.code, ProviderCode::InvalidOptions);
            assert!(error.path.starts_with("mediaBackends.office-image"));
            assert_eq!(secrets.calls.load(Ordering::SeqCst), 0);
            assert_eq!(constructions.load(Ordering::SeqCst), 0);
        }
        config
            .media_backends
            .get_mut("office-image")
            .unwrap()
            .options
            .as_mut()
            .unwrap()
            .extra
            .insert("maxOutputBytes".into(), json!(limit));
        config
            .validate(&registry)
            .unwrap()
            .bind(&secrets, None, clock());
        assert_eq!(secrets.calls.load(Ordering::SeqCst), 2);
        assert_eq!(constructions.load(Ordering::SeqCst), 2);
    }
}

fn image_request() -> MediaRenderRequest {
    MediaRenderRequest {
        kind: MediaKind::Image,
        prompt_text: "Test image".into(),
        negative_prompt: None,
        references: vec![],
        options: MediaGenerationHints::default(),
    }
}

#[test]
fn a_backend_whose_adapter_cannot_be_made_is_refused_and_the_others_are_bound() {
    let mut config = configuration("mock", "");
    let binding = config.providers["office"].chat.clone().unwrap();
    config.providers.get_mut("office").unwrap().media = Some(binding);
    // The mock image adapter draws with a font or answers with a URL, and this backend
    // gives it neither.
    config.media_backends.insert(
        "office-image".into(),
        serde_json::from_value(json!({
            "provider": "office", "model": "fixture", "capability": "image-generation",
            "options": {},
            "capabilities": {
                "supportedMediaParameters": [], "aspectRatioOptions": [], "sizeOptions": [],
                "supportsPartialImageStreaming": false, "estimatedGenerationSeconds": 1,
            },
        }))
        .unwrap(),
    );

    let configured = config
        .validate(&protocols())
        .unwrap()
        .bind(&Secrets::new(), None, clock());

    assert!(configured.media("office-image").is_none());
    let refusal = configured.media_refusal("office-image").unwrap();
    assert_eq!(refusal.code, ProviderCode::InvalidOptions);
    assert_eq!(refusal.path, "mediaBackends.office-image");
    assert_eq!(refusal.provider.as_deref(), Some("office"));
    assert!(refusal.cause.is_some());
    assert!(configured.chat("office-chat").is_some());
    assert!(configured.chat_refusal("office-chat").is_none());
}

#[test]
fn a_media_request_is_prepared_from_the_declaration_before_any_credential_resolves() {
    for protocol in [
        "openai-images",
        "google-interactions",
        "runway-tasks",
        "replicate-predictions",
    ] {
        let config = media_configuration(protocol, "https://media.example/v1/");
        let validated = config.validate(&protocols()).unwrap();

        let prepared = validated
            .prepare_media("office-image", image_request())
            .unwrap()
            .unwrap();
        assert_eq!(
            prepared.provider_prompt_text(),
            image_request().prompt_text,
            "{protocol}"
        );
        // The bound adapter prepares the same submission.
        let configured = validated.bind(&Secrets::new(), None, clock());
        let bound = configured
            .media("office-image")
            .unwrap()
            .prepare(image_request())
            .unwrap();
        assert_eq!(prepared.body(), bound.body(), "{protocol}");
        assert_eq!(prepared.path(), bound.path(), "{protocol}");

        let video = MediaRenderRequest {
            kind: MediaKind::Video,
            ..image_request()
        };
        assert!(
            validated
                .prepare_media("office-image", video)
                .unwrap()
                .is_err(),
            "{protocol}: an image backend refuses a video request"
        );
        assert!(validated
            .prepare_media("no-such-backend", image_request())
            .is_none());
    }
}

#[tokio::test]
async fn media_uses_its_own_binding_for_submission_polling_retrieval_and_cancellation() {
    for protocol in [
        "openai-images",
        "google-interactions",
        "runway-tasks",
        "replicate-predictions",
    ] {
        let (url, wire, task) = server(vec![]).await;
        let remote = matches!(protocol, "runway-tasks" | "replicate-predictions");
        let replies = match protocol {
            "openai-images" => vec![reply(json!({"created":1,"data":[{"b64_json":"aW1hZ2U="}]}))],
            "google-interactions" => vec![reply(
                json!({"id":"image-1","status":"completed","output_image":{"mime_type":"image/png","data":"aW1hZ2U="}}),
            )],
            "runway-tasks" => vec![
                reply(json!({"id":"job-1"})),
                reply(json!({"id":"job-1","status":"SUCCEEDED","output":[format!("{url}asset")]})),
                (200, "image/png".into(), "image".into()),
                reply(json!({"id":"job-2"})),
                (204, "application/json".into(), String::new()),
            ],
            _ => vec![
                reply(json!({"id":"job-1","status":"starting"})),
                reply(json!({"id":"job-1","status":"succeeded","output":[format!("{url}asset")]})),
                (200, "image/png".into(), "image".into()),
                reply(json!({"id":"job-2","status":"starting"})),
                reply(json!({"id":"job-2","status":"canceled"})),
            ],
        };
        *wire.replies.lock().unwrap() = replies.into();
        let config = media_configuration(protocol, &url);
        let credentials = Secrets::new();
        let configured = config
            .validate(&protocols())
            .unwrap()
            .bind(&credentials, None, clock());
        let adapter = configured.media("office-image").unwrap();
        assert_eq!(adapter.backend().provider, "office");
        let result = adapter
            .generate(image_request(), CancellationToken::new(), None, None)
            .await
            .unwrap();
        assert_eq!(result.assets.len(), 1);
        assert!(result.assets[0].url.starts_with("data:image/png;base64,"));
        if remote {
            let MediaSubmission::Pending(mut job) = adapter
                .submit(
                    adapter.prepare(image_request()).unwrap(),
                    CancellationToken::new(),
                    None,
                    None,
                )
                .await
                .unwrap()
            else {
                panic!("expected remote job")
            };
            assert_eq!(job.provider(), "office");
            assert_eq!(job.id(), "job-2");
            let rotated = config.validate(&protocols()).unwrap().bind(
                &FixedCredential {
                    value: "rotated",
                    scope: "account-2",
                },
                None,
                clock(),
            );
            assert_ne!(rotated.revision(), configured.revision());
            let stale = adapter.prepare(image_request()).unwrap();
            assert!(rotated
                .media("office-image")
                .unwrap()
                .submit(stale, CancellationToken::new(), None, None)
                .await
                .is_err());
            job.cancel().await.unwrap();
        }
        let calls = wire.requests.lock().unwrap();
        assert_eq!(calls.len(), if remote { 5 } else { 1 });
        for (path, headers, _) in calls.iter() {
            assert!(path.starts_with("/proxy/v1/"), "{path}");
            assert!(path.contains("token=secret-media"), "{path}");
            assert!(!headers.contains_key("authorization"));
        }
        assert_eq!(credentials.calls.load(Ordering::SeqCst), 2);
        task.abort();
    }
}

#[test]
fn authored_configuration_and_safe_export_match_the_schema() {
    let schema = compose_backend_schema(json!({"$ref":"#/$defs/providerConfiguration"})).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let config = parse_provider_configuration(include_str!("../providers.yaml")).unwrap();
    assert!(validator.is_valid(&serde_json::to_value(&config).unwrap()));
    let configured = config
        .validate(&protocols())
        .unwrap()
        .bind(&Secrets::new(), None, clock());
    assert!(validator.is_valid(&configured.snapshot()["configuration"]));
    let reloaded: ProviderConfiguration =
        serde_json::from_value(configured.snapshot()["configuration"].clone()).unwrap();
    let rebound = reloaded
        .validate(&protocols())
        .unwrap()
        .bind(&Secrets::new(), None, clock());
    assert_eq!(rebound.revision(), configured.revision());
}

#[tokio::test]
async fn application_adapter_registration_is_pinned_and_validated_before_construction() {
    let builtins = protocols();
    let mut custom = builtins.adapter("mock").unwrap().as_ref().clone();
    custom.id = "application-text".into();
    let constructions = Arc::new(AtomicUsize::new(0));
    let count = constructions.clone();
    let original = custom.chat.as_ref().unwrap().factory.clone();
    custom.chat.as_mut().unwrap().factory = Arc::new(move |backend, logger, clock| {
        count.fetch_add(1, Ordering::SeqCst);
        original(backend, logger, clock)
    });
    let mut protocols = ProtocolRegistry::default();
    protocols.register(custom.clone()).unwrap();
    assert_eq!(
        protocols.register(custom).unwrap_err().code,
        ProviderCode::DuplicateIdentity
    );
    let mut config = configuration("mock", "");
    let binding = config
        .providers
        .get_mut("office")
        .unwrap()
        .chat
        .as_mut()
        .unwrap();
    binding.adapter = "application-text".into();
    binding.auth = Authentication::None;
    // The reply is not paced: this test checks registration, not mock streaming delays.
    config
        .backends
        .get_mut("office-chat")
        .unwrap()
        .options
        .as_mut()
        .unwrap()
        .mock_stream_delay_multiplier = Some(0.0);
    let valid = config.validate(&protocols).unwrap();
    assert_eq!(constructions.load(Ordering::SeqCst), 0);
    drop(protocols);
    let secrets = Secrets::new();
    let configured = valid.bind(&secrets, None, clock());
    assert_eq!(constructions.load(Ordering::SeqCst), 1);
    assert_eq!(secrets.calls.load(Ordering::SeqCst), 0);
    let mut req = request(&config);
    req.mock_response = Some(Arc::new(|_| "custom reply".into()));
    assert!(events(configured.chat("office-chat").unwrap(), req)
        .await
        .unwrap()
        .iter()
        .any(|e| matches!(e,EngineTextStreamEvent::TextDelta { text } if text.contains("custom"))));
}

#[test]
fn application_adapter_required_headers_match_case_insensitively() {
    let builtins = protocols();
    let mut custom = builtins.adapter("mock").unwrap().as_ref().clone();
    custom.id = "application-text".into();
    custom.required_headers = vec!["X-Protocol-Version".into()];
    let constructions = Arc::new(AtomicUsize::new(0));
    let count = constructions.clone();
    let original = custom.chat.as_ref().unwrap().factory.clone();
    custom.chat.as_mut().unwrap().factory = Arc::new(move |backend, logger, clock| {
        count.fetch_add(1, Ordering::SeqCst);
        original(backend, logger, clock)
    });
    let mut registry = ProtocolRegistry::default();
    registry.register(custom).unwrap();
    let secrets = Secrets::new();
    let mut config = configuration("mock", "");
    config
        .providers
        .get_mut("office")
        .unwrap()
        .chat
        .as_mut()
        .unwrap()
        .adapter = "application-text".into();
    for header in [
        "x-protocol-version",
        "X-Protocol-Version",
        "X-PROTOCOL-VERSION",
    ] {
        config
            .providers
            .get_mut("office")
            .unwrap()
            .chat
            .as_mut()
            .unwrap()
            .headers = BTreeMap::from([(header.into(), "1".into())]);
        config
            .validate(&registry)
            .unwrap()
            .bind(&secrets, None, clock());
    }
    assert_eq!(secrets.calls.load(Ordering::SeqCst), 3);
    assert_eq!(constructions.load(Ordering::SeqCst), 3);
    config
        .providers
        .get_mut("office")
        .unwrap()
        .chat
        .as_mut()
        .unwrap()
        .headers
        .clear();
    let result = config
        .validate(&registry)
        .map(|valid| valid.bind(&secrets, None, clock()));
    assert_eq!(
        result.err().unwrap().code,
        ProviderCode::InvalidAuthentication
    );
    assert_eq!(secrets.calls.load(Ordering::SeqCst), 3);
    assert_eq!(constructions.load(Ordering::SeqCst), 3);
}

#[derive(Default)]
struct Logs(Mutex<Vec<Value>>);
#[async_trait]
impl EngineAdapterLogger for Logs {
    async fn on_request(&self, entry: EngineAdapterRequestLog) {
        self.0
            .lock()
            .unwrap()
            .push(serde_json::to_value(entry).unwrap());
    }
    async fn on_response(&self, entry: EngineAdapterResponseLog) {
        self.0
            .lock()
            .unwrap()
            .push(serde_json::to_value(entry).unwrap());
    }
    async fn on_error(&self, entry: EngineAdapterErrorLog) {
        self.0
            .lock()
            .unwrap()
            .push(serde_json::to_value(entry).unwrap());
    }
}
struct FixedCredential {
    value: &'static str,
    scope: &'static str,
}
impl CredentialResolver for FixedCredential {
    fn resolve(
        &self,
        _: &CredentialReference,
    ) -> Result<ResolvedCredential, ProviderConfigurationError> {
        Ok(ResolvedCredential {
            value: self.value.into(),
            scope_revision: self.scope.into(),
        })
    }
}

#[tokio::test]
async fn encoded_credentials_are_masked_in_returned_errors_and_request_and_error_logs() {
    for (credential, aliases) in [
        (
            "account~+ /token",
            vec![
                "account~+ /token",
                "account%7E%2B+%2Ftoken",
                "account~%2B%20%2Ftoken",
                "account~%2b%20%2ftoken",
                "%61ccount%7e%2B+%2ftoken",
            ],
        ),
        (
            r#"account\path/"token"#,
            vec![
                r#"account\path/"token"#,
                r#"account\\path\/\"token"#,
                r#"account\u005cpath\u002f\u0022token"#,
            ],
        ),
    ] {
        let replies = aliases
            .iter()
            .map(|alias| {
                (
                    401,
                    "application/json".into(),
                    json!({"error":{"message":format!("rejected {alias}"), *alias: "echoed"}})
                        .to_string(),
                )
            })
            .collect();
        let (url, wire, task) = server(replies).await;
        let config = configuration("openai-chat-completions", &url);
        let logs = Arc::new(Logs::default());
        let configured = config.validate(&protocols()).unwrap().bind(
            &FixedCredential {
                value: credential,
                scope: "account-1",
            },
            Some(logs.clone()),
            clock(),
        );
        for alias in &aliases {
            logs.0.lock().unwrap().clear();
            let mut req = request(&config);
            req.shared.messages = vec![Message::text(Role::User, format!("echo {alias}"))];
            let error = events(configured.chat("office-chat").unwrap(), req)
                .await
                .unwrap_err();
            // The provider's body is native detail, whole, with the credential masked.
            assert_eq!(
                error.native.present(),
                Some(&json!({"error":{"message":"rejected [REDACTED]","[REDACTED]":"echoed"}}))
            );
            assert_eq!(error.kind, ErrorKind::Authentication);
            assert_eq!(error.exchange.status, Some(401));
            let entries = logs.0.lock().unwrap();
            let logged_error = entries
                .iter()
                .find(|entry| entry["detail"]["message"].is_string())
                .unwrap();
            assert_eq!(
                logged_error["detail"],
                serde_json::to_value(&error).unwrap()
            );
            let logged_request = entries
                .iter()
                .find(|entry| entry["detail"]["body"].is_object())
                .unwrap();
            assert_eq!(
                logged_request["detail"]["body"]["messages"][0]["content"][0]["text"],
                "echo [REDACTED]"
            );
        }
        assert_eq!(wire.requests.lock().unwrap().len(), aliases.len());
        task.abort();
    }
}

#[tokio::test]
async fn runway_error_bodies_mask_uri_and_json_escaped_credentials() {
    let credential = r"account~+ /token\path";
    let aliases = [
        credential,
        "account%7E%2B+%2Ftoken%5Cpath",
        "account~%2B%20%2Ftoken%5Cpath",
        "account~%2b%20%2ftoken%5cpath",
    ];
    let replies = aliases
        .iter()
        .map(|alias| {
            (
                401,
                "application/json".into(),
                json!({"error":format!("rejected {alias}")})
                    .to_string()
                    .replace('/', r"\/"),
            )
        })
        .collect();
    let (url, wire, task) = server(replies).await;
    let config = media_configuration("runway-tasks", &url);
    let configured = config.validate(&protocols()).unwrap().bind(
        &FixedCredential {
            value: credential,
            scope: "account-1",
        },
        None,
        clock(),
    );
    for _ in aliases {
        let error = configured
            .media("office-image")
            .unwrap()
            .generate(image_request(), CancellationToken::new(), None, None)
            .await
            .err()
            .unwrap();
        assert_eq!(error.exchange.status, Some(401));
        assert_eq!(
            error.native.present(),
            Some(&json!({"error":"rejected [REDACTED]"}))
        );
    }
    assert_eq!(wire.requests.lock().unwrap().len(), aliases.len());
    task.abort();
}

#[tokio::test]
async fn credentials_are_redacted_and_rotation_requires_a_new_binding() {
    let (url, wire, task) = server(vec![
        (
            401,
            "application/json".into(),
            json!({"error":{"message":"rejected key A+b/ c or A%2Bb%2F+c"}}).to_string(),
        ),
        reply(completion("ok")),
    ])
    .await;
    let mut config = configuration("openai-chat-completions", &url);
    config
        .backends
        .get_mut("office-chat")
        .unwrap()
        .properties
        .as_mut()
        .unwrap()
        .stream = Some(false);
    let logs = Arc::new(Logs::default());
    let configured = config.validate(&protocols()).unwrap().bind(
        &FixedCredential {
            value: "A+b/ c",
            scope: "account-1",
        },
        Some(logs.clone()),
        clock(),
    );
    let error = events(configured.chat("office-chat").unwrap(), request(&config))
        .await
        .unwrap_err();
    assert_eq!(error.origin.provider.as_deref(), Some("office"));
    assert_eq!(error.kind, ErrorKind::Authentication);
    let diagnostics = format!(
        "{error:?} {:?} {:?}",
        configured.snapshot(),
        logs.0.lock().unwrap()
    );
    for secret in ["A+b/ c", "A%2Bb%2F+c"] {
        assert!(!diagnostics.contains(secret), "{diagnostics}");
    }
    assert!(logs
        .0
        .lock()
        .unwrap()
        .iter()
        .all(|entry| entry["context"]["provider"] == "office"));
    let rotated = config.validate(&protocols()).unwrap().bind(
        &FixedCredential {
            value: "new-token",
            scope: "account-2",
        },
        None,
        clock(),
    );
    assert_ne!(rotated.revision(), configured.revision());
    events(configured.chat("office-chat").unwrap(), request(&config))
        .await
        .unwrap();
    assert_eq!(
        wire.requests.lock().unwrap()[1].1["authorization"],
        "Bearer A+b/ c"
    );
    let refused = config.validate(&protocols()).unwrap().bind(
        &FixedCredential {
            value: "invalid\nheader",
            scope: "account-1",
        },
        None,
        clock(),
    );
    assert!(refused.chat("office-chat").is_none());
    assert_eq!(
        refused.chat_refusal("office-chat").unwrap().code,
        ProviderCode::InvalidAuthentication
    );
    task.abort();
}

#[tokio::test]
async fn incomplete_streams_and_server_failures_do_not_replay_generation() {
    for response in [
        (500, "application/json".into(), "{}".into()),
        sse(
            vec![
                json!({"choices":[{"index":0,"delta":{"content":"partial"},"finish_reason":null}]}),
            ],
            false,
        ),
    ] {
        let (url, wire, task) = server(vec![response]).await;
        let mut config = configuration("openai-chat-completions", &url);
        let options = config
            .backends
            .get_mut("office-chat")
            .unwrap()
            .options
            .as_mut()
            .unwrap();
        options.max_retries = Some(2);
        options.retry_initial_delay_ms = Some(1);
        options.retry_max_delay_ms = Some(10);
        let configured =
            config
                .validate(&protocols())
                .unwrap()
                .bind(&Secrets::new(), None, clock());
        let error = events(configured.chat("office-chat").unwrap(), request(&config))
            .await
            .unwrap_err();
        assert_ne!(error.exchange.dispatch, DispatchState::NotSent);
        assert_eq!(wire.requests.lock().unwrap().len(), 1);
        task.abort();
    }
}

#[tokio::test]
async fn background_cleanup_keeps_query_authentication_and_prefix() {
    let (url, wire, task) = server(vec![
        reply(json!({"id":"response-1","status":"queued"})),
        reply(json!({"id":"response-1","status":"in_progress"})),
        reply(json!({"id":"response-1","status":"cancelled"})),
    ])
    .await;
    let mut config = configuration("openai-responses", &url);
    config
        .providers
        .get_mut("office")
        .unwrap()
        .chat
        .as_mut()
        .unwrap()
        .auth = Authentication::Query {
        parameter: "token".into(),
        credential: CredentialReference::Host("office-key".into()),
    };
    let options = config
        .backends
        .get_mut("office-chat")
        .unwrap()
        .options
        .as_mut()
        .unwrap();
    options.background = Some(true);
    options.background_mode = Some("poll".into());
    options.background_poll_interval_ms = Some(200);
    options.background_max_wait_ms = Some(3000);
    let polling = battersea_model::ManualClock::new(0);
    let configured = config.validate(&protocols()).unwrap().bind(
        &Secrets::new(),
        None,
        Arc::new(polling.clone()),
    );
    let stream = configured
        .chat("office-chat")
        .unwrap()
        .stream_text(request(&config))
        .await
        .unwrap();
    // The queued response is retrieved after one 200ms poll interval.
    assert_eq!(
        polling
            .advance_to_timer_within(std::time::Duration::from_millis(200))
            .await,
        std::time::Duration::from_millis(200)
    );
    while wire.requests.lock().unwrap().len() < 2 {
        tokio::task::yield_now().await;
    }
    drop(stream);
    while wire.requests.lock().unwrap().len() < 3 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        wire.requests.lock().unwrap()[2].0,
        "/proxy/v1/responses/response-1/cancel?token=secret-office-key"
    );
    task.abort();
}

#[tokio::test]
async fn fragmented_completion_tools_are_validated_before_execution_and_retained_on_retry() {
    for argument in ["3", "\"wrong type\""] {
        let first = sse(
            vec![
                json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call-1","type":"function","function":{"name":"echo","arguments":"{\"value\":"}}]},"finish_reason":null}]}),
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":format!("{argument}}}")}}]},"finish_reason":"tool_calls"}]}),
            ],
            true,
        );
        let mut replies = vec![first];
        if argument == "3" {
            replies.extend([
                (429, "application/json".into(), "{}".into()),
                streamed_completion("done"),
            ]);
        }
        let (url, wire, task) = server(replies).await;
        let mut config = configuration("openai-chat-completions", &url);
        let options = config
            .backends
            .get_mut("office-chat")
            .unwrap()
            .options
            .as_mut()
            .unwrap();
        options.max_retries = Some(1);
        options.retry_initial_delay_ms = Some(1);
        options.retry_max_delay_ms = Some(20);
        let backoff = battersea_model::ManualClock::new(0);
        let configured = config.validate(&protocols()).unwrap().bind(
            &Secrets::new(),
            None,
            Arc::new(backoff.clone()),
        );
        let count = Arc::new(AtomicUsize::new(0));
        let mut req = request(&config);
        req.local_tools = vec![EngineLocalToolDefinition {
            name: "echo".into(),
            description: "Echo".into(),
            input_schema: json!({"type":"object","properties":{"value":{"type":"integer"}},"required":["value"]}),
        }];
        req.local_tool_executor = Some(Arc::new(Echo(count.clone())));
        let window = std::time::Duration::from_millis(20);
        let result = events_advancing(
            configured.chat("office-chat").unwrap(),
            req,
            &backoff,
            window,
        )
        .await;
        let calls = wire.requests.lock().unwrap();
        if argument == "3" {
            result.unwrap();
            assert_eq!(count.load(Ordering::SeqCst), 1);
            assert_eq!(calls.len(), 3);
            assert_eq!(calls[1].2, calls[2].2);
        } else {
            assert!(result.is_err());
            assert_eq!(count.load(Ordering::SeqCst), 0);
            assert_eq!(calls.len(), 1);
        }
        task.abort();
    }
}

#[tokio::test]
async fn configured_google_service_accepts_protocol_owned_storage_references() {
    let (url, wire, task) = server(vec![reply(json!({"totalTokens":8}))]).await;
    let config = configuration("google-generate-content", &url);
    let configured = config
        .validate(&protocols())
        .unwrap()
        .bind(&Secrets::new(), None, clock());
    let mut req = request(&config);
    req.shared.messages[0].content.push(ContentBlock::Image {
        url: "gs://application-bucket/input.png".into(),
        mime_type: "image/png".into(),
    });
    assert_eq!(
        configured
            .chat("office-chat")
            .unwrap()
            .count_tokens(req)
            .await
            .unwrap(),
        battersea_model::Usage::input(8)
    );
    assert!(wire.requests.lock().unwrap()[0]
        .2
        .to_string()
        .contains("gs://application-bucket/input.png"));
    task.abort();
}

#[test]
fn a_backend_states_an_erroring_context_overflow_without_advertising_the_parameter() {
    let mut config = configuration("openai-responses", "https://chat.example/v1/");
    let overflow = |config: &mut ProviderConfiguration, mode| {
        let backend = config.backends.get_mut("office-chat").unwrap();
        backend
            .capabilities
            .supported_chat_parameters
            .retain(|parameter| parameter != "contextOverflow");
        backend.properties.as_mut().unwrap().context_overflow = Some(mode);
    };

    overflow(&mut config, EngineContextOverflow::Error);
    assert!(config.validate(&protocols()).is_ok());

    overflow(&mut config, EngineContextOverflow::ProviderTruncate);
    let refusal = config.validate(&protocols()).err().unwrap();
    assert_eq!(refusal.code, ProviderCode::UnsupportedCapability);
    assert_eq!(refusal.path, "backends.office-chat.properties");
}

#[test]
fn a_refused_option_is_named_in_the_cause_and_its_value_is_left_out() {
    let value = "a-value-that-stays-out-of-diagnostics";
    let mut unknown = configuration("mock", "");
    unknown
        .backends
        .get_mut("office-chat")
        .unwrap()
        .options
        .as_mut()
        .unwrap()
        .extra
        .insert("unknownOption".into(), json!(value));
    let mut missing = configuration("openai-chat-completions", "https://chat.example/v1/");
    missing
        .backends
        .get_mut("office-chat")
        .unwrap()
        .options
        .as_mut()
        .unwrap()
        .timeout_ms = None;

    for (config, option) in [(unknown, "unknownOption"), (missing, "timeoutMs")] {
        let refusal = config.validate(&protocols()).err().unwrap();
        assert_eq!(refusal.code, ProviderCode::InvalidOptions);
        assert_eq!(refusal.path, "backends.office-chat.options");
        let cause = refusal.cause.expect("the refusal says which option");
        assert!(cause.contains(option), "{cause}");
        assert!(!cause.contains(value), "{cause}");
    }
}

#[tokio::test]
async fn a_requests_adapter_logs_to_its_own_logger_and_the_bound_adapter_to_binds() {
    let (url, _wire, task) = server(vec![reply(completion("ok")), reply(completion("ok"))]).await;
    let mut config = configuration("openai-chat-completions", &url);
    config
        .backends
        .get_mut("office-chat")
        .unwrap()
        .properties
        .as_mut()
        .unwrap()
        .stream = Some(false);
    let bound_logs = Arc::new(Logs::default());
    let request_logs = Arc::new(Logs::default());
    let configured = config.validate(&protocols()).unwrap().bind(
        &Secrets::new(),
        Some(bound_logs.clone()),
        clock(),
    );

    let for_request = configured
        .chat_for_request("office-chat", Some(request_logs.clone()), None)
        .unwrap()
        .unwrap();
    events(&for_request, request(&config)).await.unwrap();
    assert!(!request_logs.0.lock().unwrap().is_empty());
    assert!(bound_logs.0.lock().unwrap().is_empty());

    events(configured.chat("office-chat").unwrap(), request(&config))
        .await
        .unwrap();
    assert!(!bound_logs.0.lock().unwrap().is_empty());
    task.abort();
}

#[tokio::test]
async fn a_requests_adapter_takes_its_own_options_once_they_pass_the_adapters_schema() {
    let mut config = configuration("mock", "");
    let authored = config
        .backends
        .get_mut("office-chat")
        .unwrap()
        .options
        .as_mut()
        .unwrap();
    authored.mock_stream_delay_multiplier = Some(0.0);
    let authored = authored.clone();
    let configured = config
        .validate(&protocols())
        .unwrap()
        .bind(&Secrets::new(), None, clock());

    let scripted = EngineBackendOptions {
        mock_failure: Some(MockFailureSpec {
            classification: "server".into(),
            message: "scripted".into(),
            after_chunks: None,
        }),
        ..authored.clone()
    };
    let for_request = configured
        .chat_for_request("office-chat", None, Some(scripted))
        .unwrap()
        .unwrap();
    assert!(events(&for_request, request(&config)).await.is_err());
    // The bound adapter keeps the backend's own options.
    events(configured.chat("office-chat").unwrap(), request(&config))
        .await
        .unwrap();

    // Retries with no delays do not pass the options check.
    let unchecked = EngineBackendOptions {
        max_retries: Some(1),
        ..authored
    };
    let refusal = configured
        .chat_for_request("office-chat", None, Some(unchecked))
        .unwrap()
        .err()
        .unwrap();
    assert_eq!(refusal.code, ProviderCode::InvalidOptions);
    assert_eq!(refusal.provider.as_deref(), Some("office"));

    assert!(configured
        .chat_for_request("no-such-backend", None, None)
        .is_none());
}

/// Resolves every credential but the one `missing` names.
struct AllBut {
    missing: &'static str,
    calls: AtomicUsize,
}
impl CredentialResolver for AllBut {
    fn resolve(
        &self,
        reference: &CredentialReference,
    ) -> Result<ResolvedCredential, ProviderConfigurationError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (CredentialReference::Host(name) | CredentialReference::Env(name)) = reference;
        if name == self.missing {
            return Err(ProviderConfigurationError::new(
                ProviderCode::MissingCredential,
                "auth.credential",
            ));
        }
        Ok(ResolvedCredential {
            value: format!("secret-{name}").into(),
            scope_revision: format!("account-{name}-1"),
        })
    }
}

#[test]
fn binding_serves_each_service_whose_credential_resolves_and_names_each_it_refuses() {
    let mut config = configuration("openai-chat-completions", "https://service.example/v1/");
    // A second service, with two backends, whose credential does not resolve.
    let mut branch = config.providers["office"].clone();
    branch.chat.as_mut().unwrap().auth = Authentication::Bearer {
        credential: CredentialReference::Host("branch-key".into()),
    };
    config.providers.insert("branch".into(), branch);
    for id in ["branch-chat", "branch-notes"] {
        let mut backend = config.backends["office-chat"].clone();
        backend.provider = "branch".into();
        config.backends.insert(id.into(), backend);
    }
    let credentials = AllBut {
        missing: "branch-key",
        calls: AtomicUsize::new(0),
    };

    let bound = config
        .validate(&protocols())
        .unwrap()
        .bind(&credentials, None, clock());

    assert!(bound.chat("office-chat").is_some());
    assert!(bound.chat_refusal("office-chat").is_none());
    for id in ["branch-chat", "branch-notes"] {
        assert!(bound.chat(id).is_none(), "{id}");
        let refusal = bound.chat_refusal(id).unwrap();
        assert_eq!(refusal.code, ProviderCode::MissingCredential, "{id}");
        assert_eq!(refusal.provider.as_deref(), Some("branch"), "{id}");
    }
    // Each service's credential is resolved once, whether or not it resolves.
    assert_eq!(
        credentials.calls.load(Ordering::SeqCst),
        config.providers.len()
    );
}

#[test]
fn a_missing_credential_refuses_its_backend_and_unsupported_modes_fail_validation() {
    let mut config = configuration("openai-chat-completions", "https://service.example/v1/");
    let binding = config
        .providers
        .get_mut("office")
        .unwrap()
        .chat
        .as_mut()
        .unwrap();
    binding.auth = Authentication::Bearer {
        credential: CredentialReference::Env("BATTERSEA_ISSUE_5_MISSING_CREDENTIAL_7F1A".into()),
    };
    let bound = config.validate(&protocols()).unwrap().bind(
        &EnvironmentCredentials {
            scope_revision: "account-1".into(),
        },
        None,
        clock(),
    );
    assert!(bound.chat("office-chat").is_none());
    let error = bound.chat_refusal("office-chat").unwrap();
    assert_eq!(error.code, ProviderCode::MissingCredential);
    assert_eq!(error.provider.as_deref(), Some("office"));
    config
        .backends
        .get_mut("office-chat")
        .unwrap()
        .properties
        .as_mut()
        .unwrap()
        .top_k = Some(3);
    let error = config.validate(&protocols()).err().unwrap();
    assert_eq!(error.code, ProviderCode::UnsupportedCapability);
    assert!(error.cause.is_some_and(|cause| !cause.is_empty()));
    config
        .backends
        .get_mut("office-chat")
        .unwrap()
        .properties
        .as_mut()
        .unwrap()
        .top_k = None;
    config
        .backends
        .get_mut("office-chat")
        .unwrap()
        .properties
        .as_mut()
        .unwrap()
        .context_overflow = Some(EngineContextOverflow::ProviderTruncate);
    assert_eq!(
        config.validate(&protocols()).err().unwrap().code,
        ProviderCode::UnsupportedCapability
    );
}

#[test]
fn yaml_credentials_use_the_documented_mapping_form() {
    for (kind, expected) in [
        ("env", CredentialReference::Env("account-key".into())),
        ("host", CredentialReference::Host("account-key".into())),
    ] {
        let source=format!("version: 1\nproviders:\n  service:\n    chat:\n      adapter: mock\n      baseUrl: ''\n      auth:\n        type: bearer\n        credential: {{{kind}: account-key}}\n");
        let config = parse_provider_configuration(&source).unwrap();
        assert_eq!(
            config.providers["service"]
                .chat
                .as_ref()
                .unwrap()
                .auth
                .credential(),
            Some(&expected)
        );
    }
}

/// A clock no test advances unless it exercises a deadline, backoff or poll interval.
fn clock() -> Arc<dyn battersea_model::Clock> {
    Arc::new(battersea_model::ManualClock::new(0))
}
