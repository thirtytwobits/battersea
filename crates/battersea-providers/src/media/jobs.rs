//! Shared remote media lifecycle. Provider transports only encode protocol operations.
use super::*;
use async_trait::async_trait;
use base64::Engine as _;
use battersea_model::{adapter::error::DispatchState, ErrorKind};
use futures_util::StreamExt;
use jiff::{fmt::rfc2822::DateTimeParser, Timestamp};
use reqwest::{header::CONTENT_TYPE, Url};

pub(crate) struct RemoteUpdate {
    pub id: String,
    pub status: MediaJobStatus,
    pub assets: Vec<MediaAsset>,
    pub raw: Value,
    pub expires_at: Option<Timestamp>,
    pub expiry_is_estimate: bool,
    pub progress: Option<f32>,
}
#[allow(clippy::double_must_use)] // async_trait annotates its boxed futures.
#[async_trait]
pub(crate) trait JobTransport: Send + Sync {
    fn provider(&self) -> &str;
    fn backend(&self) -> &MediaBackendConfig;
    /// The adapter's clock; it judges output expiry, provider delays and cleanup deadlines.
    fn clock(&self) -> Arc<dyn battersea_model::Clock>;
    fn decode(&self, raw: Value, submission: bool) -> Result<RemoteUpdate, Failure>;
    async fn poll(&self, id: &str) -> Result<RemoteUpdate, Failure>;
    async fn cancel(&self, id: &str) -> Result<MediaJobStatus, Failure>;
    fn webhook(
        &self,
        _webhook: MediaWebhook<'_>,
        _secret: &str,
        _now: Timestamp,
    ) -> Result<RemoteUpdate, Failure> {
        Err(Failure::new(
            self.provider(),
            "Provider does not support webhooks.",
            ErrorKind::InvalidRequest,
        ))
    }
}

pub(crate) fn poll_policy(backend: &MediaBackendConfig) -> Result<MediaPollPolicy, Failure> {
    let option = |key: &str| {
        backend
            .options
            .extra
            .get(key)
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
    };
    let missing = |key| {
        Failure::new(
            &backend.provider,
            "Media backend lacks a required option.",
            ErrorKind::InvalidRequest,
        )
        .with_context("option", key)
    };
    let interval_ms = option("pollIntervalMs").ok_or_else(|| missing("pollIntervalMs"))?;
    let retry_delay_ms = option("pollRetryDelayMs").unwrap_or(interval_ms);
    let policy = MediaPollPolicy {
        interval_ms,
        retry_delay_ms,
        max_retry_delay_ms: option("maxPollRetryDelayMs")
            .unwrap_or(retry_delay_ms.saturating_mul(16)),
        max_retries: u32::try_from(
            option("maxPollRetryCount").ok_or_else(|| missing("maxPollRetryCount"))?,
        )
        .map_err(|_overflow| missing("maxPollRetryCount"))?,
    };
    policy.validate()?;
    if let Some(value) = backend.options.extra.get("maxOutputBytes") {
        if !value.as_u64().is_some_and(|bytes| {
            bytes > 0 && bytes <= battersea_model::adapter::payload::PROVIDER_PAYLOAD_BYTES as u64
        }) {
            return Err(missing(
                "maxOutputBytes (positive and within the provider payload bound)",
            ));
        }
    }
    if backend.options.timeout_ms.filter(|ms| *ms > 0).is_none() {
        return Err(missing("timeoutMs"));
    }
    Ok(policy)
}

pub(crate) struct RemoteJob {
    transport: Arc<dyn JobTransport>,
    snapshot: MediaJobSnapshot,
    update: RemoteUpdate,
    submit_body: Value,
    policy: MediaPollPolicy,
    reporter: Option<Arc<dyn MediaGenerationActivityReporter>>,
    slot_count: u8,
    timing: Option<TimingRecorder>,
    completed_timing: Option<battersea_model::Timing>,
    result: Option<MediaRenderResult>,
    cancel_attempted: bool,
}
impl RemoteJob {
    pub fn new(
        transport: Arc<dyn JobTransport>,
        raw: Value,
        submit_body: Value,
        reporter: Option<Arc<dyn MediaGenerationActivityReporter>>,
        slot_count: u8,
        timing: TimingRecorder,
    ) -> Result<Self, Failure> {
        let id = raw["id"]
            .as_str()
            .ok_or_else(|| {
                Failure::invalid_response(transport.provider(), "Submission has no job identity.")
            })?
            .to_owned();
        validate_id(transport.provider(), &id)?;
        let update = RemoteUpdate {
            id,
            status: MediaJobStatus::Queued,
            assets: vec![],
            raw: Value::Null,
            expires_at: None,
            expiry_is_estimate: false,
            progress: None,
        };
        let policy = poll_policy(transport.backend())?;
        let mut job = Self {
            snapshot: MediaJobSnapshot {
                id: update.id.clone(),
                status: update.status,
                output_expires_at: update.expires_at,
                expiry_is_estimate: update.expiry_is_estimate,
                outputs_retrieved: false,
            },
            transport,
            update,
            submit_body,
            policy,
            reporter,
            slot_count,
            timing: Some(timing),
            completed_timing: None,
            result: None,
            cancel_attempted: false,
        };
        // Acquire cleanup ownership before interpreting the rest of an accepted response.
        let update = job.transport.decode(raw, true).map_err(|error| {
            error
                .with_request_id(Some(job.snapshot.id.clone()))
                .with_dispatch(DispatchState::Accepted)
        })?;
        let _ = job.accept(update);
        Ok(job)
    }
    fn error(&self, kind: ErrorKind, message: &'static str) -> Failure {
        Failure::new(self.transport.provider(), message, kind)
            .with_request_id(Some(self.snapshot.id.clone()))
            .with_dispatch(DispatchState::Accepted)
    }
    fn accept(&mut self, update: RemoteUpdate) -> Result<MediaJobStatus, Failure> {
        if update.id != self.snapshot.id {
            return Err(self.error(
                ErrorKind::InvalidResponse,
                "Provider returned a different job identity.",
            ));
        }
        if self.snapshot.status.is_terminal() {
            return self.checked_status();
        }
        if self.snapshot.status == MediaJobStatus::Running
            && update.status == MediaJobStatus::Queued
        {
            return Ok(self.snapshot.status);
        }
        self.snapshot.status = update.status;
        if update.status.is_terminal() {
            self.completed_timing = self.timing.take().map(TimingRecorder::finish);
        }
        self.snapshot.output_expires_at = update.expires_at;
        self.snapshot.expiry_is_estimate = update.expiry_is_estimate;
        self.update = update;
        self.checked_status()
    }
    fn checked_status(&self) -> Result<MediaJobStatus, Failure> {
        match self.snapshot.status {
            MediaJobStatus::Failed => Err(self.error(ErrorKind::Provider, "Media job failed.")),
            MediaJobStatus::Cancelled => {
                Err(self.error(ErrorKind::Cancelled, "Provider cancelled media job."))
            }
            MediaJobStatus::Expired => {
                Err(self.error(ErrorKind::Expired, "Media job outputs expired."))
            }
            status => return Ok(status),
        }
        // The terminal response is the provider's account of the ending.
        .map_err(|failure| crate::http_payload::about(failure, &self.update.raw))
    }
    pub(crate) async fn announce(&self, cancellation: CancellationToken) -> Result<(), Failure> {
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(self.error(ErrorKind::Cancelled, "Media job reporting cancelled.")),
            result = self.report() => result,
        }
    }
    async fn report(&self) -> Result<(), Failure> {
        let Some(reporter) = &self.reporter else {
            return Ok(());
        };
        for slot_index in 0..self.slot_count.max(1) {
            reporter
                .report_activity(MediaGenerationActivityUpdate {
                    state: if self.snapshot.status == MediaJobStatus::Queued {
                        ControllerActivityState::Waiting
                    } else {
                        ControllerActivityState::Working
                    },
                    event: None,
                    message: String::new(),
                    provider_job_id: Some(self.snapshot.id.clone()),
                    error_code: None,
                    slot_id: None,
                    slot_index: Some(slot_index),
                    progress: self.update.progress,
                    eta_ms: None,
                    preview_asset: None,
                    partial_index: None,
                })
                .await?;
        }
        Ok(())
    }
    async fn retrieve_outputs(&mut self) -> Result<MediaRenderResult, Failure> {
        if let Some(result) = &self.result {
            return Ok(result.clone());
        }
        self.checked_status()?;
        if self.snapshot.status != MediaJobStatus::Succeeded {
            return Err(self.error(ErrorKind::InvalidRequest, "Media job has not succeeded."));
        }
        if self.update.assets.is_empty() {
            return Err(self.error(
                ErrorKind::InvalidResponse,
                "Succeeded media job returned no outputs.",
            ));
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                self.error(ErrorKind::Retrieval, "HTTP client could not be built.")
                    .caused_by(&error.without_url())
            })?;
        let mut remaining = self
            .transport
            .backend()
            .options
            .extra
            .get("maxOutputBytes")
            .and_then(Value::as_u64)
            .map(|v| v as usize)
            .unwrap_or(battersea_model::adapter::payload::PROVIDER_PAYLOAD_BYTES);
        let mut assets = Vec::new();
        for asset in &self.update.assets {
            if self
                .snapshot
                .output_expires_at
                .is_some_and(|at| at <= utc_now(self.transport.clock().as_ref()))
            {
                return Err(self.error(
                    ErrorKind::Expired,
                    "Media job outputs expired before retrieval.",
                ));
            }
            let clock = self.transport.clock();
            let download = async {
                let mut url = Url::parse(&asset.url).map_err(|cause| {
                    self.error(ErrorKind::InvalidResponse, "Invalid media output URL.")
                        .caused_by(&cause)
                })?;
                let mut redirects = 0;
                let response = loop {
                    if !matches!(url.scheme(), "https" | "http")
                        || !url.username().is_empty()
                        || url.password().is_some()
                    {
                        return Err(self.error(
                            ErrorKind::InvalidResponse,
                            "Media outputs require HTTP(S) URLs without embedded credentials.",
                        ));
                    }
                    let mut request = client.get(url.clone());
                    let binding = crate::connection::required(
                        self.transport.provider(),
                        self.transport.backend().binding.as_ref(),
                    )?;
                    let base =
                        reqwest::Url::parse(&binding.connection.base_url).expect("validated base");
                    if url.origin() == base.origin()
                        || binding
                            .connection
                            .delivery_origins
                            .contains(&url.origin().ascii_serialization())
                    {
                        request = crate::connection::authenticate(
                            request,
                            binding,
                            self.transport.backend().credential.as_ref(),
                        )?;
                    }
                    let response = request.send().await.map_err(|error| {
                        self.error(ErrorKind::Retrieval, "Media output request failed.")
                            .caused_by(&error.without_url())
                    })?;
                    if response.status().is_redirection() {
                        if redirects >= 5 {
                            return Err(
                                self.error(ErrorKind::Retrieval, "Too many output redirects.")
                            );
                        }
                        let location = response
                            .headers()
                            .get(reqwest::header::LOCATION)
                            .and_then(|v| v.to_str().ok())
                            .ok_or_else(|| {
                                self.error(ErrorKind::Retrieval, "Output redirect has no location.")
                            })?;
                        let next = url.join(location).map_err(|cause| {
                            self.error(ErrorKind::Retrieval, "Invalid output redirect.")
                                .caused_by(&cause)
                        })?;
                        if url.scheme() == "https" && next.scheme() != "https" {
                            return Err(
                                self.error(ErrorKind::Retrieval, "Insecure output redirect.")
                            );
                        }
                        url = next;
                        redirects += 1;
                        continue;
                    }
                    break response;
                };
                if !response.status().is_success() {
                    return Err(self
                        .error(
                            if matches!(response.status().as_u16(), 404 | 410) {
                                ErrorKind::Expired
                            } else {
                                ErrorKind::Retrieval
                            },
                            "Media output retrieval was rejected.",
                        )
                        .with_status_code(response.status().as_u16()));
                }
                let mime = response
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.split(';').next())
                    .map(str::to_owned)
                    .or_else(|| asset.mime_type.clone())
                    .ok_or_else(|| {
                        self.error(ErrorKind::InvalidResponse, "Media output has no MIME type.")
                    })?;
                let prefix = match asset.media_type {
                    MediaRenderType::Image => "image/",
                    MediaRenderType::Video => "video/",
                    MediaRenderType::Audio => "audio/",
                };
                if !mime.starts_with(prefix) {
                    return Err(self.error(
                        ErrorKind::InvalidResponse,
                        "Media output MIME type conflicts with requested kind.",
                    ));
                }
                let mut bytes = Vec::new();
                let mut stream = response.bytes_stream();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.map_err(|error| {
                        self.error(ErrorKind::Retrieval, "Media output stream failed.")
                            .caused_by(&error.without_url())
                    })?;
                    // Reserve enough space for the returned base64 representation before retaining bytes.
                    if bytes.len().saturating_add(chunk.len()).saturating_add(2) / 3 * 4
                        > remaining.saturating_sub(mime.len() + 13)
                    {
                        return Err(self.error(
                            ErrorKind::Retrieval,
                            "Media outputs exceed the aggregate byte limit.",
                        ));
                    }
                    bytes.extend_from_slice(&chunk);
                }
                if bytes.is_empty() {
                    return Err(self.error(ErrorKind::Retrieval, "Media output is empty."));
                }
                Ok((mime, bytes))
            };
            let (mime, bytes) =
                within_request_deadline(self.transport.backend(), clock.as_ref(), download).await?;
            let mut retained = asset.clone();
            retained.url = format!(
                "data:{mime};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            );
            retained.mime_type = Some(mime);
            remaining -= retained.url.len();
            assets.push(retained);
        }
        if self
            .snapshot
            .output_expires_at
            .is_some_and(|at| at <= utc_now(self.transport.clock().as_ref()))
        {
            return Err(self.error(
                ErrorKind::Expired,
                "Media job outputs expired during retrieval.",
            ));
        }
        let timing = self.completed_timing.clone().ok_or_else(|| {
            self.error(
                ErrorKind::InvalidRequest,
                "Media job has not reached a terminal state.",
            )
        })?;
        let result = MediaRenderResult {
            assets,
            provider_request: Some(self.submit_body.clone()),
            provider_response: Some(self.update.raw.clone()),
            report: battersea_model::CallReport {
                // Retrieval produced the result, whichever operation hands it on.
                origin: battersea_model::Origin {
                    operation: Some("media_retrieve".into()),
                    ..self.transport.backend().origin()
                },
                exchange: battersea_model::Exchange {
                    request_id: Some(self.snapshot.id.clone()),
                    ..battersea_model::report::accepted(1)
                },
                usage: battersea_model::Usage::default(),
                timing,
            },
        };
        battersea_model::adapter::payload::check_payload(&result, self.transport.provider())?;
        self.snapshot.outputs_retrieved = true;
        self.result = Some(result.clone());
        Ok(result)
    }
}
#[async_trait]
impl MediaJob for RemoteJob {
    fn provider(&self) -> &str {
        self.transport.provider()
    }
    fn clock(&self) -> Arc<dyn battersea_model::Clock> {
        self.transport.clock()
    }
    fn id(&self) -> &str {
        &self.snapshot.id
    }
    fn snapshot(&self) -> MediaJobSnapshot {
        self.snapshot.clone()
    }
    fn poll_policy(&self) -> MediaPollPolicy {
        self.policy
    }
    async fn poll(&mut self, cancellation: CancellationToken) -> Result<MediaJobStatus, Failure> {
        if self.snapshot.status.is_terminal() {
            return self.checked_status();
        }
        let update = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(self.error(ErrorKind::Cancelled, "Media polling cancelled.")),
            result = self.transport.poll(&self.snapshot.id) => match result {
                Ok(update) => update,
                Err(error) => {
                    if error.kind == ErrorKind::Expired { self.snapshot.status = MediaJobStatus::Expired; }
                    return Err(error.with_request_id(Some(self.snapshot.id.clone())).with_dispatch(DispatchState::Accepted));
                }
            },
        };
        let status = self.accept(update)?;
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(self.error(ErrorKind::Cancelled, "Media reporting cancelled.")),
            result = self.report() => result?,
        }
        Ok(status)
    }
    async fn retrieve(
        &mut self,
        cancellation: CancellationToken,
    ) -> Result<MediaRenderResult, Failure> {
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(self.error(ErrorKind::Cancelled, "Media retrieval cancelled.")),
            result = self.retrieve_outputs() => result,
        }
    }
    async fn cancel(&mut self) -> Result<(), Failure> {
        if self.snapshot.status.is_terminal() {
            return Ok(());
        }
        self.cancel_attempted = true;
        let status = self.transport.cancel(&self.snapshot.id).await?;
        if status == MediaJobStatus::Cancelled {
            self.snapshot.status = status;
            Ok(())
        } else {
            Err(self.error(
                ErrorKind::Provider,
                "Provider has not confirmed cancellation; reconcile the accepted job.",
            ))
        }
    }
    async fn webhook(
        &mut self,
        webhook: MediaWebhook<'_>,
        secret: &str,
        now: Timestamp,
    ) -> Result<MediaJobStatus, Failure> {
        let update = self.transport.webhook(webhook, secret, now)?;
        self.accept(update)
    }
}
impl Drop for RemoteJob {
    fn drop(&mut self) {
        if self.snapshot.status.is_terminal() || self.cancel_attempted {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let transport = self.transport.clone();
            let id = self.snapshot.id.clone();
            runtime.spawn(async move {
                let clock = transport.clock();
                if !matches!(battersea_model::clock::timeout(clock.as_ref(), Duration::from_secs(5), transport.cancel(&id)).await, Ok(Ok(MediaJobStatus::Cancelled))) {
                    tracing::warn!(provider = transport.provider(), job_id = %id, "Dropped media job cancellation was not confirmed");
                }
            });
        }
    }
}

pub(crate) fn validate_id(provider: &str, id: &str) -> Result<(), Failure> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err(Failure::invalid_response(
            provider,
            "Invalid provider job identity.",
        ));
    }
    Ok(())
}
/// Decodes a job operation response. `clock` measures a Retry-After date.
pub(crate) async fn json_response(
    provider: &str,
    response: reqwest::Response,
    clock: &dyn battersea_model::Clock,
) -> Result<Value, Failure> {
    use crate::http_payload::BoundedResponse as _;
    let status = response.status();
    if !status.is_success() {
        let mut error = Failure::new(
            provider,
            "The provider rejected the media job operation.",
            match status.as_u16() {
                401 => ErrorKind::Authentication,
                403 => ErrorKind::Permission,
                404 | 410 => ErrorKind::Expired,
                429 => ErrorKind::RateLimit,
                500..=599 => ErrorKind::Server,
                _ => ErrorKind::Request,
            },
        )
        .with_status_code(status.as_u16());
        if let Some(value) = response.headers().get(reqwest::header::RETRY_AFTER) {
            let delay = value
                .to_str()
                .ok()
                .and_then(|value| {
                    value
                        .parse::<u64>()
                        .ok()
                        .map(|seconds| seconds.saturating_mul(1000))
                        .or_else(|| {
                            DateTimeParser::new().parse_timestamp(value).ok().map(|at| {
                                at.as_millisecond()
                                    .saturating_sub(utc_now(clock).as_millisecond())
                                    .max(0) as u64
                            })
                        })
                })
                .ok_or_else(|| {
                    Failure::invalid_response(provider, "Invalid Retry-After header.")
                })?;
            error.exchange.retry_after_ms = Some(delay);
        }
        error.reporter = battersea_model::Reporter::Provider;
        match response.bounded_text().await {
            Ok(body) => {
                if let Some(native) = crate::http_payload::rejection_body(body) {
                    error.native = battersea_model::Detail::Present(native);
                }
            }
            Err(unreadable) => error = error.with_cause(unreadable),
        }
        return Err(error);
    }
    response.bounded_json().await
}

#[cfg(test)]
mod response_tests {
    use super::*;

    #[tokio::test]
    async fn a_rejection_with_an_unreadable_body_keeps_its_status_and_delay() {
        let response = axum::http::Response::builder()
            .status(429)
            .header("retry-after", "7")
            .body(vec![0xff])
            .unwrap();
        let clock = battersea_model::ManualClock::new(0);
        let error = json_response("fixture", response.into(), &clock)
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::RateLimit);
        assert_eq!(error.exchange.status, Some(429));
        assert_eq!(error.exchange.retry_after_ms, Some(7000));
        assert!(
            matches!(&error.cause, Some(battersea_model::Cause::Failure(cause)) if cause.message == "Provider response is not UTF-8.")
        );
    }
}
