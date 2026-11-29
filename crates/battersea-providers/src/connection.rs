//! HTTP composition for an explicitly configured service binding.
#![cfg_attr(
    not(any(
        feature = "openai",
        feature = "anthropic",
        feature = "google",
        feature = "runway",
        feature = "replicate"
    )),
    allow(dead_code)
)]
use battersea_model::{
    Authentication, EngineBackendConfig, ErrorKind, Failure, ProviderBinding,
    ProviderContentOrigin, SecretString,
};
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue},
    RequestBuilder,
};

/// The binding an adapter of `provider`'s backend is made with. Every adapter reaches its
/// service through one.
pub(crate) fn required<'a>(
    provider: &str,
    binding: Option<&'a ProviderBinding>,
) -> Result<&'a ProviderBinding, Failure> {
    binding.ok_or_else(|| {
        Failure::new(
            provider,
            "The backend is not bound to a service.",
            ErrorKind::InvalidRequest,
        )
    })
}

/// The origin of the content `backend`'s service returns: the binding it is reached through.
pub(crate) fn origin(backend: &EngineBackendConfig) -> Result<ProviderContentOrigin, Failure> {
    Ok(required(&backend.provider, backend.binding.as_ref())?.origin())
}

pub(crate) fn headers(
    binding: &ProviderBinding,
    credential: Option<&SecretString>,
) -> Result<HeaderMap, Failure> {
    let invalid = || {
        Failure::new(
            &binding.provider,
            "Invalid authentication declaration or credential.",
            ErrorKind::InvalidRequest,
        )
    };
    let mut headers = HeaderMap::new();
    for (key, value) in &binding.connection.headers {
        headers.insert(
            HeaderName::from_bytes(key.as_bytes()).map_err(|cause| invalid().caused_by(&cause))?,
            HeaderValue::from_str(value).map_err(|cause| invalid().caused_by(&cause))?,
        );
    }
    let header = match &binding.connection.auth {
        Authentication::None | Authentication::Query { .. } => None,
        Authentication::Bearer { .. } => Some((
            "authorization",
            format!("Bearer {}", credential.ok_or_else(invalid)?.expose()),
        )),
        Authentication::Header { header, .. } => Some((
            header.as_str(),
            credential.ok_or_else(invalid)?.expose().to_owned(),
        )),
    };
    if let Some((name, value)) = header {
        let mut value = HeaderValue::from_str(&value).map_err(|_credential| invalid())?;
        value.set_sensitive(true);
        headers.insert(
            HeaderName::from_bytes(name.as_bytes()).map_err(|cause| invalid().caused_by(&cause))?,
            value,
        );
    }
    Ok(headers)
}
pub(crate) fn authenticate(
    request: RequestBuilder,
    binding: &ProviderBinding,
    credential: Option<&SecretString>,
) -> Result<RequestBuilder, Failure> {
    let request = request.headers(headers(binding, credential)?);
    Ok(match &binding.connection.auth {
        Authentication::Query { parameter, .. } => request.query(&[(
            parameter,
            credential
                .ok_or_else(|| {
                    Failure::new(
                        &binding.provider,
                        "Missing credential.",
                        ErrorKind::InvalidRequest,
                    )
                })?
                .expose(),
        )]),
        _ => request,
    })
}
/// The service's API directory, with no trailing slash.
#[cfg(any(feature = "openai", feature = "anthropic", feature = "runway"))]
pub(crate) fn base(binding: &ProviderBinding) -> String {
    binding.connection.base_url.trim_end_matches('/').to_owned()
}
#[cfg(any(feature = "openai", feature = "google"))]
pub(crate) fn segment(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}
