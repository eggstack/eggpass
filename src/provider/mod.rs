//! Provider specs centralize OAuth, request, catalogue, and inference differences.
//! Shared auth and routing code operate against the spec.

pub mod media_probe;
pub mod openai;
pub mod usage;
pub mod xai;

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProviderId {
    /// x.ai, reached with the public Grok CLI client id.
    Xai,
    /// ChatGPT, reached through Sign in with ChatGPT for Open Source.
    OpenAi,
}

impl serde::Serialize for ProviderId {
    /// The provider's configuration-file spelling, so a machine-readable
    /// report names a provider the way the rest of the tool does.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for ProviderId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = <String as serde::Deserialize>::deserialize(deserializer)?;
        Self::parse(&value).ok_or_else(|| serde::de::Error::custom("unknown provider"))
    }
}

impl ProviderId {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderId::Xai => "xai",
            ProviderId::OpenAi => "openai",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            ProviderId::Xai => "x.ai",
            ProviderId::OpenAi => "ChatGPT",
        }
    }

    pub fn parse(value: &str) -> Option<ProviderId> {
        match value {
            "xai" | "x.ai" | "grok" => Some(ProviderId::Xai),
            "openai" | "chatgpt" => Some(ProviderId::OpenAi),
            _ => None,
        }
    }

    /// Every provider, in the order they are shown to the user.
    pub fn all() -> [ProviderId; 2] {
        [ProviderId::Xai, ProviderId::OpenAi]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogueKind {
    /// `{"data": [{"id": "..."}]}` — the OpenAI-compatible shape.
    DataArray,
    /// `{"models": [{"slug": "...", "visibility": "list"}]}` — the Sign in with
    /// ChatGPT shape, where `slug` is the model id.
    SlugArray,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativePaths {
    /// Both `/v1/chat/completions` and `/v1/responses`.
    Both,
    /// Only `/v1/responses`. A Chat Completions request has to be translated
    /// into a Responses request first.
    ResponsesOnly,
}

/// Media endpoints are declared only after live-account confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaPath {
    pub method: &'static str,
    pub path: &'static str,
    pub response_types: &'static [&'static str],
}

/// Routes and probes use the same media-type check; optional parameters such
/// as `charset` are ignored.
pub fn content_type_matches(response_types: &[&str], content_type: Option<&str>) -> bool {
    let Some(content_type) = content_type else {
        return false;
    };
    if response_types.is_empty() {
        return true;
    }

    let media_type = content_type.split(';').next().unwrap_or_default().trim();
    response_types
        .iter()
        .any(|expected| media_type.eq_ignore_ascii_case(expected))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RequestPolicy {
    pub strip_fields: &'static [&'static str],
    pub force_stream: bool,
    pub force_store_false: bool,
    pub require_input_array: bool,
}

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

///
/// The result is `{"object": "list", "data": [{"id": ..., "object": "model"}]}`.
pub fn normalize_catalogue(kind: CatalogueKind, body: &[u8]) -> Vec<u8> {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };

    let models: Vec<Value> = match kind {
        CatalogueKind::DataArray => value
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        CatalogueKind::SlugArray => value
            .get("models")
            .and_then(Value::as_array)
            .map(|models| {
                models
                    .iter()
                    .filter(|model| model.get("visibility").and_then(Value::as_str) == Some("list"))
                    .map(|model| {
                        let slug = model
                            .get("slug")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let mut entry = serde_json::Map::new();
                        entry.insert("id".to_string(), serde_json::json!(slug));
                        entry.insert("object".to_string(), serde_json::json!("model"));
                        entry.insert("owned_by".to_string(), serde_json::json!("openai"));

                        // Preserve provider-published capability data.
                        for field in openai::CATALOGUE_FIELDS {
                            if let Some(value) = model.get(*field) {
                                entry.insert((*field).to_string(), value.clone());
                            }
                        }

                        serde_json::Value::Object(entry)
                    })
                    .collect()
            })
            .unwrap_or_default(),
    };

    let models: Vec<Value> = models
        .into_iter()
        .map(|mut model| {
            if let Some(entry) = model.as_object_mut() {
                add_aliases(entry);
            }
            model
        })
        .collect();

    let output = serde_json::json!({
        "object": "list",
        "data": models,
    });
    serde_json::to_vec(&output).unwrap_or_else(|_| body.to_vec())
}

/// Add client aliases from published metadata; do not infer capabilities.
fn add_aliases(entry: &mut serde_json::Map<String, Value>) {
    let display_name = entry
        .get("display_name")
        .and_then(Value::as_str)
        .map(str::to_string);
    if let Some(name) = display_name {
        entry
            .entry("name".to_string())
            .or_insert_with(|| Value::String(name));
    }

    // ChatGPT uses `context_window`; x.ai uses `context_length`.
    let context = entry
        .get("context_window")
        .or_else(|| entry.get("context_length"))
        .cloned();
    if let Some(context) = context {
        entry
            .entry("limit".to_string())
            .or_insert_with(|| serde_json::json!({ "context": context }));
        entry.entry("context_length".to_string()).or_insert(context);
    }

    // Without published effort levels there is no reasoning alias. In
    // particular, a default alone does not establish an effort selector.
    let levels = effort_levels(entry);
    if levels.is_empty() {
        return;
    }

    // ChatGPT publishes a top-level default; x.ai publishes the equivalent
    // value inside capabilities. Neither value is inferred from the levels.
    let default_effort = entry
        .get("default_reasoning_level")
        .and_then(Value::as_str)
        .filter(|effort| !effort.is_empty())
        .or_else(|| {
            entry
                .get("capabilities")
                .and_then(|capabilities| capabilities.get("default_reasoning_effort"))
                .and_then(Value::as_str)
                .filter(|effort| !effort.is_empty())
        })
        .map(str::to_string);
    if let Some(default) = default_effort.as_ref() {
        entry
            .entry("default_reasoning_level".to_string())
            .or_insert_with(|| Value::String(default.clone()));
    }

    // Preserve collisions under `reasoning.provider`; retain other upstream
    // reasoning properties at their original path.
    let supported_efforts = serde_json::json!(levels.clone());
    let native_reasoning = entry.remove("reasoning");
    let has_collision = match native_reasoning.as_ref() {
        Some(Value::Object(native)) => {
            let supported_conflict = native
                .get("supported_efforts")
                .is_some_and(|value| value != &supported_efforts);
            let default_conflict = match (native.get("default_effort"), default_effort.as_ref()) {
                (Some(value), Some(default)) => value != &Value::String(default.clone()),
                (Some(_), None) => true,
                (None, _) => false,
            };
            supported_conflict || default_conflict
        }
        Some(_) => true,
        None => false,
    };
    let mut reasoning = match native_reasoning {
        Some(Value::Object(native)) if !has_collision => native,
        Some(native) => {
            let mut reasoning = serde_json::Map::new();
            reasoning.insert("provider".to_string(), native);
            reasoning
        }
        None => serde_json::Map::new(),
    };
    reasoning.insert("supported_efforts".to_string(), supported_efforts);
    if let Some(default) = default_effort {
        reasoning.insert("default_effort".to_string(), Value::String(default));
    }
    entry.insert("reasoning".to_string(), Value::Object(reasoning));

    // Preserve Eggpass's existing alias without replacing provider-owned
    // capability fields.
    let capabilities = entry
        .entry("capabilities".to_string())
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if let Some(capabilities) = capabilities.as_object_mut() {
        capabilities
            .entry("reasoning".to_string())
            .or_insert_with(|| serde_json::json!({ "supported": true, "effort": levels }));
    }
}

/// Read effort levels from either provider shape; ignore malformed entries
/// and preserve the provider's order.
fn effort_levels(entry: &serde_json::Map<String, Value>) -> Vec<String> {
    let levels: Vec<String> = entry
        .get("supported_reasoning_levels")
        .and_then(Value::as_array)
        .map(|levels| {
            levels
                .iter()
                .filter_map(|level| level.get("effort").and_then(Value::as_str))
                .filter(|effort| !effort.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if !levels.is_empty() {
        return levels;
    }

    entry
        .get("capabilities")
        .and_then(|capabilities| capabilities.get("reasoning_effort"))
        .and_then(Value::as_array)
        .map(|levels| {
            levels
                .iter()
                .filter_map(Value::as_str)
                .filter(|effort| !effort.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub fn catalogue_ids(kind: CatalogueKind, body: &[u8]) -> Vec<String> {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    match kind {
        CatalogueKind::DataArray => value
            .get("data")
            .and_then(Value::as_array)
            .map(|models| {
                models
                    .iter()
                    .filter_map(|model| model.get("id").and_then(Value::as_str))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        CatalogueKind::SlugArray => value
            .get("models")
            .and_then(Value::as_array)
            .map(|models| {
                models
                    .iter()
                    .filter(|model| model.get("visibility").and_then(Value::as_str) == Some("list"))
                    .filter_map(|model| model.get("slug").and_then(Value::as_str))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// Merge per-provider model arrays into the OpenAI list object.
///
/// The order of `catalogues` is the provider precedence: for a duplicate id the
/// first provider wins, so callers pass `ProviderId::all` order.
pub fn merge_catalogues(catalogues: &[(ProviderId, Vec<Value>)]) -> Value {
    let mut models: Vec<Value> = Vec::new();
    for (_, entries) in catalogues {
        for model in entries {
            let id = model.get("id").and_then(Value::as_str).unwrap_or_default();
            if models
                .iter()
                .any(|existing| existing.get("id").and_then(Value::as_str) == Some(id))
            {
                continue;
            }
            models.push(model.clone());
        }
    }

    serde_json::json!({ "object": "list", "data": models })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_parse_from_their_config_names() {
        assert_eq!(ProviderId::parse("xai"), Some(ProviderId::Xai));
        assert_eq!(ProviderId::parse("x.ai"), Some(ProviderId::Xai));
        assert_eq!(ProviderId::parse("openai"), Some(ProviderId::OpenAi));
        assert_eq!(ProviderId::parse("chatgpt"), Some(ProviderId::OpenAi));
        assert_eq!(ProviderId::parse("nope"), None);
    }

    #[test]
    fn the_slug_catalogue_is_normalised_and_filtered() {
        let body = br#"{"models":[
            {"slug":"gpt-5","display_name":"GPT-5","visibility":"list"},
            {"slug":"secret","visibility":"hidden"}
        ]}"#;
        let normalized = normalize_catalogue(CatalogueKind::SlugArray, body);
        let value: Value = serde_json::from_slice(&normalized).unwrap();
        let data = value["data"].as_array().unwrap();
        assert_eq!(data.len(), 1);
        assert_eq!(data[0]["id"], "gpt-5");
        assert_eq!(data[0]["object"], "model");
    }

    #[test]
    fn the_slug_catalogue_keeps_the_upstreams_capability_data() {
        let body = br#"{"models":[{
            "slug":"gpt-6.1-sol",
            "display_name":"GPT-6.1-Sol",
            "visibility":"list",
            "supported_reasoning_levels":[{"effort":"low"},{"effort":"high"}],
            "default_reasoning_level":"low",
            "supports_reasoning_effort_updates":true,
            "context_window":500000,
            "max_context_window":872000,
            "input_modalities":["text","image"],
            "base_instructions":"You are Codex, a very long internal prompt.",
            "model_messages":{"instructions_template":"another long prompt"}
        }]}"#;

        let normalized = normalize_catalogue(CatalogueKind::SlugArray, body);
        let value: Value = serde_json::from_slice(&normalized).unwrap();
        let model = &value["data"][0];

        assert_eq!(model["id"], "gpt-6.1-sol");
        assert_eq!(model["object"], "model");
        assert_eq!(model["owned_by"], "openai");
        assert_eq!(model["display_name"], "GPT-6.1-Sol");

        assert_eq!(model["supported_reasoning_levels"][0]["effort"], "low");
        assert_eq!(model["supported_reasoning_levels"][1]["effort"], "high");
        assert_eq!(model["default_reasoning_level"], "low");
        assert_eq!(model["supports_reasoning_effort_updates"], true);

        assert_eq!(model["context_window"], 500000);
        assert_eq!(model["context_length"], 500000);
        assert_eq!(model["max_context_window"], 872000);
        assert_eq!(model["input_modalities"][1], "image");

        assert!(model.get("base_instructions").is_none());
        assert!(model.get("model_messages").is_none());
    }

    #[test]
    fn the_slug_catalogue_also_answers_the_openrouter_shape() {
        let body = br#"{"models":[{
            "slug":"gpt-6.1-sol",
            "display_name":"GPT-6.1 Sol",
            "visibility":"list",
            "supported_reasoning_levels":[{"effort":"low"},{"effort":"high"}],
            "context_window":500000
        }]}"#;

        let normalized = normalize_catalogue(CatalogueKind::SlugArray, body);
        let value: Value = serde_json::from_slice(&normalized).unwrap();
        let model = &value["data"][0];

        assert_eq!(model["name"], "GPT-6.1 Sol");
        assert_eq!(
            model["reasoning"]["supported_efforts"],
            serde_json::json!(["low", "high"])
        );
        assert!(model["reasoning"].get("default_effort").is_none());
        assert!(model["reasoning"].get("default_enabled").is_none());
        assert!(model["reasoning"].get("mandatory").is_none());
        assert_eq!(model["limit"]["context"], 500000);
        assert_eq!(model["capabilities"]["reasoning"]["supported"], true);
        assert_eq!(model["capabilities"]["reasoning"]["effort"][0], "low");
        assert_eq!(model["capabilities"]["reasoning"]["effort"][1], "high");

        assert_eq!(model["supported_reasoning_levels"][0]["effort"], "low");
        assert_eq!(model["context_window"], 500000);
    }

    #[test]
    fn the_data_catalogue_is_given_the_limit_alias() {
        let body = br#"{"data":[{
            "id":"grok-build-0.1",
            "object":"model",
            "owned_by":"xai",
            "context_length":256000
        }]}"#;

        let normalized = normalize_catalogue(CatalogueKind::DataArray, body);
        let value: Value = serde_json::from_slice(&normalized).unwrap();
        let model = &value["data"][0];

        assert_eq!(model["limit"]["context"], 256000);
        assert_eq!(model["context_length"], 256000);

        assert!(model.get("capabilities").is_none());
        assert!(model.get("reasoning").is_none());
        assert!(model.get("name").is_none());
    }

    #[test]
    fn the_data_catalogue_keeps_xais_own_capabilities() {
        let body = br#"{"data":[{
            "id":"grok-4.7",
            "object":"model",
            "owned_by":"xai",
            "context_length":500000,
            "capabilities":{
                "reasoning_effort":["low","medium","high","xhigh"],
                "default_reasoning_effort":"high"
            }
        }]}"#;

        let normalized = normalize_catalogue(CatalogueKind::DataArray, body);
        let value: Value = serde_json::from_slice(&normalized).unwrap();
        let model = &value["data"][0];

        assert_eq!(model["capabilities"]["reasoning_effort"][0], "low");
        assert_eq!(model["capabilities"]["default_reasoning_effort"], "high");
        assert_eq!(model["default_reasoning_level"], "high");

        assert_eq!(
            model["reasoning"]["supported_efforts"],
            serde_json::json!(["low", "medium", "high", "xhigh"])
        );
        assert_eq!(model["reasoning"]["default_effort"], "high");
        assert!(model["reasoning"].get("default_enabled").is_none());
        assert!(model["reasoning"].get("mandatory").is_none());
        assert_eq!(model["capabilities"]["reasoning"]["supported"], true);
        assert_eq!(model["capabilities"]["reasoning"]["effort"][3], "xhigh");
        assert_eq!(model["limit"]["context"], 500000);
    }

    #[test]
    fn malformed_and_future_efforts_keep_the_provider_order() {
        let chatgpt_body = br#"{"models":[{
            "slug":"gpt-future",
            "visibility":"list",
            "supported_reasoning_levels":[
                null,
                {"effort":7},
                {"label":"missing-effort"},
                {"effort":""},
                {"effort":"future-level"},
                {"effort":"low"}
            ]
        }]}"#;
        let normalized = normalize_catalogue(CatalogueKind::SlugArray, chatgpt_body);
        let value: Value = serde_json::from_slice(&normalized).unwrap();
        let model = &value["data"][0];
        assert_eq!(
            model["reasoning"]["supported_efforts"],
            serde_json::json!(["future-level", "low"])
        );
        assert!(model["reasoning"].get("default_effort").is_none());
        // Preserve malformed native values; filter only the additive alias.
        assert_eq!(model["supported_reasoning_levels"][0], Value::Null);

        let grok_body = br#"{"data":[{
            "id":"grok-future",
            "capabilities":{"reasoning_effort":["custom-future",null,4,"","minimal"]}
        }]}"#;
        let normalized = normalize_catalogue(CatalogueKind::DataArray, grok_body);
        let value: Value = serde_json::from_slice(&normalized).unwrap();
        assert_eq!(
            value["data"][0]["reasoning"]["supported_efforts"],
            serde_json::json!(["custom-future", "minimal"])
        );
        assert!(
            value["data"][0]["reasoning"]
                .get("default_effort")
                .is_none()
        );
    }

    #[test]
    fn reasoning_collisions_and_native_capabilities_are_preserved() {
        let body = br#"{"data":[{
            "id":"grok-collision",
            "reasoning":{"supported_efforts":["provider-only"],"default_effort":"provider-default","note":"native"},
            "capabilities":{
                "reasoning_effort":["low","future"],
                "default_reasoning_effort":"future",
                "reasoning":{"engine":"provider-engine","effort":"provider-effort"},
                "tools":true
            }
        },{
            "id":"grok-legacy-boolean",
            "reasoning":true,
            "capabilities":{"reasoning_effort":["future-level"]}
        }]}"#;
        let normalized = normalize_catalogue(CatalogueKind::DataArray, body);
        let value: Value = serde_json::from_slice(&normalized).unwrap();
        let model = &value["data"][0];

        assert_eq!(
            model["reasoning"]["supported_efforts"],
            serde_json::json!(["low", "future"])
        );
        assert_eq!(model["reasoning"]["default_effort"], "future");
        assert_eq!(
            model["reasoning"]["provider"],
            serde_json::json!({
                "supported_efforts":["provider-only"],
                "default_effort":"provider-default",
                "note":"native"
            })
        );
        assert_eq!(
            model["capabilities"]["reasoning_effort"],
            serde_json::json!(["low", "future"])
        );
        assert_eq!(model["capabilities"]["default_reasoning_effort"], "future");
        assert_eq!(
            model["capabilities"]["reasoning"]["engine"],
            "provider-engine"
        );
        assert_eq!(
            model["capabilities"]["reasoning"]["effort"],
            "provider-effort"
        );
        assert_eq!(model["capabilities"]["tools"], true);

        let legacy = &value["data"][1];
        assert_eq!(
            legacy["reasoning"]["supported_efforts"],
            serde_json::json!(["future-level"])
        );
        assert_eq!(legacy["reasoning"]["provider"], true);
        assert!(legacy["reasoning"].get("default_effort").is_none());
    }

    #[test]
    fn defaults_without_published_levels_do_not_create_reasoning_aliases() {
        let body = br#"{"data":[
            {"id":"grok-default-only","capabilities":{"default_reasoning_effort":"high"}},
            {"id":"grok-empty","capabilities":{"reasoning_effort":[],"default_reasoning_effort":"low"}},
            {"id":"grok-malformed","capabilities":{"reasoning_effort":[null,5,""]}}
        ]}"#;
        let normalized = normalize_catalogue(CatalogueKind::DataArray, body);
        let value: Value = serde_json::from_slice(&normalized).unwrap();
        for model in value["data"].as_array().unwrap() {
            assert!(model.get("reasoning").is_none());
            assert!(model.get("default_reasoning_level").is_none());
        }
        assert_eq!(
            value["data"][0]["capabilities"]["default_reasoning_effort"],
            "high"
        );
    }

    #[test]
    fn the_data_catalogue_is_normalised() {
        let body = br#"{"data":[{"id":"grok-4.7","object":"model"}]}"#;
        let normalized = normalize_catalogue(CatalogueKind::DataArray, body);
        let value: Value = serde_json::from_slice(&normalized).unwrap();
        assert_eq!(value["data"][0]["id"], "grok-4.7");
        assert_eq!(value["object"], "list");
    }

    #[test]
    fn an_unparsable_catalogue_is_left_alone() {
        let body = b"not json";
        assert_eq!(normalize_catalogue(CatalogueKind::DataArray, body), body);
    }

    #[test]
    fn merging_gives_the_first_provider_precedence_on_a_duplicate() {
        let merged = merge_catalogues(&[
            (
                ProviderId::Xai,
                vec![
                    serde_json::json!({"id": "shared", "owned_by": "xai"}),
                    serde_json::json!({"id": "grok-4.7"}),
                ],
            ),
            (
                ProviderId::OpenAi,
                vec![
                    serde_json::json!({"id": "shared", "owned_by": "openai"}),
                    serde_json::json!({"id": "gpt-6.1-sol"}),
                ],
            ),
        ]);

        assert_eq!(merged["object"], "list");
        let data = merged["data"].as_array().expect("data array");
        let ids: Vec<&str> = data
            .iter()
            .map(|model| model["id"].as_str().expect("model id"))
            .collect();
        assert_eq!(ids, vec!["shared", "grok-4.7", "gpt-6.1-sol"]);
        assert_eq!(data[0]["owned_by"], "xai");
    }

    #[test]
    fn merging_nothing_produces_an_empty_list() {
        let merged = merge_catalogues(&[]);
        assert_eq!(merged["object"], "list");
        assert_eq!(merged["data"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn merging_keeps_every_model_the_providers_publish() {
        let merged = merge_catalogues(&[
            (ProviderId::Xai, vec![serde_json::json!({"id": "grok-4.7"})]),
            (
                ProviderId::OpenAi,
                vec![
                    serde_json::json!({"id": "gpt-6.1-sol"}),
                    serde_json::json!({"id": "gpt-6.1-sol-mini"}),
                ],
            ),
        ]);

        assert_eq!(merged["data"].as_array().map(Vec::len), Some(3));
    }
}
