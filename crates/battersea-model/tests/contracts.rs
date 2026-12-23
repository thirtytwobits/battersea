use async_trait::async_trait;
use battersea_model::{engine::*, media::*, *};
use futures_util::{stream, StreamExt};
use serde_json::json;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

fn backend() -> EngineBackendConfig {
    serde_json::from_value(json!({
        "id":"contract", "provider":"external", "label":"Contract", "enabled":true,
        "endpoint":"", "model":"configured", "chat":EngineChatParameters::neutral(),
        "capabilities":EngineBackendCapabilities::mock(), "context_window_tokens":8192,
        "options":{"timeoutMs":20}, "auth":{"auth_type":"none","api_key_env":"","header":null,"version_header":null,"version":null,"has_api_key":false}
    })).unwrap()
}
fn request(backend: &EngineBackendConfig) -> EngineTextStreamRequest {
    EngineTextStreamRequest {
        shared: EngineAdapterRequest {
            operation: EngineOperation::FlowTextStream,
            messages: vec![Message::text(Role::User, "input".into())],
            chat: backend.chat.clone(),
            debug_rules: None,
        },
        mock_response: None,
        local_tools: vec![],
        local_tool_executor: None,
        max_tool_rounds: 2,
    }
}
struct Transport(Arc<AtomicUsize>);
#[async_trait]
impl EngineAdapter for Transport {
    fn describe_debug_context(&self) -> EngineAdapterDebugContext {
        EngineAdapterDebugContext {
            provider: "external".into(),
            backend: "contract".into(),
            model: "configured".into(),
            sdk: "fixture".into(),
            base_url: None,
            timeout_ms: Some(20),
            max_retries: Some(0),
        }
    }
    async fn count_tokens(
        &self,
        _: EngineTextStreamRequest,
    ) -> Result<battersea_model::Usage, Failure> {
        self.0.fetch_add(1, Ordering::SeqCst);
        std::future::pending().await
    }
    async fn stream_text(&self, _: EngineTextStreamRequest) -> Result<EngineTextStream, Failure> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Box::pin(stream::pending()))
    }
}
/// A clock no test advances unless it exercises a deadline.
fn clock() -> Arc<dyn Clock> {
    Arc::new(ManualClock::new(0))
}
fn registry(calls: Arc<AtomicUsize>) -> ProviderRegistry {
    let mut registry = ProviderRegistry::default();
    registry
        .register_chat(
            "external",
            ChatProvider {
                content: crate::ContentCapabilities::text(),
                background_modes: vec![],
                parameters: backend().capabilities.supported_chat_parameters,
                factory: Arc::new(move |_, _, _| Ok(Arc::new(Transport(calls.clone())))),
            },
        )
        .unwrap();
    registry
}
#[tokio::test]
async fn open_provider_admission_rejects_modalities_and_modes_before_transport() {
    let calls = Arc::new(AtomicUsize::new(0));
    let registry = registry(calls.clone());
    let backend = backend();
    let adapter = registry
        .create_chat(backend.clone(), None, clock())
        .unwrap();
    let mut invalid = request(&backend);
    invalid.shared.messages[0].content = vec![ContentBlock::Image {
        url: "fixture".into(),
        mime_type: "image/png".into(),
    }];
    assert!(matches!(
        adapter
            .stream_text(invalid.clone())
            .await
            .err()
            .unwrap()
            .kind,
        ErrorKind::InvalidRequest
    ));
    assert!(matches!(
        adapter.count_tokens(invalid).await.unwrap_err().kind,
        ErrorKind::InvalidRequest
    ));
    let mut invalid = request(&backend);
    invalid.shared.chat.stream = false;
    assert!(matches!(
        adapter.stream_text(invalid).await.err().unwrap().kind,
        ErrorKind::InvalidRequest
    ));
    let mut invalid = request(&backend);
    invalid.local_tools.push(EngineLocalToolDefinition {
        name: "fixture".into(),
        description: "Fixture".into(),
        input_schema: json!({"type":"not-a-schema-type"}),
    });
    assert!(adapter.count_tokens(invalid).await.is_err());
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "admission must precede transport"
    );
}
#[test]
fn registry_rejects_unknown_or_inconsistent_backend_before_factory() {
    let calls = Arc::new(AtomicUsize::new(0));
    let registry = registry(calls);
    let valid = backend();
    for mutate in [
        |b: &mut EngineBackendConfig| b.provider = "unregistered".into(),
        |b: &mut EngineBackendConfig| b.model.clear(),
        |b: &mut EngineBackendConfig| b.id.clear(),
        |b: &mut EngineBackendConfig| b.enabled = false,
        |b: &mut EngineBackendConfig| b.options.timeout_ms = Some(0),
        |b: &mut EngineBackendConfig| {
            b.options.background = Some(true);
            b.options.background_mode = Some("poll".into());
        },
        |b: &mut EngineBackendConfig| {
            b.capabilities
                .supported_chat_parameters
                .push("unimplemented".into())
        },
    ] {
        let mut invalid = valid.clone();
        mutate(&mut invalid);
        assert!(matches!(
            registry
                .create_chat(invalid, None, clock())
                .err()
                .unwrap()
                .kind,
            ErrorKind::InvalidRequest
        ));
    }
}
/// Replays its events, then ends the stream or, when `stall` is set, leaves it open.
struct Scripted {
    events: Vec<Result<EngineTextStreamEvent, Failure>>,
    stall: bool,
}
#[async_trait]
impl EngineAdapter for Scripted {
    fn describe_debug_context(&self) -> EngineAdapterDebugContext {
        Transport(Default::default()).describe_debug_context()
    }
    async fn count_tokens(
        &self,
        _: EngineTextStreamRequest,
    ) -> Result<battersea_model::Usage, Failure> {
        Ok(battersea_model::Usage::default())
    }
    fn validate_conversation(
        &self,
        _: &ConversationRequest,
        _: Option<&serde_json::Value>,
    ) -> Result<ConversationBinding, Failure> {
        Ok(serde_json::from_value(json!({
            "origin": {"provider": "external", "adapter": "fixture", "bindingRevision": "fixture"},
            "configuration_revision": "fixture",
            "timeout_ms": 20,
        }))
        .unwrap())
    }
    /// A completed turn holding the scripted events; a scripted failure fails the turn.
    async fn conversation_turn(
        &self,
        _: ConversationRequest,
        _: Option<serde_json::Value>,
        _: Vec<ConversationToolResult>,
    ) -> Result<ConversationTurn, Failure> {
        Ok(ConversationTurn {
            state: serde_json::Value::Null,
            calls: vec![],
            events: self.events.iter().cloned().collect::<Result<_, _>>()?,
        })
    }
    async fn stream_text(&self, _: EngineTextStreamRequest) -> Result<EngineTextStream, Failure> {
        let events = stream::iter(self.events.clone());
        Ok(if self.stall {
            Box::pin(events.chain(stream::pending()))
        } else {
            Box::pin(events)
        })
    }
    /// The scripted stream, holding one content block open.
    async fn open_text_stream(
        &self,
        request: EngineTextStreamRequest,
    ) -> Result<OpenedTextStream, Failure> {
        Ok(OpenedTextStream {
            stream: self.stream_text(request).await?,
            unfinished: Some(Arc::new(|| vec![unfinished_block()])),
        })
    }
}
/// The content block a [`Scripted`] stream holds open.
fn unfinished_block() -> serde_json::Value {
    json!({"type": "tool_use", "partial_json": "{\"key\":"})
}
/// contracts/failures.md, Identity: a failure carries the identifiers of its own exchange.
#[tokio::test]
async fn a_later_turns_failure_does_not_carry_an_earlier_turns_identifiers() {
    let opened = |request: &str, response: Option<&str>| {
        Ok(EngineTextStreamEvent::ResponseOpened {
            request_id: Some(request.into()),
            response_id: response.map(Into::into),
            attempts: None,
            status: None,
        })
    };
    let rejected = || Err(Failure::new("external", "Rejected.", ErrorKind::Server));
    let first = vec![
        Ok(EngineTextStreamEvent::MessageStart { turn_index: 0 }),
        opened("request-1", Some("response-1")),
    ];
    for (second, request_id) in [
        (vec![rejected()], None),
        (
            vec![opened("request-2", None), rejected()],
            Some("request-2"),
        ),
    ] {
        let mut script = first.clone();
        script.push(Ok(EngineTextStreamEvent::MessageStart { turn_index: 1 }));
        script.extend(second);
        let mut registry = ProviderRegistry::default();
        registry
            .register_chat(
                "external",
                ChatProvider {
                    content: crate::ContentCapabilities::text(),
                    background_modes: vec![],
                    parameters: backend().capabilities.supported_chat_parameters,
                    factory: Arc::new(move |_, _, _| {
                        Ok(Arc::new(Scripted {
                            events: script.clone(),
                            stall: false,
                        }))
                    }),
                },
            )
            .unwrap();
        let events: Vec<_> = registry
            .create_chat(backend(), None, clock())
            .unwrap()
            .stream_text(request(&backend()))
            .await
            .unwrap()
            .collect()
            .await;
        let failure = events.last().unwrap().as_ref().unwrap_err();
        assert_eq!(failure.exchange.request_id.as_deref(), request_id);
        assert_eq!(failure.exchange.response_id, None);
    }
}
#[derive(Default)]
struct Reported(std::sync::Mutex<Vec<Failure>>);
#[async_trait]
impl EngineAdapterLogger for Reported {
    async fn on_error(&self, entry: EngineAdapterErrorLog) {
        self.0.lock().unwrap().push(entry.detail);
    }
}
/// contracts/failures.md, Identity and Partial output: however a text stream fails after its
/// response headers, the failure carries the origin, the issued identifiers, the structured
/// text Battersea held and the content blocks the adapter held open, and the observer receives
/// that failure once.
#[tokio::test]
async fn every_stream_failure_carries_origin_identifiers_and_held_text() {
    enum Ends {
        Script,
        Deadline,
        Idle,
    }
    struct Case {
        name: &'static str,
        format: Option<ResponseFormat>,
        modalities: Option<Vec<Modality>>,
        /// Text the stream delivers before `tail`; Battersea holds it under a format.
        text: &'static str,
        tail: Vec<Result<EngineTextStreamEvent, Failure>>,
        ends: Ends,
        kind: ErrorKind,
    }
    let schema = || {
        Some(ResponseFormat::JsonSchema {
            name: "result".into(),
            schema: json!({"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"]}),
        })
    };
    let stop = |class| {
        Ok(EngineTextStreamEvent::MessageStop {
            class,
            native: json!({"stop_reason": "fixture"}),
        })
    };
    let case = |name, text, tail, kind| Case {
        name,
        format: schema(),
        modalities: None,
        text,
        tail,
        ends: Ends::Script,
        kind,
    };
    let cases = vec![
        case(
            "provider error",
            "{\"ok\":",
            vec![Err(Failure::new(
                "external",
                "Rejected.",
                ErrorKind::Server,
            ))],
            ErrorKind::Server,
        ),
        // The adapter's failure already carries its unfinished block; the held text joins it.
        case(
            "provider error with blocks",
            "{\"ok\":",
            vec![Err(Failure::new(
                "external",
                "Rejected.",
                ErrorKind::Server,
            )
            .with_partial(PartialOutput {
                text: String::new(),
                blocks: vec![unfinished_block()],
            }))],
            ErrorKind::Server,
        ),
        case(
            "stream ends",
            "{\"ok\":",
            vec![],
            ErrorKind::InvalidResponse,
        ),
        case(
            "refusal",
            "{\"ok\":",
            vec![stop(StopClass::Refusal)],
            ErrorKind::Refusal,
        ),
        case(
            "truncation",
            "{\"ok\":",
            vec![stop(StopClass::Length)],
            ErrorKind::Incomplete,
        ),
        case(
            "unrecognised stop",
            "{\"ok\":true}",
            vec![stop(StopClass::Other)],
            ErrorKind::Incomplete,
        ),
        case(
            "malformed JSON",
            "{\"ok\":",
            vec![stop(StopClass::Complete)],
            ErrorKind::InvalidResponse,
        ),
        case(
            "schema violation",
            "{\"ok\":3}",
            vec![stop(StopClass::Complete)],
            ErrorKind::InvalidResponse,
        ),
        Case {
            format: Some(ResponseFormat::JsonObject),
            ..case(
                "not an object",
                "[1]",
                vec![stop(StopClass::Complete)],
                ErrorKind::InvalidResponse,
            )
        },
        case(
            "byte limit",
            "{\"ok\":",
            vec![Ok(EngineTextStreamEvent::TextDelta {
                text: " ".repeat(battersea_model::adapter::payload::PROVIDER_PAYLOAD_BYTES),
            })],
            ErrorKind::InvalidResponse,
        ),
        case(
            "unrequested modality",
            "{\"ok\":",
            vec![Ok(EngineTextStreamEvent::ContentBlock {
                block: ContentBlock::Image {
                    url: "data:image/png;base64,AA==".into(),
                    mime_type: "image/png".into(),
                },
            })],
            ErrorKind::InvalidResponse,
        ),
        Case {
            format: None,
            modalities: Some(vec![Modality::Image]),
            ..case(
                "unrequested text",
                "text",
                vec![],
                ErrorKind::InvalidResponse,
            )
        },
        Case {
            ends: Ends::Deadline,
            ..case("request deadline", "{\"ok\":", vec![], ErrorKind::Timeout)
        },
        Case {
            ends: Ends::Idle,
            ..case("idle watchdog", "{\"ok\":", vec![], ErrorKind::Timeout)
        },
    ];
    for case in cases {
        let name = case.name;
        let mut backend = backend();
        let capabilities = &mut backend.capabilities;
        capabilities.content.structured_output = vec![
            StructuredOutputMode::JsonObject,
            StructuredOutputMode::JsonSchema,
        ];
        capabilities.content.output_modalities = vec![Modality::Text, Modality::Image];
        for parameter in ["responseFormat", "outputModalities"] {
            if !capabilities
                .supported_chat_parameters
                .iter()
                .any(|held| held == parameter)
            {
                capabilities
                    .supported_chat_parameters
                    .push(parameter.into());
            }
        }
        if matches!(case.ends, Ends::Idle) {
            backend.options.stream_idle_timeout_ms = Some(10);
        }
        let mut events = vec![
            Ok(EngineTextStreamEvent::MessageStart { turn_index: 0 }),
            Ok(EngineTextStreamEvent::ResponseOpened {
                request_id: Some("request-1".into()),
                response_id: Some("response-1".into()),
                attempts: None,
                status: None,
            }),
            Ok(EngineTextStreamEvent::TextDelta {
                text: case.text.into(),
            }),
        ];
        events.extend(case.tail);
        let stall = !matches!(case.ends, Ends::Script);
        let mut registry = ProviderRegistry::default();
        registry
            .register_chat(
                "external",
                ChatProvider {
                    content: backend.capabilities.content.clone(),
                    background_modes: vec![],
                    parameters: backend.capabilities.supported_chat_parameters.clone(),
                    factory: Arc::new(move |_, _, _| {
                        Ok(Arc::new(Scripted {
                            events: events.clone(),
                            stall,
                        }))
                    }),
                },
            )
            .unwrap();
        let reported = Arc::new(Reported::default());
        let clock = ManualClock::new(0);
        let mut request = request(&backend);
        request.shared.chat.response_format = case.format.clone();
        request.shared.chat.output_modalities = case.modalities;
        let stream = registry
            .create_chat(backend, Some(reported.clone()), Arc::new(clock.clone()))
            .unwrap()
            .stream_text(request)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        let window = Duration::from_millis(match case.ends {
            Ends::Idle => 10,
            _ => 20,
        });
        let events: Vec<_> = if stall {
            let (events, remaining) =
                tokio::join!(stream.collect(), clock.advance_to_timer_within(window));
            assert_eq!(remaining, window, "{name}");
            events
        } else {
            stream.collect().await
        };
        let failure = events.last().unwrap().as_ref().expect_err(name).clone();
        assert_eq!(failure.kind, case.kind, "{name}");
        assert_eq!(
            failure.origin,
            Origin {
                operation: Some("stream_text".into()),
                provider: Some("external".into()),
                backend: Some("contract".into()),
                model: Some("configured".into()),
            },
            "{name}"
        );
        assert_eq!(
            failure.exchange.request_id.as_deref(),
            Some("request-1"),
            "{name}"
        );
        assert_eq!(
            failure.exchange.response_id.as_deref(),
            Some("response-1"),
            "{name}"
        );
        assert_eq!(
            failure.partial,
            Detail::Present(PartialOutput {
                text: if case.format.is_some() {
                    case.text.into()
                } else {
                    String::new()
                },
                blocks: vec![unfinished_block()],
            }),
            "{name}"
        );
        assert_eq!(*reported.0.lock().unwrap(), vec![failure], "{name}");
    }
}
/// contracts/failures.md, Identity and Partial output: a completed conversation turn that fails
/// Battersea's validation carries the origin, the identifiers the adapter announced and the
/// structured text of the turn, on the turn and the step interface alike. The announcement
/// leaves a turn that passes.
#[tokio::test]
async fn a_completed_turns_failure_carries_origin_identifiers_and_held_text() {
    let mut backend = backend();
    backend.capabilities.content.structured_output = vec![StructuredOutputMode::JsonSchema];
    if !backend
        .capabilities
        .supported_chat_parameters
        .iter()
        .any(|held| held == "responseFormat")
    {
        backend
            .capabilities
            .supported_chat_parameters
            .push("responseFormat".into());
    }
    let turn = |text: &str, class| {
        vec![
            Ok(EngineTextStreamEvent::ResponseOpened {
                request_id: Some("request-1".into()),
                response_id: Some("response-1".into()),
                attempts: None,
                status: None,
            }),
            Ok(EngineTextStreamEvent::MessageStart { turn_index: 0 }),
            Ok(EngineTextStreamEvent::TextDelta { text: text.into() }),
            Ok(EngineTextStreamEvent::MessageStop {
                class,
                native: json!({"stop_reason": "fixture"}),
            }),
        ]
    };
    let adapter = |events: Vec<Result<EngineTextStreamEvent, Failure>>, reported| {
        let mut registry = ProviderRegistry::default();
        registry
            .register_chat(
                "external",
                ChatProvider {
                    content: backend.capabilities.content.clone(),
                    background_modes: vec![],
                    parameters: backend.capabilities.supported_chat_parameters.clone(),
                    factory: Arc::new(move |_, _, _| {
                        Ok(Arc::new(Scripted {
                            events: events.clone(),
                            stall: false,
                        }))
                    }),
                },
            )
            .unwrap();
        registry
            .create_chat(backend.clone(), reported, clock())
            .unwrap()
    };
    let mut shared = request(&backend).shared;
    shared.chat.response_format = Some(ResponseFormat::JsonSchema {
        name: "result".into(),
        schema: json!({"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"]}),
    });
    let request = ConversationRequest {
        shared,
        tools: vec![],
        max_turns: 2,
    };
    for (name, text, class, kind) in [
        (
            "schema violation",
            "{\"ok\":3}",
            StopClass::Complete,
            ErrorKind::InvalidResponse,
        ),
        (
            "malformed JSON",
            "{\"ok\":",
            StopClass::Complete,
            ErrorKind::InvalidResponse,
        ),
        (
            "refusal",
            "{\"ok\":",
            StopClass::Refusal,
            ErrorKind::Refusal,
        ),
        (
            "truncation",
            "{\"ok\":",
            StopClass::Length,
            ErrorKind::Incomplete,
        ),
    ] {
        for operation in ["conversation_turn", "conversation_step"] {
            let name = format!("{name}, {operation}");
            let reported = Arc::new(Reported::default());
            let adapter = adapter(turn(text, class), Some(reported.clone() as _));
            let failure = if operation == "conversation_turn" {
                adapter
                    .conversation_turn(request.clone(), None, vec![])
                    .await
                    .err()
            } else {
                adapter
                    .conversation_step(request.clone(), None, vec![], ConversationCommand::Start)
                    .await
                    .err()
            }
            .unwrap_or_else(|| panic!("{name}: the turn passed"));
            assert_eq!(failure.kind, kind, "{name}");
            assert_eq!(
                failure.origin,
                Origin {
                    operation: Some(operation.into()),
                    provider: Some("external".into()),
                    backend: Some("contract".into()),
                    model: Some("configured".into()),
                },
                "{name}"
            );
            assert_eq!(
                failure.exchange.request_id.as_deref(),
                Some("request-1"),
                "{name}"
            );
            assert_eq!(
                failure.exchange.response_id.as_deref(),
                Some("response-1"),
                "{name}"
            );
            assert_eq!(
                failure
                    .partial
                    .present()
                    .map(|partial| partial.text.as_str()),
                Some(text),
                "{name}"
            );
            assert_eq!(*reported.0.lock().unwrap(), vec![failure], "{name}");
        }
    }
    let passed = adapter(turn("{\"ok\":true}", StopClass::Complete), None)
        .conversation_turn(request, None, vec![])
        .await
        .unwrap_or_else(|failure| panic!("{failure:?}"));
    assert!(!passed
        .events
        .iter()
        .any(|event| matches!(event, EngineTextStreamEvent::ResponseOpened { .. })));
}
#[tokio::test]
async fn request_deadline_covers_token_count_and_consumption_of_a_stalled_stream() {
    let clock = ManualClock::new(0);
    let adapter = registry(Default::default())
        .create_chat(backend(), None, Arc::new(clock.clone()))
        .unwrap();
    // The configured 20ms deadline is the only timer, and it elapses only when advanced.
    let window = Duration::from_millis(20);
    let (count, remaining) = tokio::join!(
        adapter.count_tokens(request(&backend())),
        clock.advance_to_timer_within(window)
    );
    assert_eq!(remaining, window);
    assert!(matches!(count.unwrap_err().kind, ErrorKind::Timeout));
    let mut stream = adapter.stream_text(request(&backend())).await.unwrap();
    let (report, remaining) = tokio::join!(stream.next(), clock.advance_to_timer_within(window));
    assert_eq!(remaining, window);
    // The request that failed reports before its failure, under the failure's origin and
    // exchange.
    let Some(Ok(EngineTextStreamEvent::Report { report })) = report else {
        panic!("the stalled request reports before it fails");
    };
    let error = stream.next().await.unwrap().unwrap_err();
    assert!(matches!(error.kind, ErrorKind::Timeout));
    assert_eq!(report.origin, error.origin);
    assert_eq!(report.exchange, error.exchange);
    assert_eq!(report.timing.elapsed_ms, 20);
    assert!(stream.next().await.is_none());
}
#[tokio::test]
async fn idle_watchdog_reports_one_typed_timeout_then_ends() {
    let clock = ManualClock::new(0);
    let mut stream = with_stream_idle_watchdog(
        Box::pin(stream::pending()),
        Duration::from_millis(10),
        "external",
        Arc::new(clock.clone()),
    );
    let (error, remaining) = tokio::join!(
        stream.next(),
        clock.advance_to_timer_within(Duration::from_millis(10))
    );
    assert_eq!(remaining, Duration::from_millis(10));
    assert!(matches!(
        error.unwrap().unwrap_err().kind,
        ErrorKind::Timeout
    ));
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn each_idle_watchdog_event_restarts_the_idle_deadline() {
    let clock = ManualClock::new(0);
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let events = tokio_stream::wrappers::UnboundedReceiverStream::new(receiver).map(Ok);
    let mut stream =
        with_stream_idle_watchdog(Box::pin(events), Duration::from_millis(10), "external", {
            Arc::new(clock.clone())
        });
    let delta = || EngineTextStreamEvent::TextDelta { text: "x".into() };
    // Nine milliseconds into each idle period an event arrives and restarts the period.
    for _ in 0..3 {
        let next = stream.next();
        tokio::pin!(next);
        let send = async {
            assert_eq!(
                clock.timer_within(Duration::from_millis(10)).await,
                Duration::from_millis(10)
            );
            clock.advance(Duration::from_millis(9));
            sender.send(delta()).unwrap();
        };
        let (event, ()) = tokio::join!(next, send);
        assert_eq!(event.unwrap().unwrap(), delta());
    }
    let (error, remaining) = tokio::join!(
        stream.next(),
        clock.advance_to_timer_within(Duration::from_millis(10))
    );
    assert_eq!(remaining, Duration::from_millis(10));
    assert!(error.unwrap().is_err());
}

struct ToolEvents(Vec<EngineTextStreamEvent>);
#[async_trait]
impl EngineAdapter for ToolEvents {
    fn describe_debug_context(&self) -> EngineAdapterDebugContext {
        Transport(Default::default()).describe_debug_context()
    }
    async fn count_tokens(
        &self,
        _: EngineTextStreamRequest,
    ) -> Result<battersea_model::Usage, Failure> {
        Ok(battersea_model::Usage::default())
    }
    async fn stream_text(&self, _: EngineTextStreamRequest) -> Result<EngineTextStream, Failure> {
        Ok(Box::pin(
            stream::iter(self.0.clone().into_iter().map(Ok)).chain(stream::pending()),
        ))
    }
}

#[tokio::test]
async fn stream_watchdogs_retain_started_and_completed_tool_evidence() {
    for completion in [
        None,
        Some(ToolCallOutcome::Completed),
        Some(ToolCallOutcome::NotDispatched),
    ] {
        let mut events = vec![EngineTextStreamEvent::ToolCallStarted {
            id: "effect-1".into(),
            name: "remote.write".into(),
            arguments: json!({}),
            started_at: String::new(),
        }];
        if let Some(outcome) = completion {
            events.push(EngineTextStreamEvent::ToolCallCompleted {
                id: "effect-1".into(),
                name: "remote.write".into(),
                ok: outcome == ToolCallOutcome::Completed,
                result: json!(null),
                failure: None,
                tool_result: None,
                tool_call: Some(ToolCallEvidence {
                    call_id: "effect-1".into(),
                    tool_name: "remote.write".into(),
                    outcome,
                    request_id: Some("remote-request".into()),
                }),
                finished_at: String::new(),
            });
        }
        for idle in [true, false] {
            let clock = ManualClock::new(0);
            let mut stream = if idle {
                with_stream_idle_watchdog(
                    ToolEvents(events.clone())
                        .stream_text(request(&backend()))
                        .await
                        .unwrap(),
                    Duration::from_millis(10),
                    "external",
                    Arc::new(clock.clone()),
                )
            } else {
                let mut registry = ProviderRegistry::default();
                let events = events.clone();
                registry
                    .register_chat(
                        "external",
                        ChatProvider {
                            content: ContentCapabilities::text(),
                            background_modes: vec![],
                            parameters: backend().capabilities.supported_chat_parameters,
                            factory: Arc::new(move |_, _, _| {
                                Ok(Arc::new(ToolEvents(events.clone())))
                            }),
                        },
                    )
                    .unwrap();
                let mut backend = backend();
                backend.options.timeout_ms = Some(100);
                registry
                    .create_chat(backend.clone(), None, Arc::new(clock.clone()))
                    .unwrap()
                    .stream_text(request(&backend))
                    .await
                    .unwrap()
            };
            // In a stream the registry built, the provider request ends where its tool
            // call starts, and reports there.
            if !idle {
                assert!(matches!(
                    stream.next().await,
                    Some(Ok(EngineTextStreamEvent::Report { .. }))
                ));
            }
            for expected in &events {
                assert_eq!(&stream.next().await.unwrap().unwrap(), expected);
            }
            // The idle watchdog allows 10ms; the request deadline allows 100ms.
            let (error, remaining) = tokio::join!(
                stream.next(),
                clock.advance_to_timer_within(Duration::from_millis(100))
            );
            assert_eq!(
                remaining,
                Duration::from_millis(if idle { 10 } else { 100 })
            );
            let error = error.unwrap().unwrap_err();
            assert_eq!(error.kind, ErrorKind::Timeout);
            let evidence = error.tool_call.clone().unwrap();
            assert_eq!(evidence.call_id, "effect-1");
            assert_eq!(
                evidence.outcome,
                completion.unwrap_or(ToolCallOutcome::Uncertain)
            );
            assert_eq!(
                evidence.request_id,
                completion.map(|_| "remote-request".into())
            );
            assert!(stream.next().await.is_none());
        }
    }
}
/// An adapter whose stream is these events, announcements among them.
struct Announcing(Vec<Result<EngineTextStreamEvent, Failure>>);
#[async_trait]
impl EngineAdapter for Announcing {
    fn describe_debug_context(&self) -> EngineAdapterDebugContext {
        Transport(Default::default()).describe_debug_context()
    }
    async fn count_tokens(&self, _: EngineTextStreamRequest) -> Result<Usage, Failure> {
        Ok(Usage::input(5))
    }
    async fn stream_text(&self, _: EngineTextStreamRequest) -> Result<EngineTextStream, Failure> {
        Ok(Box::pin(stream::iter(self.0.clone())))
    }
}

/// contracts/call-report.md, Announcements and Success and failure: the registry folds an
/// adapter's announcements into one report for the request, and a request that fails after
/// it began reports the origin and exchange its failure carries.
#[tokio::test]
async fn a_request_reports_what_its_adapter_announced_whether_it_completes_or_fails() {
    let announced = vec![
        Ok(EngineTextStreamEvent::ResponseOpened {
            request_id: Some("request-1".into()),
            response_id: Some("response-1".into()),
            attempts: Some(2),
            status: Some(200),
        }),
        Ok(EngineTextStreamEvent::MessageStart { turn_index: 0 }),
        Ok(EngineTextStreamEvent::TokenUsage {
            usage: Usage::input(5),
        }),
        Ok(EngineTextStreamEvent::TextDelta { text: "hi".into() }),
        // A later snapshot restates the figures it reports and leaves the others standing.
        Ok(EngineTextStreamEvent::TokenUsage {
            usage: Usage {
                output_tokens: Some(2),
                ..Usage::default()
            },
        }),
    ];
    let stop = EngineTextStreamEvent::MessageStop {
        class: StopClass::Complete,
        native: json!(null),
    };
    let failure = Failure::new("external", "The provider failed.", ErrorKind::Server);
    let run = |last: Result<EngineTextStreamEvent, Failure>| {
        let mut events = announced.clone();
        events.push(last);
        async move {
            let mut registry = ProviderRegistry::default();
            registry
                .register_chat(
                    "external",
                    ChatProvider {
                        content: ContentCapabilities::text(),
                        background_modes: vec![],
                        parameters: backend().capabilities.supported_chat_parameters,
                        factory: Arc::new(move |_, _, _| Ok(Arc::new(Announcing(events.clone())))),
                    },
                )
                .unwrap();
            let clock = ManualClock::new(784_111_777_000);
            registry
                .create_chat(backend(), None, Arc::new(clock))
                .unwrap()
                .stream_text(request(&backend()))
                .await
                .unwrap()
                .collect::<Vec<_>>()
                .await
        }
    };

    let completed = run(Ok(stop.clone())).await;
    let [Ok(EngineTextStreamEvent::MessageStart { .. }), Ok(EngineTextStreamEvent::TextDelta { .. }), Ok(EngineTextStreamEvent::Report { report }), Ok(stopped)] =
        &completed[..]
    else {
        panic!("a completed request is its output, its report and its stop: {completed:?}");
    };
    assert_eq!(stopped, &stop);
    assert_eq!(
        report.origin,
        Origin {
            operation: Some("stream_text".into()),
            provider: Some("external".into()),
            backend: Some("contract".into()),
            model: Some("configured".into()),
        }
    );
    assert_eq!(
        report.exchange,
        Exchange {
            request_id: Some("request-1".into()),
            response_id: Some("response-1".into()),
            status: Some(200),
            ..report::accepted(2)
        }
    );
    assert_eq!(
        report.usage,
        Usage {
            output_tokens: Some(2),
            ..Usage::input(5)
        }
    );
    assert_eq!(report.timing.started_at, "1994-11-06T08:49:37+00:00");

    let failed = run(Err(failure)).await;
    let [Ok(EngineTextStreamEvent::MessageStart { .. }), Ok(EngineTextStreamEvent::TextDelta { .. }), Ok(EngineTextStreamEvent::Report {
        report: failed_report,
    }), Err(error)] = &failed[..]
    else {
        panic!("a failed request is its output, its report and its failure: {failed:?}");
    };
    assert_eq!(error.kind, ErrorKind::Server);
    // The failure and the failed request's report name one origin and one exchange.
    assert_eq!(failed_report.origin, error.origin);
    assert_eq!(failed_report.exchange, error.exchange);
    assert_eq!(failed_report.usage, report.usage);
    // The completed request of the same adapter has that origin and those identifiers.
    assert_eq!(report.origin, error.origin);
    assert_eq!(report.exchange.request_id, error.exchange.request_id);
    assert_eq!(report.exchange.response_id, error.exchange.response_id);
    assert_eq!(report.exchange.attempts, error.exchange.attempts);
}

/// contracts/failures.md, Identity: a failure raised between provider requests, as a tool's
/// is, carries the identifiers of the request that has already reported, and that request
/// does not report again.
#[tokio::test]
async fn a_failure_after_a_request_reported_carries_that_requests_identifiers() {
    let events = vec![
        Ok(EngineTextStreamEvent::ResponseOpened {
            request_id: Some("request-1".into()),
            response_id: Some("response-1".into()),
            attempts: Some(1),
            status: Some(200),
        }),
        Ok(EngineTextStreamEvent::MessageStart { turn_index: 0 }),
        Ok(EngineTextStreamEvent::ToolCallStarted {
            id: "call-1".into(),
            name: "lookup".into(),
            arguments: json!({}),
            started_at: String::new(),
        }),
        Err(Failure::new(
            "engine",
            "The tool failed.",
            ErrorKind::Other("tool".into()),
        )),
    ];
    let mut registry = ProviderRegistry::default();
    registry
        .register_chat(
            "external",
            ChatProvider {
                content: ContentCapabilities::text(),
                background_modes: vec![],
                parameters: backend().capabilities.supported_chat_parameters,
                factory: Arc::new(move |_, _, _| Ok(Arc::new(Announcing(events.clone())))),
            },
        )
        .unwrap();
    let collected = registry
        .create_chat(backend(), None, clock())
        .unwrap()
        .stream_text(request(&backend()))
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await;
    let [Ok(EngineTextStreamEvent::MessageStart { .. }), Ok(EngineTextStreamEvent::Report { report }), Ok(EngineTextStreamEvent::ToolCallStarted { .. }), Err(failure)] =
        &collected[..]
    else {
        panic!("the request reports once, before its tool call: {collected:?}");
    };
    assert_eq!(report.exchange.request_id.as_deref(), Some("request-1"));
    assert_eq!(failure.exchange.request_id.as_deref(), Some("request-1"));
    assert_eq!(failure.exchange.response_id.as_deref(), Some("response-1"));
}

/// A provider request that takes this long and gives this answer.
type TimedTurn = (Duration, Result<Vec<EngineLocalToolCall>, Failure>);
/// A tool conversation whose provider requests each take the time its script states.
struct TimedTurns {
    clock: ManualClock,
    turns: Vec<TimedTurn>,
}
#[async_trait]
impl tool_loop::ToolConversation for TimedTurns {
    async fn next_turn(
        &mut self,
        _: &EngineTextStreamRequest,
        _: Vec<tool_loop::ExecutedToolCall>,
        _: &tool_loop::ToolEventSender,
    ) -> Result<Vec<EngineLocalToolCall>, Failure> {
        let (taken, calls) = self.turns.remove(0);
        self.clock.advance(taken);
        calls
    }
}
/// A tool that takes the time stated.
struct TimedTool(ManualClock, Duration);
#[async_trait]
impl EngineLocalToolExecutor for TimedTool {
    async fn call(&self, _: EngineLocalToolCall) -> Result<EngineLocalToolResult, Failure> {
        self.0.advance(self.1);
        Ok(EngineLocalToolResult::Json { content: json!({}) })
    }
}
/// An adapter that runs the tool loop in a task of its own behind a buffered channel, as the
/// provider adapters do, and signals when that task has finished.
struct RunsAhead {
    clock: ManualClock,
    turns: std::sync::Mutex<Vec<TimedTurn>>,
    finished: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}
#[async_trait]
impl EngineAdapter for RunsAhead {
    fn describe_debug_context(&self) -> EngineAdapterDebugContext {
        Transport(Default::default()).describe_debug_context()
    }
    async fn count_tokens(&self, _: EngineTextStreamRequest) -> Result<Usage, Failure> {
        Ok(Usage::default())
    }
    async fn stream_text(
        &self,
        request: EngineTextStreamRequest,
    ) -> Result<EngineTextStream, Failure> {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let conversation = TimedTurns {
            clock: self.clock.clone(),
            turns: std::mem::take(&mut *self.turns.lock().unwrap()),
        };
        let executor = Arc::new(TimedTool(self.clock.clone(), Duration::from_secs(50)));
        let context = self.describe_debug_context();
        let clock: Arc<dyn Clock> = Arc::new(self.clock.clone());
        let finished = self.finished.lock().unwrap().take().unwrap();
        tokio::spawn(async move {
            tool_loop::run_tool_loop(conversation, request, executor, None, context, clock, tx)
                .await;
            let _ = finished.send(());
        });
        Ok(Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx)))
    }
}

/// contracts/call-report.md, Chat: an adapter that produces its events ahead of their
/// consumer times each request where it is made, so a report's timing is the request's
/// whenever the consumer reads it.
#[tokio::test]
async fn a_request_is_timed_where_it_is_made_however_late_its_events_are_read() {
    let call = || EngineLocalToolCall {
        id: "call-1".into(),
        name: "lookup".into(),
        arguments: json!({}),
    };
    for second in [
        Ok(vec![]),
        Err(Failure::new(
            "external",
            "The provider failed.",
            ErrorKind::Server,
        )),
    ] {
        let fails = second.is_err();
        let clock = ManualClock::new(0);
        let (finished, produced) = tokio::sync::oneshot::channel();
        let adapter = Arc::new(RunsAhead {
            clock: clock.clone(),
            // The first request takes 3s and asks for a tool, which takes 50s; the second
            // takes 2s.
            turns: std::sync::Mutex::new(vec![
                (Duration::from_secs(3), Ok(vec![call()])),
                (Duration::from_secs(2), second),
            ]),
            finished: std::sync::Mutex::new(Some(finished)),
        });
        let mut registry = ProviderRegistry::default();
        registry
            .register_chat(
                "external",
                ChatProvider {
                    content: ContentCapabilities::text(),
                    background_modes: vec![],
                    parameters: backend().capabilities.supported_chat_parameters,
                    factory: Arc::new(move |_, _, _| Ok(adapter.clone())),
                },
            )
            .unwrap();
        let mut backend = backend();
        backend.options.timeout_ms = None;
        let mut request = request(&backend);
        request.local_tools = vec![EngineLocalToolDefinition {
            name: "lookup".into(),
            description: String::new(),
            input_schema: json!({"type":"object"}),
        }];
        let stream = registry
            .create_chat(backend, None, Arc::new(clock.clone()))
            .unwrap()
            .stream_text(request)
            .await
            .unwrap();
        // The adapter makes both requests and runs the tool before the consumer reads an
        // event, and the consumer then waits 100s more.
        produced.await.unwrap();
        clock.advance(Duration::from_secs(100));
        let events = stream.collect::<Vec<_>>().await;
        let timings: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Ok(EngineTextStreamEvent::Report { report }) => Some(&report.timing),
                _ => None,
            })
            .collect();
        let [first, second] = &timings[..] else {
            panic!("each request reports: {events:?}");
        };
        assert_eq!(first.started_at, "1970-01-01T00:00:00+00:00");
        assert_eq!(first.finished_at, "1970-01-01T00:00:03+00:00");
        assert_eq!(first.elapsed_ms, 3_000);
        assert_eq!(first.model_processing_ms, Some(3_000));
        assert_eq!(second.started_at, "1970-01-01T00:00:53+00:00");
        assert_eq!(second.finished_at, "1970-01-01T00:00:55+00:00");
        assert_eq!(second.elapsed_ms, 2_000);
        // The announcement that carried each timing stays inside the adapter.
        assert!(!events
            .iter()
            .any(|event| matches!(event, Ok(EngineTextStreamEvent::RequestFinished { .. }))));
        // A failed request reports before its failure, as a completed one does before its
        // stop.
        let last = events.len() - 1;
        assert_eq!(events[last].is_err(), fails);
        assert!(matches!(
            events[last - 1],
            Ok(EngineTextStreamEvent::Report { .. })
        ));
    }
}

struct PendingJob(Arc<AtomicUsize>, ManualClock);
#[async_trait]
impl MediaJob for PendingJob {
    fn id(&self) -> &str {
        "accepted-provider-id"
    }
    fn clock(&self) -> Arc<dyn Clock> {
        Arc::new(self.1.clone())
    }
    async fn wait(&mut self, _: CancellationToken) -> Result<MediaRenderResult, Failure> {
        std::future::pending().await
    }
    fn snapshot(&self) -> MediaJobSnapshot {
        MediaJobSnapshot {
            id: self.id().into(),
            status: MediaJobStatus::Queued,
            output_expires_at: None,
            expiry_is_estimate: false,
            outputs_retrieved: false,
        }
    }
    fn poll_policy(&self) -> MediaPollPolicy {
        MediaPollPolicy {
            interval_ms: 1,
            retry_delay_ms: 1,
            max_retry_delay_ms: 1,
            max_retries: 0,
        }
    }
    async fn poll(&mut self, _: CancellationToken) -> Result<MediaJobStatus, Failure> {
        std::future::pending().await
    }
    async fn retrieve(&mut self, _: CancellationToken) -> Result<MediaRenderResult, Failure> {
        unreachable!()
    }
    async fn cancel(&mut self) -> Result<(), Failure> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}
#[tokio::test]
async fn pending_media_jobs_cancel_once_on_cancellation_or_deadline() {
    for cancelled in [false, true] {
        let calls = Arc::new(AtomicUsize::new(0));
        let clock = ManualClock::new(0);
        let submission =
            MediaSubmission::Pending(Box::new(PendingJob(calls.clone(), clock.clone())));
        let cancellation = CancellationToken::new();
        if cancelled {
            cancellation.cancel();
        }
        let deadline = clock.instant() + Duration::from_millis(10);
        let wait = submission.wait(cancellation, Some(deadline));
        let result = if cancelled {
            wait.await
        } else {
            let (result, remaining) = tokio::join!(
                wait,
                clock.advance_to_timer_within(Duration::from_millis(10))
            );
            assert_eq!(remaining, Duration::from_millis(10));
            result
        }
        .unwrap_err();
        assert_eq!(
            result.kind,
            if cancelled {
                ErrorKind::Cancelled
            } else {
                ErrorKind::Timeout
            }
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
#[tokio::test]
async fn synchronous_media_completion_preserves_result_without_fabricating_a_job() {
    let result = MediaRenderResult {
        assets: vec![],
        provider_request: None,
        provider_response: None,
        report: TimingRecorder::start(clock()).report(report::accepted(1), Usage::default()),
    };
    assert_eq!(
        MediaSubmission::Complete(Box::new(result.clone()))
            .wait(CancellationToken::new(), None)
            .await
            .unwrap(),
        result
    );
}

/// An embedding adapter that answers each text with one vector, refuses the text `refuse`
/// and never answers the text `stall`.
struct ScriptedEmbedder {
    model: EmbeddingModel,
    clock: Arc<dyn Clock>,
}
impl ScriptedEmbedder {
    async fn read(&self, texts: &[String]) -> Result<Usage, Failure> {
        if texts.iter().any(|text| text == "stall") {
            std::future::pending::<()>().await;
        }
        if texts.iter().any(|text| text == "refuse") {
            return Err(Failure::new("inner", "refused", ErrorKind::InvalidRequest));
        }
        Ok(Usage::input(texts.len() as u64))
    }
}
#[async_trait]
impl EmbeddingAdapter for ScriptedEmbedder {
    fn model(&self) -> &EmbeddingModel {
        &self.model
    }
    async fn count_tokens(&self, texts: &[String]) -> Result<Usage, Failure> {
        self.read(texts).await
    }
    async fn embed(&self, texts: &[String]) -> Result<Embedded, Failure> {
        let timer = TimingRecorder::start(self.clock.clone());
        let usage = self.read(texts).await?;
        Ok(Embedded {
            vectors: vec![vec![0.0; self.model.dimension]; texts.len()],
            report: timer.report(report::accepted(1), usage),
        })
    }
}

/// contracts/call-report.md, Registry and Success and failure: the registry bounds an
/// embedding adapter's calls on the host's clock, and names one origin on its reports and
/// its failures.
#[tokio::test]
async fn a_registry_built_embedding_adapter_meets_its_deadline_and_names_its_backend() {
    let provider = EmbeddingProvider {
        factory: Arc::new(|backend, clock| {
            assert_eq!(backend.options["revision"], json!(7));
            Ok(Arc::new(ScriptedEmbedder {
                model: EmbeddingModel {
                    provider: "inner".into(),
                    id: "configured".into(),
                    dimension: 2,
                },
                clock,
            }))
        }),
    };
    let mut registry = ProviderRegistry::default();
    registry
        .register_embedding("external", provider.clone())
        .unwrap();
    for id in ["external", " "] {
        let refused = registry.register_embedding(id, provider.clone());
        assert_eq!(refused.unwrap_err().kind, ErrorKind::InvalidRequest);
    }
    let backend = EmbeddingBackendConfig {
        id: "library".into(),
        provider: "external".into(),
        timeout_ms: Some(20),
        options: [("revision".to_owned(), json!(7))].into(),
    };
    let clock = ManualClock::new(0);
    for refused in [
        EmbeddingBackendConfig {
            provider: "absent".into(),
            ..backend.clone()
        },
        EmbeddingBackendConfig {
            id: " ".into(),
            ..backend.clone()
        },
        EmbeddingBackendConfig {
            timeout_ms: Some(0),
            ..backend.clone()
        },
    ] {
        let refused = registry.create_embedding(refused, Arc::new(clock.clone()));
        assert_eq!(refused.err().unwrap().kind, ErrorKind::InvalidRequest);
    }
    let adapter = registry
        .create_embedding(backend, Arc::new(clock.clone()))
        .unwrap();
    assert_eq!(adapter.model().id, "configured");
    let origin = |operation: &str| Origin {
        operation: Some(operation.into()),
        provider: Some("external".into()),
        backend: Some("library".into()),
        model: Some("configured".into()),
    };
    let texts = |text: &str| vec![text.to_owned()];

    let embedded = adapter.embed(&texts("a")).await.unwrap();
    assert_eq!(embedded.vectors, [[0.0, 0.0]]);
    assert_eq!(embedded.report.origin, origin("embed"));
    assert_eq!(embedded.report.usage.input_tokens, Some(1));

    // The configured 20ms deadline is the only timer, and it elapses only when advanced.
    let window = Duration::from_millis(20);
    let stalled = texts("stall");
    let (late, remaining) = tokio::join!(
        adapter.embed(&stalled),
        clock.advance_to_timer_within(window)
    );
    assert_eq!(remaining, window);
    let late = late.unwrap_err();
    assert_eq!(late.kind, ErrorKind::Timeout);
    assert_eq!(late.origin, embedded.report.origin);
    let (late, remaining) = tokio::join!(
        adapter.count_tokens(&stalled),
        clock.advance_to_timer_within(window)
    );
    assert_eq!(remaining, window);
    let late = late.unwrap_err();
    assert_eq!(late.kind, ErrorKind::Timeout);
    assert_eq!(late.origin, origin("count_tokens"));

    // The adapter's own failure keeps its kind and takes the backend's origin.
    let refused = adapter.embed(&texts("refuse")).await.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::InvalidRequest);
    assert_eq!(refused.origin, origin("embed"));
}

#[test]
fn an_embedding_batch_holds_one_finite_vector_of_the_model_s_dimension_for_each_text() {
    let model = EmbeddingModel {
        provider: "external".into(),
        id: "configured".into(),
        dimension: 2,
    };
    assert_eq!(
        serde_json::to_value(&model).unwrap(),
        json!({"provider": "external", "id": "configured", "dimension": 2})
    );
    let vector = vec![0.5, -0.5];
    check_embeddings(&model, 0, &[]).unwrap();
    check_embeddings(&model, 2, &[vector.clone(), vector.clone()]).unwrap();
    for (texts, vectors, message) in [
        (2, vec![vector.clone()], "one vector for each text"),
        (1, vec![vec![0.5]], "dimension"),
        (1, vec![vec![0.5, 0.5, 0.5]], "dimension"),
        (1, vec![vec![0.5, f32::NAN]], "not finite"),
        (1, vec![vec![f32::INFINITY, 0.5]], "not finite"),
    ] {
        let failure = check_embeddings(&model, texts, &vectors).unwrap_err();
        assert_eq!(failure.kind, ErrorKind::InvalidResponse);
        assert_eq!(failure.origin.provider.as_deref(), Some("external"));
        assert!(failure.to_string().contains(message), "{failure}");
    }
}
