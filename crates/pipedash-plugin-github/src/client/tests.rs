use std::collections::HashMap;
use std::sync::{
    Arc,
    Mutex,
};
use std::time::Duration;

use pipedash_plugin_api::{
    AvailablePipeline,
    PaginatedResponse,
    PaginationParams,
};
use tokio::io::{
    AsyncReadExt,
    AsyncWriteExt,
};

use super::*;

fn history_run(number: usize) -> serde_json::Value {
    let url = "http://stub.invalid/acme/app";
    serde_json::json!({
        "id": number, "workflow_id": 42, "node_id": "n", "name": "CI",
        "head_branch": "main", "head_sha": "abc", "run_number": number, "event": "push",
        "status": "completed", "conclusion": "success",
        "created_at": "2026-10-20T10:00:00Z", "updated_at": "2026-10-20T10:01:00Z",
        "url": url, "html_url": url, "jobs_url": url, "logs_url": url,
        "check_suite_url": url, "artifacts_url": url, "cancel_url": url,
        "rerun_url": url, "workflow_url": url,
        "head_commit": {
            "id": "abc", "tree_id": "def", "message": "ship it",
            "timestamp": "2026-10-20T09:59:00Z",
            "author": {"name": "Ada", "email": "ada@example.com"},
            "committer": {"name": "Ada", "email": "ada@example.com"}
        },
        "repository": {"id": 1, "name": "app", "url": url}
    })
}

async fn stub_client<F>(respond: F) -> (GitHubClient, tokio::task::JoinHandle<()>)
where
    F: Fn(&reqwest::Url) -> (String, String) + Send + 'static,
{
    let _ = rustls::crypto::ring::default_provider().install_default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = stream.read(&mut buffer).await.unwrap();
                assert_ne!(count, 0);
                request.extend_from_slice(&buffer[..count]);
            }
            let request = String::from_utf8(request).unwrap();
            let target = request.split_whitespace().nth(1).unwrap();
            let url = reqwest::Url::parse(&format!("http://stub.invalid{target}")).unwrap();
            let (headers, body) = respond(&url);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let http_client = reqwest::Client::new();
    let octocrab = Octocrab::builder()
        .add_retry_config(octocrab::service::middleware::retry::RetryConfig::None)
        .personal_token("ghp_stub")
        .base_uri(&base_url)
        .unwrap()
        .build_with_reqwest(http_client.clone())
        .unwrap();
    let client = GitHubClient::new(octocrab, http_client, "ghp_stub".into(), &base_url).unwrap();
    (client, server)
}

fn query_page(url: &reqwest::Url) -> (usize, usize) {
    let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
    (
        query["page"].parse().unwrap(),
        query["per_page"].parse().unwrap(),
    )
}

async fn history_fixture() -> (
    GitHubClient,
    Arc<Mutex<Vec<usize>>>,
    tokio::task::JoinHandle<()>,
) {
    let pages = Arc::new(Mutex::new(Vec::new()));
    let recorded = pages.clone();
    let (client, server) = stub_client(move |url| {
        assert_eq!(url.path(), "/repos/acme/app/actions/workflows/42/runs");
        let (page, per_page) = query_page(url);
        assert_eq!(per_page, 100);
        recorded.lock().unwrap().push(page);
        let runs: Vec<_> = (1..=1025)
            .rev()
            .skip((page - 1) * 100)
            .take(100)
            .map(history_run)
            .collect();
        let body = serde_json::json!({"total_count": 1025, "workflow_runs": runs});
        (String::new(), body.to_string())
    })
    .await;
    (client, pages, server)
}

const CATALOG_REPOS: usize = 250;

fn catalog_owner(number: usize) -> &'static str {
    if number % 2 == 1 {
        "acme"
    } else {
        "ada"
    }
}

fn catalog_response(url: &reqwest::Url) -> (String, String) {
    if url.path() == "/user" {
        let link = "http://stub.invalid/ada";
        let links = [
            "avatar_url",
            "url",
            "html_url",
            "followers_url",
            "following_url",
            "gists_url",
            "starred_url",
            "subscriptions_url",
            "organizations_url",
            "repos_url",
            "events_url",
            "received_events_url",
        ];
        let mut user = serde_json::json!({
            "login": "ada", "id": 7, "node_id": "u", "gravatar_id": "",
            "type": "User", "site_admin": false
        });
        for key in links {
            user[key] = link.into();
        }
        return (String::new(), user.to_string());
    }
    assert!(matches!(url.path(), "/user/repos" | "/orgs/acme/repos"));
    let (page, per_page) = query_page(url);
    let repos: Vec<_> = (1..=CATALOG_REPOS)
        .skip((page - 1) * per_page)
        .take(per_page)
        .map(|number| {
            let full_name = format!("{}/repo-{number}", catalog_owner(number));
            serde_json::json!({
                "id": number, "name": format!("repo-{number}"), "full_name": full_name,
                "url": format!("http://stub.invalid/{full_name}")
            })
        })
        .collect();
    let headers = if page * per_page < CATALOG_REPOS {
        format!(
            "Link: <http://stub.invalid{}?per_page={per_page}&page={}>; rel=\"next\"\r\n",
            url.path(),
            page + 1
        )
    } else {
        String::new()
    };
    (headers, serde_json::Value::from(repos).to_string())
}

async fn catalog_page(
    org: &str, search: Option<&str>, page: usize, page_size: usize,
) -> PaginatedResponse<AvailablePipeline> {
    let (client, server) = stub_client(catalog_response).await;
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        client.fetch_available_pipelines_filtered(
            Some(org.into()),
            search.map(Into::into),
            Some(PaginationParams { page, page_size }),
        ),
    )
    .await;
    server.abort();
    result.unwrap().unwrap()
}

#[tokio::test]
async fn search_page_without_a_match_still_offers_the_next_page() {
    let first = catalog_page("acme", Some("repo-150"), 1, 100).await;
    assert!(first.items.is_empty());
    assert!(first.has_more);
    let second = catalog_page("acme", Some("repo-150"), 2, 100).await;
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].id, "ada/repo-150");
}

#[tokio::test]
async fn personal_page_filtered_to_owned_repos_still_offers_the_next_page() {
    let first = catalog_page("ada", None, 1, 100).await;
    assert_eq!(first.items.len(), 50);
    assert!(first.has_more);
}

#[tokio::test]
async fn page_size_above_github_cap_keeps_paging_until_the_last_page() {
    let first = catalog_page("acme", None, 1, 200).await;
    assert_eq!(first.items.len(), 100);
    assert!(first.has_more);
    let last = catalog_page("acme", None, 3, 200).await;
    assert_eq!(last.items.len(), 50);
    assert!(!last.has_more);
}

async fn assert_history_pages(limit: usize, expected: usize, last_page: usize) {
    let (client, pages, server) = history_fixture().await;
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        client.fetch_run_history("acme", "app", 42, limit),
    )
    .await;
    server.abort();
    let runs = result.unwrap().unwrap();
    assert_eq!(runs.len(), expected);
    assert_eq!(
        runs.iter().map(|run| run.id.0).collect::<Vec<_>>(),
        (1..=1025u64).rev().take(expected).collect::<Vec<_>>()
    );
    assert_eq!(
        runs.iter().map(|run| run.run_number).collect::<Vec<_>>(),
        (1..=1025i64).rev().take(expected).collect::<Vec<_>>()
    );
    assert_eq!(*pages.lock().unwrap(), (1..=last_page).collect::<Vec<_>>());
}

#[tokio::test]
async fn history_fetches_page_eleven_and_stops_on_partial_page() {
    assert_history_pages(1200, 1025, 11).await;
}

#[tokio::test]
async fn history_preserves_limit_on_page_eleven() {
    assert_history_pages(1007, 1007, 11).await;
}

#[tokio::test]
async fn history_zero_limit_sends_no_requests() {
    assert_history_pages(0, 0, 0).await;
}

#[tokio::test]
async fn older_run_details_search_past_page_ten() {
    let (client, pages, server) = history_fixture().await;
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        client.fetch_run_by_number("acme", "app", 42, 1),
    )
    .await;
    server.abort();

    let run = result.unwrap().unwrap();
    assert_eq!(run.id.0, 1);
    assert_eq!(run.run_number, 1);
    assert_eq!(*pages.lock().unwrap(), (1..=11).collect::<Vec<_>>());
}

#[tokio::test]
async fn missing_run_details_stop_after_the_partial_final_page() {
    let (client, pages, server) = history_fixture().await;
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        client.fetch_run_by_number("acme", "app", 42, 0),
    )
    .await;
    server.abort();

    assert!(matches!(
        result.unwrap(),
        Err(PluginError::PipelineNotFound(_))
    ));
    assert_eq!(*pages.lock().unwrap(), (1..=11).collect::<Vec<_>>());
}
