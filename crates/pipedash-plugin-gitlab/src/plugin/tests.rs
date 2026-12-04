use tokio::io::{
    AsyncReadExt,
    AsyncWriteExt,
};

use super::*;

const STUB_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const STUB_PARENT: &str = "fedcba9876543210fedcba9876543210fedcba98";

fn stub_pipeline(id: i64) -> serde_json::Value {
    serde_json::json!({
        "id": id, "project_id": 200, "status": "success", "ref": "main", "sha": "abc",
        "web_url": format!("https://gitlab.example/team/app/-/pipelines/{id}"),
        "created_at": "2026-10-01T00:00:00Z", "updated_at": "2026-10-01T00:00:00Z",
        "started_at": null, "finished_at": null, "duration": null, "user": null
    })
}

async fn stub_gitlab() -> (GitLabPlugin, tokio::task::JoinHandle<()>) {
    let (plugin, _, server) = recorded_gitlab().await;
    (plugin, server)
}

async fn recorded_gitlab() -> (GitLabPlugin, Requests, tokio::task::JoinHandle<()>) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Requests::default();
    let seen = requests.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = stream.read(&mut buffer).await.unwrap();
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..count]);
            }
            let request = String::from_utf8(request).unwrap();
            seen.lock().await.push(request.clone());
            let target = request.split_whitespace().nth(1).unwrap();
            let url = reqwest::Url::parse(&format!("http://{addr}{target}")).unwrap();
            let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
            let mut total = 0;
            let mut next_page = String::new();
            let mut status = "200 OK";
            let body = match url.path() {
                "/api/v4/user" => serde_json::json!({
                    "id": 7, "username": "alice", "name": "Alice"
                }),
                "/api/v4/projects/102/pipelines" => serde_json::json!([{
                    "id": 9, "status": "success", "ref": "main", "sha": "abc",
                    "web_url": format!("http://{addr}/team/backend/api/-/pipelines/9"),
                    "created_at": "2026-10-26T12:00:00Z", "updated_at": "2026-10-26T12:05:00Z"
                }]),
                "/api/v4/projects/101/pipelines"
                | "/api/v4/projects/103/pipelines"
                | "/api/v4/projects/104/pipelines" => {
                    serde_json::json!([])
                }
                "/api/v4/projects/104/repository/files/.gitlab-ci.yml" => {
                    serde_json::json!({"file_name": ".gitlab-ci.yml"})
                }
                "/api/v4/projects/101/repository/files/.gitlab-ci.yml"
                | "/api/v4/projects/103/repository/files/.gitlab-ci.yml" => {
                    status = "404 Not Found";
                    serde_json::json!({"message": "404 File Not Found"})
                }
                "/api/v4/projects/team%2Fbackend%2Fapi" => serde_json::json!({
                    "id": 102, "name": "api", "name_with_namespace": "team / backend / api",
                    "web_url": format!("http://{addr}/team/backend/api")
                }),
                "/api/v4/projects/team%2Ffrontend%2Fapi" => serde_json::json!({
                    "id": 101, "name": "root", "name_with_namespace": "team / root",
                    "web_url": format!("http://{addr}/team/root")
                }),
                "/api/v4/projects/team%2Fbusy" => {
                    status = "503 Service Unavailable";
                    serde_json::json!({"message": "503 Service Unavailable"})
                }
                "/api/v4/projects/200" => serde_json::json!({
                    "id": 200, "name": "app", "name_with_namespace": "team / app",
                    "description": null, "web_url": format!("http://{addr}/team/app")
                }),
                "/api/v4/projects/200/pipelines" => {
                    total = 150_usize;
                    let page = query.get("page").map_or(1, |p| p.parse::<usize>().unwrap());
                    let page_size = query
                        .get("per_page")
                        .map_or(20, |p| p.parse::<usize>().unwrap())
                        .min(100);
                    if page < total.div_ceil(page_size) {
                        next_page = (page + 1).to_string();
                    }
                    serde_json::Value::Array(
                        (1..=150)
                            .rev()
                            .skip((page - 1) * page_size)
                            .take(page_size)
                            .map(stub_pipeline)
                            .collect(),
                    )
                }
                path if path.starts_with("/api/v4/projects/200/pipelines/") => {
                    stub_pipeline(path.rsplit('/').next().unwrap().parse().unwrap())
                }
                "/api/v4/groups/42/projects" | "/api/v4/projects" | "/api/v4/users/7/projects" => {
                    let recursive = url.path() == "/api/v4/projects"
                        || query
                            .get("include_subgroups")
                            .is_some_and(|value| value == "true");
                    let projects: Vec<_> = [
                        (101, "team / root"),
                        (102, "team / backend / api"),
                        (103, "team / frontend / api"),
                        (104, "team / backend / nested / worker"),
                    ]
                    .into_iter()
                    .filter(|(_, path)| recursive || *path == "team / root")
                    .filter(|(_, path)| {
                        query
                            .get("search")
                            .is_none_or(|search| path.contains(search))
                    })
                    .map(|(id, path)| {
                        serde_json::json!({
                            "id": id,
                            "name": path.rsplit(" / ").next().unwrap(),
                            "name_with_namespace": path,
                            "web_url": format!("http://{addr}/{}", path.replace(" / ", "/"))
                        })
                    })
                    .collect();
                    total = projects.len();
                    let page = query.get("page").unwrap().parse::<usize>().unwrap();
                    let page_size = query.get("per_page").unwrap().parse::<usize>().unwrap();
                    serde_json::Value::Array(
                        projects
                            .into_iter()
                            .skip((page - 1) * page_size)
                            .take(page_size)
                            .collect(),
                    )
                }
                "/api/v4/groups" => {
                    let groups: Vec<_> = (1..=105)
                        .map(|id| {
                            let (name, full_path) = match id {
                                1 => ("backend".to_string(), "team-a/backend".to_string()),
                                2 => ("backend".to_string(), "team-b/backend".to_string()),
                                _ => (format!("group-{id}"), format!("group-{id}")),
                            };
                            serde_json::json!({"id": id, "name": name, "full_path": full_path})
                        })
                        .collect();
                    total = groups.len();
                    let page = query.get("page").map_or(1, |p| p.parse::<usize>().unwrap());
                    let page_size = query
                        .get("per_page")
                        .map_or(20, |p| p.parse::<usize>().unwrap())
                        .min(100);
                    if page < total.div_ceil(page_size) {
                        next_page = (page + 1).to_string();
                    }
                    serde_json::Value::Array(
                        groups
                            .into_iter()
                            .skip((page - 1) * page_size)
                            .take(page_size)
                            .collect(),
                    )
                }
                "/api/v4/projects/200/deployments" => serde_json::json!([{
                    "environment": {"name": "production"},
                    "deployable": {"pipeline": {"id": 150}}
                }]),
                "/api/v4/projects/200/environments" => serde_json::json!([
                    {"name": "production", "auto_stop_at": null}
                ]),
                "/api/v4/projects/team%2Fapp/repository/commits/main" => serde_json::json!({
                    "id": STUB_COMMIT, "message": "ship it",
                    "authored_date": "2026-10-01T10:00:00Z",
                    "committed_date": "2026-10-01T10:05:00Z",
                    "parent_ids": [STUB_PARENT]
                }),
                "/api/v4/projects/team%2Fapp/repository/compare" => {
                    let from = query.get("from").map(String::as_str);
                    serde_json::json!({
                        "commits": if from == Some(STUB_PARENT) {
                            vec![serde_json::json!({"id": STUB_COMMIT})]
                        } else {
                            Vec::new()
                        }
                    })
                }
                path if path.starts_with("/api/v4/projects/team%2Fapp/repository/commits/")
                    && path.ends_with("/diff") =>
                {
                    serde_json::json!([
                        {"new_path": "deploy/values.yaml", "diff": "@@ -1 +1 @@\n-tag: a\n+tag: b\n"},
                        {"new_path": "logo.png", "diff": ""}
                    ])
                }
                path if path.starts_with("/api/v4/projects/") && path.contains("%2F") => {
                    status = "404 Not Found";
                    serde_json::json!({"message": "404 Project Not Found"})
                }
                path => panic!("Unexpected stub path: {path}"),
            }
            .to_string();
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Total: {total}\r\nX-Next-Page: {next_page}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let mut plugin = GitLabPlugin::new();
    plugin
        .initialize(
            1,
            HashMap::from([
                ("base_url".to_string(), format!("http://{addr}")),
                ("token".to_string(), "stub-token".to_string()),
            ]),
            Some(std::sync::Arc::new(reqwest::Client::new())),
        )
        .unwrap();
    (plugin, requests, server)
}

#[tokio::test]
async fn parent_group_discovers_nested_projects_with_distinct_paths() {
    let (plugin, server) = stub_gitlab().await;
    let response = plugin
        .fetch_available_pipelines_filtered(Some("42".to_string()), None, None)
        .await
        .unwrap();

    let paths: Vec<_> = response.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        paths,
        [
            "team/root",
            "team/backend/api",
            "team/frontend/api",
            "team/backend/nested/worker"
        ]
    );
    let displayed_paths: Vec<_> = response
        .items
        .iter()
        .map(|item| {
            format!(
                "{}/{}",
                item.organization.as_deref().unwrap(),
                item.repository.as_deref().unwrap()
            )
            .replace(' ', "")
        })
        .collect();
    assert_eq!(displayed_paths, paths);
    server.abort();
}

#[tokio::test]
async fn subgroup_search_keeps_pagination_and_total_count() {
    let (plugin, server) = stub_gitlab().await;
    for (page, expected, has_more) in [
        (1, vec!["team/backend/api"], true),
        (2, vec!["team/frontend/api"], true),
        (3, vec![], false),
    ] {
        let response = plugin
            .fetch_available_pipelines_filtered(
                Some("42".to_string()),
                Some("api".to_string()),
                Some(PaginationParams { page, page_size: 1 }),
            )
            .await
            .unwrap();

        assert_eq!(
            response
                .items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(response.total_count, 2);
        assert_eq!(response.page, page);
        assert_eq!(response.has_more, has_more);
    }
    server.abort();
}

#[tokio::test]
async fn saved_subgroup_selection_still_matches_during_refresh() {
    let (mut plugin, server) = stub_gitlab().await;
    plugin
        .config
        .insert("selected_items".to_string(), "team/backend/api".to_string());
    let pipelines = plugin.fetch_pipelines().await.unwrap();

    assert_eq!(
        pipelines
            .iter()
            .map(|pipeline| pipeline.id.as_str())
            .collect::<Vec<_>>(),
        ["102"]
    );
    assert_eq!(pipelines[0].repository, "team/backend/api");
    server.abort();
}

async fn selected_refresh(selection: &str) -> (Vec<String>, bool) {
    let (mut plugin, requests, server) = recorded_gitlab().await;
    plugin
        .config
        .insert("selected_items".to_string(), selection.to_string());
    let pipelines = plugin.fetch_pipelines().await.unwrap();
    server.abort();
    let listed_members = targets(&requests)
        .await
        .iter()
        .any(|target| target.starts_with("/api/v4/projects?membership=true"));
    (
        pipelines.into_iter().map(|pipeline| pipeline.id).collect(),
        listed_members,
    )
}

#[tokio::test]
async fn selected_projects_refresh_without_listing_every_member_project() {
    assert_eq!(
        selected_refresh("team/backend/api").await,
        (vec!["102".to_string()], false)
    );
}

#[tokio::test]
async fn selected_project_whose_name_differs_from_its_path_is_still_found() {
    assert_eq!(
        selected_refresh("team/backend/api,team/backend/nested/worker").await,
        (vec!["102".to_string(), "104".to_string()], true)
    );
}

#[tokio::test]
async fn a_path_lookup_that_returns_another_project_falls_back_to_the_member_list() {
    let (mut plugin, server) = stub_gitlab().await;
    plugin.config.insert(
        "selected_items".to_string(),
        "team/frontend/api".to_string(),
    );
    let projects = plugin.fetch_all_projects().await.unwrap();
    server.abort();

    assert_eq!(
        projects
            .iter()
            .map(|project| project.id)
            .collect::<Vec<_>>(),
        [103]
    );
}

#[tokio::test]
async fn a_failed_path_lookup_fails_the_refresh_instead_of_falling_back() {
    let (mut plugin, server) = stub_gitlab().await;
    plugin
        .config
        .insert("selected_items".to_string(), "team/busy".to_string());
    let result = plugin.fetch_all_projects().await;
    server.abort();

    assert!(result.is_err());
}

#[tokio::test]
async fn only_projects_without_runs_and_ci_file_are_dropped_from_a_selection() {
    let (mut plugin, server) = stub_gitlab().await;
    let selection = "team/backend/api,team/frontend/api,team/backend/nested/worker,gone/repo";
    plugin
        .config
        .insert("selected_items".to_string(), selection.to_string());

    let kept = plugin
        .ids_with_ci(selection.split(',').map(String::from).collect())
        .await
        .unwrap();
    server.abort();

    assert_eq!(
        kept,
        [
            "team/backend/api",
            "team/backend/nested/worker",
            "gone/repo"
        ]
    );
}

#[tokio::test]
async fn tracking_every_project_lists_those_with_runs_or_a_ci_file() {
    let (plugin, server) = stub_gitlab().await;

    let pipelines = plugin.fetch_pipelines().await.unwrap();
    server.abort();

    assert_eq!(
        pipelines
            .iter()
            .map(|pipeline| (pipeline.id.as_str(), pipeline.status))
            .collect::<Vec<_>>(),
        [
            ("102", PipelineStatus::Success),
            ("104", PipelineStatus::Pending)
        ]
    );
}

#[tokio::test]
async fn group_picker_lists_every_group_by_full_path() {
    let (plugin, server) = stub_gitlab().await;
    let orgs = plugin.fetch_organizations().await.unwrap();
    server.abort();

    assert_eq!(orgs.len(), 106);
    assert_eq!(orgs[0].name, "alice");
    assert_eq!(orgs[1].name, "team-a/backend");
    assert_eq!(orgs[2].name, "team-b/backend");
    assert!(orgs.iter().any(|org| org.id == "105"));
}

#[tokio::test]
async fn run_history_reads_past_the_first_100_pipelines() {
    let (plugin, server) = stub_gitlab().await;
    let all = plugin.fetch_run_history("200", 200).await.unwrap();
    let some = plugin.fetch_run_history("200", 120).await.unwrap();
    let latest = plugin.fetch_run_history("200", 1).await.unwrap();
    server.abort();

    let numbers = |runs: &[PipelineRun]| runs.iter().map(|r| r.run_number).collect::<Vec<_>>();
    assert_eq!(numbers(&all), (1..=150).rev().collect::<Vec<_>>());
    assert_eq!(numbers(&some), (31..=150).rev().collect::<Vec<_>>());
    assert_eq!(numbers(&latest), vec![150]);
}

type Requests = std::sync::Arc<tokio::sync::Mutex<Vec<String>>>;

const PIPELINE_JOBS: &str = r#"[
    {"id":41,"name":"compile","stage":"build","status":"success","started_at":"2026-10-27T10:05:00Z","finished_at":"2026-10-27T10:06:00Z","web_url":"https://gitlab.example/team/app/-/jobs/41"},
    {"id":40,"name":"unit","stage":"test","status":"running","started_at":"2026-10-27T10:06:10Z","finished_at":null,"web_url":"https://gitlab.example/team/app/-/jobs/40"},
    {"id":14,"name":"docs","stage":"deploy","status":"skipped","started_at":null,"finished_at":null,"web_url":"https://gitlab.example/team/app/-/jobs/14"},
    {"id":13,"name":"ship","stage":"deploy","status":"manual","started_at":null,"finished_at":null,"web_url":"https://gitlab.example/team/app/-/jobs/13"},
    {"id":12,"name":"lint","stage":"test","status":"success","started_at":"2026-10-27T10:01:00Z","finished_at":"2026-10-27T10:02:00Z","web_url":"https://gitlab.example/team/app/-/jobs/12"},
    {"id":11,"name":"unit","stage":"test","status":"failed","started_at":"2026-10-27T10:01:00Z","finished_at":"2026-10-27T10:03:00Z","web_url":"https://gitlab.example/team/app/-/jobs/11"},
    {"id":10,"name":"compile","stage":"build","status":"failed","started_at":"2026-10-27T10:00:00Z","finished_at":"2026-10-27T10:00:30Z","web_url":"https://gitlab.example/team/app/-/jobs/10"}
]"#;

const JOB_TRACE: &[u8] = b"Running with gitlab-runner 17.0.0\n\
    section_start:1700000000:step_script\r\x1b[0K\x1b[36;1mExecuting step_script\x1b[0;m\n\
    $ make test\n\
    section_end:1700000007:step_script\r\x1b[0K\n";

async fn stub_jobs_and_trace() -> (GitLabPlugin, Requests, tokio::task::JoinHandle<()>) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Requests::default();
    let seen = requests.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = stream.read(&mut buffer).await.unwrap();
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..count]);
            }
            let request = String::from_utf8(request).unwrap();
            seen.lock().await.push(request.clone());
            let target = request.split_whitespace().nth(1).unwrap();
            let url = reqwest::Url::parse(&format!("http://{addr}{target}")).unwrap();
            let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
            let mut next_page = String::new();
            let (status, content_type, body) = match url.path() {
                "/api/v4/projects/200/pipelines/77/jobs" => {
                    let jobs: Vec<serde_json::Value> = serde_json::from_str(PIPELINE_JOBS).unwrap();
                    let page = query["page"].parse::<usize>().unwrap();
                    let page_size = query["per_page"].parse::<usize>().unwrap().min(2);
                    if page * page_size < jobs.len() {
                        next_page = (page + 1).to_string();
                    }
                    let items: Vec<_> = jobs
                        .into_iter()
                        .skip((page - 1) * page_size)
                        .take(page_size)
                        .collect();
                    (
                        "200 OK",
                        "application/json",
                        serde_json::Value::Array(items).to_string().into_bytes(),
                    )
                }
                "/api/v4/projects/200/jobs/41/trace" => {
                    ("200 OK", "text/plain", JOB_TRACE.to_vec())
                }
                _ => (
                    "404 Not Found",
                    "application/json",
                    br#"{"message":"404 Not found"}"#.to_vec(),
                ),
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nX-Next-Page: {next_page}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
        }
    });
    let mut plugin = GitLabPlugin::new();
    plugin
        .initialize(
            1,
            HashMap::from([
                ("base_url".to_string(), format!("http://{addr}")),
                ("token".to_string(), "stub-token".to_string()),
            ]),
            Some(std::sync::Arc::new(reqwest::Client::new())),
        )
        .unwrap();
    (plugin, requests, server)
}

fn run_77(metadata: &HashMap<String, serde_json::Value>) -> RunRef<'_> {
    RunRef {
        pipeline_id: "200",
        run_number: 77,
        run_id: "200_77",
        metadata,
    }
}

async fn read_job(plugin: &GitLabPlugin, node_id: &str) -> PluginResult<Vec<u8>> {
    let metadata = HashMap::new();
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let mut sink = LogSink::new(tx);
    let result = plugin
        .read_log(run_77(&metadata), node_id, None, &mut sink)
        .await;
    drop(sink);
    let mut bytes = Vec::new();
    while let Some(chunk) = rx.recv().await {
        bytes.extend_from_slice(&chunk);
    }
    result.map(|_| bytes)
}

async fn targets(requests: &Requests) -> Vec<String> {
    requests
        .lock()
        .await
        .iter()
        .map(|request| request.split_whitespace().nth(1).unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn pipeline_jobs_become_stages_holding_their_latest_jobs() {
    let (plugin, requests, server) = stub_jobs_and_trace().await;
    let metadata = HashMap::new();

    let nodes = plugin.fetch_log_nodes(run_77(&metadata)).await.unwrap();
    server.abort();

    let summary: Vec<_> = nodes
        .iter()
        .map(|node| {
            (
                node.id.as_str(),
                node.parent_id.as_deref(),
                node.kind,
                node.name.as_str(),
                node.status,
                node.log,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (
                "stage:build",
                None,
                LogNodeKind::Stage,
                "build",
                PipelineStatus::Success,
                None
            ),
            (
                "41",
                Some("stage:build"),
                LogNodeKind::Job,
                "compile",
                PipelineStatus::Success,
                Some(LogAvailability::Ready)
            ),
            (
                "stage:test",
                None,
                LogNodeKind::Stage,
                "test",
                PipelineStatus::Running,
                None
            ),
            (
                "40",
                Some("stage:test"),
                LogNodeKind::Job,
                "unit",
                PipelineStatus::Running,
                Some(LogAvailability::Partial)
            ),
            (
                "12",
                Some("stage:test"),
                LogNodeKind::Job,
                "lint",
                PipelineStatus::Success,
                Some(LogAvailability::Ready)
            ),
            (
                "stage:deploy",
                None,
                LogNodeKind::Stage,
                "deploy",
                PipelineStatus::Pending,
                None
            ),
            (
                "13",
                Some("stage:deploy"),
                LogNodeKind::Job,
                "ship",
                PipelineStatus::Pending,
                Some(LogAvailability::Pending)
            ),
            (
                "14",
                Some("stage:deploy"),
                LogNodeKind::Job,
                "docs",
                PipelineStatus::Skipped,
                None
            ),
        ]
    );
    assert_eq!(
        nodes[1].web_url.as_deref(),
        Some("https://gitlab.example/team/app/-/jobs/41")
    );
    assert_eq!(
        targets(&requests).await,
        (1..=4)
            .map(|page| format!(
                "/api/v4/projects/200/pipelines/77/jobs?per_page=100&include_retried=true&page={page}"
            ))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn job_trace_streams_the_raw_text() {
    let (plugin, requests, server) = stub_jobs_and_trace().await;

    let trace = read_job(&plugin, "41").await.unwrap();
    server.abort();

    assert_eq!(trace, JOB_TRACE);
    assert_eq!(
        targets(&requests).await,
        ["/api/v4/projects/200/jobs/41/trace"]
    );
    assert!(requests.lock().await[0]
        .to_lowercase()
        .contains("private-token: stub-token"));
}

#[tokio::test]
async fn missing_job_trace_is_not_found() {
    let (plugin, _, server) = stub_jobs_and_trace().await;

    let error = read_job(&plugin, "999").await.unwrap_err();
    server.abort();

    assert!(
        matches!(error, PluginError::PipelineNotFound(_)),
        "{error:?}"
    );
}

#[tokio::test]
async fn job_ids_that_are_not_numbers_are_rejected_without_a_request() {
    let (plugin, requests, server) = stub_jobs_and_trace().await;

    for node_id in [
        "",
        "../../jobs/41",
        "41/trace",
        "41?x=1",
        "-41",
        "4 1",
        "stage:test",
        "４１",
    ] {
        let error = read_job(&plugin, node_id).await.unwrap_err();
        assert!(
            matches!(error, PluginError::InvalidConfig(_)),
            "{node_id}: {error:?}"
        );
    }
    server.abort();

    assert!(requests.lock().await.is_empty());
}

struct Trace {
    body: Vec<u8>,
    honors_range: bool,
    ranges: Vec<Option<String>>,
}

type SharedTrace = std::sync::Arc<std::sync::Mutex<Trace>>;

async fn stub_trace(
    body: &[u8], honors_range: bool,
) -> (GitLabPlugin, SharedTrace, tokio::task::JoinHandle<()>) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let trace = SharedTrace::new(std::sync::Mutex::new(Trace {
        body: body.to_vec(),
        honors_range,
        ranges: Vec::new(),
    }));
    let state = trace.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = stream.read(&mut buffer).await.unwrap();
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..count]);
            }
            let request = String::from_utf8(request).unwrap();
            let range = request.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("range")
                    .then(|| value.trim().to_string())
            });
            let (status, content_range, payload) = {
                let mut trace = state.lock().unwrap();
                trace.ranges.push(range.clone());
                let total = trace.body.len();
                let start = range
                    .as_deref()
                    .and_then(|value| {
                        value
                            .strip_prefix("bytes=")?
                            .strip_suffix('-')?
                            .parse()
                            .ok()
                    })
                    .filter(|_| trace.honors_range);
                match start {
                    Some(start) if start >= total => (
                        "416 Range Not Satisfiable",
                        format!("Content-Range: bytes */{total}\r\n"),
                        Vec::new(),
                    ),
                    Some(start) => (
                        "206 Partial Content",
                        format!("Content-Range: bytes {start}-{}/{total}\r\n", total - 1),
                        trace.body[start..].to_vec(),
                    ),
                    None => ("200 OK", String::new(), trace.body.clone()),
                }
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\n{content_range}Content-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&payload).await.unwrap();
        }
    });
    let mut plugin = GitLabPlugin::new();
    plugin
        .initialize(
            1,
            HashMap::from([
                ("base_url".to_string(), format!("http://{addr}")),
                ("token".to_string(), "stub-token".to_string()),
            ]),
            Some(std::sync::Arc::new(reqwest::Client::new())),
        )
        .unwrap();
    (plugin, trace, server)
}

fn cursor(job: &str, offset: u64) -> LogCursor {
    LogCursor::new(&serde_json::json!({"job": job, "offset": offset})).unwrap()
}

async fn read_trace(
    plugin: &GitLabPlugin, from: Option<&LogCursor>,
) -> (PluginResult<LogRead>, Vec<u8>, bool) {
    let metadata = HashMap::new();
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let mut sink = LogSink::new(tx);
    let result = plugin
        .read_log(run_77(&metadata), "40", from, &mut sink)
        .await;
    let restarted = sink.restarted();
    drop(sink);
    let mut bytes = Vec::new();
    while let Some(chunk) = rx.recv().await {
        bytes.extend_from_slice(&chunk);
    }
    (result, bytes, restarted)
}

fn ranges(trace: &SharedTrace) -> Vec<Option<String>> {
    trace.lock().unwrap().ranges.clone()
}

#[tokio::test]
async fn resumed_trace_appends_only_the_new_bytes() {
    let (plugin, trace, server) = stub_trace(b"a\nb\n", true).await;

    let (first, bytes, restarted) = read_trace(&plugin, None).await;
    assert_eq!(first.unwrap(), LogRead::replace(Some(cursor("40", 4))));
    assert_eq!(bytes, b"a\nb\n");
    assert!(!restarted);

    trace.lock().unwrap().body.extend_from_slice(b"c\n");
    let (second, bytes, restarted) = read_trace(&plugin, Some(&cursor("40", 4))).await;
    assert_eq!(second.unwrap(), LogRead::append(cursor("40", 6)));
    assert_eq!(bytes, b"c\n");
    assert!(!restarted);

    let (idle, bytes, restarted) = read_trace(&plugin, Some(&cursor("40", 6))).await;
    server.abort();
    assert_eq!(idle.unwrap(), LogRead::append(cursor("40", 6)));
    assert!(bytes.is_empty() && !restarted);
    assert_eq!(
        ranges(&trace),
        [None, Some("bytes=4-".into()), Some("bytes=6-".into())]
    );
}

#[tokio::test]
async fn server_ignoring_range_restarts_with_the_whole_trace() {
    let (plugin, trace, server) = stub_trace(b"a\nb\nc\n", false).await;

    let (read, bytes, restarted) = read_trace(&plugin, Some(&cursor("40", 4))).await;
    server.abort();

    assert_eq!(read.unwrap(), LogRead::replace(Some(cursor("40", 6))));
    assert_eq!(bytes, b"a\nb\nc\n");
    assert!(restarted);
    assert_eq!(ranges(&trace), [Some("bytes=4-".into())]);
}

#[tokio::test]
async fn shrunk_trace_restarts_with_the_whole_trace() {
    let (plugin, trace, server) = stub_trace(b"a\n", true).await;

    let (read, bytes, restarted) = read_trace(&plugin, Some(&cursor("40", 6))).await;
    server.abort();

    assert_eq!(read.unwrap(), LogRead::replace(Some(cursor("40", 2))));
    assert_eq!(bytes, b"a\n");
    assert!(restarted);
    assert_eq!(ranges(&trace), [Some("bytes=6-".into()), None]);
}

#[tokio::test]
async fn unusable_cursors_restart_without_a_range_request() {
    let (plugin, trace, server) = stub_trace(b"a\nb\n", true).await;

    for stale in [LogCursor::new(&"garbage").unwrap(), cursor("39", 4)] {
        let (read, bytes, restarted) = read_trace(&plugin, Some(&stale)).await;
        assert_eq!(read.unwrap(), LogRead::replace(Some(cursor("40", 4))));
        assert_eq!(bytes, b"a\nb\n");
        assert!(restarted);
    }
    server.abort();

    assert_eq!(ranges(&trace), [None, None]);
}

#[tokio::test]
async fn run_history_carries_the_environments_a_pipeline_deployed_to() {
    let (plugin, server) = stub_gitlab().await;
    let runs = plugin.fetch_run_history("200", 3).await.unwrap();
    let details = plugin.fetch_run_details("200", 150).await.unwrap();
    server.abort();

    let names = |run: &PipelineRun| {
        run.correlation
            .targets
            .iter()
            .map(|target| target.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&runs[0]), ["production"]);
    assert_eq!(names(&details), ["production"]);
    assert!(runs[1..]
        .iter()
        .all(|run| run.correlation.targets.is_empty()));
}

#[tokio::test]
async fn commit_hooks_read_the_project_through_its_encoded_path() {
    let (plugin, server) = stub_gitlab().await;
    let repo = RepoId::from_host_path("example.test", "team/app").unwrap();
    let commit = CommitSha::parse(STUB_COMMIT).unwrap();
    let parent = CommitSha::parse(STUB_PARENT).unwrap();

    let info = plugin.resolve_commit(&repo, "main").await.unwrap();
    let comparison = plugin
        .compare_commits(&repo, &parent, &commit)
        .await
        .unwrap();
    let changes = plugin.commit_changes(&repo, &commit).await.unwrap();
    server.abort();

    assert_eq!(info.sha, commit);
    assert_eq!(info.parents, [parent]);
    assert_eq!(info.message, "ship it");
    assert_eq!(
        (comparison.ahead, comparison.behind, comparison.commits),
        (1, 0, vec![commit])
    );
    assert_eq!(
        changes,
        [
            ChangedFile {
                path: "deploy/values.yaml".to_string(),
                patch: Some("@@ -1 +1 @@\n-tag: a\n+tag: b\n".to_string()),
            },
            ChangedFile {
                path: "logo.png".to_string(),
                patch: None,
            },
        ]
    );
}

#[tokio::test]
async fn registry_credentials_are_only_given_to_the_instance_registry() {
    let (plugin, server) = stub_gitlab().await;
    let host = config::registry_host(&plugin.config).unwrap();

    let auth = plugin
        .registry_auth(&host.to_uppercase())
        .await
        .unwrap()
        .unwrap();
    let other = plugin.registry_auth("registry.other.test").await.unwrap();
    server.abort();

    assert_eq!(auth.username.as_deref(), Some("alice"));
    assert_eq!(auth.secret, "stub-token");
    assert!(!auth.bearer);
    assert_eq!(
        auth.token_hosts,
        [host.strip_prefix("registry.").unwrap().to_string()]
    );
    assert_eq!(other, None);
}

#[tokio::test]
async fn hooks_on_an_uninitialized_plugin_report_it_instead_of_unsupported() {
    let plugin = GitLabPlugin::new();
    let repo = RepoId::from_host_path("example.test", "team/app").unwrap();
    let sha = CommitSha::parse(STUB_COMMIT).unwrap();

    let errors = [
        plugin.resolve_commit(&repo, "main").await.unwrap_err(),
        plugin.compare_commits(&repo, &sha, &sha).await.unwrap_err(),
        plugin.commit_changes(&repo, &sha).await.unwrap_err(),
        plugin
            .registry_auth("registry.example.test")
            .await
            .unwrap_err(),
    ];

    for error in errors {
        assert!(matches!(error, PluginError::Internal(_)), "{error}");
    }
}

#[test]
fn source_hosts_follow_the_base_url_and_are_empty_without_configuration() {
    let plugin = GitLabPlugin::new();
    let host = |pairs: &[(&str, &str)]| {
        plugin.source_hosts(
            &pairs
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
        )
    };

    assert!(host(&[]).is_empty());
    assert_eq!(
        host(&[("base_url", "https://example.test")]),
        ["example.test"]
    );
    assert_eq!(
        host(&[("base_url", "https://Example.test:8443/gitlab/")]),
        ["example.test:8443"]
    );
    assert_eq!(host(&[("token", "t")]), ["gitlab.com"]);
}
