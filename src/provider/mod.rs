//! Provider specs centralize OAuth, request, catalogue, and inference differences.
//! Shared auth and routing code operate against the spec.

pub mod media_probe;
pub mod openai;
pub mod usage;
pub mod xai;

pub use eggpass_provider::provider::{
    CatalogueKind, MediaPath, NativePaths, ProviderId, RequestPolicy, catalogue_ids,
    content_type_matches, merge_catalogues, normalize_catalogue,
};

#[derive(Debug, Clone)]
pub struct ProviderSpec {
    pub id: ProviderId,
    pub display_name: &'static str,
    pub issuer: String,
    pub authorize_path: String,
    pub token_path: String,
    pub device_path: Option<String>,
    pub userinfo_path: Option<String>,
    pub revocation_path: Option<String>,
    /// SIWC requires `/auth/callback` exactly; only the port may vary.
    pub callback_path: &'static str,
    pub entry_client_id: String,
    pub scopes: Vec<String>,
    pub extra_authorize_params: Vec<(String, String)>,
    /// SIWC sends the agent name hint only during registration.
    pub registration_params: Vec<(String, String)>,
    pub extra_token_params: Vec<(String, String)>,
    pub base_url: String,
    pub extra_headers: Vec<(&'static str, String)>,
    pub policy: RequestPolicy,
    pub supports_device_flow: bool,
    /// Issued-client providers require the full callback: a pasted code lacks
    /// the client ID needed by the token exchange.
    pub issues_client_id: bool,
    pub trusted_device_hosts: &'static [&'static str],
    pub catalogue: CatalogueKind,
    pub native_paths: NativePaths,
    pub media_paths: &'static [MediaPath],
}

impl ProviderSpec {
    pub fn revocation_endpoint(&self) -> Option<String> {
        self.revocation_path
            .as_ref()
            .map(|path| format!("{}{}", self.issuer, path))
    }
}

pub fn spec_for(id: ProviderId, config: &crate::config::Config) -> ProviderSpec {
    match id {
        ProviderId::Xai => xai::spec(config),
        ProviderId::OpenAi => openai::spec(config),
    }
}

pub struct ProviderRuntime {
    pub spec: ProviderSpec,
    pub client: crate::auth::OAuthClient,
    pub tokens: crate::auth::TokenManager,
}

impl ProviderRuntime {
    pub fn new(
        id: ProviderId,
        config: &crate::config::Config,
        paths: &crate::paths::Paths,
    ) -> ProviderRuntime {
        let spec = spec_for(id, config);

        // The client id we present is the one the provider issued, when it has
        // issued one, and the entrypoint otherwise.
        let client_id = stored_client_id(paths, id).unwrap_or_else(|| spec.entry_client_id.clone());
        let client = crate::auth::OAuthClient::for_provider(&spec, &client_id);

        let tokens =
            crate::auth::TokenManager::new(paths.credential_file(id.as_str()), client.clone())
                .with_import_source(import_source(id, paths));

        ProviderRuntime {
            spec,
            client,
            tokens,
        }
    }
}

fn stored_client_id(paths: &crate::paths::Paths, id: ProviderId) -> Option<String> {
    let stored = crate::auth::store::load(&paths.credential_file(id.as_str())).ok()??;
    if stored.client_id.is_empty() {
        None
    } else {
        Some(stored.client_id)
    }
}

fn import_source(id: ProviderId, paths: &crate::paths::Paths) -> Option<std::path::PathBuf> {
    match id {
        // The official Grok CLI's file is an import source for x.ai.
        ProviderId::Xai => paths.grok_cli_auth_file(),
        ProviderId::OpenAi => None,
    }
}
