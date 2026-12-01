//! Provider-specific quota reporting; x.ai exposes quota while SIWC does not.
//! Proto3 omits zero-valued scalars, so absent numbers mean unknown, not zero.

pub mod codex_app_server;
pub mod openai;
pub mod report;
pub mod xai;

use serde::{Deserialize, Serialize};

use crate::provider::ProviderId;

#[derive(Debug, Clone)]
pub struct ProviderCollection {
    pub outcome: ProviderUsage,
    pub timed_out: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UsageReport {
    pub provider: ProviderId,
    pub plan: Option<String>,
    pub windows: Vec<QuotaWindow>,
    /// Product shares refer to the same allowance, not separate quotas.
    pub breakdown: Vec<ProductUsage>,
    pub credits: Option<Credits>,
    pub state: Option<QuotaState>,
}

impl UsageReport {
    /// An empty provider response means no report, not zero usage.
    pub fn says_nothing(&self) -> bool {
        self.windows.is_empty()
            && self.breakdown.is_empty()
            && self.credits.is_none()
            && self.state.is_none()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct QuotaWindow {
    pub label: WindowLabel,
    /// How much of the window is used, 0–100.
    ///
    /// `None` means the provider did not say. It never means zero.
    pub used_percent: Option<f64>,
    pub resets_at: Option<i64>,
    pub duration_secs: Option<i64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[allow(dead_code)]
pub enum WindowLabel {
    Primary,
    Secondary,
    Weekly,
    Monthly,
    Daily,
    /// A label the provider used that we do not recognise.
    Other(String),
}

impl WindowLabel {
    pub fn display(&self) -> String {
        match self {
            WindowLabel::Primary => "Primary".to_string(),
            WindowLabel::Secondary => "Secondary".to_string(),
            WindowLabel::Weekly => "Weekly".to_string(),
            WindowLabel::Monthly => "Monthly".to_string(),
            WindowLabel::Daily => "Daily".to_string(),
            WindowLabel::Other(raw) if raw.is_empty() => "Usage".to_string(),
            WindowLabel::Other(raw) => strip_period_prefix(raw),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ProductUsage {
    pub product: String,
    /// `None` means unknown, not zero.
    pub used_percent: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Credits {
    pub prepaid_cents: Option<i64>,
    pub on_demand_used_cents: Option<i64>,
    pub on_demand_cap_cents: Option<i64>,
}

/// An explicit provider state takes precedence over calculated percentages.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub enum QuotaState {
    LimitReached,
    NotEligible,
    NotAllowed,
}

impl QuotaState {
    pub fn display(&self) -> &'static str {
        match self {
            QuotaState::LimitReached => "limit reached",
            QuotaState::NotEligible => "not eligible for this plan",
            QuotaState::NotAllowed => "not allowed",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ProviderUsage {
    Reported {
        report: UsageReport,
    },
    NotSignedIn,
    Unavailable {
        reason: String,
        /// Distinguishes a missing OAuth quota scope from absent provider
        /// usage information in general.
        source: Option<String>,
        hint: Option<String>,
        signals: Vec<String>,
    },
    Failed {
        reason: String,
    },
}

#[derive(Debug)]
pub enum UsageError {
    Malformed { field: String, message: String },
}

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UsageError::Malformed { field, message } => {
                write!(f, "the usage response was malformed: {field} {message}")
            }
        }
    }
}

impl std::error::Error for UsageError {}

/// Strip known `USAGE_PERIOD_TYPE_` prefixes; leave unknown prefixes intact.
fn strip_period_prefix(raw: &str) -> String {
    const PREFIX: &str = "USAGE_PERIOD_TYPE_";
    match raw.get(..PREFIX.len()) {
        Some(head) if head.eq_ignore_ascii_case(PREFIX) => match raw.get(PREFIX.len()..) {
            Some(rest) if !rest.is_empty() => rest.to_string(),
            _ => raw.to_string(),
        },
        _ => raw.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_period_prefix_is_stripped_for_display() {
        assert_eq!(strip_period_prefix("USAGE_PERIOD_TYPE_WEEKLY"), "WEEKLY");
        assert_eq!(strip_period_prefix("usage_period_type_monthly"), "monthly");
        assert_eq!(strip_period_prefix("SOMETHING_ELSE"), "SOMETHING_ELSE");
        assert_eq!(
            strip_period_prefix("USAGE_PERIOD_TYPE_"),
            "USAGE_PERIOD_TYPE_"
        );
    }

    #[test]
    fn an_empty_report_says_nothing() {
        let report = UsageReport {
            provider: ProviderId::Xai,
            plan: None,
            windows: Vec::new(),
            breakdown: Vec::new(),
            credits: None,
            state: None,
        };
        assert!(report.says_nothing());
    }

    #[test]
    fn a_report_with_anything_in_it_does_not_say_nothing() {
        let report = UsageReport {
            provider: ProviderId::Xai,
            plan: None,
            windows: vec![QuotaWindow {
                label: WindowLabel::Weekly,
                used_percent: Some(1.0),
                resets_at: None,
                duration_secs: None,
            }],
            breakdown: Vec::new(),
            credits: None,
            state: None,
        };
        assert!(!report.says_nothing());
    }

    #[test]
    fn the_states_read_as_sentences() {
        assert_eq!(QuotaState::LimitReached.display(), "limit reached");
        assert_eq!(
            QuotaState::NotEligible.display(),
            "not eligible for this plan"
        );
        assert_eq!(QuotaState::NotAllowed.display(), "not allowed");
    }

    #[test]
    fn a_window_with_no_name_still_has_a_label() {
        assert_eq!(WindowLabel::Other(String::new()).display(), "Usage");
        assert_eq!(WindowLabel::Weekly.display(), "Weekly");
        assert_eq!(
            WindowLabel::Other("USAGE_PERIOD_TYPE_FORTNIGHTLY".to_string()).display(),
            "FORTNIGHTLY"
        );
    }
}
