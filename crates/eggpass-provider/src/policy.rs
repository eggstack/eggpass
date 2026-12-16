//! Request shaping applied before a provider's Responses endpoint sees a body.

use serde_json::{Value, json};

use crate::provider::RequestPolicy;

/// Strip rejected fields and enforce the fields the provider route requires.
pub fn apply_policy(body: &[u8], policy: &RequestPolicy) -> Vec<u8> {
    if policy.strip_fields.is_empty()
        && !policy.force_stream
        && !policy.force_store_false
        && !policy.require_input_array
    {
        return body.to_vec();
    }

    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let Some(object) = value.as_object_mut() else {
        return body.to_vec();
    };

    for field in policy.strip_fields {
        object.remove(*field);
    }
    if policy.force_stream {
        object.insert("stream".to_string(), json!(true));
    }
    if policy.force_store_false {
        object.insert("store".to_string(), json!(false));
    }
    if policy.require_input_array {
        // ChatGPT expects an input array; convert string-form conversations to that shape.
        if let Some(input) = object.get("input")
            && let Some(text) = input.as_str()
        {
            let message = json!({ "role": "user", "content": text });
            object.insert("input".to_string(), json!([message]));
        }
    }

    serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rejected_fields_are_stripped_and_the_required_ones_added() {
        let policy = crate::provider::RequestPolicy {
            strip_fields: crate::provider::openai::REJECTED_FIELDS,
            force_stream: true,
            force_store_false: true,
            require_input_array: true,
        };

        let body =
            br#"{"model":"gpt-5","temperature":0.7,"max_output_tokens":10,"metadata":{"a":1}}"#;
        let applied = apply_policy(body, &policy);
        let value: Value = serde_json::from_slice(&applied).unwrap();

        assert_eq!(value["model"], "gpt-5");
        assert!(value.get("temperature").is_none());
        assert!(value.get("metadata").is_none());
        assert_eq!(value["stream"], json!(true));
        assert_eq!(value["store"], json!(false));

        // Preserve client token limits; this route accepts `max_output_tokens`.
        assert_eq!(value["max_output_tokens"], 10);
    }

    #[test]
    fn the_rejected_fields_are_the_ones_the_route_rejects() {
        // Rejected fields must match the route; listing an accepted field would silently
        // alter client requests.
        for field in crate::provider::openai::REJECTED_FIELDS {
            assert!(
                !matches!(*field, "max_output_tokens"),
                "{field} is accepted by the route"
            );
        }
    }

    #[test]
    fn a_permissive_policy_leaves_the_body_alone() {
        let policy = crate::provider::RequestPolicy::default();
        let body = br#"{"model":"grok-4.7","temperature":0.7}"#;
        assert_eq!(apply_policy(body, &policy), body);
    }
}
