//! Explicit provider registration. Construction and admission perform no provider I/O.
use crate::{adapter::*, media::*, Clock, ErrorKind, Failure};
use async_trait::async_trait;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

type ChatFactory = dyn Fn(
        EngineBackendConfig,
        Option<Arc<dyn EngineAdapterLogger>>,
        Arc<dyn Clock>,
    ) -> Result<Arc<dyn EngineAdapter>, Failure>
    + Send
    + Sync;
type MediaFactory = dyn Fn(MediaBackendConfig, Arc<dyn Clock>) -> Result<Arc<dyn MediaGenerationAdapter>, Failure>
    + Send
    + Sync;
type EmbeddingFactory = dyn Fn(
        &crate::EmbeddingBackendConfig,
        Arc<dyn Clock>,
    ) -> Result<Arc<dyn crate::EmbeddingAdapter>, Failure>
    + Send
    + Sync;
type MediaPrepare = dyn Fn(&MediaBackendConfig, MediaRenderRequest) -> Result<PreparedMediaRequest, Failure>
    + Send
    + Sync;

#[derive(Clone)]
pub struct ChatProvider {
    pub content: crate::ContentCapabilities,
    pub factory: Arc<ChatFactory>,
    pub parameters: Vec<String>,
    pub background_modes: Vec<String>,
}
#[derive(Clone)]
pub struct MediaProvider {
    pub factory: Arc<MediaFactory>,
    pub prepare: Arc<MediaPrepare>,
    pub parameters: Vec<String>,
    pub capabilities: MediaProviderCapabilities,
    pub accepts_aspect_ratio: fn(&str, &str) -> bool,
    pub accepts_size: fn(&str, &str) -> bool,
}
/// An embedding provider: what makes its adapter from a backend's configuration.
#[derive(Clone)]
pub struct EmbeddingProvider {
    pub factory: Arc<EmbeddingFactory>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaProviderCapabilities {
    pub kinds: Vec<MediaKind>,
    pub references: bool,
    pub negative_prompt: bool,
    pub partial_images: bool,
    pub remote_jobs: bool,
    pub remote_cancellation: bool,
    pub webhooks: bool,
}

#[derive(Default)]
pub struct ProviderRegistry {
    chat: BTreeMap<String, ChatProvider>,
    media: BTreeMap<String, MediaProvider>,
    embedding: BTreeMap<String, EmbeddingProvider>,
}
fn invalid(provider: &str, message: &'static str) -> Failure {
    Failure::new(provider, message, ErrorKind::InvalidRequest)
}
impl ProviderRegistry {
    pub fn register_chat(
        &mut self,
        id: impl Into<String>,
        provider: ChatProvider,
    ) -> Result<(), Failure> {
        let id = id.into();
        if id.trim().is_empty() || self.chat.contains_key(&id) {
            return Err(invalid(&id, "Duplicate or blank chat provider identifier."));
        }
        self.chat.insert(id, provider);
        Ok(())
    }
    pub fn register_media(
        &mut self,
        id: impl Into<String>,
        provider: MediaProvider,
    ) -> Result<(), Failure> {
        let id = id.into();
        if id.trim().is_empty() || self.media.contains_key(&id) {
            return Err(invalid(
                &id,
                "Duplicate or blank media provider identifier.",
            ));
        }
        self.media.insert(id, provider);
        Ok(())
    }
    pub fn register_embedding(
        &mut self,
        id: impl Into<String>,
        provider: EmbeddingProvider,
    ) -> Result<(), Failure> {
        let id = id.into();
        if id.trim().is_empty() || self.embedding.contains_key(&id) {
            return Err(invalid(
                &id,
                "Duplicate or blank embedding provider identifier.",
            ));
        }
        self.embedding.insert(id, provider);
        Ok(())
    }
    /// The identifier of every registered chat provider, in order.
    pub fn chat_provider_ids(&self) -> impl Iterator<Item = &str> {
        self.chat.keys().map(String::as_str)
    }
    pub fn chat_provider(&self, id: &str) -> Result<&ChatProvider, Failure> {
        self.chat
            .get(id)
            .ok_or_else(|| invalid(id, "Chat provider is not registered."))
    }
    pub fn media_provider(&self, id: &str) -> Result<&MediaProvider, Failure> {
        self.media
            .get(id)
            .ok_or_else(|| invalid(id, "Media provider is not registered."))
    }
    pub fn validate_chat_backend(&self, backend: &EngineBackendConfig) -> Result<(), Failure> {
        let provider = self.chat_provider(&backend.provider)?;
        backend
            .capabilities
            .content
            .validate_subset(&provider.content)
            .map_err(|message| {
                invalid(
                    &backend.provider,
                    "Backend declares content the provider does not implement.",
                )
                .caused_by_text(message)
            })?;
        if backend.options.background == Some(true)
            && !backend
                .options
                .background_mode
                .as_ref()
                .is_some_and(|mode| provider.background_modes.contains(mode))
        {
            return Err(invalid(
                &backend.provider,
                "Provider does not implement the configured background mode.",
            ));
        }
        if !backend.enabled || backend.id.trim().is_empty() || backend.model.trim().is_empty() {
            return Err(invalid(
                &backend.provider,
                "Backend must be enabled with an explicit identity and model.",
            ));
        }
        if backend.options.timeout_ms == Some(0)
            || backend.options.stream_idle_timeout_ms == Some(0)
        {
            return Err(invalid(
                &backend.provider,
                "Request deadlines and stream watchdogs must be positive.",
            ));
        }
        for parameter in &backend.capabilities.supported_chat_parameters {
            if !provider.parameters.contains(parameter) {
                return Err(invalid(
                    &backend.provider,
                    "Provider does not implement an advertised parameter.",
                )
                .with_context("parameter", parameter.as_str()));
            }
        }
        if backend
            .capabilities
            .supported_tool_execution_modes
            .iter()
            .any(|mode| mode != "engine-orchestrated")
        {
            return Err(invalid(
                &backend.provider,
                "Provider does not implement the configured tool execution mode.",
            ));
        }
        backend
            .capabilities
            .validate_chat_parameters(&backend.chat)
            .map_err(|message| {
                invalid(
                    &backend.provider,
                    "Backend does not support a configured chat parameter.",
                )
                .caused_by_text(message)
            })?;
        if backend
            .capabilities
            .supported_chat_parameters
            .iter()
            .any(|name| name == "reasoningEffort")
        {
            for effort in &backend.capabilities.supported_reasoning_efforts {
                backend
                    .capabilities
                    .validate_reasoning_effort(Some(*effort))
                    .map_err(|message| {
                        invalid(
                            &backend.provider,
                            "Backend declares an unsupported reasoning effort.",
                        )
                        .caused_by_text(message)
                    })?;
            }
        }
        Ok(())
    }
    /// `clock` drives the adapter's deadlines, backoff, polling and idle watchdogs.
    pub fn create_chat(
        &self,
        backend: EngineBackendConfig,
        logger: Option<Arc<dyn EngineAdapterLogger>>,
        clock: Arc<dyn Clock>,
    ) -> Result<Arc<dyn EngineAdapter>, Failure> {
        self.validate_chat_backend(&backend)?;
        let inner = (self.chat_provider(&backend.provider)?.factory)(
            backend.clone(),
            logger.clone(),
            clock.clone(),
        )?;
        Ok(Arc::new(AdmittedAdapter {
            stamp: Arc::new(Stamp {
                named: Named {
                    provider: backend.provider.clone(),
                    backend: backend.id.clone(),
                    model: backend.model.clone(),
                },
                context: inner.describe_debug_context(),
                backend,
                logger,
            }),
            inner,
            clock,
        }))
    }
    pub fn validate_media_backend(&self, backend: &MediaBackendConfig) -> Result<(), Failure> {
        let provider = self.media_provider(&backend.provider)?;
        let capabilities = &provider.capabilities;
        for parameter in &backend.capabilities.supported_media_parameters {
            if !provider.parameters.contains(parameter) {
                return Err(invalid(
                    &backend.provider,
                    "Provider does not implement an advertised media parameter.",
                )
                .with_context("parameter", parameter.as_str()));
            }
        }
        let kind = match backend.capability {
            MediaCapability::ImageGeneration => MediaKind::Image,
            MediaCapability::VideoGeneration => MediaKind::Video,
            MediaCapability::AudioGeneration => MediaKind::Audio,
            MediaCapability::PromptPlanner => {
                return Err(invalid(&backend.provider, "Unsupported media capability."))
            }
        };
        if !backend.enabled
            || backend.id.trim().is_empty()
            || backend.model.trim().is_empty()
            || !capabilities.kinds.contains(&kind)
        {
            return Err(invalid(
                &backend.provider,
                "Backend is disabled, lacks a model or advertises an unsupported media kind.",
            ));
        }
        if backend.options.timeout_ms == Some(0)
            || backend.options.stream_idle_timeout_ms == Some(0)
        {
            return Err(invalid(
                &backend.provider,
                "Request deadlines and watchdogs must be positive.",
            ));
        }
        if backend.capabilities.supports_partial_image_streaming && !capabilities.partial_images {
            return Err(invalid(
                &backend.provider,
                "Provider does not implement partial image streaming.",
            ));
        }
        Ok(())
    }
    /// `clock` drives the adapter's deadlines, backoff and polling.
    pub fn create_media(
        &self,
        backend: MediaBackendConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<Arc<dyn MediaGenerationAdapter>, Failure> {
        self.validate_media_backend(&backend)?;
        let inner = (self.media_provider(&backend.provider)?.factory)(backend.clone(), clock)?;
        Ok(Arc::new(AdmittedMedia {
            origin: Arc::new(Named {
                provider: backend.provider,
                backend: backend.id,
                model: backend.model,
            }),
            inner,
        }))
    }
    /// The embedding adapter of `backend`. Each call the adapter makes is bounded by the
    /// backend's deadline on `clock`, and each report and failure names the backend.
    pub fn create_embedding(
        &self,
        backend: crate::EmbeddingBackendConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<Arc<dyn crate::EmbeddingAdapter>, Failure> {
        let provider = self
            .embedding
            .get(&backend.provider)
            .ok_or_else(|| invalid(&backend.provider, "Embedding provider is not registered."))?;
        if backend.id.trim().is_empty() || backend.timeout_ms == Some(0) {
            return Err(invalid(
                &backend.provider,
                "Backend lacks an identifier or states a deadline of zero.",
            ));
        }
        let inner = (provider.factory)(&backend, clock.clone())?;
        Ok(Arc::new(AdmittedEmbedding {
            named: Named {
                provider: backend.provider,
                backend: backend.id,
                model: inner.model().id.clone(),
            },
            timeout_ms: backend.timeout_ms,
            inner,
            clock,
        }))
    }
    pub fn prepare_media(
        &self,
        backend: &MediaBackendConfig,
        request: MediaRenderRequest,
    ) -> Result<PreparedMediaRequest, Failure> {
        self.validate_media_backend(backend)?;
        let provider = self.media_provider(&backend.provider)?;
        let configured_kind = match backend.capability {
            MediaCapability::ImageGeneration => MediaKind::Image,
            MediaCapability::AudioGeneration => MediaKind::Audio,
            _ => MediaKind::Video,
        };
        if request.kind != configured_kind
            || request.prompt_text.trim().is_empty()
            || (!request.references.is_empty() && !provider.capabilities.references)
            || (request.negative_prompt.is_some() && !provider.capabilities.negative_prompt)
        {
            return Err(invalid(
                &backend.provider,
                "Media request conflicts with provider or backend capabilities.",
            ));
        }
        for (name, present) in [
            ("count", request.options.count.is_some()),
            ("size", request.options.size.is_some()),
            ("aspect_ratio", request.options.aspect_ratio.is_some()),
            ("seed", request.options.seed.is_some()),
            (
                "duration_seconds",
                request.options.duration_seconds.is_some(),
            ),
        ] {
            if present
                && !backend
                    .capabilities
                    .supported_media_parameters
                    .iter()
                    .any(|p| p == name)
            {
                return Err(invalid(
                    &backend.provider,
                    "Backend does not support a media parameter.",
                )
                .with_context("parameter", name));
            }
        }
        if request.options.count == Some(0) || request.options.duration_seconds == Some(0) {
            return Err(invalid(
                &backend.provider,
                "Media count and duration must be positive.",
            ));
        }
        (provider.prepare)(backend, request)
    }
}

/// The provider, backend and model an admitted adapter runs on. It names every report and
/// failure of the adapter, whichever kind of call made them.
struct Named {
    provider: String,
    backend: String,
    model: String,
}
impl Named {
    /// The origin of `operation` on the adapter's backend.
    fn origin(&self, operation: &str) -> crate::Origin {
        crate::Origin {
            operation: Some(operation.into()),
            provider: Some(self.provider.clone()),
            backend: Some(self.backend.clone()),
            model: Some(self.model.clone()),
        }
    }
    /// Names the adapter's backend on `origin`, and `operation` where the origin states none.
    fn name(&self, operation: &str, origin: &mut crate::Origin) {
        let operation = origin.operation.take().unwrap_or_else(|| operation.into());
        *origin = self.origin(&operation);
    }
    fn stamp(&self, operation: &str, mut failure: Failure) -> Failure {
        self.name(operation, &mut failure.origin);
        failure
    }
    /// Names `operation` and the backend on a media result's report, as on a failure.
    fn report(
        &self,
        operation: &str,
        mut result: crate::media::MediaRenderResult,
    ) -> crate::media::MediaRenderResult {
        self.name(operation, &mut result.report.origin);
        result
    }
}

/// Awaits `call` until the host's clock passes the deadline `timeout_ms` states. A call that
/// outlasts its deadline fails as a timeout of `provider` with `message`.
async fn within<T>(
    clock: &dyn Clock,
    timeout_ms: Option<u64>,
    provider: &str,
    message: &'static str,
    call: impl std::future::Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    match timeout_ms {
        Some(ms) => crate::clock::timeout(clock, std::time::Duration::from_millis(ms), call)
            .await
            .unwrap_or_else(|_elapsed| Err(Failure::new(provider, message, ErrorKind::Timeout))),
        None => call.await,
    }
}

/// Names the operation a failure or a report belongs to and passes the failure to the
/// observer. Every failure of an admitted adapter leaves through [`Stamp::failure`].
struct Stamp {
    named: Named,
    backend: EngineBackendConfig,
    context: EngineAdapterDebugContext,
    logger: Option<Arc<dyn EngineAdapterLogger>>,
}
impl Stamp {
    fn origin(&self, operation: &str) -> crate::Origin {
        self.named.origin(operation)
    }
    fn stamp(&self, operation: &str, failure: &mut Failure) {
        self.named.name(operation, &mut failure.origin);
    }
    async fn failure(&self, operation: &str, mut failure: Failure) -> Failure {
        self.stamp(operation, &mut failure);
        crate::adapter::emit_error(
            self.logger.as_ref(),
            &self.context,
            EngineOperation::FlowTextStream,
            &failure,
        )
        .await;
        failure
    }
    async fn result<T>(&self, operation: &str, result: Result<T, Failure>) -> Result<T, Failure> {
        match result {
            Ok(value) => Ok(value),
            Err(failure) => Err(self.failure(operation, failure).await),
        }
    }
    fn stamped<T>(&self, operation: &str, result: Result<T, Failure>) -> Result<T, Failure> {
        result.map_err(|mut failure| {
            self.stamp(operation, &mut failure);
            failure
        })
    }
}

struct AdmittedAdapter {
    stamp: Arc<Stamp>,
    inner: Arc<dyn EngineAdapter>,
    clock: Arc<dyn Clock>,
}
impl std::ops::Deref for AdmittedAdapter {
    type Target = Stamp;
    fn deref(&self) -> &Stamp {
        &self.stamp
    }
}
impl AdmittedAdapter {
    /// Validates a completed turn and replaces the adapter's observations of the exchange
    /// and its usage, which leave the turn here, with the provider request's report.
    async fn validate_conversation_output(
        &self,
        operation: &str,
        timer: crate::TimingRecorder,
        request: &crate::ConversationRequest,
        turn: &mut crate::ConversationTurn,
    ) -> Result<(), Failure> {
        let mut observed = Observed::default();
        turn.events
            .retain(|event| !observed.note(event) && !is_report(event));
        self.validated_output(request, turn)
            .await
            .map_err(|failure| observed.identify(failure))?;
        let exchange = observed.accepted();
        let report = EngineTextStreamEvent::Report {
            report: Box::new(Request { observed, timer }.report(self.origin(operation), exchange)),
        };
        // A turn's events end with its `MessageStop`; the report precedes it.
        let stop = turn
            .events
            .iter()
            .rposition(|event| matches!(event, EngineTextStreamEvent::MessageStop { .. }))
            .unwrap_or(turn.events.len());
        turn.events.insert(stop, report);
        Ok(())
    }
    async fn validated_output(
        &self,
        request: &crate::ConversationRequest,
        turn: &mut crate::ConversationTurn,
    ) -> Result<(), Failure> {
        let format = request.shared.chat.response_format.clone();
        let modalities = request
            .shared
            .chat
            .output_modalities
            .clone()
            .unwrap_or_else(|| vec![crate::Modality::Text]);
        if turn.calls.is_empty() {
            use futures_util::StreamExt;
            let stream = Box::pin(futures_util::stream::iter(
                std::mem::take(&mut turn.events).into_iter().map(Ok),
            ));
            let mut validated = crate::adapter::output::validate_output(
                stream,
                self.backend.provider.clone(),
                format,
                modalities,
            );
            let mut events = Vec::new();
            while let Some(event) = validated.next().await {
                events.push(event?);
            }
            turn.events = events;
        }
        crate::adapter::payload::check_payload(turn, &self.backend.provider)?;
        Ok(())
    }
}

#[async_trait]
impl EngineAdapter for AdmittedAdapter {
    fn validate_conversation(
        &self,
        request: &crate::ConversationRequest,
        state: Option<&Value>,
    ) -> Result<crate::ConversationBinding, Failure> {
        self.stamped("validate_conversation", {
            validate_chat_request(&self.backend, &request.to_request())
                .and_then(|()| self.inner.validate_conversation(request, state))
        })
    }
    fn validate_conversation_turn(
        &self,
        request: &crate::ConversationRequest,
        previous: Option<&Value>,
        results: &[crate::ConversationToolResult],
        turn: &crate::ConversationTurn,
    ) -> Result<crate::ConversationBinding, Failure> {
        self.stamped("validate_conversation_turn", {
            validate_chat_request(&self.backend, &request.to_request()).and_then(|()| {
                self.inner
                    .validate_conversation_turn(request, previous, results, turn)
            })
        })
    }
    fn validate_conversation_step(
        &self,
        request: &crate::ConversationRequest,
        previous: Option<&Value>,
        results: &[crate::ConversationToolResult],
        command: &crate::ConversationCommand,
        step: &crate::ConversationStep,
    ) -> Result<crate::ConversationBinding, Failure> {
        self.stamped("validate_conversation_step", {
            validate_chat_request(&self.backend, &request.to_request()).and_then(|()| {
                self.inner
                    .validate_conversation_step(request, previous, results, command, step)
            })
        })
    }
    async fn conversation_step(
        &self,
        request: crate::ConversationRequest,
        previous: Option<Value>,
        results: Vec<crate::ConversationToolResult>,
        command: crate::ConversationCommand,
    ) -> Result<crate::ConversationStep, Failure> {
        let step = self.step(request, previous, results, command).await;
        self.result(CONVERSATION_STEP, step).await
    }
    async fn conversation_turn(
        &self,
        request: crate::ConversationRequest,
        state: Option<Value>,
        results: Vec<crate::ConversationToolResult>,
    ) -> Result<crate::ConversationTurn, Failure> {
        let turn = self.turn(request, state, results).await;
        self.result(CONVERSATION_TURN, turn).await
    }

    fn describe_debug_context(&self) -> EngineAdapterDebugContext {
        self.inner.describe_debug_context()
    }
    async fn count_tokens(
        &self,
        request: EngineTextStreamRequest,
    ) -> Result<crate::Usage, Failure> {
        let count = self.count(request).await;
        self.result("count_tokens", count).await
    }
    async fn stream_text(
        &self,
        request: EngineTextStreamRequest,
    ) -> Result<EngineTextStream, Failure> {
        let stream = self.stream(request).await;
        self.result(STREAM_TEXT, stream).await
    }
}

const STREAM_TEXT: &str = "stream_text";
const CONVERSATION_TURN: &str = "conversation_turn";
const CONVERSATION_STEP: &str = "conversation_step";

fn is_report(event: &EngineTextStreamEvent) -> bool {
    matches!(event, EngineTextStreamEvent::Report { .. })
}

/// What an adapter has announced of the provider request in progress: the facts of its
/// exchange and the usage it has reported so far.
#[derive(Default)]
struct Observed {
    request_id: Option<String>,
    response_id: Option<String>,
    attempts: Option<u32>,
    status: Option<u16>,
    usage: crate::Usage,
    /// The timing the adapter measured where it made the request.
    timing: Option<crate::Timing>,
}
impl Observed {
    /// Records what `event` announces and reports whether it is an announcement, which the
    /// registry consumes.
    fn note(&mut self, event: &EngineTextStreamEvent) -> bool {
        match event {
            EngineTextStreamEvent::ResponseOpened {
                request_id,
                response_id,
                attempts,
                status,
            } => {
                // An event names the facts it knows; the others stand.
                if request_id.is_some() {
                    self.request_id.clone_from(request_id);
                }
                if response_id.is_some() {
                    self.response_id.clone_from(response_id);
                }
                self.attempts = attempts.or(self.attempts);
                self.status = status.or(self.status);
                true
            }
            EngineTextStreamEvent::TokenUsage { usage } => {
                self.usage.update(usage.clone());
                true
            }
            EngineTextStreamEvent::RequestFinished { timing } => {
                self.timing = Some(timing.clone());
                true
            }
            _ => false,
        }
    }
    /// Carries the identifiers and the attempt count on `failure` where the failure states
    /// none of its own.
    fn identify(&self, mut failure: Failure) -> Failure {
        let exchange = &mut failure.exchange;
        if exchange.request_id.is_none() {
            exchange.request_id.clone_from(&self.request_id);
        }
        if exchange.response_id.is_none() {
            exchange.response_id.clone_from(&self.response_id);
        }
        if exchange.attempts == 0 {
            exchange.attempts = self.attempts.unwrap_or(0);
        }
        failure
    }
    /// The exchange of the request once the provider has answered it.
    fn accepted(&self) -> crate::Exchange {
        crate::Exchange {
            status: self.status,
            request_id: self.request_id.clone(),
            response_id: self.response_id.clone(),
            ..crate::report::accepted(self.attempts.unwrap_or(1))
        }
    }
}

/// One provider request of a stream: what the adapter has announced of it and when it began.
struct Request {
    observed: Observed,
    timer: crate::TimingRecorder,
}
impl Request {
    /// The report of the request under `origin` and `exchange`. The timing is the one the
    /// adapter announced; an adapter whose events the consumer's reads draw from the provider
    /// announces none, and the request is timed to this read.
    fn report(self, origin: crate::Origin, exchange: crate::Exchange) -> crate::CallReport {
        crate::CallReport {
            origin,
            exchange,
            usage: self.observed.usage,
            timing: self.observed.timing.unwrap_or_else(|| self.timer.finish()),
        }
    }
}
impl Request {
    fn start(clock: &Arc<dyn Clock>) -> Self {
        Self {
            observed: Observed::default(),
            timer: crate::TimingRecorder::start(clock.clone()),
        }
    }
}

impl AdmittedAdapter {
    /// Awaits `call` within the backend's request deadline.
    async fn within<T>(
        &self,
        message: &'static str,
        call: impl std::future::Future<Output = Result<T, Failure>>,
    ) -> Result<T, Failure> {
        within(
            self.clock.as_ref(),
            self.backend.options.timeout_ms,
            &self.backend.provider,
            message,
            call,
        )
        .await
    }
    async fn step(
        &self,
        request: crate::ConversationRequest,
        previous: Option<Value>,
        results: Vec<crate::ConversationToolResult>,
        command: crate::ConversationCommand,
    ) -> Result<crate::ConversationStep, Failure> {
        validate_chat_request(&self.backend, &request.to_request())?;
        self.inner
            .validate_conversation(&request, previous.as_ref())?;
        let timer = crate::TimingRecorder::start(self.clock.clone());
        let call = self
            .inner
            .conversation_step(request.clone(), previous, results, command);
        let mut step = self
            .within("Provider operation deadline exceeded.", call)
            .await?;
        if let crate::ConversationStep::Completed { turn } = &mut step {
            self.validate_conversation_output(CONVERSATION_STEP, timer, &request, turn)
                .await?;
        }
        crate::adapter::payload::check_payload(&step, &self.backend.provider)?;
        Ok(step)
    }
    async fn turn(
        &self,
        request: crate::ConversationRequest,
        state: Option<Value>,
        results: Vec<crate::ConversationToolResult>,
    ) -> Result<crate::ConversationTurn, Failure> {
        validate_chat_request(&self.backend, &request.to_request())?;
        self.inner.validate_conversation(&request, state.as_ref())?;
        let request_for_output = request.clone();
        let timer = crate::TimingRecorder::start(self.clock.clone());
        let call = self.inner.conversation_turn(request, state, results);
        let mut turn = self
            .within("Provider turn deadline exceeded.", call)
            .await?;
        self.validate_conversation_output(CONVERSATION_TURN, timer, &request_for_output, &mut turn)
            .await?;
        Ok(turn)
    }

    async fn count(&self, request: EngineTextStreamRequest) -> Result<crate::Usage, Failure> {
        validate_chat_request(&self.backend, &request)?;
        let call = self.inner.count_tokens(request);
        self.within("Token counting deadline exceeded.", call).await
    }
    async fn stream(&self, request: EngineTextStreamRequest) -> Result<EngineTextStream, Failure> {
        validate_chat_request(&self.backend, &request)?;
        let timer = crate::TimingRecorder::start(self.clock.clone());
        let deadline = self.backend.options.timeout_ms.and_then(|ms| {
            crate::clock::deadline_after(self.clock.as_ref(), std::time::Duration::from_millis(ms))
        });
        let response_format = request.shared.chat.response_format.clone();
        let output_modalities = request
            .shared
            .chat
            .output_modalities
            .clone()
            .unwrap_or_else(|| vec![crate::Modality::Text]);
        let call = self.inner.open_text_stream(request);
        let crate::OpenedTextStream { stream, unfinished } = match deadline {
            Some(deadline) => crate::clock::timeout_at(self.clock.as_ref(), deadline, call)
                .await
                .map_err(|_elapsed| {
                    Failure::new(
                        &self.backend.provider,
                        "Request deadline exceeded.",
                        ErrorKind::Timeout,
                    )
                })??,
            None => call.await?,
        };
        let provider = self.backend.provider.clone();
        let stream = match self.backend.options.stream_idle_timeout_ms {
            Some(ms) => with_stream_idle_watchdog(
                stream,
                std::time::Duration::from_millis(ms),
                provider.clone(),
                self.clock.clone(),
            ),
            None => stream,
        };
        // The deadline ends the stream beneath output validation, which holds the structured
        // text the failure carries.
        let stream = match deadline {
            Some(deadline) => super::adapter::with_stream_deadline(
                stream,
                deadline,
                provider.clone(),
                self.clock.clone(),
            ),
            None => stream,
        };
        let validated = super::adapter::output::validate_output(
            stream,
            provider.clone(),
            response_format,
            output_modalities,
        );
        let stream = validated;
        struct Open {
            stream: EngineTextStream,
            stamp: Arc<Stamp>,
            clock: Arc<dyn Clock>,
            unfinished: Option<crate::UnfinishedBlocks>,
            /// The provider request in progress.
            request: Option<Request>,
            /// The identifiers of the request last reported. A failure raised before the
            /// next request begins, as a tool's is, carries them.
            issued: (Option<String>, Option<String>),
            /// What the stream yields next, ahead of the adapter's next event.
            pending: std::collections::VecDeque<Result<EngineTextStreamEvent, Failure>>,
            ended: bool,
        }
        impl Open {
            fn request(&mut self) -> &mut Request {
                if self.request.is_none() {
                    // Another request's identifiers do not describe this request's failures.
                    self.issued = Default::default();
                }
                let clock = &self.clock;
                self.request.get_or_insert_with(|| Request::start(clock))
            }
            /// Ends the provider request in progress and queues its report.
            fn report(&mut self) {
                if let Some(request) = self.request.take() {
                    self.issued = (
                        request.observed.request_id.clone(),
                        request.observed.response_id.clone(),
                    );
                    let exchange = request.observed.accepted();
                    self.pending.push_back(Ok(EngineTextStreamEvent::Report {
                        report: Box::new(request.report(self.stamp.origin(STREAM_TEXT), exchange)),
                    }));
                }
            }
        }
        Ok(Box::pin(futures_util::stream::unfold(
            Some(Open {
                stream,
                stamp: self.stamp.clone(),
                clock: self.clock.clone(),
                unfinished,
                // The first provider request began when the stream was asked for.
                request: Some(Request {
                    observed: Observed::default(),
                    timer,
                }),
                issued: Default::default(),
                pending: Default::default(),
                ended: false,
            }),
            |state| async move {
                use futures_util::StreamExt;
                let mut open = state?;
                loop {
                    if let Some(next) = open.pending.pop_front() {
                        let failed = next.is_err();
                        return Some((next, (!failed).then_some(open)));
                    }
                    if open.ended {
                        return None;
                    }
                    match open.stream.next().await {
                        None => {
                            open.ended = true;
                            open.report();
                        }
                        Some(Ok(event)) => {
                            if is_report(&event) {
                                continue;
                            }
                            // An announcement belongs to the request in progress, or opens
                            // the next one.
                            if matches!(
                                event,
                                EngineTextStreamEvent::ResponseOpened { .. }
                                    | EngineTextStreamEvent::TokenUsage { .. }
                                    | EngineTextStreamEvent::RequestFinished { .. }
                            ) {
                                open.request().observed.note(&event);
                                continue;
                            }
                            match &event {
                                // A later provider turn is another request.
                                EngineTextStreamEvent::MessageStart { turn_index }
                                    if *turn_index > 0 =>
                                {
                                    open.report();
                                    open.request();
                                }
                                // The provider request has ended once its tool calls run or
                                // its message stops.
                                EngineTextStreamEvent::ToolCallStarted { .. }
                                | EngineTextStreamEvent::MessageStop { .. } => open.report(),
                                _ => {}
                            }
                            open.pending.push_back(Ok(event));
                        }
                        Some(Err(mut failure)) => {
                            // The failure ends the stream, so it carries the content blocks
                            // the provider stream left unfinished.
                            let blocks = open.unfinished.take().map(|take| take());
                            if let Some(blocks) = blocks.filter(|blocks| !blocks.is_empty()) {
                                match &mut failure.partial {
                                    crate::Detail::Present(partial)
                                        if partial.blocks.is_empty() =>
                                    {
                                        partial.blocks = blocks;
                                    }
                                    crate::Detail::Absent => {
                                        failure.partial =
                                            crate::Detail::Present(crate::PartialOutput {
                                                text: String::new(),
                                                blocks,
                                            });
                                    }
                                    _ => {}
                                }
                            }
                            let request = open.request.take();
                            match &request {
                                Some(request) => failure = request.observed.identify(failure),
                                // The request has reported; its identifiers stand until the
                                // next request begins.
                                None => {
                                    let (request_id, response_id) =
                                        std::mem::take(&mut open.issued);
                                    let exchange = &mut failure.exchange;
                                    if exchange.request_id.is_none() {
                                        exchange.request_id = request_id;
                                    }
                                    if exchange.response_id.is_none() {
                                        exchange.response_id = response_id;
                                    }
                                }
                            }
                            let failure = open.stamp.failure(STREAM_TEXT, failure).await;
                            // The request that failed reports what it used, under the origin
                            // and exchange its failure carries.
                            if let Some(request) = request {
                                open.pending.push_back(Ok(EngineTextStreamEvent::Report {
                                    report: Box::new(
                                        request.report(
                                            failure.origin.clone(),
                                            failure.exchange.clone(),
                                        ),
                                    ),
                                }));
                            }
                            open.pending.push_back(Err(failure));
                        }
                    }
                }
            },
        )))
    }
}

struct AdmittedMedia {
    origin: Arc<Named>,
    inner: Arc<dyn MediaGenerationAdapter>,
}
#[async_trait]
impl MediaGenerationAdapter for AdmittedMedia {
    fn backend(&self) -> &MediaBackendConfig {
        self.inner.backend()
    }
    fn clock(&self) -> Arc<dyn Clock> {
        self.inner.clock()
    }
    fn prepare(&self, request: MediaRenderRequest) -> Result<PreparedMediaRequest, Failure> {
        self.inner
            .prepare(request)
            .map_err(|failure| self.origin.stamp("media_prepare", failure))
    }
    async fn submit(
        &self,
        prepared: PreparedMediaRequest,
        cancellation: tokio_util::sync::CancellationToken,
        activity: Option<Arc<dyn crate::media::MediaGenerationActivityReporter>>,
        batch: Option<Arc<dyn crate::media::MediaGenerationBatchReporter>>,
    ) -> Result<crate::media::MediaSubmission, Failure> {
        match self
            .inner
            .submit(prepared, cancellation, activity, batch)
            .await
        {
            Ok(crate::media::MediaSubmission::Pending(inner)) => Ok(
                crate::media::MediaSubmission::Pending(Box::new(AdmittedJob {
                    origin: self.origin.clone(),
                    inner,
                })),
            ),
            Ok(crate::media::MediaSubmission::Complete(result)) => {
                Ok(crate::media::MediaSubmission::Complete(Box::new(
                    self.origin.report("media_submit", *result),
                )))
            }
            Err(failure) => Err(self.origin.stamp("media_submit", failure)),
        }
    }
    async fn cancel(&self, id: &str) -> Result<(), Failure> {
        self.inner
            .cancel(id)
            .await
            .map_err(|failure| self.origin.stamp("media_cancel", failure))
    }
}

struct AdmittedJob {
    origin: Arc<Named>,
    inner: Box<dyn crate::media::MediaJob>,
}
#[async_trait]
impl crate::media::MediaJob for AdmittedJob {
    fn provider(&self) -> &str {
        self.inner.provider()
    }
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn clock(&self) -> Arc<dyn Clock> {
        self.inner.clock()
    }
    fn snapshot(&self) -> crate::media::MediaJobSnapshot {
        self.inner.snapshot()
    }
    fn poll_policy(&self) -> crate::media::MediaPollPolicy {
        self.inner.poll_policy()
    }
    async fn wait(
        &mut self,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> Result<crate::media::MediaRenderResult, Failure> {
        self.inner
            .wait(cancellation)
            .await
            .map(|result| self.origin.report("media_wait", result))
            .map_err(|failure| self.origin.stamp("media_wait", failure))
    }
    async fn poll(
        &mut self,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> Result<crate::media::MediaJobStatus, Failure> {
        self.inner
            .poll(cancellation)
            .await
            .map_err(|failure| self.origin.stamp("media_poll", failure))
    }
    async fn retrieve(
        &mut self,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> Result<crate::media::MediaRenderResult, Failure> {
        self.inner
            .retrieve(cancellation)
            .await
            .map(|result| self.origin.report("media_retrieve", result))
            .map_err(|failure| self.origin.stamp("media_retrieve", failure))
    }
    async fn cancel(&mut self) -> Result<(), Failure> {
        self.inner
            .cancel()
            .await
            .map_err(|failure| self.origin.stamp("media_cancel", failure))
    }
    async fn webhook(
        &mut self,
        webhook: crate::media::MediaWebhook<'_>,
        secret: &str,
        now: jiff::Timestamp,
    ) -> Result<crate::media::MediaJobStatus, Failure> {
        self.inner
            .webhook(webhook, secret, now)
            .await
            .map_err(|failure| self.origin.stamp("media_webhook", failure))
    }
}

const EMBED: &str = "embed";

struct AdmittedEmbedding {
    named: Named,
    timeout_ms: Option<u64>,
    inner: Arc<dyn crate::EmbeddingAdapter>,
    clock: Arc<dyn Clock>,
}
impl AdmittedEmbedding {
    /// Awaits `call` within the backend's deadline and names the backend on its failure.
    async fn bounded<T>(
        &self,
        operation: &str,
        message: &'static str,
        call: impl std::future::Future<Output = Result<T, Failure>>,
    ) -> Result<T, Failure> {
        within(
            self.clock.as_ref(),
            self.timeout_ms,
            &self.named.provider,
            message,
            call,
        )
        .await
        .map_err(|failure| self.named.stamp(operation, failure))
    }
}
#[async_trait]
impl crate::EmbeddingAdapter for AdmittedEmbedding {
    fn model(&self) -> &crate::EmbeddingModel {
        self.inner.model()
    }
    fn batch_limit(&self) -> Option<usize> {
        self.inner.batch_limit()
    }
    async fn count_tokens(&self, texts: &[String]) -> Result<crate::Usage, Failure> {
        self.bounded(
            "count_tokens",
            "Token counting deadline exceeded.",
            self.inner.count_tokens(texts),
        )
        .await
    }
    async fn embed(&self, texts: &[String]) -> Result<crate::Embedded, Failure> {
        let mut embedded = self
            .bounded(
                EMBED,
                "Embedding deadline exceeded.",
                self.inner.embed(texts),
            )
            .await?;
        self.named.name(EMBED, &mut embedded.report.origin);
        Ok(embedded)
    }
}
