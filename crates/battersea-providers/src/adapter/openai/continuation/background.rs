//! Copyright (c) Scott A Dixon
//! Explicit operations on a retained background response; the host owns its lifetime.
use super::*;
use battersea_model::{ConversationCommand, ConversationStep};

/// The timing of a background response from the step that created it to the step that
/// retrieved it complete. The steps may run in different processes, so the timing is the
/// difference of their wall times. The adapter saw the response only by polling, so the time
/// is one phase outside model processing.
fn since_creation(
    started_at: &str,
    finished: jiff::Timestamp,
) -> Result<battersea_model::Timing, Failure> {
    let started: jiff::Timestamp = started_at
        .parse()
        .map_err(|cause| invalid("Invalid Responses checkpoint.").caused_by(&cause))?;
    let elapsed_ms =
        u64::try_from(finished.as_millisecond() - started.as_millisecond()).unwrap_or(0);
    let finished_at = battersea_model::clock::rfc3339(finished);
    Ok(battersea_model::Timing {
        started_at: started_at.to_owned(),
        finished_at: finished_at.clone(),
        elapsed_ms,
        model_processing_ms: None,
        phases: vec![battersea_model::TimingPhase {
            name: "background response".into(),
            started_at: started_at.to_owned(),
            finished_at,
            duration_ms: elapsed_ms,
            category: "poll-wait".into(),
            included_in_model_processing: false,
        }],
    })
}

fn native_response(response: &Value) -> Result<(), Failure> {
    check_payload(response, "openai")?;
    serde_json::from_value::<async_openai::types::responses::Response>(response.clone())
        .map_err(|cause| invalid("Invalid background Responses response.").caused_by(&cause))?;
    if response["background"] != true
        || response["id"]
            .as_str()
            .is_none_or(|id| id.trim().is_empty())
    {
        return Err(invalid("Missing background response identity."));
    }
    Ok(())
}

impl OpenAiEngineAdapter {
    fn retrieve_durable_response(
        &self,
        request: &ConversationRequest,
        id: &str,
    ) -> reqwest::RequestBuilder {
        let query: Vec<_> = durable_includes(request)
            .into_iter()
            .map(|field| ("include[]", field))
            .collect();
        self.http_client
            .get(format!("{}/responses/{id}", self.base_url))
            .query(&query)
    }

    fn pending_checkpoint(
        &self,
        request: &ConversationRequest,
        previous: Option<&Value>,
        results: &[ConversationToolResult],
        state: &Value,
    ) -> Result<Checkpoint, Failure> {
        let binding = self.validate_durable_request(request, previous)?;
        let checkpoint = decode(state)?;
        native_response(&checkpoint.response)?;
        if !self.background
            || checkpoint.version != 2
            || checkpoint.started_at.is_none()
            || checkpoint.binding != binding
            || checkpoint.request_revision
                != configuration_digest(&serde_json::to_value(request).expect("request"))
            || checkpoint.input != self.continuation_input(request, previous, results)?
            || !matches!(
                checkpoint.response["status"].as_str(),
                Some("queued" | "in_progress")
            )
            || !checkpoint.response["error"].is_null()
            || !checkpoint.response["incomplete_details"].is_null()
        {
            return Err(invalid(
                "Background response does not match its retained request.",
            ));
        }
        Ok(checkpoint)
    }

    pub(crate) fn validate_durable_step(
        &self,
        request: &ConversationRequest,
        previous: Option<&Value>,
        results: &[ConversationToolResult],
        command: &ConversationCommand,
        step: &ConversationStep,
    ) -> Result<ConversationBinding, Failure> {
        let binding = self.validate_durable_request(request, previous)?;
        let pending = match command {
            ConversationCommand::Start => None,
            ConversationCommand::Poll { state } | ConversationCommand::Cancel { state } => {
                Some(self.pending_checkpoint(request, previous, results, state)?)
            }
        };
        match (command, step) {
            (
                ConversationCommand::Start | ConversationCommand::Poll { .. },
                ConversationStep::Completed { turn },
            ) => {
                self.validate_durable_turn(request, previous, results, turn)?;
                if self.background {
                    let checkpoint = decode(&turn.state)?;
                    native_response(&checkpoint.response)?;
                    if pending
                        .as_ref()
                        .is_some_and(|p| p.response["id"] != checkpoint.response["id"])
                    {
                        return Err(invalid("Background response identity changed."));
                    }
                }
            }
            (
                ConversationCommand::Start | ConversationCommand::Poll { .. },
                ConversationStep::Pending { state },
            ) => {
                self.pending_checkpoint(request, previous, results, state)?;
                if let ConversationCommand::Poll { state: known } = command {
                    if state != known {
                        return Err(invalid("Background response handle changed."));
                    }
                }
            }
            (ConversationCommand::Cancel { .. }, ConversationStep::Cancelled { state }) => {
                native_response(state)?;
                if state["id"] != pending.expect("cancel handle").response["id"]
                    || !is_terminal_background_status(state["status"].as_str().unwrap_or_default())
                {
                    return Err(invalid(
                        "Background cancellation did not confirm a terminal response.",
                    ));
                }
            }
            _ => return Err(invalid("Invalid background response transition.")),
        }
        Ok(binding)
    }

    pub(crate) async fn durable_step(
        &self,
        request: ConversationRequest,
        previous: Option<Value>,
        results: Vec<ConversationToolResult>,
        command: ConversationCommand,
    ) -> Result<ConversationStep, Failure> {
        let mut identifiers = crate::retry::Identifiers::default();
        let mut response = Value::Null;
        let mut timing = None;
        let step = self
            .identified_step(
                request,
                previous,
                results,
                command,
                &mut identifiers,
                &mut response,
                &mut timing,
            )
            .await;
        match step {
            Ok(mut step) => {
                if let ConversationStep::Completed { turn } = &mut step {
                    identifiers.announce(&mut turn.events);
                    if let Some(timing) = timing {
                        turn.events
                            .push(EngineTextStreamEvent::RequestFinished { timing });
                    }
                }
                Ok(step)
            }
            Err(failure) => Err(crate::http_payload::about(
                identifiers.stamp(failure),
                &response,
            )),
        }
    }

    /// Runs one step, recording in `identifiers` what the provider's response names, in
    /// `received` the response itself and in `timing` the timing of a response a poll
    /// retrieved complete.
    #[allow(clippy::too_many_arguments)]
    async fn identified_step(
        &self,
        request: ConversationRequest,
        previous: Option<Value>,
        results: Vec<ConversationToolResult>,
        command: ConversationCommand,
        identifiers: &mut crate::retry::Identifiers,
        received: &mut Value,
        timing: &mut Option<battersea_model::Timing>,
    ) -> Result<ConversationStep, Failure> {
        let began = battersea_model::clock::utc_now(self.clock.as_ref());
        let binding = self.validate_durable_request(&request, previous.as_ref())?;
        if !self.background {
            return match command {
                ConversationCommand::Start => self
                    .durable_turn(request, previous, results)
                    .await
                    .map(|turn| ConversationStep::Completed { turn }),
                _ => Err(invalid("Foreground response has no remote continuation.")),
            };
        }
        let input = self.continuation_input(&request, previous.as_ref(), &results)?;
        let headers = build_openai_headers(&self.backend)?;
        let (http, pending) = match &command {
            ConversationCommand::Start => {
                let mut body = to_background_body(build_local_tool_body(
                    &self.backend,
                    &request.to_request(),
                    json!(input),
                ));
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
                (
                    self.http_client
                        .post(format!("{}/responses", self.base_url))
                        .headers(headers)
                        .json(&body),
                    None,
                )
            }
            ConversationCommand::Poll { state } | ConversationCommand::Cancel { state } => {
                let pending =
                    self.pending_checkpoint(&request, previous.as_ref(), &results, state)?;
                let id =
                    crate::connection::segment(pending.response["id"].as_str().expect("identity"));
                let url = format!("{}/responses/{id}", self.base_url);
                let http = if matches!(command, ConversationCommand::Cancel { .. }) {
                    self.http_client.post(format!("{url}/cancel"))
                } else {
                    battersea_model::clock::sleep(
                        self.clock.as_ref(),
                        std::time::Duration::from_millis(self.background_poll_interval_ms),
                    )
                    .await;
                    self.retrieve_durable_response(&request, &id)
                };
                emit_request(
                    self.logger.as_ref(),
                    &self.context,
                    &request.shared,
                    None,
                    None,
                )
                .await;
                (http.headers(headers), Some(pending))
            }
        };
        let sent = crate::retry::send(
            http,
            &self.backend,
            self.logger.as_ref(),
            self.clock.as_ref(),
        )
        .await;
        let response: Value = match sent {
            Ok(response) => {
                *identifiers = crate::retry::Identifiers::of(&response);
                response.bounded_json().await.map_err(|cause| {
                    invalid("Invalid background response payload.").with_cause(cause)
                })?
            }
            Err(error)
                if matches!(command, ConversationCommand::Cancel { .. })
                    && matches!(error.exchange.status, Some(400 | 409)) =>
            {
                // A response can finish between the last retrieval and cancellation.
                let id = crate::connection::segment(
                    pending.as_ref().expect("cancel handle").response["id"]
                        .as_str()
                        .expect("identity"),
                );
                let retrieved = crate::retry::send(
                    self.retrieve_durable_response(&request, &id)
                        .headers(build_openai_headers(&self.backend)?),
                    &self.backend,
                    self.logger.as_ref(),
                    self.clock.as_ref(),
                )
                .await?;
                *identifiers = crate::retry::Identifiers::of(&retrieved);
                let response: Value = retrieved.bounded_json().await.map_err(|cause| {
                    invalid("Invalid background response payload.").with_cause(cause)
                })?;
                let step = ConversationStep::Cancelled {
                    state: response.clone(),
                };
                self.validate_durable_step(&request, previous.as_ref(), &results, &command, &step)
                    .map_err(|_invalid_step| error)?;
                response
            }
            Err(error) => return Err(error),
        };
        identifiers.name(response.get("id"));
        received.clone_from(&response);
        native_response(&response)?;
        if pending
            .as_ref()
            .is_some_and(|p| p.response["id"] != response["id"])
        {
            return Err(invalid("Background response identity changed."));
        }
        let status = response["status"].as_str().unwrap_or_default();
        let step = if matches!(command, ConversationCommand::Cancel { .. }) {
            ConversationStep::Cancelled {
                state: response.clone(),
            }
        } else if matches!(status, "queued" | "in_progress") {
            if !response["error"].is_null() || !response["incomplete_details"].is_null() {
                return Err(invalid(
                    "Pending background response contains terminal details.",
                ));
            }
            let state = match &command {
                ConversationCommand::Poll { state } => state.clone(),
                _ => serde_json::to_value(Checkpoint {
                    version: 2,
                    started_at: Some(battersea_model::clock::rfc3339(began)),
                    binding: binding.clone(),
                    request_revision: configuration_digest(
                        &serde_json::to_value(&request).expect("request"),
                    ),
                    input,
                    response: response.clone(),
                })
                .expect("checkpoint"),
            };
            ConversationStep::Pending { state }
        } else {
            finalize_background_response(response.clone(), status)?;
            if let Some(started_at) = pending.as_ref().and_then(|p| p.started_at.as_deref()) {
                *timing = Some(since_creation(
                    started_at,
                    battersea_model::clock::utc_now(self.clock.as_ref()),
                )?);
            }
            return self
                .completed_turn(&request, binding, input, response, false)
                .await
                .map(|turn| ConversationStep::Completed { turn });
        };
        self.validate_durable_step(&request, previous.as_ref(), &results, &command, &step)?;
        emit_response(
            self.logger.as_ref(),
            &self.context,
            request.shared.operation,
            200,
            EngineAdapterResponseDetail {
                ok: true,
                request_id: None,
                response_id: response["id"].as_str().map(ToOwned::to_owned),
                output_chars: None,
                usage: response.get("usage").cloned(),
                streaming: Some(false),
                stop_reason: None,
            },
        )
        .await;
        Ok(step)
    }
}
