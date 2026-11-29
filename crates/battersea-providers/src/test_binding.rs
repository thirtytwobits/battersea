//! Service bindings for adapter tests.
#![allow(dead_code)]
use battersea_model::engine::EngineContextOverflow;
use battersea_model::{
    Authentication, CredentialReference, ProtocolRegistry, ProviderBinding, ProviderConnection,
    ProviderRegistry,
};

/// A credential reference for a binding whose test supplies the credential itself.
fn credential() -> CredentialReference {
    CredentialReference::Host("test".into())
}

/// A binding of `provider` to the service at `base_url`, speaking `adapter`'s protocol, whose
/// requests carry `auth` and `headers`.
pub(crate) fn binding(
    provider: &str,
    adapter: &str,
    base_url: &str,
    auth: Authentication,
    headers: &[(&str, &str)],
) -> ProviderBinding {
    let connection = ProviderConnection {
        base_url: base_url.into(),
        auth,
        headers: headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        delivery_origins: Vec::new(),
    }
    .normalise()
    .expect("a valid test connection");
    let mut binding = ProviderBinding {
        provider: provider.into(),
        adapter: adapter.into(),
        contract_version: 1,
        chat_streaming: vec![true, false],
        context_overflow: vec![
            EngineContextOverflow::Error,
            EngineContextOverflow::ProviderTruncate,
        ],
        revision: String::new(),
        credential_scope_revision: "test-scope".into(),
        connection,
    };
    binding.seal();
    binding
}

/// A binding whose credential travels as a bearer token.
pub(crate) fn bearer(provider: &str, adapter: &str, base_url: &str) -> ProviderBinding {
    binding(
        provider,
        adapter,
        base_url,
        Authentication::Bearer {
            credential: credential(),
        },
        &[],
    )
}

/// A binding whose credential travels in the header `header`.
pub(crate) fn header(
    provider: &str,
    adapter: &str,
    base_url: &str,
    header: &str,
    headers: &[(&str, &str)],
) -> ProviderBinding {
    binding(
        provider,
        adapter,
        base_url,
        Authentication::Header {
            header: header.into(),
            credential: credential(),
        },
        headers,
    )
}

/// A binding whose credential travels in the query parameter `parameter`.
pub(crate) fn query(
    provider: &str,
    adapter: &str,
    base_url: &str,
    parameter: &str,
) -> ProviderBinding {
    binding(
        provider,
        adapter,
        base_url,
        Authentication::Query {
            parameter: parameter.into(),
            credential: credential(),
        },
        &[],
    )
}

/// Moves `binding` to the service at `base_url`, keeping its authentication and headers.
pub(crate) fn rebase(binding: &mut Option<ProviderBinding>, base_url: &str) {
    let bound = binding.as_mut().expect("a bound test backend");
    bound.connection.base_url = base_url.into();
    bound.connection = bound
        .connection
        .normalise()
        .expect("a valid test connection");
    bound.seal();
}

/// The media binding of the built-in `provider`, at the service whose API directory is
/// `base_url`.
pub(crate) fn media(provider: &str, base_url: &str) -> ProviderBinding {
    match provider {
        "openai" => bearer(provider, "openai-images", base_url),
        "google" => header(
            provider,
            "google-interactions",
            base_url,
            "x-goog-api-key",
            &[],
        ),
        "runway" => binding(
            provider,
            "runway-tasks",
            base_url,
            Authentication::Bearer {
                credential: credential(),
            },
            &[("x-runway-version", "2024-11-06")],
        ),
        "replicate" => bearer(provider, "replicate-predictions", base_url),
        other => panic!("no media binding for {other}"),
    }
}

/// The provider name these tests give the service of each built-in chat adapter that
/// contacts one.
pub(crate) const CHAT_ADAPTERS: &[(&str, &str)] = &[
    ("openai", "openai-responses"),
    ("anthropic", "anthropic-messages"),
    ("google", "google-generate-content"),
];

/// The chat binding of the built-in `provider`, at the service whose API directory is
/// `base_url`.
pub(crate) fn chat(provider: &str, base_url: &str) -> ProviderBinding {
    let adapter = CHAT_ADAPTERS
        .iter()
        .find(|(name, _)| *name == provider)
        .map(|(_, adapter)| *adapter)
        .unwrap_or_else(|| panic!("no chat binding for {provider}"));
    match provider {
        "anthropic" => header(
            provider,
            adapter,
            base_url,
            "x-api-key",
            &[("anthropic-version", "2023-06-01")],
        ),
        "google" => query(provider, adapter, base_url, "key"),
        _ => bearer(provider, adapter, base_url),
    }
}

/// A registry that makes the adapter `adapter` names, for the provider `provider`.
pub(crate) fn registry(
    protocols: &ProtocolRegistry,
    provider: &str,
    adapter: &str,
) -> ProviderRegistry {
    let adapter = protocols.adapter(adapter).expect("a registered adapter");
    let mut registry = ProviderRegistry::default();
    if let Some(chat) = &adapter.chat {
        registry
            .register_chat(provider, chat.clone())
            .expect("one chat registration");
    }
    if let Some(media) = &adapter.media {
        registry
            .register_media(provider, media.clone())
            .expect("one media registration");
    }
    registry
}
