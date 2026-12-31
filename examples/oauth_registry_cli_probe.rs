use eggpass_auth::{ClientOptions, EggfetchClient, Error, OAuthClient, OAuthProviderConfig};
use std::time::Duration;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let base = &args[1];
    assert_eq!(args[2], "default");
    let provider = OAuthProviderConfig::custom("fixture", base, "fixture-client")
        .authorization_endpoint(format!("{base}/authorize"))
        .token_endpoint(format!("{base}/token"))
        .revocation_endpoint(format!("{base}/revoke"))
        .build()
        .unwrap();
    let mut options = ClientOptions::default();
    options.timeout.connect = Some(Duration::from_secs(2));
    options.timeout.total = Some(Duration::from_secs(3));
    let oauth = OAuthClient::new(EggfetchClient::new(), provider)
        .with_options(options)
        .unwrap();
    let result = oauth.revoke("synthetic-fixture-token", None).await;
    match args[3].as_str() {
        "success" => assert!(result.is_ok(), "{result:?}"),
        "reject" => assert!(matches!(&result, Err(Error::Transport)), "{result:?}"),
        _ => panic!("invalid fixture expectation"),
    }
}
