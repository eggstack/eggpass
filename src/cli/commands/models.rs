//! `eggpass models` prints what the signed-in providers publish.
//!
//! Each provider is asked directly on every run: the daemon's catalogue is
//! cached in its own process, and the CLI cannot present one of the hashed
//! client keys to its daemon.

use serde_json::Value;

use crate::cli::{CommandError, Context};
use crate::provider::{self, ProviderId, ProviderRuntime};
use crate::upstream::{Method, UpstreamClient, UpstreamError, send_with_auth};

use super::login::is_signed_in;
use super::usage::selected_provider_ids;

/// One provider's answer for this run, or why it could not answer.
type Fetched = (ProviderId, Result<Vec<Value>, String>);

pub fn models(
    context: &Context,
    provider: Option<ProviderId>,
    json: bool,
) -> Result<(), CommandError> {
    let selected = selected_provider_ids(provider, &context.config)?;
    let signed_in: Vec<ProviderId> = selected
        .into_iter()
        .filter(|provider| is_signed_in(context, *provider))
        .collect();

    if signed_in.is_empty() {
        eprintln!("Not logged in to any provider. Run `eggpass login` first.");
        return Err(CommandError::silent(2));
    }

    let results = collect(context, &signed_in);
    for (provider, result) in &results {
        if let Err(err) = result {
            eprintln!("{}: {err}", provider.display_name());
        }
    }

    if json {
        println!("{}", render_json(&results));
    } else {
        print!("{}", render(&results));
    }

    if printed_a_model(&results) {
        Ok(())
    } else {
        Err(CommandError::silent(1))
    }
}

fn collect(context: &Context, providers: &[ProviderId]) -> Vec<Fetched> {
    providers
        .iter()
        .map(|provider| (*provider, fetch(context, *provider)))
        .collect()
}

/// Ask one provider for its model list.
///
/// `send_with_auth` refreshes a token that is inside the expiry skew, so a
/// credential about to lapse is not silently reported as fewer models.
fn fetch(context: &Context, provider: ProviderId) -> Result<Vec<Value>, String> {
    let runtime = ProviderRuntime::new(provider, &context.config, &context.paths);
    let upstream = UpstreamClient::with_timeouts(&runtime.spec, context.config.timeouts);

    let mut response = send_with_auth(
        &upstream,
        &runtime.tokens,
        Method::Get,
        "/v1/models",
        &[],
        None,
    )
    .map_err(|err| match err {
        UpstreamError::Token(_) => "the stored credential could not be used".to_string(),
        other => other.to_string(),
    })?;

    if response.status != 200 {
        return Err(format!("the provider returned HTTP {}", response.status));
    }

    let body = response
        .read_to_vec()
        .map_err(|err| format!("the model list could not be read ({err})"))?;
    let normalized = provider::normalize_catalogue(runtime.spec.catalogue, &body);
    let value: Value = serde_json::from_slice(&normalized)
        .map_err(|_| "the model list was not valid JSON".to_string())?;
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "the model list had no model array".to_string())?;

    Ok(data.clone())
}

/// At least one model was printed, so the run succeeded.
fn printed_a_model(results: &[Fetched]) -> bool {
    results
        .iter()
        .any(|(_, result)| matches!(result, Ok(models) if !models.is_empty()))
}

fn render_json(results: &[Fetched]) -> String {
    let catalogues: Vec<(ProviderId, Vec<Value>)> = results
        .iter()
        .filter_map(|(provider, result)| {
            result
                .as_ref()
                .ok()
                .map(|models| (*provider, models.clone()))
        })
        .collect();

    let merged = provider::merge_catalogues(&catalogues);
    serde_json::to_string_pretty(&merged).unwrap_or_else(|err| format!("{{\"error\":\"{err}\"}}"))
}

/// Group by provider. A duplicate model is shown under both, which the merged
/// route cannot do because it keeps only the first.
fn render(results: &[Fetched]) -> String {
    let mut output = String::new();

    for (provider, result) in results {
        let Ok(models) = result else { continue };
        if models.is_empty() {
            continue;
        }
        if !output.is_empty() {
            output.push('\n');
        }

        output.push_str(provider.display_name());
        output.push('\n');

        let width = models
            .iter()
            .filter_map(|model| model_id(model).map(str::len))
            .max()
            .unwrap_or(0);

        for model in models {
            let id = model_id(model).unwrap_or("(unnamed)");
            let mut line = format!("  {id:width$}");
            if let Some(context) = context_length(model) {
                line.push_str(&format!("  context {context}"));
            }
            if let Some(efforts) = efforts(model) {
                line.push_str(&format!("  effort {efforts}"));
            }
            output.push_str(line.trim_end());
            output.push('\n');
        }
    }

    output
}

fn model_id(model: &Value) -> Option<&str> {
    model
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

/// Published context size, in either provider's spelling.
fn context_length(model: &Value) -> Option<u64> {
    model
        .get("limit")
        .and_then(|limit| limit.get("context"))
        .or_else(|| model.get("context_length"))
        .or_else(|| model.get("context_window"))
        .and_then(Value::as_u64)
}

/// Published reasoning levels; never inferred from a default.
fn efforts(model: &Value) -> Option<String> {
    let levels = model
        .get("reasoning")?
        .get("supported_efforts")?
        .as_array()?;
    let levels: Vec<&str> = levels.iter().filter_map(Value::as_str).collect();
    if levels.is_empty() {
        return None;
    }
    Some(levels.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn model(id: &str, context: u64, levels: &[&str]) -> Value {
        json!({
            "id": id,
            "object": "model",
            "limit": { "context": context },
            "reasoning": { "supported_efforts": levels },
        })
    }

    fn fetched() -> Vec<Fetched> {
        vec![
            (
                ProviderId::Xai,
                Ok(vec![
                    model("grok-4.7", 500_000, &["low", "high"]),
                    model("shared-model", 200_000, &["xai-level"]),
                ]),
            ),
            (
                ProviderId::OpenAi,
                Ok(vec![
                    model("gpt-6.1-sol", 500_000, &["low", "high"]),
                    model("shared-model", 200_000, &["openai-level"]),
                ]),
            ),
        ]
    }

    #[test]
    fn the_text_output_groups_models_under_each_provider() {
        let output = render(&fetched());
        let mut lines = output.lines();

        assert_eq!(lines.next(), Some("x.ai"));
        assert!(
            lines
                .next()
                .expect("a model line")
                .starts_with("  grok-4.7")
        );
        assert!(
            lines
                .next()
                .expect("a model line")
                .starts_with("  shared-model")
        );
        assert_eq!(lines.next(), Some(""));
        assert_eq!(lines.next(), Some("ChatGPT"));
        assert!(
            lines
                .next()
                .expect("a model line")
                .starts_with("  gpt-6.1-sol")
        );
        assert_eq!(
            lines.next(),
            Some("  shared-model  context 200000  effort openai-level")
        );
    }

    #[test]
    fn text_output_reports_the_published_context_and_efforts() {
        let output = render(&fetched());
        assert!(
            output.contains("  grok-4.7      context 500000  effort low, high"),
            "{output}"
        );
    }

    #[test]
    fn text_output_omits_metadata_the_provider_did_not_publish() {
        let results = vec![(ProviderId::Xai, Ok(vec![json!({ "id": "grok-bare" })]))];
        assert_eq!(render(&results), "x.ai\n  grok-bare\n");
    }

    #[test]
    fn a_duplicate_model_appears_under_both_providers() {
        let output = render(&fetched());
        assert_eq!(output.matches("shared-model").count(), 2, "{output}");
    }

    #[test]
    fn a_failed_provider_does_not_hide_the_others() {
        let results = vec![
            (ProviderId::Xai, Err("503".to_string())),
            (
                ProviderId::OpenAi,
                Ok(vec![model("gpt-6.1-sol", 500_000, &[])]),
            ),
        ];
        let output = render(&results);
        assert!(!output.contains("x.ai"), "{output}");
        assert!(output.contains("ChatGPT"), "{output}");
        assert!(output.contains("gpt-6.1-sol"), "{output}");
    }

    #[test]
    fn the_json_output_is_the_merged_list_in_provider_order() {
        let document: Value = serde_json::from_str(&render_json(&fetched())).expect("json");
        assert_eq!(document["object"], "list");
        let ids: Vec<&str> = document["data"]
            .as_array()
            .expect("data array")
            .iter()
            .map(|model| model["id"].as_str().expect("model id"))
            .collect();
        assert_eq!(ids, vec!["grok-4.7", "shared-model", "gpt-6.1-sol"]);
        // The first provider wins the duplicate, which the text output keeps apart.
        assert_eq!(
            document["data"][1]["reasoning"]["supported_efforts"][0],
            "xai-level"
        );
    }

    #[test]
    fn the_json_output_keeps_the_merged_shape_when_a_provider_fails() {
        let results = vec![
            (ProviderId::Xai, Err("503".to_string())),
            (
                ProviderId::OpenAi,
                Ok(vec![model("gpt-6.1-sol", 500_000, &[])]),
            ),
        ];
        let document: Value = serde_json::from_str(&render_json(&results)).expect("json");
        assert_eq!(document["data"].as_array().map(Vec::len), Some(1));
        assert_eq!(document["data"][0]["id"], "gpt-6.1-sol");
    }

    #[test]
    fn a_run_that_printed_no_model_is_not_a_success() {
        assert!(printed_a_model(&fetched()));
        assert!(printed_a_model(&[
            (ProviderId::Xai, Err("503".to_string())),
            (
                ProviderId::OpenAi,
                Ok(vec![model("gpt-6.1-sol", 500_000, &[])])
            ),
        ]));
        assert!(!printed_a_model(&[
            (ProviderId::Xai, Err("503".to_string())),
            (ProviderId::OpenAi, Err("503".to_string())),
        ]));
        assert!(!printed_a_model(&[(ProviderId::Xai, Ok(Vec::new())),]));
    }

    #[test]
    fn without_credentials_the_command_exits_two() {
        let directory = tempfile::tempdir().expect("temp dir");
        let context = Context {
            paths: crate::paths::Paths::in_directory(directory.path()),
            config: crate::config::Config::default(),
            cli: crate::cli::args::Cli {
                command: crate::cli::args::Command::Status,
                config_path: None,
                verbose: false,
            },
        };

        let error = models(&context, None, false).expect_err("nobody is signed in");
        assert_eq!(error.code, 2);
    }
}
