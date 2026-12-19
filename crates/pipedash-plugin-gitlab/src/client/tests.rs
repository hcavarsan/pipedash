use std::collections::HashMap;
use std::sync::Arc;

use pipedash_plugin_api::Plugin;
use tokio::io::{
    AsyncBufReadExt,
    AsyncWriteExt,
    BufReader,
};

use crate::GitLabPlugin;

async fn check_refresh(status: u16, body: &'static str, expected: Option<&str>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut checks = 0;
        for _ in 0..3 {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut request).await.unwrap(), 0);
            }
            assert!(request.to_lowercase().contains("private-token: original"));
            let (code, data) = if request.starts_with("GET /api/v4/personal_access_tokens/self ") {
                checks += 1;
                (status, body)
            } else {
                assert!(request.starts_with("GET /api/v4/projects?"));
                (200, "[]")
            };
            let response = format!(
                "HTTP/1.1 {code} Stub\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
                data.len()
            );
            reader
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        }
        checks
    });
    let mut plugin = GitLabPlugin::new();
    let http = Arc::new(reqwest::Client::new());
    let config = |token: &str| {
        HashMap::from([
            ("base_url".to_string(), base.clone()),
            ("token".to_string(), token.to_string()),
        ])
    };
    plugin
        .initialize(1, config("original"), Some(http.clone()))
        .unwrap();
    let expected: Option<chrono::DateTime<chrono::Utc>> = expected.map(|s| s.parse().unwrap());
    for _ in 0..2 {
        assert!(plugin.fetch_pipelines().await.unwrap().is_empty());
        assert_eq!(plugin.token_expires_at(), expected);
    }
    let checks = tokio::time::timeout(std::time::Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(checks, 1);
    plugin
        .initialize(1, config("replacement"), Some(http))
        .unwrap();
    assert_eq!(plugin.token_expires_at(), None);
}

#[tokio::test]
async fn token_probe_is_optional_and_cached_even_on_failure() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    check_refresh(
        200,
        r#"{"expires_at":"2030-04-03"}"#,
        Some("2030-04-03T00:00:00Z"),
    )
    .await;
    check_refresh(200, r#"{"expires_at":null}"#, None).await;
    check_refresh(200, r#"{"expires_at":"invalid"}"#, None).await;
    check_refresh(200, "broken", None).await;
    for status in [403, 404, 429] {
        check_refresh(status, "{}", None).await;
    }
}
