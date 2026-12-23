//! Copyright (c) Scott A Dixon
//! Responses checkpoints retain native evidence and derive durable observations.
use super::*;
use battersea_model::{
    adapter::payload::check_payload, configuration_digest, ContentBlock, ConversationBinding,
    ConversationRequest, ConversationToolResult, ConversationTurn, ErrorKind, StopClass, ToolCode,
};
use serde::{Deserialize, Serialize};

mod background;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    version: u32,
    binding: ConversationBinding,
    request_revision: String,
    /// Exact input sent for this turn, including the preceding tool-result projections.
    input: Vec<Value>,
    response: Value,
    /// When the step that created a background response began, on the adapter's clock. The
    /// checkpoint of a pending response states it, and the step that retrieves the response
    /// complete times the turn from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    started_at: Option<String>,
}

fn durable_includes(request: &ConversationRequest) -> Vec<&'static str> {
    let mut include = vec!["reasoning.encrypted_content"];
    if request.shared.chat.logprobs == Some(true) || request.shared.chat.top_logprobs.is_some() {
        include.push("message.output_text.logprobs");
    }
    include
}

fn invalid(message: &'static str) -> Failure {
    Failure::invalid_response("openai", message)
}

/// Attaches the text a durable turn's stream delivered before the failure that ended the stream.
fn with_held_text(mut failure: Failure, text: String) -> Failure {
    if text.is_empty() {
        return failure;
    }
    match &mut failure.partial {
        battersea_model::Detail::Present(partial) if partial.text.is_empty() => {
            partial.text = text;
        }
        battersea_model::Detail::Absent => {
            failure = failure.with_partial(battersea_model::PartialOutput {
                text,
                blocks: vec![],
            });
        }
        _ => {}
    }
    failure
}

fn decode(state: &Value) -> Result<Checkpoint, Failure> {
    check_payload(state, "openai")?;
    serde_json::from_value(state.clone())
        .map_err(|cause| invalid("Invalid Responses checkpoint.").caused_by(&cause))
}

impl OpenAiEngineAdapter {
    pub(super) fn validate_durable_request(
        &self,
        request: &ConversationRequest,
        state: Option<&Value>,
    ) -> Result<ConversationBinding, Failure> {
        super::super::validate_chat_request(&self.backend, &request.to_request())?;
        if (self.background && self.background_mode != "poll")
            || (!self.background && !request.shared.chat.stream)
        {
            return Err(Failure::new(
                &self.backend.provider,
                "Durable Responses continuation requires foreground streaming or background polling.",
                ErrorKind::InvalidRequest,
            )
            .with_tool_code(ToolCode::UnsupportedToolContinuation));
        }
        if request.shared.chat.context_overflow != EngineContextOverflow::Error {
            return Err(Failure::new(
                &self.backend.provider,
                "Durable Responses continuation requires contextOverflow=error.",
                ErrorKind::InvalidRequest,
            ));
        }
        let binding = ConversationBinding {
            origin: self
                .backend
                .binding
                .as_ref()
                .ok_or_else(|| invalid("Missing Responses binding."))?
                .origin(),
            configuration_revision: configuration_digest(
                &serde_json::to_value(&self.backend).expect("safe backend"),
            ),
            timeout_ms: self
                .backend
                .options
                .timeout_ms
                .ok_or_else(|| invalid("Missing Responses timeout."))?
                .min(if self.background {
                    self.background_max_wait_ms
                } else {
                    u64::MAX
                }),
        };
        let original =
            crate::content::messages("openai", &self.backend.provider, &request.shared.messages)?;
        if let Some(state) = state {
            let checkpoint = decode(state)?;
            if checkpoint.version != 2
                || checkpoint.binding != binding
                || checkpoint.request_revision
                    != configuration_digest(&serde_json::to_value(request).expect("request"))
                || !checkpoint.input.starts_with(&original)
            {
                return Err(invalid(
                    "Responses checkpoint does not match its request and binding.",
                ));
            }
            response_events(
                &self.backend.provider,
                &binding.origin,
                request,
                &checkpoint.response,
                false,
            )?;
        }
        Ok(binding)
    }

    fn continuation_input(
        &self,
        request: &ConversationRequest,
        previous: Option<&Value>,
        results: &[ConversationToolResult],
    ) -> Result<Vec<Value>, Failure> {
        let (mut input, calls) = if let Some(state) = previous {
            self.validate_durable_request(request, Some(state))?;
            let checkpoint = decode(state)?;
            let calls = collect_openai_function_calls(&checkpoint.response)?;
            if calls.is_empty() {
                return Err(invalid("Completed Responses turn cannot continue."));
            }
            let mut input = checkpoint.input;
            input.extend(
                checkpoint.response["output"]
                    .as_array()
                    .expect("validated output")
                    .iter()
                    .cloned(),
            );
            (input, calls)
        } else {
            (
                crate::content::messages(
                    "openai",
                    &self.backend.provider,
                    &request.shared.messages,
                )?,
                vec![],
            )
        };
        if calls.len() != results.len()
            || calls.iter().zip(results).any(|(call, result)| {
                call.id != result.call.id
                    || call.name != super::super::local_tool_name(&result.call.name)
                    || call.arguments != result.call.arguments
            })
        {
            return Err(invalid(
                "Responses results differ from the retained call batch.",
            ));
        }
        for result in results {
            input.push(
                json!({"type":"function_call_output", "call_id":result.call.id,
                "output":result.result.provider_content()?.to_string()}),
            );
        }
        check_payload(&input, "openai")?;
        Ok(input)
    }

    pub(super) fn validate_durable_turn(
        &self,
        request: &ConversationRequest,
        previous: Option<&Value>,
        results: &[ConversationToolResult],
        turn: &ConversationTurn,
    ) -> Result<ConversationBinding, Failure> {
        check_payload(turn, "openai")?;
        let binding = self.validate_durable_request(request, Some(&turn.state))?;
        let checkpoint = decode(&turn.state)?;
        if checkpoint.input != self.continuation_input(request, previous, results)? {
            return Err(invalid(
                "Responses transcript differs from its predecessor and recorded results.",
            ));
        }
        let calls = collect_openai_function_calls(&checkpoint.response)?;
        if calls.len() != turn.calls.len()
            || calls.iter().zip(&turn.calls).any(|(a, b)| {
                a.id != b.id
                    || a.name != super::super::local_tool_name(&b.name)
                    || a.arguments != b.arguments
            })
        {
            return Err(invalid(
                "Responses calls differ from the retained response.",
            ));
        }
        let expected = response_events(
            &self.backend.provider,
            &binding.origin,
            request,
            &checkpoint.response,
            true,
        )?;
        let mut actual = turn.events.clone();
        for event in &mut actual {
            match event {
                EngineTextStreamEvent::MessageStart { turn_index } => *turn_index = 0,
                EngineTextStreamEvent::ContentBlock {
                    block: ContentBlock::Native { origin, .. },
                } if origin != &binding.origin => {
                    return Err(invalid("Responses event belongs to another binding."));
                }
                _ => (),
            }
        }
        // A turn the registry reported states its usage in the report.
        if battersea_model::split_usage(&actual) != battersea_model::split_usage(&expected) {
            return Err(invalid(
                "Responses events differ from retained provider evidence.",
            ));
        }
        Ok(binding)
    }

    pub(super) async fn durable_turn(
        &self,
        request: ConversationRequest,
        state: Option<Value>,
        results: Vec<ConversationToolResult>,
    ) -> Result<ConversationTurn, Failure> {
        if self.background {
            return Err(Failure::new(
                &self.backend.provider,
                "Background Responses requires the durable step interface.",
                ErrorKind::InvalidRequest,
            )
            .with_tool_code(ToolCode::UnsupportedToolContinuation));
        }
        let binding = self.validate_durable_request(&request, state.as_ref())?;
        let input = self.continuation_input(&request, state.as_ref(), &results)?;
        let runtime = request.to_request();
        let mut body = build_local_tool_body(&self.backend, &runtime, json!(input));
        body["include"] = json!(durable_includes(&request));
        check_payload(&body, "openai")?;
        emit_request(
            self.logger.as_ref(),
            &self.context,
            &request.shared,
            None,
            Some(body.clone()),
        )
        .await;
        let conversation = OpenAiToolConversation {
            http_client: self.http_client.clone(),
            base_url: self.base_url.clone(),
            backend: self.backend.clone(),
            logger: self.logger.clone(),
            clock: self.clock.clone(),
            context: self.context.clone(),
            input: vec![],
            transport: OpenAiTurnTransport::Stream {
                idle_ms: self.stream_idle_timeout_ms,
            },
        };
        let (tx, mut rx) = mpsc::channel(1);
        let work = conversation.stream_turn(
            &body,
            request.shared.operation,
            &tx,
            self.stream_idle_timeout_ms,
        );
        tokio::pin!(work);
        // The stream announces the identifiers; the completed response names its own.
        let mut identifiers = crate::retry::Identifiers::default();
        // A durable turn delivers its text with the completed turn, so text streamed before a
        // failure is held output.
        let mut text = String::new();
        let mut note = |event: &EngineTextStreamEvent,
                        identifiers: &mut crate::retry::Identifiers| {
            if let EngineTextStreamEvent::TextDelta { text: delta } = event {
                text.push_str(delta);
            }
            identifiers.note(event);
        };
        let response = loop {
            tokio::select! {
                result = &mut work => break result,
                Some(event) = rx.recv() => match event {
                    Ok(event) => note(&event, &mut identifiers),
                    Err(failure) => break Err(failure),
                },
            }
        };
        // The turn can end with its last event still in the channel.
        while let Ok(Ok(event)) = rx.try_recv() {
            note(&event, &mut identifiers);
        }
        let turn = match response {
            Ok(response) => {
                identifiers.name(response.get("id"));
                self.completed_turn(&request, binding, input, response, true)
                    .await
            }
            Err(failure) => Err(with_held_text(failure, text)),
        };
        match turn {
            Ok(mut turn) => {
                identifiers.announce(&mut turn.events);
                Ok(turn)
            }
            Err(failure) => Err(identifiers.stamp(failure)),
        }
    }

    async fn completed_turn(
        &self,
        request: &ConversationRequest,
        binding: ConversationBinding,
        input: Vec<Value>,
        response: Value,
        streaming: bool,
    ) -> Result<ConversationTurn, Failure> {
        // The completed native response determines durable events; partial stream observations
        // remain diagnostics and cannot disagree with restored output.
        let about = |failure| crate::http_payload::about(failure, &response);
        let events = response_events(
            &self.backend.provider,
            &binding.origin,
            request,
            &response,
            false,
        )
        .map_err(about)?;
        let calls = collect_openai_function_calls(&response).map_err(about)?;
        emit_response(
            self.logger.as_ref(),
            &self.context,
            request.shared.operation,
            200,
            EngineAdapterResponseDetail {
                ok: true,
                request_id: None,
                response_id: response["id"].as_str().map(ToOwned::to_owned),
                output_chars: Some(
                    events
                        .iter()
                        .filter_map(|event| match event {
                            EngineTextStreamEvent::TextDelta { text } => Some(text.chars().count()),
                            _ => None,
                        })
                        .sum(),
                ),
                usage: response.get("usage").cloned(),
                streaming: Some(streaming),
                stop_reason: None,
            },
        )
        .await;
        let checkpoint = Checkpoint {
            version: 2,
            started_at: None,
            binding,
            request_revision: configuration_digest(
                &serde_json::to_value(request).expect("request"),
            ),
            input,
            response,
        };
        let turn = ConversationTurn {
            state: serde_json::to_value(checkpoint).expect("checkpoint"),
            calls,
            events,
        };
        check_payload(&turn, "openai")?;
        Ok(turn)
    }
}

/// Project completed native evidence in a fixed order. The registry adds final structured output.
fn response_events(
    provider: &str,
    origin: &battersea_model::ProviderContentOrigin,
    request: &ConversationRequest,
    response: &Value,
    structured: bool,
) -> Result<Vec<EngineTextStreamEvent>, Failure> {
    // Recovery admits the same native schema as the live stream without reserialising it.
    serde_json::from_value::<async_openai::types::responses::Response>(response.clone())
        .map_err(|cause| invalid("Invalid native Responses response.").caused_by(&cause))?;
    if response["status"] == "incomplete" || !response["incomplete_details"].is_null() {
        // The response and the text it holds travel with the failure.
        return Err(battersea_model::terminal_failure(
            provider,
            StopClass::Length,
            response.clone(),
            read_openai_output_text(response),
        ));
    }
    if response["status"] != "completed" || !response["error"].is_null() {
        return Err(invalid("Responses turn is not successfully completed."));
    }
    let output = response["output"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| invalid("Responses turn has no output items."))?;
    let mut text = String::new();
    let mut reasoning = String::new();
    for item in output {
        if !item["status"].is_null() && item["status"] != "completed" {
            return Err(invalid("Responses output item is incomplete."));
        }
        match item["type"].as_str() {
            Some("message") if item["role"] == "assistant" => {
                for block in item["content"]
                    .as_array()
                    .ok_or_else(|| invalid("Invalid Responses message content."))?
                {
                    if block["type"] == "refusal" {
                        return Err(battersea_model::terminal_failure(
                            provider,
                            StopClass::Refusal,
                            response.clone(),
                            String::new(),
                        ));
                    }
                    if block["type"] != "output_text" {
                        return Err(invalid("Responses output contains unsupported content."));
                    }
                    text.push_str(
                        block["text"]
                            .as_str()
                            .ok_or_else(|| invalid("Invalid Responses text."))?,
                    );
                }
            }
            Some("reasoning") => {
                for block in item["summary"]
                    .as_array()
                    .ok_or_else(|| invalid("Invalid Responses reasoning summary."))?
                {
                    if block["type"] != "summary_text" {
                        return Err(invalid("Unsupported Responses reasoning summary."));
                    }
                    reasoning.push_str(
                        block["text"]
                            .as_str()
                            .ok_or_else(|| invalid("Invalid Responses reasoning text."))?,
                    );
                }
            }
            Some("function_call") if item["arguments"].is_string() => (),
            _ => return Err(invalid("Unsupported Responses output item.")),
        }
    }
    if !response["output_text"].is_null() && response["output_text"] != text {
        return Err(invalid(
            "Responses text disagrees with its native output items.",
        ));
    }
    let calls = collect_openai_function_calls(response)?;
    super::super::tool_loop::validate_tool_calls(provider, &request.to_request(), &calls)?;
    if calls.is_empty() && text.trim().is_empty() {
        return Err(invalid("Responses final turn has no output text."));
    }
    let mut events = vec![EngineTextStreamEvent::MessageStart { turn_index: 0 }];
    if !reasoning.is_empty() {
        events.push(EngineTextStreamEvent::ReasoningDelta { text: reasoning });
    }
    for item in output {
        events.push(EngineTextStreamEvent::ContentBlock {
            block: ContentBlock::Native {
                origin: origin.clone(),
                payload: item.clone(),
            },
        });
    }
    if let Some(usage) = extract_token_usage(response) {
        events.push(EngineTextStreamEvent::TokenUsage { usage });
    }
    if !text.is_empty() {
        events.push(EngineTextStreamEvent::TextDelta { text: text.clone() });
    }
    if calls.is_empty() {
        if let Some(format) = &request.shared.chat.response_format {
            let value = format.parse(provider, &text)?;
            if structured {
                events.push(EngineTextStreamEvent::StructuredOutput { value });
            }
        }
    }
    events.push(EngineTextStreamEvent::MessageStop {
        class: if calls.is_empty() {
            StopClass::Complete
        } else {
            StopClass::ToolUse
        },
        native: serde_json::Value::Null,
    });
    Ok(events)
}
