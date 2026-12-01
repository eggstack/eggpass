//! Async OAuth authentication building blocks for Eggfetch applications.
//!
//! The crate accepts a caller-owned [`EggfetchClient`] and never creates a
//! runtime, launches a browser, opens a listener, or touches credential files;
//! the application owns runtime, UI, callbacks, and storage. Owned API values
//! are `Send + Sync`.
//!
//! [`OAuthClient::begin_authorization`] returns a URL; pass the full callback
//! URL to [`OAuthClient::complete_authorization`], which checks origin, path,
//! state, and the ID-token nonce before releasing credentials. [`TokenManager`]
//! coalesces refreshes within one process only. Requests use finite timeouts
//! and bounded bodies, disable redirects and retries, and expose status and
//! sanitized OAuth codes without bodies or tokens.

mod authorization;
mod client;
mod error;
mod manager;
mod pkce;
mod provider;
mod token;

pub use client::{ClientOptions, OAuthClient, PendingAuthorization};
pub use eggfetch_core::Client as EggfetchClient;
pub use error::{Error, Result, StorageError};
pub use manager::{CredentialStore, TokenManager};
pub use pkce::{challenge_for, random_verifier};
pub use provider::{
    ClientIdPolicy, OAuthProviderConfig, OAuthProviderConfigBuilder, OPENAI_ENTRY_CLIENT_ID,
    OPENAI_ISSUER, OPENAI_RESOURCE, XAI_CLIENT_ID, XAI_ISSUER,
};
pub use token::{Credentials, DeviceCode, DevicePoll, TokenSet, UserInfo};
pub use tokio_util::sync::CancellationToken;
