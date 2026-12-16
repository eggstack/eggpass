# eggpass-provider

Provider protocol pieces shared by [Eggpass](https://github.com/eggstack/eggpass) and
embedders: provider identities and request policies, catalogue normalization, content-part
mapping, and Chat Completions/Responses translation.

The crate is protocol-only. It creates no HTTP client, opens no listener, stores no
credential, and renders no UI; OAuth primitives live in `eggpass-auth`.
