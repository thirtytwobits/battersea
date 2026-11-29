//! OpenAI Chat Completions, with a distinct request and stream codec.
use super::tool_loop::*;
use super::*;
use crate::http_payload::BoundedResponse as _;
use async_trait::async_trait;
use battersea_model::{engine::*, *};
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{
    collections::{btree_map::Entry, BTreeMap},
    sync::Arc,
};
use tokio_stream::wrappers::ReceiverStream;

pub(crate) fn registration() -> ChatProvider {
    ChatProvider {
        content:ContentCapabilities { input_modalities:vec![Modality::Text,Modality::Image],output_modalities:vec![Modality::Text],structured_output:vec![StructuredOutputMode::JsonObject,StructuredOutputMode::JsonSchema],native_continuation:true,prompt_caching:false },
        parameters:"responseFormat outputModalities model stream maxOutputTokens temperature topP stopSequences toolExecution maxToolRounds toolChoice parallelToolCalls strictToolInputs contextOverflow".split_whitespace().map(str::to_owned).collect(),
        background_modes:vec![],factory:Arc::new(create),
    }
}
fn create(
    backend: EngineBackendConfig,
    logger: Option<Arc<dyn EngineAdapterLogger>>,
    clock: Arc<dyn Clock>,
) -> Result<Arc<dyn EngineAdapter>, Failure> {
    crate::retry::validate(&backend)?;
    let binding = backend
        .binding
        .as_ref()
        .ok_or_else(|| missing_backend_option(&backend.provider, "binding"))?;
    crate::connection::headers(binding, backend.credential.as_ref())?;
    if backend.chat.context_overflow != EngineContextOverflow::Error {
        return Err(Failure::new(
            &backend.provider,
            "Chat Completions requires contextOverflow=error.",
            ErrorKind::InvalidRequest,
        ));
    }
    backend
        .options
        .timeout_ms
        .ok_or_else(|| missing_backend_option(&backend.provider, "timeoutMs"))?;
    let client = reqwest::Client::builder()
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|cause| {
            Failure::new(
                &backend.provider,
                "Could not construct HTTP client.",
                ErrorKind::InvalidRequest,
            )
            .caused_by(&cause)
        })?;
    Ok(Arc::new(Completions {
        backend,
        logger,
        client,
        clock,
    }))
}
struct Completions {
    backend: EngineBackendConfig,
    logger: Option<Arc<dyn EngineAdapterLogger>>,
    client: reqwest::Client,
    clock: Arc<dyn Clock>,
}
#[async_trait]
impl EngineAdapter for Completions {
    fn validate_conversation(
        &self,
        request: &ConversationRequest,
        state: Option<&Value>,
    ) -> Result<ConversationBinding, Failure> {
        validate_chat_request(&self.backend, &request.to_request())?;
        if request.shared.chat.context_overflow != EngineContextOverflow::Error {
            return Err(invalid(
                &self.backend.provider,
                "Durable continuation requires contextOverflow=error.",
            ));
        }
        let binding = ConversationBinding {
            origin: self
                .backend
                .binding
                .as_ref()
                .ok_or_else(|| invalid(&self.backend.provider, "Missing binding."))?
                .origin(),
            configuration_revision: configuration_digest(
                &serde_json::to_value(&self.backend).expect("safe backend"),
            ),
            timeout_ms: self
                .backend
                .options
                .timeout_ms
                .ok_or_else(|| invalid(&self.backend.provider, "Missing timeout."))?,
        };
        let original = messages(&self.backend.provider, &request.shared.messages)?;
        if let Some(state) = state {
            let checkpoint: CompletionCheckpoint =
                serde_json::from_value(state.clone()).map_err(|cause| {
                    invalid(&self.backend.provider, "Invalid completion checkpoint.")
                        .caused_by(&cause)
                })?;
            if checkpoint.version != 2
                || checkpoint.binding != binding
                || checkpoint.request_revision
                    != configuration_digest(&serde_json::to_value(request).expect("request"))
                || !checkpoint.messages.starts_with(&original)
                || checkpoint.messages.len() <= original.len()
                || checkpoint
                    .messages
                    .last()
                    .is_none_or(|m| m["role"] != "assistant")
            {
                return Err(invalid(
                    &self.backend.provider,
                    "Completion checkpoint does not match its request and binding.",
                ));
            }
            let mut pending = Vec::new();
            let mut terminal = false;
            for message in &checkpoint.messages[original.len()..] {
                match message["role"].as_str() {
                    Some("assistant") if pending.is_empty() && !terminal => {
                        if !message["refusal"].is_null() {
                            return Err(invalid(
                                &self.backend.provider,
                                "Retained completion was refused.",
                            ));
                        }
                        if !message["content"].is_null() && !message["content"].is_string() {
                            return Err(invalid(
                                &self.backend.provider,
                                "Invalid retained completion content.",
                            ));
                        }
                        let calls = completion_calls(&self.backend.provider, message)?;
                        validate_tool_calls(&self.backend.provider, &request.to_request(), &calls)?;
                        terminal = calls.is_empty();
                        pending = calls.into_iter().map(|c| c.id).collect();
                    }
                    Some("tool") if !pending.is_empty() => {
                        if message["tool_call_id"] != pending.remove(0)
                            || !message["content"].is_string()
                        {
                            return Err(invalid(
                                &self.backend.provider,
                                "Invalid retained tool result.",
                            ));
                        }
                    }
                    _ => {
                        return Err(invalid(
                            &self.backend.provider,
                            "Invalid completion transcript order.",
                        ))
                    }
                }
            }
        }
        Ok(binding)
    }
    fn validate_conversation_turn(
        &self,
        request: &ConversationRequest,
        previous: Option<&Value>,
        results: &[ConversationToolResult],
        turn: &ConversationTurn,
    ) -> Result<ConversationBinding, Failure> {
        let binding = self.validate_conversation(request, Some(&turn.state))?;
        let checkpoint: CompletionCheckpoint =
            serde_json::from_value(turn.state.clone()).map_err(|cause| {
                invalid(&self.backend.provider, "Invalid completion checkpoint.").caused_by(&cause)
            })?;
        let calls = completion_calls(
            &self.backend.provider,
            checkpoint.messages.last().expect("validated transcript"),
        )?;
        if calls.len() != turn.calls.len()
            || calls.iter().zip(&turn.calls).any(|(a, b)| {
                a.id != b.id || a.name != local_tool_name(&b.name) || a.arguments != b.arguments
            })
        {
            return Err(invalid(
                &self.backend.provider,
                "Retained call batch does not match the completion transcript.",
            ));
        }
        let mut prefix = if let Some(previous) = previous {
            self.validate_conversation(request, Some(previous))?;
            serde_json::from_value::<CompletionCheckpoint>(previous.clone())
                .map_err(|cause| {
                    invalid(&self.backend.provider, "Invalid predecessor checkpoint.")
                        .caused_by(&cause)
                })?
                .messages
        } else {
            messages(&self.backend.provider, &request.shared.messages)?
        };
        let expected = if previous.is_some() {
            completion_calls(
                &self.backend.provider,
                prefix.last().expect("validated transcript"),
            )?
        } else {
            Vec::new()
        };
        if expected.len() != results.len()
            || expected.iter().zip(results).any(|(a, b)| {
                a.id != b.call.id
                    || a.name != local_tool_name(&b.call.name)
                    || a.arguments != b.call.arguments
            })
        {
            return Err(invalid(
                &self.backend.provider,
                "Continuation results differ from the preceding call batch.",
            ));
        }
        for result in results {
            prefix.push(json!({"role":"tool","tool_call_id":result.call.id,"content":result.result.provider_content()?.to_string()}));
        }
        if checkpoint.messages.len() != prefix.len() + 1
            || !checkpoint.messages.starts_with(&prefix)
        {
            return Err(invalid(
                &self.backend.provider,
                "Completion transcript does not extend the retained state and results.",
            ));
        }
        validate_completion_events(&self.backend.provider, request, &checkpoint, &turn.events)?;
        Ok(binding)
    }
    async fn conversation_turn(
        &self,
        request: ConversationRequest,
        state: Option<Value>,
        results: Vec<ConversationToolResult>,
    ) -> Result<ConversationTurn, Failure> {
        let binding = self.validate_conversation(&request, state.as_ref())?;
        let messages = match state {
            Some(state) => {
                serde_json::from_value::<CompletionCheckpoint>(state)
                    .map_err(|cause| {
                        invalid(&self.backend.provider, "Invalid completion checkpoint.")
                            .caused_by(&cause)
                    })?
                    .messages
            }
            None => messages(&self.backend.provider, &request.shared.messages)?,
        };
        let expected = if let Some(last) = messages.last().filter(|m| m["role"] == "assistant") {
            completion_calls(&self.backend.provider, last)?
        } else {
            vec![]
        };
        if expected.len() != results.len()
            || expected.iter().zip(&results).any(|(a, b)| {
                a.id != b.call.id
                    || a.name != local_tool_name(&b.call.name)
                    || a.arguments != b.call.arguments
            })
        {
            return Err(invalid(
                &self.backend.provider,
                "Continuation results do not match the retained call batch.",
            ));
        }
        let results = results
            .into_iter()
            .map(|r| {
                let provider_content = r.result.provider_content()?;
                Ok(ExecutedToolCall {
                    call: r.call,
                    result: r.result,
                    provider_content,
                })
            })
            .collect::<Result<Vec<_>, Failure>>()?;
        let context = self.describe_debug_context();
        let mut conversation = Conversation {
            backend: self.backend.clone(),
            logger: self.logger.clone(),
            client: self.client.clone(),
            clock: self.clock.clone(),
            messages,
            context,
            usage: Value::Null,
            begun: BegunTools::default(),
        };
        let runtime = request.to_request();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let mut events = vec![EngineTextStreamEvent::MessageStart { turn_index: 0 }];
        let mut retained = payload::check_payload(&events, &self.backend.provider)?;
        let idle = std::time::Duration::from_millis(
            self.backend
                .options
                .stream_idle_timeout_ms
                .unwrap_or(binding.timeout_ms),
        );
        let mut identifiers = crate::retry::Identifiers::default();
        let turn = async {
        let calls = {
            let work = conversation.next_turn(&runtime, results, &tx);
            tokio::pin!(work);
            let mut timer = battersea_model::clock::deadline_after(self.clock.as_ref(), idle)
                .map(|deadline| self.clock.sleep_until(deadline))
                .unwrap_or_else(|| Box::pin(std::future::pending()));
            loop {
                tokio::select! {
                    result=&mut work=> {
                        rx.close();
                        while let Some(event)=rx.recv().await { retain_event(&self.backend.provider,&mut events,&mut retained,&mut identifiers,event?)?; }
                        break result?;
                    },
                    Some(event)=rx.recv()=> {
                        retain_event(&self.backend.provider,&mut events,&mut retained,&mut identifiers,event?)?;
                        timer = battersea_model::clock::deadline_after(self.clock.as_ref(), idle)
                            .map(|deadline| self.clock.sleep_until(deadline))
                            .unwrap_or_else(|| Box::pin(std::future::pending()));
                    },
                    _=&mut timer=>return Err(Failure::new(&self.backend.provider,"Durable provider turn exceeded its idle timeout.",ErrorKind::Timeout)),
                }
            }
        };
        events.push(EngineTextStreamEvent::MessageStop {
            class: if calls.is_empty() {
                StopClass::Complete
            } else {
                StopClass::ToolUse
            },
            native: serde_json::Value::Null,
        });
        let state = serde_json::to_value(CompletionCheckpoint {
            version: 2,
            binding,
            request_revision: configuration_digest(
                &serde_json::to_value(&request).expect("request"),
            ),
            messages: conversation.messages,
            usage: conversation.usage,
        })
        .expect("checkpoint");
        let turn = ConversationTurn {
            state,
            calls,
            events,
        };
        payload::check_payload(&turn, &self.backend.provider)?;
            Ok(turn)
        }
        .await;
        match turn {
            Ok(mut turn) => {
                identifiers.announce(&mut turn.events);
                Ok(turn)
            }
            Err(failure) => Err(identifiers.stamp(failure)),
        }
    }

    fn describe_debug_context(&self) -> EngineAdapterDebugContext {
        EngineAdapterDebugContext {
            provider: self.backend.provider.clone(),
            backend: self.backend.id.clone(),
            model: self.backend.model.clone(),
            sdk: "reqwest".into(),
            base_url: self
                .backend
                .binding
                .as_ref()
                .map(|binding| binding.connection.base_url.clone()),
            timeout_ms: self.backend.options.timeout_ms,
            max_retries: self.backend.options.max_retries,
        }
    }
    async fn count_text_stream_input_tokens(
        &self,
        _request: EngineTextStreamRequest,
    ) -> Result<u64, Failure> {
        Err(Failure::new(
            &self.backend.provider,
            "Chat Completions does not implement preflight input counting.",
            ErrorKind::InvalidRequest,
        ))
    }
    async fn stream_text(
        &self,
        request: EngineTextStreamRequest,
    ) -> Result<EngineTextStream, Failure> {
        Ok(self.open_text_stream(request).await?.stream)
    }

    async fn open_text_stream(
        &self,
        request: EngineTextStreamRequest,
    ) -> Result<battersea_model::OpenedTextStream, Failure> {
        validate_chat_request(&self.backend, &request)?;
        if request.shared.chat.context_overflow != EngineContextOverflow::Error {
            return Err(Failure::new(
                &self.backend.provider,
                "Chat Completions requires contextOverflow=error.",
                ErrorKind::InvalidRequest,
            ));
        }
        let messages = messages(&self.backend.provider, &request.shared.messages)?;
        let context = self.describe_debug_context();
        let conversation = Conversation {
            backend: self.backend.clone(),
            logger: self.logger.clone(),
            client: self.client.clone(),
            clock: self.clock.clone(),
            messages,
            context: context.clone(),
            usage: Value::Null,
            begun: BegunTools::default(),
        };
        let begun = conversation.begun.clone();
        let executor = request
            .local_tool_executor
            .clone()
            .unwrap_or_else(|| Arc::new(NoLocalTools));
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        tokio::spawn(run_tool_loop(
            conversation,
            request,
            executor,
            self.logger.clone(),
            context,
            self.clock.clone(),
            tx,
        ));
        Ok(battersea_model::OpenedTextStream {
            stream: Box::pin(ReceiverStream::new(rx)),
            unfinished: Some(Arc::new(move || take_begun(&begun))),
        })
    }
}

/// The tool calls a streamed completion has begun, by index, until its terminal event.
type BegunTools = Arc<std::sync::Mutex<BTreeMap<u64, Value>>>;

/// Takes the tool calls a streamed completion had begun.
fn take_begun(begun: &BegunTools) -> Vec<Value> {
    let mut begun = begun
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::mem::take(&mut *begun).into_values().collect()
}
fn messages(provider: &str, messages: &[Message]) -> Result<Vec<Value>, Failure> {
    let mut result = Vec::new();
    for message in messages {
        let role = match message.role {
            Role::System => "system",
            Role::Assistant => "assistant",
            Role::User => "user",
            Role::Tool => "tool",
        };
        let mut content = Vec::new();
        let mut calls = Vec::new();
        let mut special = false;
        for block in &message.content {
            match block {
                ContentBlock::Text { text } => content.push(json!({"type":"text","text":text})),
                ContentBlock::Image { url,mime_type } => {
                    if !crate::content::OPENAI_IMAGE_MIME_TYPES.contains(&mime_type.as_str()) {
                        return Err(Failure::new(provider,"Chat Completions does not support the requested image type.",ErrorKind::InvalidRequest));
                    }
                    crate::content::media_source("openai",provider,url,mime_type)?;
                    content.push(json!({"type":"image_url","image_url":{"url":url}}));
                },
                ContentBlock::ToolCall { id,name,arguments } => calls.push(json!({"id":id,"type":"function","function":{"name":local_tool_name(name),"arguments":arguments.to_string()}})),
                ContentBlock::ToolResult { id,content } => { special=true;result.push(json!({"role":"tool","tool_call_id":id,"content":content.to_string()})); },
                ContentBlock::Native { provider:owner,payload } if owner == provider && payload["role"] == "assistant" => { special=true;result.push(payload.clone()); },
                _ => return Err(Failure::new(provider,"Unsupported Chat Completions content.",ErrorKind::InvalidRequest)),
            }
        }
        if special && (!content.is_empty() || !calls.is_empty()) {
            return Err(Failure::new(
                provider,
                "Native or tool-result messages must retain their own envelope.",
                ErrorKind::InvalidRequest,
            ));
        }
        if !special {
            let mut value = json!({"role":role,"content":if content.is_empty() { Value::Null } else { json!(content) }});
            if !calls.is_empty() {
                value["tool_calls"] = json!(calls);
            }
            result.push(value);
        }
    }
    Ok(result)
}
struct Conversation {
    backend: EngineBackendConfig,
    logger: Option<Arc<dyn EngineAdapterLogger>>,
    client: reqwest::Client,
    clock: Arc<dyn Clock>,
    messages: Vec<Value>,
    context: EngineAdapterDebugContext,
    usage: Value,
    begun: BegunTools,
}
#[async_trait]
impl ToolConversation for Conversation {
    async fn next_turn(
        &mut self,
        request: &EngineTextStreamRequest,
        results: Vec<ExecutedToolCall>,
        events: &ToolEventSender,
    ) -> Result<Vec<EngineLocalToolCall>, Failure> {
        let provider = &self.backend.provider;
        for result in results {
            self.messages.push(json!({"role":"tool","tool_call_id":result.call.id,"content":result.provider_content.to_string()}));
        }
        let chat = &request.shared.chat;
        let mut body =
            json!({"model":self.backend.model,"messages":self.messages,"stream":chat.stream});
        if self.backend.capabilities.temperature_dispatch == EngineTemperatureDispatch::Always {
            body["temperature"] = json!(chat.temperature);
        }
        if let Some(value) = chat.max_output_tokens {
            body["max_completion_tokens"] = json!(value);
        }
        if let Some(value) = chat.top_p {
            body["top_p"] = json!(value);
        }
        if !chat.stop_sequences.is_empty() {
            body["stop"] = json!(chat.stop_sequences);
        }
        if let Some(format) = &chat.response_format {
            body["response_format"] = match format {
                ResponseFormat::JsonObject => json!({"type":"json_object"}),
                ResponseFormat::JsonSchema { name, schema } => {
                    json!({"type":"json_schema","json_schema":{"name":name,"schema":schema,"strict":true}})
                }
            };
        }
        if !request.local_tools.is_empty() {
            body["tools"] = json!(request.local_tools.iter().map(|tool| {
                let mut function = json!({"name":local_tool_name(&tool.name),"description":tool.description,"parameters":tool.input_schema});
                if let Some(strict) = chat.strict_tool_inputs { function["strict"] = json!(strict); }
                json!({"type":"function","function":function})
            }).collect::<Vec<_>>());
            body["tool_choice"] = match chat.tool_choice.mode {
                EngineChatToolChoiceMode::Auto => json!("auto"),
                EngineChatToolChoiceMode::None => json!("none"),
                EngineChatToolChoiceMode::Required | EngineChatToolChoiceMode::Any => {
                    json!("required")
                }
                EngineChatToolChoiceMode::Tool => {
                    json!({"type":"function","function":{"name":local_tool_name(chat.tool_choice.tool_name.as_deref().unwrap_or(""))}})
                }
            };
            if let Some(parallel) = chat.parallel_tool_calls {
                body["parallel_tool_calls"] = json!(parallel);
            }
        }
        if chat.stream {
            body["stream_options"] = json!({"include_usage":true});
        }
        payload::check_payload(&body, provider)?;
        emit_request(
            self.logger.as_ref(),
            &self.context,
            &request.shared,
            None,
            Some(body.clone()),
        )
        .await;
        let url = self
            .backend
            .binding
            .as_ref()
            .unwrap()
            .connection
            .route("chat/completions")?;
        let response = crate::retry::send(
            self.client.post(url).json(&body),
            &self.backend,
            self.logger.as_ref(),
            self.clock.as_ref(),
        )
        .await?;
        send_event(events, crate::retry::opened(&response)).await?;
        let request_id = response
            .headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let status = response.status().as_u16();
        // `native` is the provider's account of the turn's end: its response, or for a stream
        // the chunk that named the finish reason.
        let (message, finish, usage, native) = if chat.stream {
            decode_stream(provider, response, events, &self.begun).await?
        } else {
            let value: Value = response.bounded_json().await?;
            if let Some(identified) = crate::retry::identified(value.get("id")) {
                send_event(events, identified).await?;
            }
            if value["choices"].as_array().is_none_or(|v| v.len() != 1) {
                return Err(crate::http_payload::about(
                    invalid(provider, "Expected one completion choice."),
                    &value,
                ));
            }
            let choice = &value["choices"][0];
            (
                choice["message"].clone(),
                choice["finish_reason"].as_str().unwrap_or("").to_owned(),
                value["usage"].clone(),
                value,
            )
        };
        // A stream's native account is its terminal chunk, so a failure of the assembled turn
        // also carries the tool calls the stream delivered in fragments.
        let begun = match &message["tool_calls"] {
            Value::Array(calls) if chat.stream => calls.clone(),
            _ => vec![],
        };
        let about = |failure| {
            let mut failure: Failure = crate::http_payload::about(failure, &native);
            if !begun.is_empty() {
                match &mut failure.partial {
                    battersea_model::Detail::Present(partial) if partial.blocks.is_empty() => {
                        partial.blocks.clone_from(&begun);
                    }
                    battersea_model::Detail::Absent => {
                        failure = failure.with_partial(battersea_model::PartialOutput {
                            text: String::new(),
                            blocks: begun.clone(),
                        });
                    }
                    _ => {}
                }
            }
            failure
        };
        if !matches!(finish.as_str(), "stop" | "tool_calls")
            || message["role"] != "assistant"
            || !message["refusal"].is_null()
        {
            let class = if !message["refusal"].is_null() || finish == "content_filter" {
                StopClass::Refusal
            } else if finish == "length" {
                StopClass::Length
            } else {
                StopClass::Other
            };
            return Err(about(terminal_failure(
                provider,
                class,
                native.clone(),
                String::new(),
            )));
        }
        let calls = completion_calls(provider, &message).map_err(about)?;
        if (finish == "tool_calls") == calls.is_empty() {
            return Err(about(invalid(
                provider,
                "Finish reason disagrees with the tool calls.",
            )));
        }
        if !chat.stream {
            if let Some(text) = message["content"].as_str() {
                send_event(
                    events,
                    EngineTextStreamEvent::TextDelta { text: text.into() },
                )
                .await?;
            } else if !message["content"].is_null() {
                return Err(about(invalid(provider, "Unsupported completion content.")));
            }
        }
        if usage.is_object() {
            send_event(
                events,
                EngineTextStreamEvent::TokenUsage {
                    usage: completion_usage(&usage).expect("object usage"),
                },
            )
            .await?;
        }
        emit_response(
            self.logger.as_ref(),
            &self.context,
            request.shared.operation,
            status,
            EngineAdapterResponseDetail {
                ok: true,
                request_id,
                response_id: None,
                output_chars: message["content"].as_str().map(str::len),
                usage: usage.is_object().then_some(usage.clone()),
                streaming: Some(chat.stream),
                stop_reason: Some(finish),
            },
        )
        .await;
        send_event(
            events,
            EngineTextStreamEvent::ContentBlock {
                block: ContentBlock::Native {
                    provider: provider.clone(),
                    payload: message.clone(),
                },
            },
        )
        .await?;
        self.messages.push(message);
        self.usage = usage;
        Ok(calls)
    }
}
fn invalid(provider: &str, message: &'static str) -> Failure {
    Failure::invalid_response(provider, message)
}

struct CompletionBuffer {
    text: String,
    tools: BegunTools,
    budget: CompletionBudget,
}
struct CompletionBudget {
    encoded_bytes: usize,
    limit: usize,
}
impl CompletionBudget {
    fn reserve(&mut self, bytes: usize, provider: &str) -> Result<(), Failure> {
        if bytes > self.limit.saturating_sub(self.encoded_bytes) {
            return Err(invalid(
                provider,
                "Completion exceeds its encoded-byte limit.",
            ));
        }
        self.encoded_bytes += bytes;
        Ok(())
    }
    fn reserve_string(&mut self, part: &str, provider: &str) -> Result<(), Failure> {
        // Fragment quotes already belong to the retained string's envelope.
        self.reserve(payload::check_payload(part, provider)? - 2, provider)
    }
}
impl CompletionBuffer {
    fn new(limit: usize, tools: BegunTools) -> Self {
        Self {
            text: String::new(),
            tools,
            budget: CompletionBudget {
                encoded_bytes: b"[\"\",{}]".len(),
                limit,
            },
        }
    }
    fn push_text(&mut self, part: &str, provider: &str) -> Result<(), Failure> {
        self.budget.reserve_string(part, provider)?;
        self.text.push_str(part);
        Ok(())
    }
    fn push_tool(&mut self, call: &Value, provider: &str) -> Result<(), Failure> {
        if !call["type"].is_null() && call["type"] != "function" {
            return Err(invalid(provider, "Unsupported streamed tool type."));
        }
        let index = call["index"]
            .as_u64()
            .ok_or_else(|| invalid(provider, "Missing tool index."))?;
        let mut tools = self
            .tools
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let separator = usize::from(!tools.is_empty());
        if let Entry::Vacant(entry) = tools.entry(index) {
            let tool = json!({"id":"","type":"function","function":{"name":"","arguments":""}});
            let entry_bytes = payload::check_payload(&tool, provider)?
                + index.to_string().len()
                + 3 // Map key quotes and colon.
                + separator;
            self.budget.reserve(entry_bytes, provider)?;
            entry.insert(tool);
        }
        for pointer in ["/id", "/function/name", "/function/arguments"] {
            if call
                .pointer(pointer)
                .is_some_and(|v| !v.is_null() && !v.is_string())
            {
                return Err(invalid(provider, "Malformed tool delta."));
            }
            if let Some(part) = call.pointer(pointer).and_then(Value::as_str) {
                self.budget.reserve_string(part, provider)?;
                let Value::String(target) =
                    tools.get_mut(&index).unwrap().pointer_mut(pointer).unwrap()
                else {
                    unreachable!("tool string fields retain their type")
                };
                target.push_str(part);
            }
        }
        Ok(())
    }
}

/// Decodes a streamed completion into its message, finish reason, usage and the chunk that
/// named the finish reason. A failure carries
/// the event Battersea was handling as native detail and the tool calls the stream had begun as
/// partial output.
async fn decode_stream(
    provider: &str,
    response: reqwest::Response,
    events: &ToolEventSender,
    begun: &BegunTools,
) -> Result<(Value, String, Value, Value), Failure> {
    take_begun(begun);
    let mut buffer = CompletionBuffer::new(payload::PROVIDER_PAYLOAD_BYTES, begun.clone());
    let mut current = Value::Null;
    match decode_events(provider, response, events, &mut buffer, &mut current).await {
        Ok((finish, usage, terminal)) => {
            let mut message = json!({"role":"assistant","content":buffer.text});
            let tools = take_begun(begun);
            if !tools.is_empty() {
                message["tool_calls"] = json!(tools);
            }
            Ok((message, finish, usage, terminal))
        }
        Err(failure) => {
            let failure = crate::http_payload::about(failure, &current);
            let blocks = take_begun(begun);
            if blocks.is_empty() || !failure.partial.is_absent() {
                return Err(failure);
            }
            Err(failure.with_partial(battersea_model::PartialOutput {
                text: String::new(),
                blocks,
            }))
        }
    }
}

/// Reads the stream's events into `buffer`. `current` holds the event being handled, and is
/// null while the next event is read.
async fn decode_events(
    provider: &str,
    response: reqwest::Response,
    events: &ToolEventSender,
    buffer: &mut CompletionBuffer,
    current: &mut Value,
) -> Result<(String, Value, Value), Failure> {
    let stream = crate::http_payload::bounded_stream(response).eventsource();
    futures_util::pin_mut!(stream);
    let mut finish = String::new();
    let mut terminal = Value::Null;
    let mut usage = Value::Null;
    let mut done = false;
    let mut identified = false;
    loop {
        *current = Value::Null;
        let Some(event) = stream.next().await else {
            break;
        };
        let event = event.map_err(|cause| {
            crate::http_payload::event_stream_failure(
                invalid(provider, "Interrupted completion stream."),
                cause,
            )
        })?;
        if event.data == "[DONE]" {
            done = true;
            break;
        }
        *current = serde_json::from_str(&event.data).map_err(|cause| {
            invalid(provider, "Malformed completion event.")
                .with_native(
                    battersea_model::Reporter::Provider,
                    Value::String(event.data.clone()),
                )
                .caused_by(&cause)
        })?;
        let value = &*current;
        // Every chunk of a completion repeats its identifier.
        if !identified {
            if let Some(event) = crate::retry::identified(value.get("id")) {
                identified = true;
                send_event(events, event).await?;
            }
        }
        if value["usage"].is_object() {
            usage = value["usage"].clone();
        }
        let choices = value["choices"]
            .as_array()
            .ok_or_else(|| invalid(provider, "Missing stream choices."))?;
        if choices.is_empty() {
            continue;
        }
        if choices.len() != 1 || choices[0]["index"] != 0 {
            return Err(invalid(provider, "Unexpected completion choice."));
        }
        if !finish.is_empty() {
            return Err(invalid(
                provider,
                "Completion content followed its terminal choice.",
            ));
        }
        let delta = &choices[0]["delta"];
        if !delta.is_object()
            || (!delta["role"].is_null() && delta["role"] != "assistant")
            || (!delta["content"].is_null() && !delta["content"].is_string())
            || (!delta["tool_calls"].is_null() && !delta["tool_calls"].is_array())
        {
            return Err(invalid(provider, "Malformed completion delta."));
        }
        if delta
            .as_object()
            .unwrap()
            .keys()
            .any(|key| !matches!(key.as_str(), "role" | "content" | "tool_calls" | "refusal"))
        {
            return Err(invalid(provider, "Unsupported completion delta field."));
        }
        if !delta["refusal"].is_null() {
            return Err(terminal_failure(
                provider,
                StopClass::Refusal,
                value.clone(),
                buffer.text.clone(),
            ));
        }
        if let Some(part) = delta["content"].as_str() {
            buffer.push_text(part, provider)?;
            send_event(
                events,
                EngineTextStreamEvent::TextDelta { text: part.into() },
            )
            .await?;
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                buffer.push_tool(call, provider)?;
            }
        }
        if let Some(reason) = choices[0]["finish_reason"].as_str() {
            if !finish.is_empty() {
                return Err(invalid(provider, "Repeated completion finish."));
            }
            finish = reason.into();
            terminal = value.clone();
        }
    }
    if !done || finish.is_empty() {
        return Err(invalid(
            provider,
            "Completion stream ended before its terminal event.",
        ));
    }
    Ok((finish, usage, terminal))
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletionCheckpoint {
    version: u32,
    binding: ConversationBinding,
    request_revision: String,
    messages: Vec<Value>,
    usage: Value,
}
fn completion_usage(usage: &Value) -> Option<EngineTokenUsage> {
    usage.is_object().then(|| EngineTokenUsage {
        turn_index: 0,
        input_tokens: usage["prompt_tokens"].as_u64(),
        output_tokens: usage["completion_tokens"].as_u64(),
        total_tokens: usage["total_tokens"].as_u64(),
        cached_input_tokens: usage["prompt_tokens_details"]["cached_tokens"].as_u64(),
        cache_write_input_tokens: usage["prompt_tokens_details"]["cache_write_tokens"].as_u64(),
        reasoning_output_tokens: usage["completion_tokens_details"]["reasoning_tokens"].as_u64(),
    })
}
fn validate_completion_events(
    provider: &str,
    request: &ConversationRequest,
    checkpoint: &CompletionCheckpoint,
    events: &[EngineTextStreamEvent],
) -> Result<(), Failure> {
    let message = checkpoint.messages.last().expect("validated transcript");
    let mut text = String::new();
    let mut native = 0;
    let mut usage = None;
    let mut structured = None;
    for event in events {
        match event {
            EngineTextStreamEvent::MessageStart { .. }
            | EngineTextStreamEvent::MessageStop { .. } => (),
            EngineTextStreamEvent::TextDelta { text: part } => text.push_str(part),
            EngineTextStreamEvent::TokenUsage { usage: value } if usage.is_none() => {
                let mut value = *value;
                value.turn_index = 0;
                usage = Some(value);
            }
            EngineTextStreamEvent::StructuredOutput { value } if structured.is_none() => {
                structured = Some(value)
            }
            EngineTextStreamEvent::ContentBlock { block } => {
                let payload = match block {
                    ContentBlock::Native {
                        provider: owner,
                        payload,
                    } if owner == provider => payload,
                    ContentBlock::NativeV2 { origin, payload }
                        if origin == &checkpoint.binding.origin =>
                    {
                        payload
                    }
                    _ => return Err(invalid(provider, "Unexpected retained completion content.")),
                };
                if payload != message {
                    return Err(invalid(
                        provider,
                        "Native event differs from the retained response.",
                    ));
                }
                native += 1;
            }
            _ => return Err(invalid(provider, "Unexpected retained completion event.")),
        }
    }
    if native != 1
        || text != message["content"].as_str().unwrap_or("")
        || usage != completion_usage(&checkpoint.usage)
    {
        return Err(invalid(
            provider,
            "Completion events differ from the retained response.",
        ));
    }
    let format = if completion_calls(provider, message)?.is_empty() {
        request.shared.chat.response_format.as_ref()
    } else {
        None
    };
    match (format, structured) {
        (Some(format), Some(value)) if &format.parse(provider, &text)? == value => (),
        (None, None) => (),
        _ => {
            return Err(invalid(
                provider,
                "Structured event is missing or differs from the retained response.",
            ))
        }
    }
    Ok(())
}
fn completion_calls(provider: &str, message: &Value) -> Result<Vec<EngineLocalToolCall>, Failure> {
    let mut calls = Vec::new();
    if !message["tool_calls"].is_null() && !message["tool_calls"].is_array() {
        return Err(invalid(provider, "Malformed completion tool calls."));
    }
    if let Some(items) = message["tool_calls"].as_array() {
        for call in items {
            if call["type"] != "function" {
                return Err(invalid(provider, "Unsupported completion tool type."));
            }
            let arguments = call["function"]["arguments"]
                .as_str()
                .and_then(|s| serde_json::from_str(s).ok());
            calls.push(decode_tool_call(
                provider,
                call.get("id"),
                call["function"].get("name"),
                arguments,
            )?);
        }
    }
    Ok(calls)
}
fn retain_event(
    provider: &str,
    events: &mut Vec<EngineTextStreamEvent>,
    retained: &mut usize,
    identifiers: &mut crate::retry::Identifiers,
    event: EngineTextStreamEvent,
) -> Result<(), Failure> {
    // The opened response is an observation of the exchange, not part of the durable turn.
    if identifiers.note(&event) {
        return Ok(());
    }
    *retained = retained.saturating_add(payload::check_payload(&event, provider)?);
    if *retained > payload::PROVIDER_PAYLOAD_BYTES {
        return Err(invalid(
            provider,
            "Durable event buffer exceeds its byte limit.",
        ));
    }
    events.push(event);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_encoded_size(buffer: &CompletionBuffer) {
        assert_eq!(
            buffer.budget.encoded_bytes,
            serde_json::to_vec(&(&buffer.text, &buffer.tools))
                .unwrap()
                .len()
        );
    }

    #[test]
    fn stream_budget_counts_escaping_and_each_tool_map_envelope() {
        let mut buffer =
            CompletionBuffer::new(payload::PROVIDER_PAYLOAD_BYTES, BegunTools::default());
        assert_encoded_size(&buffer);
        for part in ["plain", "\"\\\n\r\t\u{0008}\u{000c}\0", "\u{001f}é🦀", ""] {
            buffer.push_text(part, "test").unwrap();
            assert_encoded_size(&buffer);
        }
        for index in [0, 10, u64::MAX] {
            for call in [
                json!({"index":index,"type":"function","id":"call-\"","function":{"name":"ec\\ho","arguments":"{\"value\":\""}}),
                json!({"index":index,"id":"end","function":{"name":"é","arguments":"\n\0🦀\"}"}}),
                json!({"index":index,"function":{"arguments":""}}),
            ] {
                buffer.push_tool(&call, "test").unwrap();
                assert_encoded_size(&buffer);
            }
        }
    }

    #[test]
    fn stream_budget_accepts_the_limit_and_refuses_growth_before_retaining_it() {
        let call = json!({"index":10,"id":"call","function":{"name":"echo","arguments":"{\"value\":\"é\\\n\"}"}});
        let mut reference =
            CompletionBuffer::new(payload::PROVIDER_PAYLOAD_BYTES, BegunTools::default());
        reference.push_text("answer\n", "test").unwrap();
        reference.push_tool(&call, "test").unwrap();
        let limit = reference.budget.encoded_bytes;
        let mut exact = CompletionBuffer::new(limit, BegunTools::default());
        exact.push_text("answer\n", "test").unwrap();
        exact.push_tool(&call, "test").unwrap();
        assert_encoded_size(&exact);
        assert!(exact.push_text("\0", "test").is_err());
        assert!(exact.push_tool(&json!({"index":0}), "test").is_err());
        assert!(exact
            .push_tool(&json!({"index":10,"function":{"arguments":"\""}}), "test")
            .is_err());
        assert_eq!(exact.budget.encoded_bytes, limit);
        assert_eq!(exact.text, reference.text);
        assert_eq!(
            *exact.tools.lock().unwrap(),
            *reference.tools.lock().unwrap()
        );

        let mut smaller = CompletionBuffer::new(limit - 1, BegunTools::default());
        smaller.push_text("answer\n", "test").unwrap();
        assert!(smaller.push_tool(&call, "test").is_err());
        assert_encoded_size(&smaller);
        assert!(smaller.budget.encoded_bytes < limit);
    }

    #[test]
    fn fragmented_text_and_tool_arguments_append_to_the_retained_buffers() {
        let mut buffer =
            CompletionBuffer::new(payload::PROVIDER_PAYLOAD_BYTES, BegunTools::default());
        let call = json!({"index":0,"function":{"arguments":"é\n\""}});
        for _ in 0..20_000 {
            buffer.push_text("text", "test").unwrap();
            buffer.push_tool(&call, "test").unwrap();
        }
        assert_eq!(buffer.text, "text".repeat(20_000));
        assert_eq!(
            buffer.tools.lock().unwrap()[&0]["function"]["arguments"],
            "é\n\"".repeat(20_000)
        );
        assert_encoded_size(&buffer);
    }
}
