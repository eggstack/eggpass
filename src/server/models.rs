//! Merged live catalogue from signed-in providers, cached per provider in memory.
//!
//! A client that polls the model list must not turn every poll into one
//! upstream request per provider. Each provider's answer is reused for five
//! minutes, and a refresh failure keeps serving the last good answer.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::Timeouts;
use crate::provider::{ProviderId, ProviderSpec};
use crate::upstream::{self, Method, TokenProvider, UpstreamClient};

use super::{Request, Response, ServerContext, openai_error};

/// A published model list is reused for this long before it is fetched again.
const CATALOGUE_TTL: Duration = Duration::from_secs(300);

/// A provider that failed is not asked again inside this window.
const CATALOGUE_RETRY_INTERVAL: Duration = Duration::from_secs(30);

/// Catalogue requests get shorter deadlines than an inference, so a stalled
/// provider cannot hold its cache slot for the configured request timeout.
pub const CATALOGUE_TIMEOUTS: Timeouts = Timeouts {
    connect_seconds: 5,
    global_seconds: 15,
    body_seconds: 15,
};

/// The 502 text when every signed-in provider failed. Never an upstream body.
const NO_CATALOGUE: &str = "no signed-in provider returned a model list";

/// The last answer of one provider, and the last failure if there was one.
struct CatalogueEntry {
    models: Vec<Value>,
    /// When the provider last answered successfully. `None` means it never has,
    /// which is not the same as answering with an empty list.
    fetched_at: Option<Instant>,
    failed_at: Option<Instant>,
    error: Option<String>,
}

/// One cache slot per provider, behind that provider's own mutex.
///
/// The slots are independent, so a slow provider does not delay a cached answer
/// from the other one.
pub struct CatalogueCache {
    entries: HashMap<ProviderId, Mutex<Option<CatalogueEntry>>>,
    ttl: Duration,
    retry_interval: Duration,
}

impl CatalogueCache {
    pub fn new() -> CatalogueCache {
        CatalogueCache::with_policy(CATALOGUE_TTL, CATALOGUE_RETRY_INTERVAL)
    }

    /// Policy overrides are used only by deterministic tests.
    pub(crate) fn with_policy(ttl: Duration, retry_interval: Duration) -> CatalogueCache {
        let entries = ProviderId::all()
            .into_iter()
            .map(|provider| (provider, Mutex::new(None)))
            .collect();
        CatalogueCache {
            entries,
            ttl,
            retry_interval,
        }
    }

    /// The provider's models, fetched when the cached answer has expired.
    ///
    /// The fetch runs while this provider's slot is held, so concurrent
    /// requests coalesce onto one upstream request.
    pub fn models<F>(
        &self,
        provider: ProviderId,
        now: Instant,
        fetch: F,
    ) -> Result<Vec<Value>, String>
    where
        F: FnOnce() -> Result<Vec<Value>, String>,
    {
        let Some(slot) = self.entries.get(&provider) else {
            return Err("the provider has no catalogue slot".to_string());
        };
        let mut slot = lock(slot);

        if let Some(entry) = slot.as_ref() {
            // A provider that keeps failing is asked at most once per interval.
            let failed_recently = entry.failed_at.is_some_and(|failed_at| {
                now.saturating_duration_since(failed_at) < self.retry_interval
            });
            if failed_recently {
                return cached_answer(entry);
            }

            let fetched_recently = entry
                .fetched_at
                .is_some_and(|fetched_at| now.saturating_duration_since(fetched_at) < self.ttl);
            if fetched_recently {
                return Ok(entry.models.clone());
            }
        }

        match fetch() {
            Ok(models) => {
                *slot = Some(CatalogueEntry {
                    models: models.clone(),
                    fetched_at: Some(now),
                    failed_at: None,
                    error: None,
                });
                Ok(models)
            }
            Err(err) => {
                let previous = slot.take().unwrap_or(CatalogueEntry {
                    models: Vec::new(),
                    fetched_at: None,
                    failed_at: None,
                    error: None,
                });
                let models = previous.models.clone();
                let served_stale = previous.fetched_at.is_some();
                *slot = Some(CatalogueEntry {
                    models,
                    fetched_at: previous.fetched_at,
                    failed_at: Some(now),
                    error: Some(err.clone()),
                });

                if served_stale {
                    crate::logging::debug(&format!(
                        "{} model catalogue refresh failed ({}); serving the cached list",
                        provider.display_name(),
                        err
                    ));
                    Ok(previous.models)
                } else {
                    crate::logging::debug(&format!(
                        "{} model catalogue refresh failed ({})",
                        provider.display_name(),
                        err
                    ));
                    Err(err)
                }
            }
        }
    }
}

impl Default for CatalogueCache {
    fn default() -> CatalogueCache {
        CatalogueCache::new()
    }
}

/// The stored answer, whether or not the last refresh failed.
fn cached_answer(entry: &CatalogueEntry) -> Result<Vec<Value>, String> {
    match entry.fetched_at {
        Some(_) => Ok(entry.models.clone()),
        None => Err(entry
            .error
            .clone()
            .unwrap_or_else(|| "the model catalogue refresh failed".to_string())),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Handle `GET /v1/models`.
pub fn list(_request: &Request, context: &ServerContext) -> Response {
    match merged_catalogue(context) {
        Ok(Some(catalogue)) => Response::json(200, catalogue.to_string()),
        Ok(None) => Response::json(200, json!({ "object": "list", "data": [] }).to_string()),
        Err(err) => openai_error(502, &err, "server_error"),
    }
}

/// Handle `GET /v1/models/{id}`.
pub fn single(_request: &Request, context: &ServerContext, id: &str) -> Response {
    let catalogue = match merged_catalogue(context) {
        Ok(Some(catalogue)) => catalogue,
        Ok(None) => {
            return openai_error(
                404,
                &format!("unknown model `{id}`"),
                "invalid_request_error",
            );
        }
        Err(err) => return openai_error(502, &err, "server_error"),
    };

    let found = catalogue["data"]
        .as_array()
        .and_then(|models| {
            models
                .iter()
                .find(|model| model.get("id").and_then(Value::as_str) == Some(id))
        })
        .cloned();

    match found {
        Some(model) => Response::json(200, model.to_string()),
        None => openai_error(
            404,
            &format!("unknown model `{id}`"),
            "invalid_request_error",
        ),
    }
}

///
/// `Ok(None)` means no provider is signed in.
fn merged_catalogue(context: &ServerContext) -> Result<Option<Value>, String> {
    let now = Instant::now();
    let mut catalogues: Vec<(ProviderId, Vec<Value>)> = Vec::new();
    let mut errored = false;

    // ProviderId::all is stable precedence; for duplicate IDs, the first provider wins.
    for provider in ProviderId::all() {
        let Some(handle) = context.providers.get(&provider) else {
            continue;
        };

        // The credential is read before the cache, so logout drops the
        // provider's models on the next request without waiting for the TTL.
        // A missing credential means signed out, not failed; any other token
        // error is a failure, which the cache records.
        if let Ok(None) = handle.tokens.current() {
            continue;
        }

        let fetched = context.catalogue_cache.models(provider, now, || {
            fetch_catalogue(
                &handle.catalogue_upstream,
                &handle.spec,
                handle.tokens.as_ref(),
            )
        });

        match fetched {
            Ok(models) => catalogues.push((provider, models)),
            Err(_) => errored = true,
        }
    }

    if catalogues.is_empty() {
        return if errored {
            Err(NO_CATALOGUE.to_string())
        } else {
            Ok(None)
        };
    }

    Ok(Some(crate::provider::merge_catalogues(&catalogues)))
}

fn fetch_catalogue(
    upstream: &UpstreamClient,
    spec: &ProviderSpec,
    tokens: &dyn TokenProvider,
) -> Result<Vec<Value>, String> {
    let mut response =
        upstream::send_with_auth(upstream, tokens, Method::Get, "/v1/models", &[], None)
            .map_err(describe_upstream_error)?;

    if response.status != 200 {
        return Err(format!(
            "the model catalogue request returned HTTP {}",
            response.status
        ));
    }

    let body = response
        .read_to_vec()
        .map_err(|err| format!("the model catalogue could not be read ({err})"))?;
    let normalized = crate::provider::normalize_catalogue(spec.catalogue, &body);
    let value: Value = serde_json::from_slice(&normalized)
        .map_err(|_| "the model catalogue was not valid JSON".to_string())?;
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "the model catalogue had no model array".to_string())?;

    Ok(data.clone())
}

/// Describe a failure without ever including a token or a response body.
fn describe_upstream_error(err: upstream::UpstreamError) -> String {
    match err {
        upstream::UpstreamError::Token(_) => {
            "the stored credential could not be used for the model catalogue".to_string()
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn entries(ids: &[&str]) -> Vec<Value> {
        ids.iter().map(|id| json!({ "id": id })).collect()
    }

    fn cache(ttl_secs: u64, retry_secs: u64) -> CatalogueCache {
        CatalogueCache::with_policy(
            Duration::from_secs(ttl_secs),
            Duration::from_secs(retry_secs),
        )
    }

    #[test]
    fn a_cold_provider_is_fetched_once_and_then_reused() {
        let calls = AtomicUsize::new(0);
        let cache = cache(300, 30);
        let start = Instant::now();

        let first = cache
            .models(ProviderId::Xai, start, || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(entries(&["grok-4.7"]))
            })
            .expect("a successful answer");
        assert_eq!(first.len(), 1);

        let second = cache
            .models(ProviderId::Xai, start + Duration::from_secs(299), || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(entries(&["unexpected"]))
            })
            .expect("the cached answer");
        assert_eq!(second[0]["id"], "grok-4.7");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_expired_answer_is_fetched_again() {
        let calls = AtomicUsize::new(0);
        let cache = cache(300, 30);
        let start = Instant::now();

        cache
            .models(ProviderId::Xai, start, || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(entries(&["grok-4.7"]))
            })
            .expect("a successful answer");

        let refreshed = cache
            .models(ProviderId::Xai, start + Duration::from_secs(300), || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(entries(&["grok-5"]))
            })
            .expect("a refreshed answer");
        assert_eq!(refreshed[0]["id"], "grok-5");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_failed_refresh_serves_the_last_good_answer() {
        let cache = cache(300, 30);
        let start = Instant::now();

        cache
            .models(ProviderId::Xai, start, || Ok(entries(&["grok-4.7"])))
            .expect("a successful answer");

        let stale = cache
            .models(ProviderId::Xai, start + Duration::from_secs(300), || {
                Err("the model catalogue request returned HTTP 503".to_string())
            })
            .expect("the last good answer");
        assert_eq!(stale[0]["id"], "grok-4.7");
    }

    #[test]
    fn a_failed_provider_is_not_asked_again_inside_the_retry_interval() {
        let calls = AtomicUsize::new(0);
        let cache = cache(300, 30);
        let start = Instant::now();

        cache
            .models(ProviderId::Xai, start, || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(entries(&["grok-4.7"]))
            })
            .expect("a successful answer");

        let failed_at = start + Duration::from_secs(300);
        cache
            .models(ProviderId::Xai, failed_at, || Err("503".to_string()))
            .expect("the stale answer");

        let served = cache
            .models(ProviderId::Xai, failed_at + Duration::from_secs(29), || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(entries(&["unexpected"]))
            })
            .expect("the stale answer");
        assert_eq!(served[0]["id"], "grok-4.7");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_provider_that_never_succeeded_is_retried_once_per_interval() {
        let calls = AtomicUsize::new(0);
        let cache = cache(300, 30);
        let start = Instant::now();

        let first = cache.models(ProviderId::Xai, start, || {
            calls.fetch_add(1, Ordering::SeqCst);
            Err("503".to_string())
        });
        assert!(first.is_err());

        let inside = cache.models(ProviderId::Xai, start + Duration::from_secs(10), || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(entries(&["early"]))
        });
        assert!(inside.is_err(), "the interval must not be skipped");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let recovered = cache
            .models(ProviderId::Xai, start + Duration::from_secs(30), || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(entries(&["grok-4.7"]))
            })
            .expect("the recovered answer");
        assert_eq!(recovered[0]["id"], "grok-4.7");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn an_empty_catalogue_is_a_successful_answer() {
        let calls = AtomicUsize::new(0);
        let cache = cache(300, 30);
        let start = Instant::now();

        // A provider publishing no models has still answered, so this is cached.
        let empty = cache
            .models(ProviderId::Xai, start, || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Vec::new())
            })
            .expect("a successful empty answer");
        assert!(empty.is_empty());

        let stale = cache.models(ProviderId::Xai, start + Duration::from_secs(300), || {
            calls.fetch_add(1, Ordering::SeqCst);
            Err("503".to_string())
        });
        assert_eq!(stale.as_ref().map(Vec::len), Ok(0));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn providers_expire_and_fail_independently() {
        let xai_calls = AtomicUsize::new(0);
        let openai_calls = AtomicUsize::new(0);
        let cache = cache(300, 30);
        let start = Instant::now();

        cache
            .models(ProviderId::Xai, start, || {
                xai_calls.fetch_add(1, Ordering::SeqCst);
                Ok(entries(&["grok-4.7"]))
            })
            .expect("x.ai answers");
        cache
            .models(ProviderId::OpenAi, start, || {
                openai_calls.fetch_add(1, Ordering::SeqCst);
                Ok(entries(&["gpt-6.1-sol"]))
            })
            .expect("ChatGPT answers");

        // Only the expired provider is fetched again, and the other is a hit.
        cache
            .models(ProviderId::Xai, start + Duration::from_secs(300), || {
                xai_calls.fetch_add(1, Ordering::SeqCst);
                Ok(entries(&["grok-4.7"]))
            })
            .expect("x.ai refreshes");
        cache
            .models(ProviderId::OpenAi, start + Duration::from_secs(300), || {
                openai_calls.fetch_add(1, Ordering::SeqCst);
                Ok(entries(&["gpt-6.1-sol"]))
            })
            .expect("ChatGPT answers again");

        assert_eq!(xai_calls.load(Ordering::SeqCst), 2);
        assert_eq!(openai_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn concurrent_requests_on_a_cold_provider_fetch_once() {
        let cache = Arc::new(cache(300, 30));
        let calls = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();

        for _ in 0..4 {
            let cache = Arc::clone(&cache);
            let calls = Arc::clone(&calls);
            handles.push(std::thread::spawn(move || {
                cache
                    .models(ProviderId::Xai, Instant::now(), || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(50));
                        Ok(entries(&["grok-4.7"]))
                    })
                    .expect("every caller gets the answer")
            }));
        }

        for handle in handles {
            let models = handle.join().expect("the thread finishes");
            assert_eq!(models[0]["id"], "grok-4.7");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
