//! Re-exports the shared provider protocol translation and keeps the checks
//! that depend on binary-only modules and repository fixtures.

pub use eggpass_provider::translate::*;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::io::Read;

    struct Trickle {
        data: Vec<u8>,
        at: usize,
        size: usize,
    }

    impl std::io::Read for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let left = self.data.len() - self.at;
            let take = left.min(buf.len()).min(self.size);
            buf[..take].copy_from_slice(&self.data[self.at..self.at + take]);
            self.at += take;
            Ok(take)
        }
    }

    fn translate(stream: &str, read_size: usize) -> String {
        let data = stream.as_bytes().to_vec();
        let mut subject = ResponsesToChatStream::new(Trickle {
            data,
            at: 0,
            size: read_size,
        });
        let mut out = Vec::new();
        subject.read_to_end(&mut out).expect("the stream reads");
        String::from_utf8(out).expect("the output is UTF-8")
    }

    #[test]
    fn documented_fixture_image_is_preserved_and_image_only_messages_survive() {
        let body = include_str!("../../tests/fixtures/media/chat-completions-image.json");
        let converted = chat_request_to_responses(body.as_bytes()).unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();
        assert_eq!(value["input"][0]["content"][0]["type"], "input_image");
        assert_eq!(value["input"][0]["content"][0]["detail"], "high");
        assert_eq!(
            value["input"][0]["content"][0]["image_url"],
            "https://example.invalid/fixture.png"
        );
    }

    #[test]
    fn refusal_fixture_is_projected_as_ordered_content_parts() {
        let fixture = include_str!("../../tests/fixtures/media/responses-refusal.json");
        let value: Value =
            serde_json::from_slice(&responses_to_chat_completion(fixture.as_bytes()).unwrap())
                .unwrap();
        assert_eq!(
            value["choices"][0]["message"]["content"][0],
            json!({"type":"text","text":"I cannot help with that request."})
        );
        assert_eq!(
            value["choices"][0]["message"]["content"][1],
            json!({"type":"refusal","refusal":"The request is not supported."})
        );
    }

    #[test]
    fn image_generation_output_returns_a_named_translation_error() {
        let fixture = include_str!("../../tests/fixtures/media/responses-image-generation.json");
        let error = responses_to_chat_completion(fixture.as_bytes()).unwrap_err();
        assert_eq!(error.code(), "unmappable_output_item");
        assert!(error.message().contains("image_generation_call"));
        assert!(error.message().contains("ig_fixture_1"));
    }

    #[test]
    fn refusal_stream_fixture_emits_refusal_deltas_once() {
        let fixture = include_str!("../../tests/fixtures/media/responses-stream-refusal.txt");
        let output = translate(fixture, 3);
        assert_eq!(
            output.matches(r#""refusal":"I cannot help""#).count(),
            1,
            "{output}"
        );
        assert_eq!(
            output.matches("I cannot help with that request.").count(),
            0,
            "{output}"
        );
        assert!(output.contains("data: [DONE]"), "{output}");
    }

    /// Closed allowlist prevents prompts, bodies, or credentials entering fixtures.
    /// Add new metadata fields only after review.
    const ALLOWED_METADATA_KEYS: &[&str] = &[
        "record_type",
        "captured_on",
        "retained_material",
        "probes",
        "provider_media_probes",
        "case",
        "request_shape",
        "http_status",
        "content_type",
        "response_bytes",
        "error_type",
        "error_code",
        "classification",
        "response_content_shape",
        "finish_reason",
        "content_part_type",
        "text_part_count",
        "field",
        "values",
        "value_shape",
        "candidates",
        "provider",
        "enabled",
        // Probe metadata must come from `eggpass probe media`, not handwritten rows.
        "candidate_path",
        "probe_method",
        "request_model",
        "auth_mode",
        "upstream_origin",
        "content_type_accepted",
        "upstream_error_type",
        "upstream_error_code",
        "signal_source",
        "measured",
        "provider_signal",
        "upstream_contacted",
    ];

    /// Reject unreviewed metadata keys at any depth.
    fn assert_only_allowlisted_metadata_keys(value: &Value, path: &str) {
        match value {
            Value::Object(object) => {
                for (key, nested) in object {
                    assert!(
                        ALLOWED_METADATA_KEYS.contains(&key.as_str()),
                        "{path}.{key} is not a reviewed metadata field"
                    );
                    assert_only_allowlisted_metadata_keys(nested, &format!("{path}.{key}"));
                }
            }
            Value::Array(values) => {
                for (index, nested) in values.iter().enumerate() {
                    assert_only_allowlisted_metadata_keys(nested, &format!("{path}[{index}]"));
                }
            }
            _ => {}
        }
    }

    #[test]
    fn l1_probe_fixture_contains_only_sanitized_metadata() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/media/l1-live-probe-metadata.json"
        ))
        .unwrap();
        assert_eq!(fixture["record_type"], "sanitized_live_probe_metadata");
        assert_only_allowlisted_metadata_keys(&fixture, "l1");
        let probes = fixture["probes"].as_array().expect("probe list");
        for probe in probes {
            assert!(probe.get("request_body").is_none());
            assert!(probe.get("response_body").is_none());
            assert!(probe.get("prompt").is_none());
            assert!(probe.get("response_text").is_none());
            assert!(
                probe["probe_method"].is_string(),
                "{}: every record says how it was measured",
                probe["case"]
            );
        }
        assert!(
            probes
                .iter()
                .any(|probe| probe["case"] == "translated_chat_input_audio")
        );
        assert!(
            probes
                .iter()
                .any(|probe| probe["case"] == "chat_modalities_text_only")
        );
        let disabled = probes
            .iter()
            .find(|probe| probe["case"] == "disabled_media_routes")
            .expect("the disabled-route record");
        assert_eq!(disabled["measured"], "proxy_route_enablement");
        assert_eq!(disabled["provider_signal"], serde_json::json!(false));
        assert_eq!(disabled["upstream_contacted"], serde_json::json!(false));
        assert_eq!(
            disabled["classification"], "historical_proxy_state_not_a_provider_measurement",
            "a proxy-state row must say it is not a provider measurement"
        );

        // Only direct measurements may claim a provider signal; proxy-carried rows and
        // captured bodies are not valid probe fixtures.
        let provider_probes = fixture["provider_media_probes"]
            .as_array()
            .expect("the direct provider probe list");
        assert!(!provider_probes.is_empty());
        for probe in provider_probes {
            assert_eq!(
                probe["probe_method"], "cli_direct",
                "a direct provider probe never travels through the proxy"
            );
            assert_eq!(probe["signal_source"], "provider");
            assert_eq!(probe["upstream_contacted"], serde_json::json!(true));
            assert!(probe.get("response_body").is_none());
        }
        let confirmed = provider_probes
            .iter()
            .find(|probe| probe["http_status"] == 200)
            .expect("the confirmed x.ai probe");
        assert_eq!(confirmed["provider"], "xai");
        assert_eq!(confirmed["content_type"], "application/json");
        assert_eq!(confirmed["content_type_accepted"], serde_json::json!(true));
    }

    #[test]
    fn every_reported_probe_field_is_an_allowlisted_metadata_field() {
        for key in crate::provider::media_probe::REPORT_KEYS {
            assert!(
                ALLOWED_METADATA_KEYS.contains(key),
                "{key} is reported by the provider probe but is not an allowlisted metadata field"
            );
        }
    }

    #[test]
    #[should_panic(expected = "reviewed metadata field")]
    fn a_metadata_key_outside_the_allowlist_is_rejected() {
        let value = serde_json::json!({
            "probes": [{ "case": "fixture", "response_body": "not reviewed" }],
        });
        assert_only_allowlisted_metadata_keys(&value, "l1");
    }

    #[test]
    fn documented_stripped_fields_match_the_provider_policy() {
        let docs = include_str!("../../docs/how-it-works.md");
        let section = docs
            .split_once("<!-- REJECTED_FIELDS:START -->")
            .and_then(|(_, rest)| rest.split_once("<!-- REJECTED_FIELDS:END -->"))
            .map(|(section, _)| section)
            .expect("the stripped-field list has sync-guard markers");
        let documented: Vec<&str> = section.split(char::from(96)).skip(1).step_by(2).collect();
        assert_eq!(
            documented,
            eggpass_provider::provider::openai::REJECTED_FIELDS
        );
    }

    #[test]
    fn every_advertised_image_model_is_accepted_for_every_provider_spec() {
        let catalogue: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/media/chatgpt-models.json"
        ))
        .unwrap();
        let models: Vec<Value> = catalogue["models"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|model| {
                model["input_modalities"]
                    .as_array()
                    .is_some_and(|modalities| modalities.iter().any(|value| value == "image"))
            })
            .cloned()
            .collect();
        assert!(
            models.len() >= 2,
            "tests/fixtures/media/chatgpt-models.json must advertise at least two image models; otherwise this invariant is vacuous"
        );
        for provider in crate::provider::ProviderId::all() {
            let spec = crate::provider::spec_for(provider, &crate::config::Config::default());
            let expected_paths = match provider {
                crate::provider::ProviderId::Xai => crate::provider::NativePaths::Both,
                crate::provider::ProviderId::OpenAi => crate::provider::NativePaths::ResponsesOnly,
            };
            assert_eq!(
                spec.native_paths,
                expected_paths,
                "provider spec drift for {}",
                provider.as_str()
            );
            for model in &models {
                let slug = model["slug"].as_str().unwrap();
                let request = json!({"model":slug,"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.invalid/image.png"}}]}]});
                let translated = chat_request_to_responses(&serde_json::to_vec(&request).unwrap())
                    .unwrap_or_else(|err| {
                        panic!("provider {} model {slug}: {err}", provider.as_str())
                    });
                let translated: Value = serde_json::from_slice(&translated).unwrap();
                assert_eq!(
                    translated["input"][0]["content"][0]["type"],
                    "input_image",
                    "provider {} model {slug}",
                    provider.as_str()
                );
            }
        }
    }
}
