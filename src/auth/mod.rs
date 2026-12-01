//! OAuth 2.1 support shared across providers.
//! Both use Authorization Code + PKCE without a client secret; x.ai uses a
//! public ID and OpenAI issues its ID during registration.

pub mod bridge;
pub mod client;
pub mod flow;
pub mod refresh;
pub mod store;

pub use client::OAuthClient;
pub use refresh::TokenManager;

/// Public Grok CLI client ID, overridable for upstream compatibility.
pub const DEFAULT_CLIENT_ID: &str = crate::provider::xai::CLIENT_ID;

pub const DEFAULT_ISSUER: &str = crate::provider::xai::ISSUER;

/// xAI tracks `referrer`; try `eggpass` first and fall back to `grok-build`
/// if login is refused.
pub const DEFAULT_REFERRER: &str = "eggpass";

pub const FALLBACK_REFERRER: &str = "grok-build";

/// xAI uses these scopes if it refuses the full set.
pub const FALLBACK_SCOPES: &[&str] = crate::provider::xai::FALLBACK_SCOPES;

pub const CALLBACK_TIMEOUT_SECS: u64 = 600;
