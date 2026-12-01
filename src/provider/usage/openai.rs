//! SIWC exposes no quota windows. Its documented error codes are signals, but
//! they do not justify inferring total-plan exhaustion or a reset time.

use crate::provider::usage::ProviderUsage;

pub const USAGE_PAGE: &str = "https://chatgpt.com/settings/usage";

/// SIWC grants no quota scope; its token does not expose remaining allowance.
pub const SOURCE: &str = "not exposed by OAuth";

pub const SIGNALS: &[&str] = &[
    "429 subscription_sharing_usage_limit_exceeded",
    "503 subscription_sharing_usage_unavailable",
    "403 subscription_sharing_user_not_eligible",
];

/// Return the SIWC fallback when this credential exposes no quota API.
/// This performs no network request.
pub fn unavailable() -> ProviderUsage {
    ProviderUsage::Unavailable {
        reason: "Sign in with ChatGPT does not expose a quota API".to_string(),
        source: Some(SOURCE.to_string()),
        hint: Some(USAGE_PAGE.to_string()),
        signals: SIGNALS.iter().map(|signal| (*signal).to_string()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_signals_name_the_documented_codes() {
        assert_eq!(SIGNALS.len(), 3);
        assert!(SIGNALS[0].contains("subscription_sharing_usage_limit_exceeded"));
        assert!(SIGNALS[1].contains("subscription_sharing_usage_unavailable"));
        assert!(SIGNALS[2].contains("subscription_sharing_user_not_eligible"));
    }

    #[test]
    fn the_usage_page_is_openais_own() {
        assert_eq!(USAGE_PAGE, "https://chatgpt.com/settings/usage");
    }

    #[test]
    fn the_source_says_the_grant_is_what_is_missing() {
        assert_eq!(SOURCE, "not exposed by OAuth");
    }

    #[test]
    fn the_answer_names_the_source_and_the_place_to_look() {
        match unavailable() {
            ProviderUsage::Unavailable {
                reason,
                source,
                hint,
                signals,
            } => {
                assert!(reason.contains("does not expose a quota API"), "{reason}");
                assert_eq!(source.as_deref(), Some(SOURCE));
                assert_eq!(hint.as_deref(), Some(USAGE_PAGE));
                assert_eq!(signals.len(), 3);
            }
            other => panic!("expected an unavailable answer, got {other:?}"),
        }
    }
}
