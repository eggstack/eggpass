//! ChatGPT issues a client ID, requires `stream: true` and `store: false`, and
//! returns models as a `models` array with `slug` identifiers. Inference uses
//! the public `https://api.openai.com/v1` endpoint.

use super::{CatalogueKind, NativePaths, ProviderId, ProviderSpec, RequestPolicy};

/// OpenAI returns a different client ID during first registration.
pub const ENTRY_CLIENT_ID: &str = "dynamic_agent_client";

pub const ISSUER: &str = "https://auth.openai.com";

pub const RESOURCE: &str = "https://api.openai.com/v1";

/// Scopes for refresh tokens and ChatGPT plan access.
pub const SCOPES: &[&str] = &[
    "openid",
    "profile",
    "email",
    "offline_access",
    "resource.invoke",
    "chatgpt.tokens.use.direct",
];

/// The scope whose presence means ChatGPT plan usage is enabled.
pub const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";

/// Fields the SIWC route rejects. `max_output_tokens` is accepted and stays
/// in the request body.
pub const REJECTED_FIELDS: &[&str] = &[
    "background",
    "conversation",
    "max_tool_calls",
    "metadata",
    "moderation",
    "multi_agent",
    "prompt",
    "prompt_cache_retention",
    "safety_identifier",
    "temperature",
    "top_logprobs",
    "top_p",
    "truncation",
    "user",
];

/// Catalogue fields safe to expose. The upstream's internal instructions are
/// excluded because they contain private prompt text.
pub const CATALOGUE_FIELDS: &[&str] = &[
    "display_name",
    "description",
    "supported_reasoning_levels",
    "default_reasoning_level",
    "supports_reasoning_effort_updates",
    "supports_reasoning_summaries",
    "supports_reasoning_summary_parameter",
    "multi_agent_reasoning_effort",
    "context_window",
    "max_context_window",
    "truncation_policy",
    "default_verbosity",
    "support_verbosity",
    "input_modalities",
    "tool_mode",
    "shell_type",
    "experimental_supported_tools",
    "supported_in_api",
    "priority",
    "service_tiers",
    "additional_speed_tiers",
];

/// Generate a stable, non-user-identifying installation ID for SIWC. UUIDv4
/// is supported as an alternative to a JWK thumbprint.
pub fn generate_host_id() -> String {
    use rand::Rng;

    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Strip `/v1` from the base URL because inference paths already include it.
pub fn api_origin(resource: &str) -> String {
    let trimmed = resource.trim_end_matches('/');
    trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_string()
}

/// Build the ChatGPT provider spec from the configuration.
pub fn spec(config: &crate::config::Config) -> ProviderSpec {
    let oauth = &config.oauth.openai;
    let resource = oauth.resource.clone();

    let mut extra_authorize_params = vec![("resource".to_string(), resource.clone())];

    // The stable host ID is required on every authorization request.
    if let Some(host_id) = &oauth.ext_agent_host_id {
        extra_authorize_params.push(("ext_agent_host_id".to_string(), host_id.clone()));
    }

    // Send the agent hint only during registration, not when reusing the
    // issued client ID.
    let registration_params = vec![("agent_name_hint".to_string(), oauth.agent_name_hint.clone())];

    ProviderSpec {
        id: ProviderId::OpenAi,
        display_name: "ChatGPT",
        issuer: oauth.issuer.clone(),
        authorize_path: "/api/accounts/authorize".to_string(),
        token_path: "/api/accounts/oauth/token".to_string(),
        device_path: None,
        userinfo_path: Some("/api/accounts/oauth/userinfo".to_string()),
        revocation_path: Some("/api/accounts/oauth/revoke".to_string()),
        callback_path: "/auth/callback",
        entry_client_id: ENTRY_CLIENT_ID.to_string(),
        scopes: oauth.scopes.clone(),
        extra_authorize_params,
        registration_params,
        extra_token_params: vec![("resource".to_string(), resource.clone())],
        base_url: api_origin(&resource),
        extra_headers: Vec::new(),
        policy: RequestPolicy {
            strip_fields: REJECTED_FIELDS,
            force_stream: true,
            force_store_false: true,
            require_input_array: true,
        },
        supports_device_flow: false,
        // Sign in with ChatGPT issues a client id of its own and returns it in
        // the callback, so a pasted code would carry no client id to exchange.
        issues_client_id: true,
        trusted_device_hosts: &[],
        catalogue: CatalogueKind::SlugArray,
        native_paths: NativePaths::ResponsesOnly,
        // The subscription token hit the hardened OAuth boundary with 401, so
        // endpoint support is unmeasured. Re-probe with an accepted credential.
        media_paths: &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_api_origin_has_no_version_prefix() {
        assert_eq!(
            api_origin("https://api.openai.com/v1"),
            "https://api.openai.com"
        );
        assert_eq!(
            api_origin("https://api.openai.com/v1/"),
            "https://api.openai.com"
        );
        assert_eq!(
            api_origin("https://api.openai.com"),
            "https://api.openai.com"
        );
    }

    #[test]
    fn the_spec_sends_requests_to_the_origin() {
        let config = crate::config::Config::default();
        let spec = spec(&config);
        assert_eq!(spec.base_url, "https://api.openai.com");

        let target = crate::upstream::build_path("/v1/responses", "");
        assert_eq!(
            format!("{}{target}", spec.base_url),
            "https://api.openai.com/v1/responses"
        );
    }
}
