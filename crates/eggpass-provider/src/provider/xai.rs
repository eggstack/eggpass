//! x.ai uses the OpenAI wire format over OAuth 2.1 with PKCE. Requests pass
//! through unchanged using the public Grok CLI client ID.

/// The public Grok CLI client id.
///
/// This is a public credential — it ships inside the official Grok Build
/// binary. It is overridable through the configuration so that a future
/// change does not require a release.
pub const CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";

pub const ISSUER: &str = "https://auth.x.ai";

pub const GROK_BUILD_CLIENT_VERSION: &str = "1.0.77";

pub const GROK_BUILD_MINIMUM_VERSION: &str = "1.0.13";

/// Scopes for refresh, API access, and parity with the official CLI.
pub const SCOPES: &[&str] = &[
    "openid",
    "profile",
    "email",
    "offline_access",
    "grok-cli:access",
    "api:access",
    "conversations:read",
    "conversations:write",
    "workspaces:read",
    "workspaces:write",
];

/// The shorter scope set used when xAI refuses the full set.
pub const FALLBACK_SCOPES: &[&str] = &[
    "openid",
    "profile",
    "email",
    "offline_access",
    "grok-cli:access",
    "api:access",
];
