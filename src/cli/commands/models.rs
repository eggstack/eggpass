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

/// Column labels, printed once per group rather than once per model.
const MODEL_HEADER: &str = "MODEL";
const CONTEXT_HEADER: &str = "CTX";
const EFFORTS_HEADER: &str = "EFFORTS";

/// The published reasoning levels in the order providers escalate them. Used
/// only to recognise a run of consecutive levels; a level outside this list is
/// printed exactly as the provider published it.
const EFFORT_LADDER: [&str; 7] = ["none", "low", "medium", "high", "xhigh", "max", "ultra"];

/// One model line before it is padded into columns.
struct Row {
    id: String,
    context: Option<String>,
    efforts: Option<String>,
}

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
///
/// Columns are labelled once per group and sized across every group, so the
/// blocks line up and no field name is repeated on each line.
fn render(results: &[Fetched]) -> String {
    let groups: Vec<(&str, Vec<Row>)> = results
        .iter()
        .filter_map(|(provider, result)| {
            let models = result.as_ref().ok()?;
            if models.is_empty() {
                return None;
            }

            let rows = models
                .iter()
                .map(|model| Row {
                    id: model_id(model).unwrap_or("(unnamed)").to_string(),
                    context: context_length(model).map(compact_context),
                    efforts: efforts(model),
                })
                .collect();

            Some((provider.display_name(), rows))
        })
        .collect();

    let all: Vec<&Row> = groups.iter().flat_map(|(_, rows)| rows.iter()).collect();

    let id_width = all
        .iter()
        .map(|row| row.id.len())
        .max()
        .unwrap_or(0)
        .max(MODEL_HEADER.len());
    let context_width = all
        .iter()
        .filter_map(|row| row.context.as_deref().map(str::len))
        .max()
        .unwrap_or(0);
    let show_efforts = all.iter().any(|row| row.efforts.is_some());

    let mut output = String::new();

    for (provider, rows) in &groups {
        if !output.is_empty() {
            output.push('\n');
        }
        output.push_str(&format!(
            "{provider}  {count} {model}\n",
            count = rows.len(),
            model = if rows.len() == 1 { "model" } else { "models" },
        ));

        if context_width > 0 || show_efforts {
            output.push_str(&format!("{:<width$}", MODEL_HEADER, width = id_width));
            if context_width > 0 {
                output.push_str(&context_cell(CONTEXT_HEADER, context_width));
            }
            if show_efforts {
                output.push_str("  ");
                output.push_str(EFFORTS_HEADER);
            }
            output.push('\n');
        }

        for row in rows {
            let mut line = format!("{:<width$}", row.id, width = id_width);
            if context_width > 0 {
                line.push_str(&context_cell(
                    row.context.as_deref().unwrap_or(""),
                    context_width,
                ));
            }
            if let Some(levels) = &row.efforts {
                line.push_str("  ");
                line.push_str(levels);
            }
            output.push_str(line.trim_end());
            output.push('\n');
        }
    }

    output
}

/// A context cell, right aligned so the digits line up under a short header.
fn context_cell(value: &str, width: usize) -> String {
    format!("  {:>width$}", value, width = width)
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

/// A published context size, shortened only when it converts exactly, so the
/// number on screen is never rounded.
fn compact_context(value: u64) -> String {
    if value.is_multiple_of(1_000_000) {
        format!("{}M", value / 1_000_000)
    } else if value.is_multiple_of(1_000) {
        format!("{}k", value / 1_000)
    } else {
        value.to_string()
    }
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
    Some(compact_levels(&levels))
}

/// Collapse a run of three or more consecutive levels to `low..xhigh`. Any
/// other set is listed in full, so a range never claims a level the provider
/// did not publish.
fn compact_levels(levels: &[&str]) -> String {
    if levels.len() >= 3 && consecutive(levels) {
        return format!("{}..{}", levels[0], levels[levels.len() - 1]);
    }
    levels.join(",")
}

/// Every level names a rung of the ladder and each rung follows the one before.
fn consecutive(levels: &[&str]) -> bool {
    let mut previous: Option<usize> = None;
    for level in levels {
        let Some(position) = EFFORT_LADDER.iter().position(|known| known == level) else {
            return false;
        };
        if matches!(previous, Some(before) if position != before + 1) {
            return false;
        }
        previous = Some(position);
    }
    true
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
        let expected = "\
x.ai  2 models
MODEL          CTX  EFFORTS
grok-4.7      500k  low,high
shared-model  200k  xai-level

ChatGPT  2 models
MODEL          CTX  EFFORTS
gpt-6.1-sol   500k  low,high
shared-model  200k  openai-level
";

        assert_eq!(render(&fetched()), expected);
    }

    #[test]
    fn both_groups_share_one_column_layout() {
        let results = vec![
            (
                ProviderId::Xai,
                Ok(vec![model("grok-4.20-0309-non-reasoning", 1_000_000, &[])]),
            ),
            (ProviderId::OpenAi, Ok(vec![model("gpt-6", 500_000, &[])])),
        ];

        let output = render(&results);
        let headers: Vec<&str> = output
            .lines()
            .filter(|line| line.starts_with(MODEL_HEADER))
            .collect();

        assert_eq!(headers.len(), 2, "{headers:?}");
        assert_eq!(headers[0], headers[1], "the columns drifted between groups");
    }

    #[test]
    fn a_context_size_is_shortened_only_when_it_converts_exactly() {
        assert_eq!(compact_context(1_000_000), "1M");
        assert_eq!(compact_context(500_000), "500k");
        assert_eq!(compact_context(272_000), "272k");
        assert_eq!(compact_context(16_000), "16k");
        assert_eq!(compact_context(131_072), "131072");
        assert_eq!(compact_context(999), "999");
    }

    #[test]
    fn a_run_of_consecutive_efforts_becomes_a_range() {
        assert_eq!(
            compact_levels(&["low", "medium", "high", "xhigh"]),
            "low..xhigh"
        );
        assert_eq!(compact_levels(&["none", "low", "medium"]), "none..medium");
        // Two levels stay listed, and a gap stops the range.
        assert_eq!(compact_levels(&["low", "high"]), "low,high");
        assert_eq!(
            compact_levels(&["low", "medium", "high", "max"]),
            "low,medium,high,max"
        );
        // The published order decides, so an unsorted or unknown set is kept.
        assert_eq!(compact_levels(&["xhigh", "low"]), "xhigh,low");
        assert_eq!(compact_levels(&["made-up"]), "made-up");
    }

    #[test]
    fn text_output_omits_metadata_the_provider_did_not_publish() {
        let results = vec![(ProviderId::Xai, Ok(vec![json!({ "id": "grok-bare" })]))];
        assert_eq!(render(&results), "x.ai  1 model\ngrok-bare\n");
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
