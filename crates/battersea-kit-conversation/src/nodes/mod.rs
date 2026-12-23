//! Copyright (c) Scott A Dixon
//!
//! The kit's handlers, generic over the port they reach the application through, and what
//! they share: token and message conversions, parameter reads and formatter rendering.
use crate::{codes, Port, ToolPlan, Turn};
use battersea_flow::{
    ports::effective_parameter_value,
    prompt_markdown::{prompt_fragment_text, prompt_fragment_value, PromptFragmentEncoding},
    FlowNode, FlowNodeDefinition,
};
pub(crate) use battersea_kit::node::{record, render, token};
use battersea_model::{
    engine::EngineChatParameters, EngineAdapter, EngineAdapterRequest, EngineOperation,
    EngineTextStreamRequest, Failure, Message,
};
use battersea_runtime::{error_codes, Error, RegistryBuilder, Token};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

pub mod chat;
pub mod inline;
pub mod sinks;
pub mod sources;
pub use chat::ChatHandler;
pub use inline::{
    BufferHandler, CompactionParserHandler, RefinementParserHandler, SignalTapHandler,
};
pub use sinks::{
    CompactionRequestHandler, MemoryOutputHandler, OutputHandler, RefinementOutputHandler,
    TranscriptOutputHandler,
};
pub use sources::{
    MemoryHandler, PromptHandler, RefinementSourceHandler, StaticPromptHandler, TranscriptHandler,
};

/// Installs the kit's handlers on a host that implements [`Port`].
pub fn register_handlers<H: Port>(builder: &mut RegistryBuilder<H>) -> Result<(), String> {
    builder.register(PromptHandler)?;
    builder.register(StaticPromptHandler)?;
    builder.register(TranscriptHandler)?;
    builder.register(MemoryHandler)?;
    builder.register(ChatHandler)?;
    builder.register(BufferHandler)?;
    builder.register(SignalTapHandler)?;
    builder.register(OutputHandler)?;
    builder.register(TranscriptOutputHandler)?;
    builder.register(CompactionRequestHandler)?;
    builder.register(CompactionParserHandler)?;
    builder.register(MemoryOutputHandler)?;
    builder.register(RefinementSourceHandler)?;
    builder.register(RefinementParserHandler)?;
    builder.register(RefinementOutputHandler)?;
    Ok(())
}

/// The node's unsigned parameter, the manifest's default applied.
pub(crate) fn unsigned(
    node: &FlowNode,
    definition: &FlowNodeDefinition,
    name: &str,
) -> Option<u64> {
    effective_parameter_value(node, definition, name).and_then(|value| value.as_u64())
}

/// `text` as a plain-text prompt fragment.
pub(crate) fn fragment(text: impl Into<String>) -> Token {
    Token {
        token_type: "prompt.fragment".into(),
        value: prompt_fragment_value(text, PromptFragmentEncoding::PlainText),
    }
}

/// The text of a `prompt.fragment` or `chat.raw` token.
pub(crate) fn text_of(token: &Token) -> Result<String, Error> {
    prompt_fragment_text(&token.value).ok_or_else(|| {
        Error::invalid_request(
            error_codes::INCOMPATIBLE_TOKEN_TYPE,
            battersea_model::Failure::from("The token carries no text.")
                .with_context("tokenType", token.token_type.as_str()),
        )
    })
}

/// The turns a `conversation.turn` or `conversation.turns` token carries.
pub(crate) fn turns_of<X: DeserializeOwned>(token: &Token) -> Result<Vec<Turn<X>>, Error> {
    match token.token_type.as_str() {
        "conversation.turn" => Ok(vec![record(token)?]),
        _ => record(token),
    }
}

/// The messages a chat request makes of `turns`.
pub(crate) fn messages<X>(turns: &[Turn<X>]) -> Vec<Message> {
    turns
        .iter()
        .map(|turn| Message {
            role: turn.role,
            content: turn.content.clone(),
        })
        .collect()
}

/// A request for `messages` with `chat` and the tools of `plan`, allowed `rounds` tool rounds.
pub(crate) fn request(
    messages: Vec<Message>,
    chat: EngineChatParameters,
    plan: &ToolPlan,
    rounds: usize,
) -> EngineTextStreamRequest {
    EngineTextStreamRequest {
        mock_response: None,
        shared: EngineAdapterRequest {
            operation: EngineOperation::FlowTextStream,
            messages,
            chat,
            debug_rules: None,
        },
        local_tools: plan.definitions.clone(),
        local_tool_executor: plan.executor.clone(),
        max_tool_rounds: rounds,
    }
}

/// The input tokens `engine` counts for `messages`, as it counts a chat request without tools.
/// An empty list measures zero without a request, since the adapters refuse one. The request
/// keeps the default round limit, which the adapters validate although no tool is offered.
pub(crate) async fn count(
    engine: &dyn EngineAdapter,
    messages: Vec<Message>,
) -> Result<u64, Failure> {
    if messages.is_empty() {
        return Ok(0);
    }
    let chat = EngineChatParameters::neutral();
    let rounds = chat.max_tool_rounds();
    counted(
        engine
            .count_tokens(request(messages, chat, &ToolPlan::default(), rounds))
            .await?,
    )
}

/// The input tokens a count states. A count that states none measures nothing against a
/// budget, so it is a failure of the engine.
pub(crate) fn counted(usage: battersea_model::Usage) -> Result<u64, Failure> {
    usage
        .input_tokens
        .ok_or_else(|| Failure::from("The engine counted no input tokens."))
}

/// A provider's refusal as the kit's `conversation.provider_failed`.
pub(crate) fn provider_failed(error: &Failure) -> Error {
    Error::recoverable(codes::PROVIDER_FAILED, error.clone())
}

/// What the formatter blocks bind for one turn.
pub(crate) fn turn_binding<X>(turn: &Turn<X>) -> Value {
    json!({"role": turn.role, "text": turn.text_content()})
}

/// The clock reading of `host`, in milliseconds since the Unix epoch.
pub(crate) fn now<H: Port>(host: &H) -> Result<u64, Error> {
    host.clock()
        .unix_ms()
        .ok_or_else(|| Error::internal("The clock reads before the Unix epoch."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use battersea_model::{
        engine::EngineBackendCapabilities, EngineAdapterDebugContext, EngineBackendConfig,
        EngineTextStream, Role,
    };

    /// contracts/failures.md, Kits: a kit's provider failure carries the adapter's failure
    /// unchanged, so the host holds the provider's refusal detail and its request identifier.
    #[test]
    fn a_provider_failure_reaches_the_host_unchanged() {
        use battersea_model::{ErrorKind, Reporter};
        let mut failure = Failure::new(
            "anthropic",
            "Provider refused the request.",
            ErrorKind::Refusal,
        )
        .with_native(
            Reporter::Provider,
            json!({"delta": {"stop_reason": "refusal", "stop_details": {
                    "category": "fixture_category", "explanation": "A fixture policy applies."}}}),
        );
        failure.exchange.request_id = Some("req-fixture".into());
        let error: Error = provider_failed(&failure);
        assert_eq!(error.failure(), &failure);
        assert_eq!(error.reason_code(), Some(codes::PROVIDER_FAILED));
        let classified = error
            .recoverable_node_failure()
            .expect("a recoverable failure");
        assert_eq!(classified.code, codes::PROVIDER_FAILED);
        assert_eq!(classified.failure, failure);
    }

    /// Counts as the built-in adapters do: the request is validated first.
    struct Validating;
    #[async_trait]
    impl EngineAdapter for Validating {
        fn describe_debug_context(&self) -> EngineAdapterDebugContext {
            EngineAdapterDebugContext {
                provider: "test".into(),
                backend: "validating".into(),
                model: "validating".into(),
                sdk: "test".into(),
                base_url: None,
                timeout_ms: None,
                max_retries: None,
            }
        }
        async fn count_tokens(
            &self,
            request: EngineTextStreamRequest,
        ) -> Result<battersea_model::Usage, Failure> {
            let backend = EngineBackendConfig {
                binding: None,
                id: "test".into(),
                provider: "test".into(),
                label: "Test".into(),
                enabled: true,
                model: "validating".into(),
                display_order: None,
                chat: EngineChatParameters::neutral(),
                capabilities: EngineBackendCapabilities::mock(),
                context_window_tokens: 1_000,
                options: Default::default(),
                credential: None,
                short_description: String::new(),
                long_description: String::new(),
            };
            battersea_model::validate_chat_request(&backend, &request)?;
            Ok(battersea_model::Usage::input(
                request.shared.messages.len() as u64
            ))
        }
        async fn stream_text(
            &self,
            _request: EngineTextStreamRequest,
        ) -> Result<EngineTextStream, Failure> {
            unreachable!("counting only")
        }
    }

    #[tokio::test]
    async fn a_counting_request_passes_the_adapters_validation() {
        let messages = vec![Message::text(Role::User, "hello".into())];
        assert_eq!(count(&Validating, messages).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn an_empty_list_measures_zero_without_a_request() {
        assert_eq!(count(&Validating, vec![]).await.unwrap(), 0);
    }
}
