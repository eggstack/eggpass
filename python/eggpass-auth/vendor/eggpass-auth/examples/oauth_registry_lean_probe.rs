use eggfetch_core::{Client, TlsConfig};
use eggpass_auth::{ClientOptions, Error, OAuthClient, OAuthProviderConfig};
use std::time::Duration;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let base = &args[1];
    let caller = if args[2] == "default" {
        Client::new()
    } else {
        Client::builder()
            .tls_config(TlsConfig::builder().ca_certificate_path(&args[2]).unwrap().build())
            .build()
    };
    let provider = OAuthProviderConfig::custom("fixture", base, "fixture-client")
        .authorization_endpoint(format!("{base}/authorize"))
        .token_endpoint(format!("{base}/token"))
        .revocation_endpoint(format!("{base}/revoke"))
        .build()
        .unwrap();
    let mut options = ClientOptions::default();
    options.timeout.connect = Some(Duration::from_secs(2));
    options.timeout.total = Some(Duration::from_secs(3));
    let oauth = OAuthClient::new(caller, provider)
        .with_options(options)
        .unwrap();
    let result = oauth.revoke("synthetic-fixture-token", None).await;
    match args[3].as_str() {
        "success" => assert!(result.is_ok(), "{result:?}"),
        "reject" => assert!(matches!(&result, Err(Error::Transport)), "{result:?}"),
        _ => panic!("invalid fixture expectation"),
    }
}
