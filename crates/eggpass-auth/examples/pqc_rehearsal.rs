//! Disposable synthetic OAuth revocation client used only in staging CI.
use eggfetch_core::{Client, HttpVersionPolicy, TlsConfig};
use eggpass_auth::{OAuthClient, OAuthProviderConfig};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let base = &args[1];
    let mut tls = TlsConfig::builder();
    if args[2] != "-" {
        tls = tls.ca_certificate_path(&args[2]).expect("fixture CA");
    }
    let caller = Client::builder()
        .http_version_policy(HttpVersionPolicy::Http1Only)
        .tls_config(tls.build())
        .build();
    let provider = OAuthProviderConfig::custom("fixture", base, "fixture-client")
        .authorization_endpoint(format!("{base}/authorize"))
        .token_endpoint(format!("{base}/token"))
        .revocation_endpoint(format!("{base}/revoke"))
        .build()
        .expect("fixture provider");
    let oauth = OAuthClient::new(caller, provider);
    let result = oauth.revoke("synthetic-fixture-token", None).await;
    assert_eq!(result.is_ok(), args[3] == "success");
}
