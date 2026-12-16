//! Provider-neutral protocol pieces that Eggpass and its embedders share.
//!
//! The crate owns provider identities, request policies, catalogue normalization,
//! content-part mapping, and Chat Completions/Responses translation. OAuth,
//! transport, storage, and UI stay with the application.

pub mod parts;
pub mod policy;
pub mod provider;
pub mod translate;

pub use parts::{Role, content_text, parse_chat_content, to_responses_parts};
pub use policy::apply_policy;
pub use provider::{
    CatalogueKind, MediaPath, NativePaths, ProviderId, RequestPolicy, catalogue_ids,
    content_type_matches, merge_catalogues, normalize_catalogue,
};
pub use translate::{
    ResponsesToChat, ResponsesToChatStream, TranslateError, chat_request_to_responses,
    response_text, responses_to_chat_completion,
};
