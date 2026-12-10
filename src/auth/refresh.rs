//! Refresh proactively before expiry and share concurrent refreshes. The
//! in-process mutex, credential-file lock, and post-lock re-read coordinate
//! callers across threads and processes.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use super::client::{AuthError, OAuthClient, TokenSet};
use super::store::{self, StoreError, StoredAuth};
use crate::timeutil;

/// How long before expiry we refresh the access token.
pub const REFRESH_SKEW_SECS: i64 = 5 * 60;

/// A daemon refresh check should not hold shutdown open during an outage.
const BACKGROUND_REFRESH_TIMEOUT: Duration = Duration::from_secs(4);

/// How often a bounded lock wait checks the lock again.
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug)]
pub enum TokenError {
    NotLoggedIn,
    Store(StoreError),
    /// The provider issued new credentials that could not be written.
    NotSaved(StoreError),
    Lock(std::io::Error),
    Auth(AuthError),
    NoRefreshToken,
}

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TokenError::NotLoggedIn => write!(f, "not logged in — run `eggpass login`"),
            TokenError::Store(err) => write!(f, "{err}"),
            TokenError::NotSaved(err) => write!(
                f,
                "the refreshed credentials could not be saved ({err}) — run `eggpass login`"
            ),
            TokenError::Lock(err) => {
                write!(f, "could not acquire the credential refresh lock ({err})")
            }
            TokenError::Auth(err) => write!(
                f,
                "the stored credentials could not be refreshed ({err}) — run `eggpass login`"
            ),
            TokenError::NoRefreshToken => {
                write!(
                    f,
                    "the stored credentials have expired and carry no refresh token — run `eggpass login`"
                )
            }
        }
    }
}

impl std::error::Error for TokenError {}

impl From<StoreError> for TokenError {
    fn from(err: StoreError) -> TokenError {
        TokenError::Store(err)
    }
}

impl From<AuthError> for TokenError {
    fn from(err: AuthError) -> TokenError {
        TokenError::Auth(err)
    }
}

/// One manager per provider, with a per-provider mutex and a sidecar lock for
/// coordination between the daemon and CLI.
#[derive(Debug)]
pub struct TokenManager {
    path: PathBuf,
    client: OAuthClient,
    import_source: Option<PathBuf>,
    lock: Mutex<()>,
    skew: i64,
    /// Credentials from a refresh that could not be written.
    ///
    /// The provider rotates the refresh token during the call, so a failed
    /// write leaves the stored one dead. The new credentials stay here so the
    /// session keeps working until the next sign-in.
    latest: Mutex<Option<StoredAuth>>,
}

impl crate::upstream::TokenProvider for TokenManager {
    fn token(&self) -> Result<String, TokenError> {
        self.access_token()
    }

    fn refresh(&self, failed_token: &str) -> Result<String, TokenError> {
        self.force_refresh(failed_token)
    }
}

impl TokenManager {
    pub fn new(path: PathBuf, client: OAuthClient) -> TokenManager {
        TokenManager {
            path,
            client,
            import_source: None,
            lock: Mutex::new(()),
            skew: REFRESH_SKEW_SECS,
            latest: Mutex::new(None),
        }
    }

    /// Import the official Grok CLI credential file if ours is missing.
    pub fn with_import_source(mut self, source: Option<PathBuf>) -> TokenManager {
        self.import_source = source;
        self
    }

    /// Read credentials without triggering a refresh.
    pub fn current(&self) -> Result<Option<StoredAuth>, TokenError> {
        let stored = store::load_or_import(&self.path, self.import_source.as_deref())?;
        Ok(self.preferred(stored))
    }

    /// The credential file is the shared truth. A credential kept in memory is
    /// used only while it is newer and still valid, and only while the file is
    /// still there: a removed file means the credential was revoked.
    fn preferred(&self, stored: Option<StoredAuth>) -> Option<StoredAuth> {
        let file = stored?;
        let remembered = self
            .latest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(remembered) = remembered else {
            return Some(file);
        };
        // A refresh that lands in the same second as the stored credential
        // is still the newer one, so the file does not win a tie.
        if remembered.obtained_at >= file.obtained_at
            && remembered.is_fresh(timeutil::now_unix(), 0)
        {
            Some(remembered)
        } else {
            Some(file)
        }
    }

    /// Keep credentials that could not be written.
    fn remember(&self, auth: &StoredAuth) {
        let mut latest = self
            .latest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *latest = Some(auth.clone());
    }

    /// Drop the credentials kept in memory; the file holds the current ones.
    fn forget(&self) {
        let mut latest = self
            .latest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *latest = None;
    }

    /// Refresh first if the access token is about to expire.
    pub fn access_token(&self) -> Result<String, TokenError> {
        self.usable_auth(None)?
            .map(|auth| auth.access_token)
            .ok_or(TokenError::NotLoggedIn)
    }

    /// Called periodically by the daemon; missing credentials are not an error.
    pub fn refresh_if_needed(&self) -> Result<(), TokenError> {
        self.usable_auth(Some(BACKGROUND_REFRESH_TIMEOUT))
            .map(|_| ())
    }

    /// Force refresh even when the access token is still fresh.
    pub fn refresh_now(&self) -> Result<(), TokenError> {
        self.refresh_now_within(None)
    }

    /// Force refresh within a deadline.
    ///
    /// The lock wait and the OAuth call share the deadline, so the whole
    /// refresh is bounded by it.
    pub fn refresh_now_with_timeout(&self, timeout: Duration) -> Result<(), TokenError> {
        self.refresh_now_within(Some(timeout))
    }

    fn refresh_now_within(&self, timeout: Option<Duration>) -> Result<(), TokenError> {
        if self.current()?.is_none() {
            return Err(TokenError::NotLoggedIn);
        }
        let deadline = timeout.map(|timeout| Instant::now() + timeout);
        let guard = self.lock_until(deadline)?;
        let _process_guard = self.process_lock_until(deadline)?;
        let Some(auth) = self.current()? else {
            return Err(TokenError::NotLoggedIn);
        };
        let call_timeout =
            deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
        self.refresh_locked(&guard, &auth, call_timeout).map(|_| ())
    }

    fn usable_auth(
        &self,
        refresh_timeout: Option<Duration>,
    ) -> Result<Option<StoredAuth>, TokenError> {
        let Some(auth) = self.current()? else {
            return Ok(None);
        };

        if auth.is_fresh(timeutil::now_unix(), self.skew) {
            return Ok(Some(auth));
        }

        let guard = self.lock();
        let _process_guard = self.process_lock()?;
        // Re-read after locking to detect another process's refresh.
        let Some(auth) = self.current()? else {
            return Ok(None);
        };
        if auth.is_fresh(timeutil::now_unix(), self.skew) {
            return Ok(Some(auth));
        }

        match self.refresh_locked(&guard, &auth, refresh_timeout) {
            Ok(refreshed) => Ok(Some(refreshed)),
            // The provider issued a usable token but the write failed. Keep it
            // for this session; a new sign-in is needed to make it durable.
            Err(TokenError::NotSaved(error)) => {
                self.warn_not_saved(&error);
                Ok(self.current()?)
            }
            Err(error) => Err(error),
        }
    }

    /// Refresh only if the rejected token is still current, avoiding a 401
    /// refresh stampede.
    pub fn force_refresh(&self, failed_token: &str) -> Result<String, TokenError> {
        if self.current()?.is_none() {
            return Err(TokenError::NotLoggedIn);
        }
        let guard = self.lock();
        let _process_guard = self.process_lock()?;
        let Some(auth) = self.current()? else {
            return Err(TokenError::NotLoggedIn);
        };

        if auth.access_token != failed_token {
            // Another caller refreshed already; use its token.
            return Ok(auth.access_token);
        }

        match self.refresh_locked(&guard, &auth, None) {
            Ok(refreshed) => Ok(refreshed.access_token),
            Err(TokenError::NotSaved(error)) => {
                self.warn_not_saved(&error);
                match self.current()? {
                    Some(auth) => Ok(auth.access_token),
                    None => Err(TokenError::NotLoggedIn),
                }
            }
            Err(error) => Err(error),
        }
    }

    /// The caller must hold the refresh lock.
    fn refresh_locked(
        &self,
        _guard: &MutexGuard<'_, ()>,
        current: &StoredAuth,
        timeout: Option<Duration>,
    ) -> Result<StoredAuth, TokenError> {
        let Some(refresh_token) = current.refresh_token.clone() else {
            return Err(TokenError::NoRefreshToken);
        };

        // OpenAI refreshes must present the issued client ID, not the entrypoint.
        let client_id = if current.client_id.is_empty() {
            self.client.client_id().to_string()
        } else {
            current.client_id.clone()
        };
        let tokens = match timeout {
            Some(timeout) if timeout.is_zero() => {
                return Err(TokenError::Auth(AuthError::Timeout("refresh")));
            }
            Some(timeout) => {
                self.client
                    .refresh_as_with_timeout(&refresh_token, &client_id, timeout)?
            }
            None => self.client.refresh_as(&refresh_token, &client_id)?,
        };
        let refreshed = merge_refreshed(current, &tokens);

        match store::save(&self.path, &refreshed) {
            Ok(()) => {
                // The file is the truth again, so the remembered copy is stale.
                self.forget();
                Ok(refreshed)
            }
            Err(error) => {
                // The provider already rotated the refresh token, so the
                // stored one is dead. Keep the new credentials in memory: the
                // session keeps working even though the file does not.
                self.remember(&refreshed);
                Err(TokenError::NotSaved(error))
            }
        }
    }

    /// The refreshed credentials work but are not on disk.
    fn warn_not_saved(&self, error: &StoreError) {
        crate::logging::warn(&format!(
            "the refreshed credentials could not be saved ({error}); sign in again to make them durable"
        ));
    }

    /// Prevent the daemon and CLI from rotating the same refresh token at once.
    fn process_lock(&self) -> Result<File, TokenError> {
        self.process_lock_until(None)
    }

    /// Take the sidecar lock, giving up at the deadline instead of waiting.
    fn process_lock_until(&self, deadline: Option<Instant>) -> Result<File, TokenError> {
        let Some(file_name) = self.path.file_name() else {
            return Err(TokenError::Lock(io::Error::new(
                io::ErrorKind::InvalidInput,
                "credential path has no file name",
            )));
        };
        let mut lock_name = file_name.to_os_string();
        lock_name.push(".refresh.lock");
        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent).map_err(TokenError::Lock)?;
        let lock_path = parent.join(lock_name);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(TokenError::Lock)?;
        crate::paths::restrict_permissions(&lock_path, 0o600).map_err(TokenError::Lock)?;

        match deadline {
            None => {
                file.lock().map_err(TokenError::Lock)?;
            }
            Some(deadline) => {
                // The lock is taken without waiting, so a refresh that is
                // already running elsewhere is reported rather than waited on.
                loop {
                    match file.try_lock() {
                        Ok(()) => break,
                        Err(TryLockError::WouldBlock) => {}
                        Err(TryLockError::Error(error)) => return Err(TokenError::Lock(error)),
                    }
                    if Instant::now() >= deadline {
                        return Err(TokenError::Lock(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "the credential refresh lock is held by another process",
                        )));
                    }
                    thread::sleep(LOCK_POLL_INTERVAL);
                }
            }
        }
        Ok(file)
    }

    /// Ignore lock poisoning so an unrelated panic cannot stop token refresh.
    fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// Take the in-process refresh lock, giving up at the deadline.
    fn lock_until(&self, deadline: Option<Instant>) -> Result<MutexGuard<'_, ()>, TokenError> {
        let Some(deadline) = deadline else {
            return Ok(self.lock());
        };
        loop {
            match self.lock.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                    return Ok(poisoned.into_inner());
                }
                Err(std::sync::TryLockError::WouldBlock) => {}
            }
            if Instant::now() >= deadline {
                return Err(TokenError::Lock(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the credential refresh lock is held by another thread",
                )));
            }
            thread::sleep(LOCK_POLL_INTERVAL);
        }
    }
}

/// Fold a refresh response into the stored credentials.
///
/// The subtle part is refresh-token rotation: when the response omits a new
/// refresh token we keep the old one. Losing it would break the *next*
/// refresh.
pub fn merge_refreshed(current: &StoredAuth, tokens: &TokenSet) -> StoredAuth {
    StoredAuth {
        access_token: tokens.access_token.clone(),
        refresh_token: tokens
            .refresh_token
            .clone()
            .or_else(|| current.refresh_token.clone()),
        id_token: tokens.id_token.clone().or_else(|| current.id_token.clone()),
        token_type: if tokens.token_type.is_empty() {
            current.token_type.clone()
        } else {
            tokens.token_type.clone()
        },
        scope: tokens.scope.clone().or_else(|| current.scope.clone()),
        client_id: if current.client_id.is_empty() {
            self::client_id_default()
        } else {
            current.client_id.clone()
        },
        issuer: if current.issuer.is_empty() {
            self::issuer_default()
        } else {
            current.issuer.clone()
        },
        expires_at: tokens.expires_at,
        obtained_at: timeutil::now_unix(),
        user_id: current.user_id.clone(),
        email: current.email.clone(),
        ext_agent_host_id: current.ext_agent_host_id.clone(),
        plan_enabled: current.plan_enabled,
    }
}

fn client_id_default() -> String {
    super::DEFAULT_CLIENT_ID.to_string()
}

fn issuer_default() -> String {
    super::DEFAULT_ISSUER.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored() -> StoredAuth {
        StoredAuth {
            access_token: "old-access".to_string(),
            refresh_token: Some("old-refresh".to_string()),
            id_token: None,
            token_type: "Bearer".to_string(),
            scope: None,
            client_id: "client".to_string(),
            issuer: "https://auth.x.ai".to_string(),
            expires_at: Some(1000),
            obtained_at: 0,
            user_id: Some("user".to_string()),
            email: Some("a@b.c".to_string()),
            ext_agent_host_id: None,
            plan_enabled: false,
        }
    }

    fn tokens(access: &str, refresh: Option<&str>) -> TokenSet {
        TokenSet {
            access_token: access.to_string(),
            refresh_token: refresh.map(str::to_string),
            id_token: None,
            token_type: "Bearer".to_string(),
            scope: None,
            expires_at: Some(9999),
        }
    }

    #[test]
    fn a_new_refresh_token_is_stored() {
        let merged = merge_refreshed(&stored(), &tokens("new-access", Some("new-refresh")));
        assert_eq!(merged.access_token, "new-access");
        assert_eq!(merged.refresh_token.as_deref(), Some("new-refresh"));
    }

    #[test]
    fn a_missing_refresh_token_keeps_the_old_one() {
        let merged = merge_refreshed(&stored(), &tokens("new-access", None));
        assert_eq!(merged.refresh_token.as_deref(), Some("old-refresh"));
        assert_eq!(merged.access_token, "new-access");
    }

    #[test]
    fn account_details_survive_a_refresh() {
        let merged = merge_refreshed(&stored(), &tokens("new-access", None));
        assert_eq!(merged.email.as_deref(), Some("a@b.c"));
        assert_eq!(merged.user_id.as_deref(), Some("user"));
    }

    fn local_token_manager(path: &std::path::Path) -> TokenManager {
        let config = crate::config::Config::default();
        let mut spec = crate::provider::spec_for(crate::provider::ProviderId::OpenAi, &config);
        // Keep test refresh traffic on loopback; never send credentials to a
        // real provider.
        spec.issuer = "http://127.0.0.1:9".to_string();
        let client = OAuthClient::for_provider(&spec, &spec.entry_client_id);
        TokenManager::new(path.to_path_buf(), client)
    }
    /// A loopback OAuth stub that answers `count` refresh requests.
    fn oauth_stub(count: usize) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("local OAuth stub binds");
        let address = listener.local_addr().expect("local OAuth stub address");
        let server = std::thread::spawn(move || {
            for index in 0..count {
                let (mut stream, _) = listener.accept().expect("refresh request connects");
                let mut request = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    let read = stream.read(&mut chunk).expect("refresh request reads");
                    assert_ne!(read, 0, "client closed before sending request headers");
                    request.extend_from_slice(&chunk[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }

                let body = format!(
                    r#"{{"access_token":"fresh-access-{index}","refresh_token":"rotated-refresh-{index}","id_token":"fresh-id","token_type":"Bearer","expires_in":3600}}"#
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream
                    .write_all(response.as_bytes())
                    .expect("response headers write");
                stream
                    .write_all(body.as_bytes())
                    .expect("response body write");
            }
        });

        (format!("http://{address}"), server)
    }

    #[test]
    fn periodic_refresh_is_a_noop_without_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let manager = local_token_manager(&directory.path().join("auth.json"));

        assert!(manager.refresh_if_needed().is_ok());
    }

    #[test]
    fn manual_refresh_without_credentials_reports_not_logged_in() {
        let directory = tempfile::tempdir().unwrap();
        let manager = local_token_manager(&directory.path().join("auth.json"));

        assert!(matches!(
            manager.refresh_now(),
            Err(TokenError::NotLoggedIn)
        ));
    }

    #[test]
    fn periodic_refresh_leaves_fresh_credentials_alone() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("auth.json");
        let now = timeutil::now_unix();
        let mut auth = stored();
        auth.expires_at = Some(now + 3600);
        auth.obtained_at = now;
        store::save(&path, &auth).unwrap();
        let manager = local_token_manager(&path);

        assert!(manager.refresh_if_needed().is_ok());
        assert_eq!(
            manager.current().unwrap().unwrap().access_token,
            "old-access"
        );
    }

    #[test]
    fn manual_refresh_updates_credentials_even_when_the_access_token_is_fresh() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("local OAuth stub binds");
        let address = listener.local_addr().expect("local OAuth stub address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("refresh request connects");
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let read = stream.read(&mut chunk).expect("refresh request reads");
                assert_ne!(read, 0, "client closed before sending request headers");
                request.extend_from_slice(&chunk[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }

            let response_body = br#"{"access_token":"fresh-access","refresh_token":"rotated-refresh","id_token":"fresh-id","token_type":"Bearer","expires_in":3600}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                response_body.len()
            );
            stream
                .write_all(response.as_bytes())
                .expect("response headers write");
            stream
                .write_all(response_body)
                .expect("response body write");
        });

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("auth.json");
        let now = timeutil::now_unix();
        let mut auth = stored();
        auth.expires_at = Some(now + 3600);
        auth.obtained_at = now;
        store::save(&path, &auth).unwrap();

        let config = crate::config::Config::default();
        let mut spec = crate::provider::spec_for(crate::provider::ProviderId::OpenAi, &config);
        spec.issuer = format!("http://{address}");
        let client = OAuthClient::for_provider(&spec, &spec.entry_client_id);
        let manager = TokenManager::new(path, client);

        manager.refresh_now().expect("manual refresh succeeds");
        server.join().expect("OAuth stub finishes");

        let refreshed = manager.current().unwrap().unwrap();
        assert_eq!(refreshed.access_token, "fresh-access");
        assert_eq!(refreshed.refresh_token.as_deref(), Some("rotated-refresh"));
        assert_eq!(refreshed.id_token.as_deref(), Some("fresh-id"));
    }

    #[test]
    fn periodic_refresh_attempts_due_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("auth.json");
        let now = timeutil::now_unix();
        let mut auth = stored();
        auth.expires_at = Some(now + REFRESH_SKEW_SECS - 1);
        auth.obtained_at = now;
        store::save(&path, &auth).unwrap();
        let manager = local_token_manager(&path);

        assert!(matches!(
            manager.refresh_if_needed(),
            Err(TokenError::Auth(_))
        ));
    }
    #[cfg(unix)]
    #[test]
    fn a_failed_write_keeps_the_rotated_credentials_in_memory() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("auth.json");
        let now = timeutil::now_unix();
        let mut auth = stored();
        auth.expires_at = Some(now + 3600);
        auth.obtained_at = now;
        store::save(&path, &auth).unwrap();

        let (issuer, server) = oauth_stub(1);
        let config = crate::config::Config::default();
        let mut spec = crate::provider::spec_for(crate::provider::ProviderId::OpenAi, &config);
        spec.issuer = issuer;
        let client = OAuthClient::for_provider(&spec, &spec.entry_client_id);
        let manager = TokenManager::new(path.clone(), client);

        // The write cannot finish, so it fails.
        let temporary = directory
            .path()
            .join(format!(".auth.json.tmp.{}", std::process::id()));
        std::os::unix::fs::symlink("/dev/full", &temporary).expect("the write fails");

        assert!(matches!(
            manager.refresh_now(),
            Err(TokenError::NotSaved(_))
        ));
        server.join().expect("OAuth stub finishes");

        assert!(
            std::fs::symlink_metadata(&temporary).is_err(),
            "the temporary file was left behind"
        );
        // The provider rotated the refresh token, so the stored one is dead.
        // The session keeps working with the credentials it holds.
        let current = manager.current().unwrap().unwrap();
        assert_eq!(current.access_token, "fresh-access-0");
        assert_eq!(current.refresh_token.as_deref(), Some("rotated-refresh-0"));
        assert_eq!(manager.access_token().unwrap(), "fresh-access-0");
    }

    #[cfg(unix)]
    #[test]
    fn a_successful_write_replaces_the_remembered_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("auth.json");
        let now = timeutil::now_unix();
        let mut auth = stored();
        auth.expires_at = Some(now + 3600);
        auth.obtained_at = now;
        store::save(&path, &auth).unwrap();

        let (issuer, server) = oauth_stub(2);
        let config = crate::config::Config::default();
        let mut spec = crate::provider::spec_for(crate::provider::ProviderId::OpenAi, &config);
        spec.issuer = issuer;
        let client = OAuthClient::for_provider(&spec, &spec.entry_client_id);
        let manager = TokenManager::new(path.clone(), client);

        let temporary = directory
            .path()
            .join(format!(".auth.json.tmp.{}", std::process::id()));
        std::os::unix::fs::symlink("/dev/full", &temporary).expect("the write fails");
        assert!(matches!(
            manager.refresh_now(),
            Err(TokenError::NotSaved(_))
        ));

        // The failed write left nothing behind, so the next refresh can be
        // written again.
        assert!(
            std::fs::symlink_metadata(&temporary).is_err(),
            "the temporary file was left behind"
        );
        assert!(manager.refresh_now().is_ok());
        server.join().expect("OAuth stub finishes");

        let current = manager.current().unwrap().unwrap();
        assert_eq!(current.access_token, "fresh-access-1");
        let stored = store::load(&path).unwrap().unwrap();
        assert_eq!(stored.access_token, "fresh-access-1");
    }
}
