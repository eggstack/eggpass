//! Per-provider inference status stays in daemon memory for `eggpass usage`
//! when a provider exposes no quota; local `401` and `502` results are included.

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::provider::ProviderId;

#[derive(Debug, Default)]
pub struct InferenceState {
    state: Mutex<BTreeMap<ProviderId, u16>>,
}

impl InferenceState {
    pub fn new() -> InferenceState {
        InferenceState::default()
    }

    pub fn record(&self, provider: ProviderId, status: u16) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.insert(provider, status);
    }

    pub fn snapshot(&self) -> BTreeMap<ProviderId, u16> {
        self.state
            .lock()
            .map(|state| state.clone())
            .unwrap_or_default()
    }
}

/// A 2xx maps to `succeeded`; other statuses map to `failed` with their code.
pub fn outcome_text(status: u16) -> String {
    if (200..300).contains(&status) {
        "succeeded".to_string()
    } else {
        format!("failed ({status})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_is_kept_per_provider() {
        let state = InferenceState::new();
        assert!(state.snapshot().is_empty());

        state.record(ProviderId::OpenAi, 200);
        state.record(ProviderId::Xai, 429);

        let snapshot = state.snapshot();
        assert_eq!(snapshot.get(&ProviderId::OpenAi), Some(&200));
        assert_eq!(snapshot.get(&ProviderId::Xai), Some(&429));
    }

    #[test]
    fn the_last_status_wins() {
        let state = InferenceState::new();
        state.record(ProviderId::OpenAi, 429);
        state.record(ProviderId::OpenAi, 200);
        assert_eq!(state.snapshot().get(&ProviderId::OpenAi), Some(&200));
    }

    #[test]
    fn the_snapshot_carries_every_provider_that_has_had_one() {
        let state = InferenceState::new();
        state.record(ProviderId::OpenAi, 200);
        let snapshot = state.snapshot();
        assert_eq!(snapshot.len(), 1);
        assert!(!snapshot.contains_key(&ProviderId::Xai));
    }

    #[test]
    fn a_success_reads_as_a_success() {
        assert_eq!(outcome_text(200), "succeeded");
        assert_eq!(outcome_text(204), "succeeded");
    }

    #[test]
    fn a_refusal_reads_as_a_failure_with_its_status() {
        assert_eq!(outcome_text(429), "failed (429)");
        assert_eq!(outcome_text(401), "failed (401)");
        assert_eq!(outcome_text(502), "failed (502)");
    }
}
