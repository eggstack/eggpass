//! x.ai's CLI proxy exposes subscription quota at
//! `GET /v1/billing?format=credits`; the internal endpoint's fields are
//! optional. Proto3 omissions mean unknown, and its deprecated unformatted
//! response has no percentage, so it is not parsed.

use serde_json::Value;

use crate::provider::usage::{
    Credits, ProductUsage, ProviderUsage, QuotaState, QuotaWindow, UsageError, UsageReport,
    WindowLabel,
};
use crate::timeutil;
use crate::upstream::{Method, UpstreamClient, UpstreamError, send_with_auth};

/// Billing always uses the CLI proxy, not the configured inference upstream.
pub const BILLING_BASE_URL: &str = "https://cli-chat-proxy.grok.com";

pub const BILLING_PATH: &str = "/v1/billing?format=credits";

pub const BILLING_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";

pub const SETTINGS_PATH: &str = "/v1/settings";

pub const SETTINGS_URL: &str = "https://cli-chat-proxy.grok.com/v1/settings";

pub const TOKEN_AUTH_HEADER: &str = "X-XAI-Token-Auth";

pub const TOKEN_AUTH_VALUE: &str = "xai-grok-cli";

/// Clarify that the consumer subscription quota is separate from API-tier
/// inference charges.
pub fn caption(upstream: crate::config::Upstream) -> &'static str {
    match upstream {
        crate::config::Upstream::Build => "This is the pool `eggpass` draws from.",
        crate::config::Upstream::Api => {
            "This is your Grok subscription. `eggpass` requests are billed separately against the xAI API tier."
        }
    }
}

/// Preserve timeout classification for the daemon's finite retry policy.
pub fn collect_detailed(
    tokens: &crate::auth::refresh::TokenManager,
    timeouts: crate::config::Timeouts,
    base_url: &str,
) -> crate::provider::usage::ProviderCollection {
    debug_assert_eq!(format!("{BILLING_BASE_URL}{BILLING_PATH}"), BILLING_URL);
    debug_assert_eq!(format!("{BILLING_BASE_URL}{SETTINGS_PATH}"), SETTINGS_URL);

    let client = UpstreamClient::for_endpoint(base_url, &headers(tokens), timeouts);
    let mut response = match send_with_auth(&client, tokens, Method::Get, BILLING_PATH, &[], None) {
        Ok(response) => response,
        Err(err) => return failed(describe(&err), is_timeout(&err)),
    };

    match response.status {
        200 => {}
        401 => return failed("the provider rejected the token".to_string(), false),
        404 => {
            return failed(
                "the endpoint is not available (HTTP 404)".to_string(),
                false,
            );
        }
        429 => {
            return failed(
                "the provider is rate-limiting this account".to_string(),
                false,
            );
        }
        status => return failed(format!("the provider answered HTTP {status}"), false),
    }

    let body = match response.read_to_vec() {
        Ok(body) => body,
        Err(err) => {
            let timed_out = err.kind() == std::io::ErrorKind::TimedOut;
            return failed(
                format!("could not read the provider's answer ({err})"),
                timed_out,
            );
        }
    };

    let mut report = match parse_billing(&body) {
        Ok(report) => report,
        Err(err) => {
            crate::logging::warn(&format!("billing response: {err}"));
            return failed(err.to_string(), false);
        }
    };

    // Plan lookup is best-effort enrichment. A settings timeout does not make
    // an otherwise complete billing report incomplete or retryable.
    report.plan = fetch_plan(&client, tokens);

    let outcome = if report.says_nothing() {
        ProviderUsage::Unavailable {
            reason: "the provider reported no usage information".to_string(),
            source: None,
            hint: None,
            signals: Vec::new(),
        }
    } else {
        ProviderUsage::Reported { report }
    };
    crate::provider::usage::ProviderCollection {
        outcome,
        timed_out: false,
    }
}

fn failed(reason: String, timed_out: bool) -> crate::provider::usage::ProviderCollection {
    crate::provider::usage::ProviderCollection {
        outcome: ProviderUsage::Failed { reason },
        timed_out,
    }
}

fn is_timeout(err: &UpstreamError) -> bool {
    match err {
        UpstreamError::Network(message) => is_timeout_message(message),
        UpstreamError::Token(crate::auth::refresh::TokenError::Auth(err)) => {
            is_timeout_message(&err.to_string())
        }
        _ => false,
    }
}

fn is_timeout_message(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("timed out") || message.contains("timeout")
}

/// Billing sends the bearer token, token header, client version, and user ID,
/// not inference-only `x-grok-client-identifier` or `x-authenticateresponse`.
fn headers(tokens: &crate::auth::refresh::TokenManager) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        (TOKEN_AUTH_HEADER, TOKEN_AUTH_VALUE.to_string()),
        ("Accept", "application/json".to_string()),
        (
            "x-grok-client-version",
            crate::provider::xai::GROK_BUILD_CLIENT_VERSION.to_string(),
        ),
    ];

    // The proxy accepts this optional user ID as client metadata.
    if let Some(user_id) = tokens
        .current()
        .ok()
        .flatten()
        .and_then(|auth| auth.user_id)
    {
        headers.push(("x-userid", user_id));
    }

    headers
}

/// Read the plan name; failures are nonfatal.
fn fetch_plan(
    client: &UpstreamClient,
    tokens: &crate::auth::refresh::TokenManager,
) -> Option<String> {
    let mut response =
        send_with_auth(client, tokens, Method::Get, SETTINGS_PATH, &[], None).ok()?;
    if response.status != 200 {
        return None;
    }
    let body = response.read_to_vec().ok()?;
    parse_settings(&body)
}

pub fn parse_billing(body: &[u8]) -> Result<UsageReport, UsageError> {
    let value: Value = serde_json::from_slice(body).map_err(|err| UsageError::Malformed {
        field: "the response body".to_string(),
        message: format!("it is not JSON ({err})"),
    })?;

    let mut report = UsageReport {
        provider: crate::provider::ProviderId::Xai,
        plan: None,
        windows: Vec::new(),
        breakdown: Vec::new(),
        credits: None,
        state: None,
    };

    // A null or missing config means no quota data was reported.
    let Some(config) = value.get("config").filter(|config| config.is_object()) else {
        return Ok(report);
    };

    let used_percent = match read_percent(
        config.get("creditUsagePercent"),
        "config.creditUsagePercent",
    ) {
        Ok(value) => value,
        Err(err) => {
            // Log the field path only, never the response body.
            crate::logging::warn(&format!("billing response: {err}"));
            None
        }
    };

    let period = config
        .get("currentPeriod")
        .filter(|period| period.is_object());
    let label = match period
        .and_then(|period| period.get("type"))
        .and_then(Value::as_str)
    {
        Some(raw) => window_label(raw),
        None => WindowLabel::Other(String::new()),
    };

    // Prefer the current period's reset time, then the billing period's.
    let resets_at = period
        .and_then(|period| period.get("end"))
        .and_then(Value::as_str)
        .and_then(timeutil::parse_rfc3339_to_unix)
        .or_else(|| {
            config
                .get("billingPeriodEnd")
                .and_then(Value::as_str)
                .and_then(timeutil::parse_rfc3339_to_unix)
        });

    report.windows.push(QuotaWindow {
        label,
        used_percent,
        resets_at,
        duration_secs: None,
    });

    report.breakdown = read_products(config.get("productUsage"));
    report.credits = read_credits(config);
    report.state = read_state(config);

    Ok(report)
}

/// Settings may return the plan name at the root or under `config`.
pub fn parse_settings(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let tier = find_tier(&value)?;
    let tier = tier.trim();
    if tier.is_empty() {
        return None;
    }
    Some(tier.to_string())
}

fn find_tier(value: &Value) -> Option<&str> {
    const FIELD: &str = "subscription_tier_display";

    if let Some(text) = value.get(FIELD).and_then(Value::as_str) {
        return Some(text);
    }

    let object = value.as_object()?;
    for nested in object.values() {
        if let Some(text) = nested.get(FIELD).and_then(Value::as_str) {
            return Some(text);
        }
    }

    None
}

/// Reject values outside 0–100 rather than inventing a clamped percentage.
fn read_percent(value: Option<&Value>, field: &str) -> Result<Option<f64>, UsageError> {
    let Some(value) = value else {
        return Ok(None);
    };

    // Null and omission both mean the provider did not report a value.
    if value.is_null() {
        return Ok(None);
    }

    let Some(number) = value.as_f64() else {
        return Err(UsageError::Malformed {
            field: field.to_string(),
            message: "is not a number".to_string(),
        });
    };

    if !(0.0..=100.0).contains(&number) {
        return Err(UsageError::Malformed {
            field: field.to_string(),
            message: "is outside the range 0 to 100".to_string(),
        });
    }

    // Proto3 omits zero-valued scalars, so this zero is indistinguishable
    // from an unreported percentage.
    if number == 0.0 {
        return Ok(None);
    }

    Ok(Some(number))
}

fn read_products(value: Option<&Value>) -> Vec<ProductUsage> {
    const FIELD: &str = "config.productUsage[].usagePercent";

    let Some(entries) = value.and_then(Value::as_array) else {
        return Vec::new();
    };

    entries
        .iter()
        .filter_map(|entry| {
            let product = entry.get("product").and_then(Value::as_str)?;
            let used_percent = match read_percent(entry.get("usagePercent"), FIELD) {
                Ok(value) => value,
                Err(err) => {
                    crate::logging::warn(&format!("billing response: {err}"));
                    None
                }
            };
            Some(ProductUsage {
                product: product.to_string(),
                used_percent,
            })
        })
        .collect()
}

/// An absent `prepaidBalance` is unknown; a present balance with missing `val`
/// is zero because proto3 omits zero-valued scalars.
fn read_credits(config: &Value) -> Option<Credits> {
    let prepaid_cents = read_cents(config.get("prepaidBalance"));
    let on_demand_used_cents = read_cents(config.get("onDemandUsed"));
    let on_demand_cap_cents = read_cents(config.get("onDemandCap"));

    if prepaid_cents.is_none() && on_demand_used_cents.is_none() && on_demand_cap_cents.is_none() {
        return None;
    }

    Some(Credits {
        prepaid_cents,
        on_demand_used_cents,
        on_demand_cap_cents,
    })
}

fn read_cents(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if !value.is_object() {
        return None;
    }

    match value.get("val") {
        // Missing `val` in a present credit object means zero.
        None => Some(0),
        Some(number) if number.is_null() => Some(0),
        Some(number) => {
            if let Some(cents) = number.as_i64() {
                return Some(cents);
            }
            if let Some(cents) = number.as_f64() {
                return Some(cents.round() as i64);
            }
            None
        }
    }
}

/// Use only explicit states; 100% usage does not imply a limit-reached state.
fn read_state(config: &Value) -> Option<QuotaState> {
    match config.get("isUnifiedBillingUser") {
        Some(Value::Bool(false)) => Some(QuotaState::NotEligible),
        _ => None,
    }
}

/// Match known period suffixes and preserve unknown enum values verbatim.
fn window_label(raw: &str) -> WindowLabel {
    let suffix = raw.rsplit('_').next().unwrap_or(raw);
    match suffix.to_ascii_uppercase().as_str() {
        "WEEKLY" => WindowLabel::Weekly,
        "MONTHLY" => WindowLabel::Monthly,
        "DAILY" => WindowLabel::Daily,
        _ => WindowLabel::Other(raw.to_string()),
    }
}

fn describe(err: &UpstreamError) -> String {
    match err {
        UpstreamError::Network(message) => {
            format!("the provider could not be reached ({message})")
        }
        UpstreamError::Protocol(message) => format!("the provider answered badly ({message})"),
        UpstreamError::Token(err) => err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ProviderId;

    /// The payload captured first-hand on 2026-11-13.
    const VERIFIED: &str = r#"{"config":{
      "currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY",
                       "start":"2026-11-13T03:07:08Z","end":"2026-11-20T03:07:08Z"},
      "creditUsagePercent":1.0,
      "productUsage":[{"product":"Cursor","usagePercent":1.0}],
      "isUnifiedBillingUser":true,
      "prepaidBalance":{"val":0},
      "topUpMethod":"TOP_UP_METHOD_SAVED_PAYMENT_METHOD",
      "billingPeriodStart":"2026-11-13T03:07:08Z",
      "billingPeriodEnd":"2026-11-20T03:07:08Z"}}"#;

    #[test]
    fn the_verified_payload_is_parsed() {
        let report = parse_billing(VERIFIED.as_bytes()).unwrap();

        assert_eq!(report.provider, ProviderId::Xai);
        assert_eq!(report.windows.len(), 1);
        assert_eq!(report.windows[0].used_percent, Some(1.0));
        assert!(matches!(report.windows[0].label, WindowLabel::Weekly));
        assert_eq!(report.windows[0].resets_at, Some(1_795_144_028));

        let credits = report.credits.expect("the payload carries a balance");
        assert_eq!(credits.prepaid_cents, Some(0));

        assert!(report.state.is_none());
    }

    #[test]
    fn a_missing_percentage_is_unknown_not_zero() {
        let body = br#"{"config":{"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY"}}}"#;
        let report = parse_billing(body).unwrap();
        assert_eq!(report.windows[0].used_percent, None);
    }

    #[test]
    fn a_zero_percentage_is_the_same_as_a_missing_one() {
        let body = br#"{"config":{"creditUsagePercent":0.0}}"#;
        let report = parse_billing(body).unwrap();
        assert_eq!(report.windows[0].used_percent, None);
    }

    #[test]
    fn the_period_type_is_read_from_the_enum_name() {
        let body = br#"{"config":{"currentPeriod":{"type":"USAGE_PERIOD_TYPE_WEEKLY"}}}"#;
        let report = parse_billing(body).unwrap();
        assert!(matches!(report.windows[0].label, WindowLabel::Weekly));
    }

    #[test]
    fn an_unknown_period_type_is_kept_verbatim() {
        let body = br#"{"config":{"currentPeriod":{"type":"USAGE_PERIOD_TYPE_FORTNIGHTLY"}}}"#;
        let report = parse_billing(body).unwrap();
        assert!(matches!(
            report.windows[0].label,
            WindowLabel::Other(ref raw) if raw == "USAGE_PERIOD_TYPE_FORTNIGHTLY"
        ));
    }

    #[test]
    fn the_period_type_matches_on_a_suffix() {
        let body = br#"{"config":{"currentPeriod":{"type":"USAGE_PERIOD_TYPE_MONTHLY"}}}"#;
        let report = parse_billing(body).unwrap();
        assert!(matches!(report.windows[0].label, WindowLabel::Monthly));

        let body = br#"{"config":{"currentPeriod":{"type":"SOMETHING_WEEKLY"}}}"#;
        let report = parse_billing(body).unwrap();
        assert!(matches!(report.windows[0].label, WindowLabel::Weekly));
    }

    #[test]
    fn a_null_config_is_unavailable() {
        let report = parse_billing(br#"{"config":null}"#).unwrap();
        assert!(report.windows.is_empty());
        assert!(report.says_nothing());
    }

    #[test]
    fn an_absent_config_is_unavailable() {
        let report = parse_billing(br#"{}"#).unwrap();
        assert!(report.windows.is_empty());
        assert!(report.says_nothing());
    }

    #[test]
    fn an_empty_prepaid_balance_is_zero() {
        let body = br#"{"config":{"prepaidBalance":{}}}"#;
        let report = parse_billing(body).unwrap();
        let credits = report.credits.expect("the balance is there");
        assert_eq!(credits.prepaid_cents, Some(0));
    }

    #[test]
    fn an_absent_prepaid_balance_is_unknown() {
        let body = br#"{"config":{"creditUsagePercent":12.5}}"#;
        let report = parse_billing(body).unwrap();
        assert!(report.credits.is_none());
    }

    #[test]
    fn a_null_value_is_the_same_as_an_absent_one() {
        let body = br#"{"config":{"creditUsagePercent":null,"prepaidBalance":{"val":null}}}"#;
        let report = parse_billing(body).unwrap();
        assert_eq!(report.windows[0].used_percent, None);
        let credits = report.credits.expect("the balance is there");
        assert_eq!(credits.prepaid_cents, Some(0));
    }

    #[test]
    fn the_on_demand_amounts_are_read_as_cents() {
        let body = br#"{"config":{"onDemandUsed":{"val":123},"onDemandCap":{"val":5000}}}"#;
        let report = parse_billing(body).unwrap();
        let credits = report.credits.expect("the amounts are there");
        assert_eq!(credits.on_demand_used_cents, Some(123));
        assert_eq!(credits.on_demand_cap_cents, Some(5_000));
        assert_eq!(credits.prepaid_cents, None);
    }

    #[test]
    fn an_out_of_range_percentage_is_rejected() {
        let body = br#"{"config":{"creditUsagePercent":100.5}}"#;
        let report = parse_billing(body).unwrap();
        assert_eq!(report.windows[0].used_percent, None);
    }

    #[test]
    fn a_percentage_out_of_range_names_the_field() {
        let body = br#"{"config":{"creditUsagePercent":100.5}}"#;
        let report = parse_billing(body).unwrap();
        assert_eq!(report.windows[0].used_percent, None);

        let value = serde_json::json!(100.5);
        let err = read_percent(Some(&value), "config.creditUsagePercent").unwrap_err();
        let text = err.to_string();
        assert!(text.contains("config.creditUsagePercent"), "{text}");
        assert!(text.contains("outside the range"), "{text}");
    }

    #[test]
    fn a_percentage_that_is_not_a_number_names_the_field() {
        let value = serde_json::json!("forty");
        let err = read_percent(Some(&value), "config.creditUsagePercent").unwrap_err();
        let text = err.to_string();
        assert!(text.contains("config.creditUsagePercent"), "{text}");
        assert!(text.contains("is not a number"), "{text}");
    }

    #[test]
    fn a_product_without_a_percentage_is_kept() {
        let body = br#"{"config":{"productUsage":[{"product":"GrokChat"}]}}"#;
        let report = parse_billing(body).unwrap();
        assert_eq!(report.breakdown.len(), 1);
        assert_eq!(report.breakdown[0].product, "GrokChat");
        assert_eq!(report.breakdown[0].used_percent, None);
    }

    #[test]
    fn a_reset_time_is_parsed() {
        let body = br#"{"config":{"currentPeriod":{"end":"2026-11-20T03:07:08Z"}}}"#;
        let report = parse_billing(body).unwrap();
        assert_eq!(report.windows[0].resets_at, Some(1_795_144_028));
    }

    #[test]
    fn an_offset_timestamp_is_parsed() {
        let body = br#"{"config":{"currentPeriod":{"end":"2026-11-20T03:07:08.930537+00:00"}}}"#;
        let report = parse_billing(body).unwrap();
        assert_eq!(report.windows[0].resets_at, Some(1_795_144_028));
    }

    #[test]
    fn the_billing_period_is_the_fallback_reset_time() {
        let body = br#"{"config":{"billingPeriodEnd":"2026-11-20T03:07:08Z"}}"#;
        let report = parse_billing(body).unwrap();
        assert_eq!(report.windows[0].resets_at, Some(1_795_144_028));
    }

    #[test]
    fn a_non_json_body_is_an_error() {
        let err = parse_billing(b"<html>").unwrap_err();
        let text = err.to_string();
        assert!(text.contains("malformed"), "{text}");
        assert!(!text.contains("<html>"), "{text}");
    }

    #[test]
    fn an_ineligible_account_is_a_state() {
        let body = br#"{"config":{"isUnifiedBillingUser":false,"creditUsagePercent":40}}"#;
        let report = parse_billing(body).unwrap();
        assert_eq!(report.state, Some(QuotaState::NotEligible));
    }

    #[test]
    fn the_plan_name_is_read_from_the_settings_body() {
        let body = br#"{"subscription_tier_display":"SuperGrok"}"#;
        assert_eq!(parse_settings(body).as_deref(), Some("SuperGrok"));

        let body = br#"{"config":{"subscription_tier_display":"SuperGrok Heavy"}}"#;
        assert_eq!(parse_settings(body).as_deref(), Some("SuperGrok Heavy"));

        assert_eq!(parse_settings(br#"{}"#), None);
        assert_eq!(parse_settings(b"not json"), None);
    }

    #[test]
    fn the_caption_names_the_pool() {
        let api = caption(crate::config::Upstream::Api);
        assert!(
            api.contains("billed separately against the xAI API tier"),
            "{api}"
        );

        let build = caption(crate::config::Upstream::Build);
        assert!(build.contains("draws from"), "{build}");
    }

    #[test]
    fn only_transport_or_oauth_deadlines_are_retryable_timeouts() {
        assert!(is_timeout(&UpstreamError::Network(
            "operation timed out".to_string()
        )));
        assert!(!is_timeout(&UpstreamError::Network(
            "connection refused".to_string()
        )));
        assert!(is_timeout_message("OAuth HTTP request timed out"));
        assert!(!is_timeout_message("OAuth network request failed"));
        assert!(!is_timeout(&UpstreamError::Protocol(
            "invalid response".to_string()
        )));
    }
}
