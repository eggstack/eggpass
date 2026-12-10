//! Authenticated daemon usage route and its process-local refresh cache.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use crate::provider::ProviderId;
use crate::provider::usage::{
    ProviderUsage,
    report::{CollectedEntry, ProviderEntry, UsageReportJson, attach_inferences},
};
use crate::timeutil;

const CACHE_TTL: Duration = Duration::from_secs(600);
/// A report with a provider that did not answer is asked again sooner.
const PARTIAL_TTL: Duration = Duration::from_secs(30);
const CLIENT_WAIT: Duration = Duration::from_secs(30);
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
];
const FAILURE_COOLDOWN: Duration = Duration::from_secs(600);
const CACHE_CONTROL: &str = "private, no-store";

/// Collect usage using the daemon's shared token manager.
type Collector = dyn Fn(ProviderId) -> CollectedEntry + Send + Sync + 'static;

/// Policy overrides are used only by deterministic cache tests.
#[derive(Debug, Clone, Copy)]
struct CachePolicy {
    ttl: Duration,
    partial_ttl: Duration,
    client_wait: Duration,
    retry_delays: [Duration; 3],
    cooldown: Duration,
}

const DEFAULT_POLICY: CachePolicy = CachePolicy {
    ttl: CACHE_TTL,
    partial_ttl: PARTIAL_TTL,
    client_wait: CLIENT_WAIT,
    retry_delays: RETRY_DELAYS,
    cooldown: FAILURE_COOLDOWN,
};

/// A complete cached report. Monotonic time controls expiry; wall time is only
/// used for the public RFC 3339 update header.
#[derive(Clone)]
struct Snapshot {
    entries: Vec<ProviderEntry>,
    completed_at: Instant,
    updated_at_unix: i64,
    /// One provider did not answer, so the report is not complete.
    partial: bool,
}

#[derive(Default)]
struct CacheState {
    snapshot: Option<Snapshot>,
    refresh: Option<RefreshState>,
    cooldown_until: Option<Instant>,
}

struct RefreshState {
    next_retry_at: Option<Instant>,
    retry_after_hint: u64,
}

enum CacheResponse {
    Complete { snapshot: Snapshot, stale: bool },
    Pending { retry_after: u64 },
    TimedOut { retry_after: u64 },
    Unavailable { retry_after: u64 },
}

/// One process-local usage cache and one finite, request-triggered refresh job.
pub struct UsageCache {
    providers: Vec<ProviderId>,
    collector: Arc<Collector>,
    state: Arc<Mutex<CacheState>>,
    changed: Arc<Condvar>,
    policy: CachePolicy,
}

impl UsageCache {
    /// Create a cold cache over only the providers selected for this daemon.
    pub fn new<F>(providers: Vec<ProviderId>, collector: F) -> UsageCache
    where
        F: Fn(ProviderId) -> CollectedEntry + Send + Sync + 'static,
    {
        UsageCache::with_policy(providers, collector, DEFAULT_POLICY)
    }

    fn with_policy<F>(providers: Vec<ProviderId>, collector: F, policy: CachePolicy) -> UsageCache
    where
        F: Fn(ProviderId) -> CollectedEntry + Send + Sync + 'static,
    {
        UsageCache {
            providers,
            collector: Arc::new(collector),
            state: Arc::new(Mutex::new(CacheState::default())),
            changed: Arc::new(Condvar::new()),
            policy,
        }
    }

    /// Return a fresh snapshot, or trigger/share one finite refresh.
    fn get(&self) -> CacheResponse {
        self.get_at(Instant::now())
    }

    fn get_at(&self, now: Instant) -> CacheResponse {
        let mut state = lock(&self.state);
        if let Some(response) = response_for_state(&state, now, self.policy) {
            // A request that arrives during a refresh is served the report
            // that exists, or 202 when there is none, instead of blocking a
            // handler thread.
            return response;
        }

        state.cooldown_until = None;
        state.refresh = Some(RefreshState {
            next_retry_at: None,
            retry_after_hint: self.policy.retry_delays[0].as_secs().max(1),
        });
        drop(state);

        let providers = self.providers.clone();
        let collector = Arc::clone(&self.collector);
        let worker_state = Arc::clone(&self.state);
        let changed = Arc::clone(&self.changed);
        let policy = self.policy;
        if thread::Builder::new()
            .name("eggpass-usage-refresh".to_string())
            .spawn(move || run_refresh(providers, collector, worker_state, changed, policy))
            .is_err()
        {
            let mut state = lock(&self.state);
            state.refresh = None;
            self.changed.notify_all();
            return CacheResponse::Unavailable { retry_after: 1 };
        }

        self.wait_for_started_refresh(now)
    }

    fn wait_for_started_refresh(&self, now: Instant) -> CacheResponse {
        let deadline = Instant::now() + self.policy.client_wait;
        let mut state = lock(&self.state);
        loop {
            // A report that is already available is served at once, even while
            // the providers that did not answer are still being retried. The
            // caller's clock decides what is fresh, so the wait agrees with
            // the answer that started it.
            if let Some(snapshot) = fresh_snapshot(&state, now, self.policy) {
                return CacheResponse::Complete {
                    snapshot,
                    stale: false,
                };
            }
            if state.refresh.is_none() {
                if let Some(response) = response_for_state(&state, now, self.policy) {
                    return response;
                }
                return CacheResponse::Unavailable { retry_after: 1 };
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                // The deadline is reached. A report that exists is served,
                // even when it is stale, so a client that waited gets the
                // report instead of an error.
                if let Some(CacheResponse::Complete { snapshot, stale }) =
                    response_for_state(&state, now, self.policy)
                {
                    return CacheResponse::Complete { snapshot, stale };
                }
                return CacheResponse::TimedOut {
                    retry_after: retry_after(&state, now),
                };
            }
            let (next, timeout) = self
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
            if timeout.timed_out() {
                // The deadline is reached. The loop reports it, unless a
                // report was published in the meantime.
                continue;
            }
        }
    }
}

fn run_refresh(
    providers: Vec<ProviderId>,
    collector: Arc<Collector>,
    state: Arc<Mutex<CacheState>>,
    changed: Arc<Condvar>,
    policy: CachePolicy,
) {
    let mut entries = Vec::with_capacity(providers.len());
    let mut timed_out = Vec::new();
    for provider in providers {
        let result = collect_safely(collector.as_ref(), provider);
        if result.timed_out {
            timed_out.push(provider);
        }
        entries.push(result.entry);
    }

    if timed_out.is_empty() {
        finish_success(entries, &state, &changed);
        return;
    }

    // Some providers did not answer. Publish the report now, so the client is
    // not held for the whole retry ladder, and keep retrying the slow ones in
    // the background.
    if answered(&entries, &timed_out) > 0 {
        publish_partial(entries.clone(), &state, &changed);
    }

    for (retry_index, delay) in policy.retry_delays.iter().copied().enumerate() {
        {
            let mut current = lock(&state);
            if let Some(refresh) = current.refresh.as_mut() {
                refresh.next_retry_at = Some(Instant::now() + delay);
                refresh.retry_after_hint = delay.as_secs().max(1);
            }
            changed.notify_all();
        }
        thread::sleep(delay);
        {
            let mut current = lock(&state);
            if let Some(refresh) = current.refresh.as_mut() {
                refresh.next_retry_at = None;
                refresh.retry_after_hint = policy
                    .retry_delays
                    .get(retry_index + 1)
                    .map(|next| next.as_secs().max(1))
                    .unwrap_or(1);
            }
        }

        let retrying = std::mem::take(&mut timed_out);
        for provider in retrying {
            let result = collect_safely(collector.as_ref(), provider);
            if let Some(entry) = entries.iter_mut().find(|entry| entry.provider == provider) {
                *entry = result.entry;
            }
            if result.timed_out {
                timed_out.push(provider);
            }
        }

        if timed_out.is_empty() {
            finish_success(entries, &state, &changed);
            return;
        }
        if answered(&entries, &timed_out) > 0 {
            // Keep the published report current while the slow providers are
            // retried, so it does not expire under the client.
            publish_partial(entries.clone(), &state, &changed);
        }
    }

    let mut current = lock(&state);
    current.refresh = None;
    if answered(&entries, &timed_out) == 0 {
        // Nothing was collected, so back off instead of asking again at once.
        current.cooldown_until = Some(Instant::now() + policy.cooldown);
    }
    changed.notify_all();
}

/// The providers that answered, as opposed to the ones that timed out.
fn answered(entries: &[ProviderEntry], timed_out: &[ProviderId]) -> usize {
    entries.len() - timed_out.len()
}

fn collect_safely(collector: &Collector, provider: ProviderId) -> CollectedEntry {
    match catch_unwind(AssertUnwindSafe(|| collector(provider))) {
        Ok(result) => result,
        Err(_) => CollectedEntry {
            entry: ProviderEntry {
                provider,
                outcome: ProviderUsage::Failed {
                    reason: "the usage collector failed unexpectedly".to_string(),
                },
                source: None,
                caption: None,
                last_inference: None,
            },
            timed_out: false,
        },
    }
}

fn finish_success(entries: Vec<ProviderEntry>, state: &Mutex<CacheState>, changed: &Condvar) {
    let mut current = lock(state);
    current.snapshot = Some(Snapshot {
        entries,
        completed_at: Instant::now(),
        updated_at_unix: timeutil::now_unix(),
        partial: false,
    });
    current.refresh = None;
    current.cooldown_until = None;
    changed.notify_all();
}

/// Publish the report that is available now. The refresh continues in the
/// background, so the client is not held for the whole retry ladder.
fn publish_partial(entries: Vec<ProviderEntry>, state: &Mutex<CacheState>, changed: &Condvar) {
    let mut current = lock(state);
    current.snapshot = Some(Snapshot {
        entries,
        completed_at: Instant::now(),
        updated_at_unix: timeutil::now_unix(),
        partial: true,
    });
    changed.notify_all();
}

fn response_for_state(
    state: &CacheState,
    now: Instant,
    policy: CachePolicy,
) -> Option<CacheResponse> {
    if let Some(snapshot) = fresh_snapshot(state, now, policy) {
        return Some(CacheResponse::Complete {
            snapshot,
            stale: false,
        });
    }

    if let Some(until) = state.cooldown_until.filter(|until| *until > now) {
        let retry_after = seconds_ceil(until.saturating_duration_since(now));
        return Some(match &state.snapshot {
            Some(snapshot) => CacheResponse::Complete {
                snapshot: snapshot.clone(),
                stale: true,
            },
            None => CacheResponse::Unavailable { retry_after },
        });
    }

    if state.refresh.is_some() {
        // A refresh is running. A report that was published earlier is still
        // worth serving: the provider that did not answer is retried in the
        // background, so the client keeps the report it already has.
        return Some(match &state.snapshot {
            Some(snapshot) => CacheResponse::Complete {
                snapshot: snapshot.clone(),
                stale: true,
            },
            None => CacheResponse::Pending {
                retry_after: retry_after(state, now),
            },
        });
    }

    None
}

/// A report that is still current. A partial report expires sooner, so the
/// provider that did not answer is asked again.
fn fresh_snapshot(state: &CacheState, now: Instant, policy: CachePolicy) -> Option<Snapshot> {
    let snapshot = state.snapshot.as_ref()?;
    let ttl = if snapshot.partial {
        policy.partial_ttl
    } else {
        policy.ttl
    };
    if now.saturating_duration_since(snapshot.completed_at) < ttl {
        return Some(snapshot.clone());
    }
    None
}

fn retry_after(state: &CacheState, now: Instant) -> u64 {
    state.refresh.as_ref().map_or(1, |refresh| {
        refresh
            .next_retry_at
            .map(|at| seconds_ceil(at.saturating_duration_since(now)))
            .unwrap_or(refresh.retry_after_hint.max(1))
    })
}

fn seconds_ceil(duration: Duration) -> u64 {
    duration.as_secs() + u64::from(duration.subsec_nanos() > 0)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Serve the authenticated usage route after the common request guard passed.
pub(crate) fn handle(context: &super::ServerContext) -> super::Response {
    match context.usage_cache.get() {
        CacheResponse::Complete { snapshot, stale } => {
            let inferences = context.inferences.snapshot();
            let entries = attach_inferences(&snapshot.entries, &inferences);
            let body = match serde_json::to_string(&UsageReportJson {
                providers: &entries,
            }) {
                Ok(body) => body,
                Err(_) => {
                    return api_error(
                        500,
                        "the usage report could not be serialized",
                        "usage_report_serialization_failed",
                        None,
                    );
                }
            };
            let age = Instant::now()
                .saturating_duration_since(snapshot.completed_at)
                .as_secs();
            let mut response = super::Response::json(200, body);
            response.headers.extend([
                ("Cache-Control".to_string(), CACHE_CONTROL.to_string()),
                ("X-Eggpass-Usage-Age".to_string(), age.to_string()),
                (
                    "X-Eggpass-Usage-Updated-At".to_string(),
                    timeutil::format_rfc3339(snapshot.updated_at_unix),
                ),
            ]);
            if stale {
                response
                    .headers
                    .push(("X-Eggpass-Usage-Stale".to_string(), "true".to_string()));
            }
            response
        }
        CacheResponse::Pending { retry_after } => api_error(
            202,
            "a usage report refresh is already in progress",
            "usage_refresh_pending",
            Some(retry_after),
        ),
        CacheResponse::TimedOut { retry_after } => api_error(
            504,
            "the usage report refresh did not finish within 30 seconds",
            "usage_refresh_timeout",
            Some(retry_after),
        ),
        CacheResponse::Unavailable { retry_after } => api_error(
            503,
            "the usage report is temporarily unavailable",
            "usage_refresh_unavailable",
            Some(retry_after),
        ),
    }
}

fn api_error(status: u16, message: &str, code: &str, retry_after: Option<u64>) -> super::Response {
    let mut response = super::openai_error_with_code(status, message, "server_error", Some(code));
    response
        .headers
        .push(("Cache-Control".to_string(), CACHE_CONTROL.to_string()));
    if let Some(seconds) = retry_after {
        response
            .headers
            .push(("Retry-After".to_string(), seconds.max(1).to_string()));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{self, Receiver};

    fn policy(client_wait: Duration, retry_delays: [Duration; 3]) -> CachePolicy {
        CachePolicy {
            ttl: Duration::from_secs(600),
            partial_ttl: Duration::from_secs(30),
            client_wait,
            retry_delays,
            cooldown: Duration::from_millis(100),
        }
    }

    fn entry(provider: ProviderId, timed_out: bool) -> CollectedEntry {
        CollectedEntry {
            entry: ProviderEntry {
                provider,
                outcome: if timed_out {
                    ProviderUsage::Failed {
                        reason: "provider request timed out".to_string(),
                    }
                } else {
                    ProviderUsage::Unavailable {
                        reason: "test fixture outcome".to_string(),
                        source: None,
                        hint: None,
                        signals: Vec::new(),
                    }
                },
                source: None,
                caption: None,
                last_inference: None,
            },
            timed_out,
        }
    }

    fn wait_until_idle(cache: &UsageCache, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = lock(&cache.state);
        while state.refresh.is_some() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (next, result) = cache
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
            if result.timed_out() && state.refresh.is_some() {
                return false;
            }
        }
        true
    }

    /// Wait until the published report is no longer fresh.
    fn wait_until_stale(cache: &UsageCache, timeout: Duration) -> CacheResponse {
        let deadline = Instant::now() + timeout;
        loop {
            let response = cache.get();
            if matches!(response, CacheResponse::Complete { stale: true, .. }) {
                return response;
            }
            assert!(
                Instant::now() < deadline,
                "the published report never went stale"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn production_policy_matches_the_selected_contract() {
        assert_eq!(DEFAULT_POLICY.ttl, Duration::from_secs(600));
        assert_eq!(DEFAULT_POLICY.partial_ttl, Duration::from_secs(30));
        assert_eq!(DEFAULT_POLICY.client_wait, Duration::from_secs(30));
        assert_eq!(
            DEFAULT_POLICY.retry_delays,
            [
                Duration::from_secs(5),
                Duration::from_secs(15),
                Duration::from_secs(30),
            ]
        );
        assert_eq!(DEFAULT_POLICY.cooldown, Duration::from_secs(600));
    }

    #[test]
    fn a_fresh_snapshot_is_reused_and_an_expired_snapshot_refreshes_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let policy = policy(Duration::from_millis(300), [Duration::ZERO; 3]);
        let cache = UsageCache::with_policy(
            vec![ProviderId::Xai],
            move |provider| {
                counted.fetch_add(1, Ordering::SeqCst);
                entry(provider, false)
            },
            policy,
        );

        assert!(matches!(
            cache.get(),
            CacheResponse::Complete { stale: false, .. }
        ));
        assert!(matches!(
            cache.get(),
            CacheResponse::Complete { stale: false, .. }
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let expired_at = Instant::now() + cache.policy.ttl;
        assert!(matches!(
            cache.get_at(expired_at),
            CacheResponse::Complete { stale: false, .. }
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_client_timeout_does_not_cancel_or_duplicate_the_active_refresh() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let wait_for_release = Arc::clone(&release_rx);
        let cache = UsageCache::with_policy(
            vec![ProviderId::Xai],
            move |provider| {
                counted.fetch_add(1, Ordering::SeqCst);
                let _ = recv_release(&wait_for_release);
                entry(provider, false)
            },
            policy(Duration::from_millis(10), [Duration::ZERO; 3]),
        );

        assert!(matches!(cache.get(), CacheResponse::TimedOut { .. }));
        assert!(matches!(
            cache.get(),
            CacheResponse::Pending { retry_after: 1.. }
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        release_tx.send(()).unwrap();
        assert!(wait_until_idle(&cache, Duration::from_millis(300)));
        assert!(matches!(
            cache.get(),
            CacheResponse::Complete { stale: false, .. }
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    fn recv_release(receiver: &Arc<Mutex<Receiver<()>>>) -> Result<(), mpsc::RecvTimeoutError> {
        receiver
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .recv_timeout(Duration::from_secs(1))
    }

    #[test]
    fn retries_only_the_timed_out_provider_and_respects_each_delay() {
        let xai_calls = Arc::new(AtomicUsize::new(0));
        let openai_calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::new(Mutex::new(Vec::new()));
        let xai_counter = Arc::clone(&xai_calls);
        let openai_counter = Arc::clone(&openai_calls);
        let observed_times = Arc::clone(&observed);
        let delays = [
            Duration::from_millis(2),
            Duration::from_millis(5),
            Duration::from_millis(8),
        ];
        let cache = UsageCache::with_policy(
            vec![ProviderId::Xai, ProviderId::OpenAi],
            move |provider| match provider {
                ProviderId::Xai => {
                    observed_times.lock().unwrap().push(Instant::now());
                    let attempt = xai_counter.fetch_add(1, Ordering::SeqCst);
                    entry(provider, attempt < 3)
                }
                ProviderId::OpenAi => {
                    openai_counter.fetch_add(1, Ordering::SeqCst);
                    entry(provider, false)
                }
            },
            policy(Duration::from_millis(300), delays),
        );

        assert!(matches!(
            cache.get(),
            CacheResponse::Complete { stale: false, .. }
        ));
        // The client is served as soon as the first pass finishes; the retries
        // of the slow provider run in the background.
        assert!(wait_until_idle(&cache, Duration::from_secs(5)));
        assert_eq!(xai_calls.load(Ordering::SeqCst), 4);
        assert_eq!(openai_calls.load(Ordering::SeqCst), 1);
        let observed = observed.lock().unwrap();
        assert_eq!(observed.len(), 4);
        for (index, delay) in delays.iter().enumerate() {
            assert!(observed[index + 1].duration_since(observed[index]) >= *delay);
        }
    }
    #[test]
    fn a_partial_report_is_served_while_the_slow_provider_is_retried() {
        let xai_calls = Arc::new(AtomicUsize::new(0));
        let openai_calls = Arc::new(AtomicUsize::new(0));
        let xai_counter = Arc::clone(&xai_calls);
        let openai_counter = Arc::clone(&openai_calls);
        let cache = UsageCache::with_policy(
            vec![ProviderId::Xai, ProviderId::OpenAi],
            move |provider| match provider {
                ProviderId::Xai => {
                    xai_counter.fetch_add(1, Ordering::SeqCst);
                    entry(provider, false)
                }
                ProviderId::OpenAi => {
                    openai_counter.fetch_add(1, Ordering::SeqCst);
                    entry(provider, true)
                }
            },
            policy(
                Duration::from_secs(5),
                [
                    Duration::from_millis(400),
                    Duration::from_millis(400),
                    Duration::from_millis(400),
                ],
            ),
        );

        let started = Instant::now();
        let response = cache.get();
        let elapsed = started.elapsed();

        let CacheResponse::Complete { snapshot, stale } = response else {
            panic!("a partial report is served at once");
        };
        assert!(!stale);
        assert!(snapshot.partial, "the report is marked partial");
        assert_eq!(snapshot.entries.len(), 2);
        assert!(
            elapsed < Duration::from_millis(500),
            "the client waited for the retry ladder ({elapsed:?})"
        );

        assert!(wait_until_idle(&cache, Duration::from_secs(5)));
        assert_eq!(xai_calls.load(Ordering::SeqCst), 1);
        assert_eq!(openai_calls.load(Ordering::SeqCst), 4);
        assert!(lock(&cache.state).snapshot.as_ref().unwrap().partial);
    }

    #[test]
    fn an_expired_partial_report_is_served_while_the_ladder_continues() {
        let openai_calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&openai_calls);
        let mut policy = policy(
            Duration::from_secs(5),
            [
                Duration::from_millis(300),
                Duration::from_millis(300),
                Duration::from_millis(300),
            ],
        );
        policy.partial_ttl = Duration::from_millis(50);
        let cache = UsageCache::with_policy(
            vec![ProviderId::Xai, ProviderId::OpenAi],
            move |provider| match provider {
                ProviderId::Xai => entry(provider, false),
                ProviderId::OpenAi => {
                    counter.fetch_add(1, Ordering::SeqCst);
                    entry(provider, true)
                }
            },
            policy,
        );

        // The first pass publishes a partial report, which is served at once.
        assert!(matches!(
            cache.get(),
            CacheResponse::Complete { stale: false, .. }
        ));

        // Once that report expires it is still served, while the provider that
        // did not answer keeps being retried.
        let stale = wait_until_stale(&cache, Duration::from_secs(2));
        assert!(matches!(stale, CacheResponse::Complete { stale: true, .. }));
        let calls = openai_calls.load(Ordering::SeqCst);

        assert!(wait_until_idle(&cache, Duration::from_secs(5)));
        assert!(
            openai_calls.load(Ordering::SeqCst) > calls,
            "the provider that did not answer was not retried"
        );
    }

    #[test]
    fn a_waiting_client_is_served_the_report_that_exists() {
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let wait_for_release = Arc::clone(&release_rx);
        let mut policy = policy(Duration::from_millis(50), [Duration::ZERO; 3]);
        policy.ttl = Duration::ZERO;
        let cache = UsageCache::with_policy(
            vec![ProviderId::Xai],
            move |provider| {
                let _ = recv_release(&wait_for_release);
                entry(provider, false)
            },
            policy,
        );
        {
            // A report from an earlier run, already expired.
            let mut state = lock(&cache.state);
            state.snapshot = Some(Snapshot {
                entries: vec![entry(ProviderId::Xai, false).entry],
                completed_at: Instant::now() - Duration::from_secs(1),
                updated_at_unix: 1_800_000_000,
                partial: false,
            });
        }

        // The refresh produces nothing new, so the client that waited is
        // served the report that exists instead of a timeout.
        assert!(matches!(
            cache.get(),
            CacheResponse::Complete { stale: true, .. }
        ));
        release_tx.send(()).unwrap();
        assert!(wait_until_idle(&cache, Duration::from_millis(300)));
    }

    #[test]
    fn a_partial_report_is_asked_again_before_a_complete_one_expires() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let mut policy = policy(Duration::from_secs(5), [Duration::ZERO; 3]);
        policy.partial_ttl = Duration::from_millis(50);
        let cache = UsageCache::with_policy(
            vec![ProviderId::Xai, ProviderId::OpenAi],
            move |provider| {
                counted.fetch_add(1, Ordering::SeqCst);
                entry(provider, provider == ProviderId::OpenAi)
            },
            policy,
        );

        assert!(matches!(cache.get(), CacheResponse::Complete { .. }));
        assert!(wait_until_idle(&cache, Duration::from_secs(5)));
        let first = calls.load(Ordering::SeqCst);

        // The provider that did not answer is asked again long before a
        // complete report would expire.
        std::thread::sleep(Duration::from_millis(80));
        assert!(matches!(cache.get(), CacheResponse::Complete { .. }));
        assert!(calls.load(Ordering::SeqCst) > first);
    }

    #[test]
    fn the_report_becomes_complete_when_the_slow_provider_answers() {
        let openai_calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&openai_calls);
        let cache = UsageCache::with_policy(
            vec![ProviderId::Xai, ProviderId::OpenAi],
            move |provider| match provider {
                ProviderId::Xai => entry(provider, false),
                ProviderId::OpenAi => {
                    let attempt = counter.fetch_add(1, Ordering::SeqCst);
                    entry(provider, attempt < 2)
                }
            },
            policy(
                Duration::from_secs(5),
                [
                    Duration::from_millis(100),
                    Duration::from_millis(100),
                    Duration::from_millis(100),
                ],
            ),
        );

        let CacheResponse::Complete { snapshot, .. } = cache.get() else {
            panic!("the partial report is served at once");
        };
        assert!(snapshot.partial);

        assert!(wait_until_idle(&cache, Duration::from_secs(5)));
        let snapshot = lock(&cache.state).snapshot.clone().unwrap();
        assert!(!snapshot.partial, "a complete report is not partial");
        assert_eq!(openai_calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn retry_exhaustion_serves_only_the_previous_report_as_stale() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let mut policy = policy(Duration::from_millis(300), [Duration::ZERO; 3]);
        policy.ttl = Duration::ZERO;
        let cache = UsageCache::with_policy(
            vec![ProviderId::Xai],
            move |provider| {
                counted.fetch_add(1, Ordering::SeqCst);
                entry(provider, true)
            },
            policy,
        );
        {
            let mut state = lock(&cache.state);
            state.snapshot = Some(Snapshot {
                entries: vec![entry(ProviderId::Xai, false).entry],
                completed_at: Instant::now(),
                updated_at_unix: 1_800_000_000,
                partial: false,
            });
        }

        assert!(matches!(
            cache.get(),
            CacheResponse::Complete { stale: true, .. }
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        assert!(matches!(
            cache.get(),
            CacheResponse::Complete { stale: true, .. }
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn retry_exhaustion_without_a_good_snapshot_returns_503_during_cooldown() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let cache = UsageCache::with_policy(
            vec![ProviderId::Xai],
            move |provider| {
                counted.fetch_add(1, Ordering::SeqCst);
                entry(provider, true)
            },
            policy(Duration::from_millis(300), [Duration::ZERO; 3]),
        );

        assert!(matches!(
            cache.get(),
            CacheResponse::Unavailable { retry_after: 1.. }
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        assert!(matches!(
            cache.get(),
            CacheResponse::Unavailable { retry_after: 1.. }
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn a_new_empty_cache_is_cold_and_returns_an_empty_provider_list() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let cache = UsageCache::new(Vec::new(), move |provider| {
            counted.fetch_add(1, Ordering::SeqCst);
            entry(provider, false)
        });
        match cache.get() {
            CacheResponse::Complete {
                snapshot,
                stale: false,
            } => assert!(snapshot.entries.is_empty()),
            _ => panic!("an empty enabled-provider set completes with an empty report"),
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(lock(&cache.state).snapshot.is_some());
    }

    fn route_context(cache: UsageCache) -> (crate::server::ServerContext, tempfile::TempDir) {
        let directory = tempfile::tempdir().unwrap();
        let keys =
            Arc::new(crate::keys::KeyStore::open(directory.path().join("keys.json")).unwrap());
        let context = crate::server::ServerContext {
            host: "127.0.0.1".to_string(),
            port: 8484,
            api_key: "route-test-key".to_string(),
            usage_key: String::new(),
            eggpool_enrollment: None,
            keys,
            providers: std::collections::HashMap::new(),
            default_provider: ProviderId::Xai,
            routing: crate::config::Routing::default(),
            upstream_in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_upstream_requests: crate::server::DEFAULT_MAX_UPSTREAM_REQUESTS,
            inferences: Arc::new(crate::inference::InferenceState::new()),
            usage_cache: Arc::new(cache),
            catalogue_cache: crate::server::models::CatalogueCache::new(),
        };
        (context, directory)
    }

    fn response_header<'a>(response: &'a crate::server::Response, name: &str) -> Option<&'a str> {
        response
            .headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn the_route_returns_504_then_202_while_one_refresh_continues() {
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let wait_for_release = Arc::clone(&release_rx);
        let cache = UsageCache::with_policy(
            vec![ProviderId::Xai],
            move |provider| {
                let _ = recv_release(&wait_for_release);
                entry(provider, false)
            },
            policy(Duration::from_millis(10), [Duration::ZERO; 3]),
        );
        let (context, _directory) = route_context(cache);

        let timed_out = handle(&context);
        assert_eq!(timed_out.status, 504);
        assert_eq!(response_header(&timed_out, "Retry-After"), Some("1"));
        assert_eq!(
            response_header(&timed_out, "Cache-Control"),
            Some(CACHE_CONTROL)
        );

        let pending = handle(&context);
        assert_eq!(pending.status, 202);
        assert!(response_header(&pending, "Retry-After").is_some());
        release_tx.send(()).unwrap();
        assert!(wait_until_idle(
            &context.usage_cache,
            Duration::from_millis(300)
        ));
        assert_eq!(handle(&context).status, 200);
    }

    #[test]
    fn the_route_marks_a_stale_snapshot_and_returns_503_without_one() {
        let mut policy = policy(Duration::from_millis(300), [Duration::ZERO; 3]);
        policy.ttl = Duration::ZERO;
        let stale_cache = UsageCache::with_policy(
            vec![ProviderId::Xai],
            |provider| entry(provider, true),
            policy,
        );
        {
            let mut state = lock(&stale_cache.state);
            state.snapshot = Some(Snapshot {
                entries: vec![entry(ProviderId::Xai, false).entry],
                completed_at: Instant::now(),
                updated_at_unix: 1_800_000_000,
                partial: false,
            });
        }
        let (stale_context, _stale_directory) = route_context(stale_cache);
        let stale = handle(&stale_context);
        assert_eq!(stale.status, 200);
        assert_eq!(
            response_header(&stale, "X-Eggpass-Usage-Stale"),
            Some("true")
        );
        assert!(
            response_header(&stale, "X-Eggpass-Usage-Age")
                .and_then(|value| value.parse::<u64>().ok())
                .is_some()
        );
        assert!(response_header(&stale, "X-Eggpass-Usage-Updated-At").is_some());
        assert_eq!(
            response_header(&stale, "Cache-Control"),
            Some(CACHE_CONTROL)
        );

        let empty_cache = UsageCache::with_policy(
            vec![ProviderId::Xai],
            |provider| entry(provider, true),
            policy,
        );
        let (empty_context, _empty_directory) = route_context(empty_cache);
        let empty = handle(&empty_context);
        assert_eq!(empty.status, 503);
        assert!(response_header(&empty, "Retry-After").is_some());
        assert_eq!(
            response_header(&empty, "Cache-Control"),
            Some(CACHE_CONTROL)
        );
        assert_eq!(handle(&empty_context).status, 503);
    }

    #[test]
    fn the_route_serves_a_stale_partial_report_instead_of_202() {
        let mut policy = policy(
            Duration::from_secs(5),
            [
                Duration::from_millis(300),
                Duration::from_millis(300),
                Duration::from_millis(300),
            ],
        );
        policy.partial_ttl = Duration::from_millis(50);
        let cache = UsageCache::with_policy(
            vec![ProviderId::Xai, ProviderId::OpenAi],
            |provider| entry(provider, provider == ProviderId::OpenAi),
            policy,
        );
        let (context, _directory) = route_context(cache);

        assert_eq!(handle(&context).status, 200);

        // The published report expires while the ladder runs, and the route
        // keeps serving it instead of answering 202.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let response = handle(&context);
            if response_header(&response, "X-Eggpass-Usage-Stale") == Some("true") {
                assert_eq!(response.status, 200);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the route never served the stale report"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(wait_until_idle(
            &context.usage_cache,
            Duration::from_secs(5)
        ));
    }
}
