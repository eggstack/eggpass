//! Store credentials with mode 0700 directories, mode 0600 files, and atomic
//! writes. When our file is missing, import the official Grok CLI file.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paths::restrict_permissions;
use crate::timeutil;

#[derive(Debug)]
pub enum StoreError {
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    Invalid {
        path: PathBuf,
        message: String,
    },
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Io { path, source } => write!(f, "{}: {source}", path.display()),
            StoreError::Invalid { path, message } => {
                write!(f, "{}: {message}", path.display())
            }
        }
    }
}

impl std::error::Error for StoreError {}

#[derive(Clone, Serialize, Deserialize)]
pub struct StoredAuth {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub id_token: Option<String>,
    #[serde(default = "default_token_type")]
    pub token_type: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub issuer: String,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub obtained_at: i64,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    /// SIWC reuses this ID across logins to keep the same registration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ext_agent_host_id: Option<String>,
    #[serde(default)]
    pub plan_enabled: bool,
}

impl std::fmt::Debug for StoredAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredAuth")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("id_token", &self.id_token.as_ref().map(|_| "<redacted>"))
            .field("token_type", &self.token_type)
            .field("scope", &self.scope)
            .field("client_id", &"<redacted>")
            .field("issuer", &self.issuer)
            .field("expires_at", &self.expires_at)
            .field("obtained_at", &self.obtained_at)
            .field("user_id", &self.user_id)
            .field("email", &self.email)
            .field(
                "ext_agent_host_id",
                &self.ext_agent_host_id.as_ref().map(|_| "<redacted>"),
            )
            .field("plan_enabled", &self.plan_enabled)
            .finish()
    }
}

fn default_token_type() -> String {
    "Bearer".to_string()
}

impl StoredAuth {
    /// Use the Grok CLI's conservative 30-day lifetime when expiry is absent.
    pub fn effective_expires_at(&self) -> i64 {
        self.expires_at.unwrap_or(self.obtained_at + 30 * 86_400)
    }

    pub fn is_fresh(&self, now: i64, skew: i64) -> bool {
        now + skew < self.effective_expires_at()
    }

    pub fn scopes(&self) -> Vec<String> {
        self.scope
            .as_deref()
            .map(|scope| scope.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default()
    }

    pub fn has_scope(&self, wanted: &str) -> bool {
        self.scopes().iter().any(|scope| scope == wanted)
    }

    pub fn account_label(&self) -> String {
        self.email
            .clone()
            .or_else(|| self.user_id.clone())
            .unwrap_or_else(|| "unknown account".to_string())
    }
}

pub fn load(path: &Path) -> Result<Option<StoredAuth>, StoreError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(StoreError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    let auth: StoredAuth = serde_json::from_str(&text).map_err(|err| StoreError::Invalid {
        path: path.to_path_buf(),
        message: format!("could not parse the credential file: {err}"),
    })?;

    if auth.access_token.is_empty() {
        return Err(StoreError::Invalid {
            path: path.to_path_buf(),
            message: "the credential file holds no access token".to_string(),
        });
    }

    Ok(Some(auth))
}

/// Write credentials atomically with restrictive permissions.
pub fn save(path: &Path, auth: &StoredAuth) -> Result<(), StoreError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        std::fs::create_dir_all(parent).map_err(|source| StoreError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    restrict_permissions(parent, 0o700).map_err(|source| StoreError::Io {
        path: parent.to_path_buf(),
        source,
    })?;

    let text = serde_json::to_string_pretty(auth).map_err(|err| StoreError::Invalid {
        path: path.to_path_buf(),
        message: err.to_string(),
    })?;

    let temporary = parent.join(format!(
        ".{}.tmp.{}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));

    if let Err(error) = write_private_file(&temporary, text.as_bytes()) {
        // A failed write leaves the temporary file behind. Remove it so the
        // credentials directory holds only real credential files.
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    match std::fs::rename(&temporary, path) {
        Ok(()) => {}
        Err(source) => {
            let _ = std::fs::remove_file(&temporary);
            return Err(StoreError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    }

    Ok(())
}

pub fn remove(path: &Path) -> Result<bool, StoreError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(StoreError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// The official Grok CLI file is keyed by its sign-in origin.
pub fn import_grok_cli(path: &Path) -> Result<Option<StoredAuth>, StoreError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(StoreError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    let value: Value = serde_json::from_str(&text).map_err(|err| StoreError::Invalid {
        path: path.to_path_buf(),
        message: format!("could not parse the credential file: {err}"),
    })?;

    let entry = pick_grok_cli_entry(&value).ok_or_else(|| StoreError::Invalid {
        path: path.to_path_buf(),
        message: "no usable credentials found".to_string(),
    })?;

    let access_token = entry
        .get("key")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| StoreError::Invalid {
            path: path.to_path_buf(),
            message: "no access token found".to_string(),
        })?
        .to_string();

    let expires_at = match entry.get("expires_at") {
        Some(Value::String(text)) => timeutil::parse_rfc3339_to_unix(text),
        Some(Value::Number(number)) => number.as_i64(),
        _ => None,
    };

    let obtained_at = match entry.get("create_time") {
        Some(Value::String(text)) => {
            timeutil::parse_rfc3339_to_unix(text).unwrap_or_else(timeutil::now_unix)
        }
        _ => timeutil::now_unix(),
    };

    Ok(Some(StoredAuth {
        access_token,
        refresh_token: entry
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .map(str::to_string),
        id_token: None,
        token_type: default_token_type(),
        scope: None,
        client_id: entry
            .get("oidc_client_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        issuer: entry
            .get("oidc_issuer")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        expires_at,
        obtained_at,
        user_id: entry
            .get("user_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string),
        email: entry
            .get("email")
            .and_then(Value::as_str)
            .filter(|email| !email.is_empty())
            .map(str::to_string),
        ext_agent_host_id: None,
        plan_enabled: false,
    }))
}

/// Prefer entries with refresh tokens, or the import expires with the access
/// token.
fn pick_grok_cli_entry(value: &Value) -> Option<&Value> {
    let Value::Object(map) = value else {
        return None;
    };

    let mut fallback = None;
    for entry in map.values() {
        if !entry.is_object() {
            continue;
        }
        let has_key = entry
            .get("key")
            .and_then(Value::as_str)
            .is_some_and(|token| !token.is_empty());
        if !has_key {
            continue;
        }
        let has_refresh = entry
            .get("refresh_token")
            .and_then(Value::as_str)
            .is_some_and(|token| !token.is_empty());
        if has_refresh {
            return Some(entry);
        }
        if fallback.is_none() {
            fallback = Some(entry);
        }
    }
    fallback
}

pub fn load_or_import(
    path: &Path,
    grok_cli_path: Option<&Path>,
) -> Result<Option<StoredAuth>, StoreError> {
    if let Some(auth) = load(path)? {
        return Ok(Some(auth));
    }
    let Some(grok_cli_path) = grok_cli_path else {
        return Ok(None);
    };
    import_grok_cli(grok_cli_path)
}

/// Write bytes so only the owner can read the file.
fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    use std::io::Write;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut file = options.open(path).map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    file.write_all(bytes).map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    file.sync_all().map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    restrict_permissions(path, 0o600).map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> StoredAuth {
        StoredAuth {
            access_token: "access".to_string(),
            refresh_token: Some("refresh".to_string()),
            id_token: None,
            token_type: "Bearer".to_string(),
            scope: None,
            client_id: "client".to_string(),
            issuer: "https://auth.x.ai".to_string(),
            expires_at: Some(1_000),
            obtained_at: 0,
            user_id: Some("user".to_string()),
            email: Some("a@b.c".to_string()),
            ext_agent_host_id: None,
            plan_enabled: false,
        }
    }

    #[test]
    fn debug_redacts_all_secret_bearing_fields() {
        let mut auth = sample();
        auth.access_token = "access-secret-value".to_string();
        auth.refresh_token = Some("refresh-secret-value".to_string());
        auth.id_token = Some("id-secret-value".to_string());
        auth.client_id = "issued-client-id-value".to_string();
        let debug = format!("{auth:?}");
        for secret in [
            "access-secret-value",
            "refresh-secret-value",
            "id-secret-value",
            "issued-client-id-value",
        ] {
            assert!(!debug.contains(secret), "unexpected secret in {debug}");
        }
    }

    #[test]
    fn round_trips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        save(&path, &sample()).unwrap();
        let loaded = load(&path).unwrap().unwrap();
        assert_eq!(loaded.access_token, "access");
        assert_eq!(loaded.refresh_token.as_deref(), Some("refresh"));
        assert_eq!(loaded.email.as_deref(), Some("a@b.c"));
    }

    #[test]
    fn the_file_is_not_world_readable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        save(&path, &sample()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "mode was {:o}", mode & 0o777);
        }
    }

    #[test]
    fn a_missing_file_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(&dir.path().join("absent.json")).unwrap().is_none());
    }

    #[test]
    fn removing_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        assert!(!remove(&path).unwrap());
        save(&path, &sample()).unwrap();
        assert!(remove(&path).unwrap());
        assert!(!remove(&path).unwrap());
    }

    #[test]
    fn the_official_grok_cli_file_is_imported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            r#"{
              "https://accounts.x.ai/sign-in": {
                "key": "official-access",
                "auth_mode": "oidc",
                "create_time": "2026-11-13T05:12:18Z",
                "user_id": "user-1",
                "email": "me@example.com",
                "refresh_token": "official-refresh",
                "expires_at": "2026-12-13T05:12:18Z",
                "oidc_issuer": "https://auth.x.ai",
                "oidc_client_id": "b1a00492-073a-47ea-816f-4c329264a828"
              }
            }"#,
        )
        .unwrap();

        let imported = import_grok_cli(&path).unwrap().unwrap();
        assert_eq!(imported.access_token, "official-access");
        assert_eq!(imported.refresh_token.as_deref(), Some("official-refresh"));
        assert_eq!(imported.email.as_deref(), Some("me@example.com"));
        assert_eq!(imported.user_id.as_deref(), Some("user-1"));
        assert_eq!(imported.expires_at, Some(1_797_138_738));
        assert_eq!(imported.obtained_at, 1_794_546_738);
    }

    #[test]
    fn our_own_file_wins_over_the_official_one() {
        let dir = tempfile::tempdir().unwrap();
        let ours = dir.path().join("ours.json");
        let theirs = dir.path().join("theirs.json");
        save(&ours, &sample()).unwrap();
        std::fs::write(
            &theirs,
            r#"{"https://accounts.x.ai/sign-in":{"key":"other"}}"#,
        )
        .unwrap();

        let loaded = load_or_import(&ours, Some(&theirs)).unwrap().unwrap();
        assert_eq!(loaded.access_token, "access");
    }

    #[test]
    fn freshness_uses_the_server_expiry() {
        let auth = sample();
        assert!(auth.is_fresh(0, 300));
        assert!(!auth.is_fresh(900, 300));
    }
    #[cfg(unix)]
    #[test]
    fn a_failed_write_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        // The write cannot finish, so it fails.
        let temporary = dir
            .path()
            .join(format!(".auth.json.tmp.{}", std::process::id()));
        std::os::unix::fs::symlink("/dev/full", &temporary).expect("the write fails");

        assert!(save(&path, &sample()).is_err());
        assert!(
            std::fs::symlink_metadata(&temporary).is_err(),
            "the temporary file was left behind"
        );
        assert!(!path.exists(), "the credential file was written");
    }
}
