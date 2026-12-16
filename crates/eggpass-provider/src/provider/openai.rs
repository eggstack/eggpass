//! ChatGPT issues a client ID, requires `stream: true` and `store: false`, and
//! returns models as a `models` array with `slug` identifiers. Inference uses
//! the public `https://api.openai.com/v1` endpoint.

use super::RequestPolicy;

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

/// The request policy ChatGPT's Responses route requires.
pub const REQUEST_POLICY: RequestPolicy = RequestPolicy {
    strip_fields: REJECTED_FIELDS,
    force_stream: true,
    force_store_false: true,
    require_input_array: true,
};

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
}
