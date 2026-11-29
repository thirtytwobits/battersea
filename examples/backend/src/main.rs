//! A standalone application: declared services, a local tool and media generation.
use battersea_model::{engine::*, media::*, *};
use battersea_tools::ToolRegistry;
use clapham::{Bounds, Call, Contribution, Effect, OAuthContext, TypedOperation};
use futures_util::StreamExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// The text the echo operation is called with, and returns.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Text {
    text: String,
}
/// The application's services and backends: one keyless mock service, reached by a chat
/// backend whose model calls the echo tool, and by an image backend.
fn configuration() -> Result<battersea_config::ProviderConfiguration, serde_json::Error> {
    let keyless = json!({"adapter": "mock", "baseUrl": "", "auth": {"type": "none"}});
    serde_json::from_value(json!({
        "version": 1,
        "providers": {"example": {"chat": keyless, "media": keyless}},
        "backends": {"example-chat": {
            "provider": "example",
            "label": "Example chat",
            "model": "example",
            "contextWindowTokens": 8192,
            "capabilities": EngineBackendCapabilities::mock(),
            "properties": {
                "stream": true,
                "temperature": 1,
                "stopSequences": [],
                "toolExecution": "engine-orchestrated",
                "maxToolRounds": 2,
                "toolChoice": {"mode": "auto"},
                "contextOverflow": "error",
            },
            "options": {
                "mockToolCalls": [
                    {"name": "example.echo", "arguments": {"text": "tool result"}, "round": 1},
                ],
                "mockStreamDelayMultiplier": 0,
            },
        }},
        "mediaBackends": {"example-image": {
            "provider": "example",
            "capability": "image-generation",
            "label": "Example image",
            "model": "example",
            "capabilities": MediaBackendCapabilities::mock(),
            "options": {"mockUrl": "https://example.invalid/image.png"},
        }},
    }))
}
async fn demonstrate() -> Result<(), Box<dyn std::error::Error>> {
    let mut protocols = ProtocolRegistry::default();
    battersea_providers::register_builtin_adapters(&mut protocols)?;
    let configuration = configuration()?;
    let chat = battersea_config::resolve_chat_parameters(
        configuration.backends["example-chat"]
            .properties
            .clone()
            .expect("the chat backend states its properties"),
    )?;
    // The host owns time; tests of this host pass a clock they advance.
    let clock: Arc<dyn battersea_model::Clock> = Arc::new(battersea_model::SystemClock);
    let providers = configuration.validate(&protocols)?.bind(
        &EnvironmentCredentials {
            scope_revision: "example-account-1".into(),
        },
        None,
        clock,
    );
    let echo = TypedOperation::<Text, Text>::new(
        "example.echo",
        "Echo the supplied text.",
        Effect::Query,
    )?
    .title("Echo text");
    let set = clapham::compose(
        [Contribution::new("example")
            .typed_operation(echo, |_: Call, text: Text| async move { Ok(text) })],
        Bounds::default(),
    )?;
    let selection = set.select(["example.echo"])?;
    // The host verifies the grant each run's tool calls are made under.
    let grant = OAuthContext::from_verified(
        "https://identity.example.com",
        "https://backend.example.com",
        "example-agent",
        Vec::<String>::new(),
    );
    let tools = ToolRegistry::new(set, selection, grant)?;
    let adapter = providers
        .chat("example-chat")
        .ok_or("the chat backend is bound")?;
    let input = "A quiet landscape.";
    let mut stream = adapter
        .stream_text(EngineTextStreamRequest {
            shared: EngineAdapterRequest {
                operation: EngineOperation::FlowTextStream,
                messages: vec![Message::text(Role::User, input.into())],
                chat,
                debug_rules: None,
            },
            local_tools: tools.definitions(),
            local_tool_executor: Some(Arc::new(tools)),
            max_tool_rounds: 2,
            mock_response: None,
        })
        .await?;
    let mut completed_tool = false;
    let mut output = String::new();
    while let Some(event) = stream.next().await {
        match event? {
            EngineTextStreamEvent::ToolCallCompleted { ok, result, .. } => {
                assert!(ok);
                assert!(result.get("text").is_some());
                completed_tool = true;
            }
            EngineTextStreamEvent::TextDelta { text } => output.push_str(&text),
            _ => {}
        }
    }
    assert!(completed_tool && output.contains(input) && output.contains("tool result"));
    let generator = providers
        .media("example-image")
        .ok_or("the image backend is bound")?;
    let prepared = generator.prepare(MediaRenderRequest {
        kind: MediaKind::Image,
        prompt_text: input.into(),
        negative_prompt: None,
        references: vec![],
        options: MediaGenerationHints::default(),
    })?;
    let submission = generator
        .submit(prepared, CancellationToken::new(), None, None)
        .await?;
    let MediaSubmission::Complete(result) = submission else {
        return Err("Mock generation must complete synchronously".into());
    };
    assert!(!result.assets.is_empty());
    assert!(result
        .assets
        .iter()
        .all(|asset| asset.media_type == MediaRenderType::Image));
    println!("Chat, registered tool and media completed independently.");
    Ok(())
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    demonstrate().await
}
#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn standalone_backend_contract() {
        super::demonstrate().await.unwrap();
    }
}
