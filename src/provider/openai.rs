//! ChatGPT issues a client ID, requires `stream: true` and `store: false`, and
//! returns models as a `models` array with `slug` identifiers. Inference uses
//! the public `https://api.openai.com/v1` endpoint.

pub use eggpass_provider::provider::openai::{
    ENTRY_CLIENT_ID, ISSUER, PLAN_SCOPE, REQUEST_POLICY, RESOURCE, SCOPES, api_origin,
    generate_host_id,
};

use super::{CatalogueKind, NativePaths, ProviderId, ProviderSpec};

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
        policy: REQUEST_POLICY,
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
