use super::*;

fn deployments() -> Vec<types::Deployment> {
    let status = |run_id: u64| serde_json::json!([{"log_url": format!("https://github.test/acme/app/actions/runs/{run_id}/job/5")}]);
    serde_json::from_value(serde_json::json!([
        {"id": 1, "environment": "production", "statuses": status(9001), "created_at": "2026-10-20T10:05:00Z"},
        {"id": 2, "environment": "production", "statuses": status(9001), "created_at": "2026-10-20T10:06:00Z"},
        {
            "id": 3, "environment": "preview-7", "created_at": "2026-10-20T10:04:00Z",
            "transient_environment": true, "statuses": status(9001)
        },
        {"id": 4, "environment": "staging", "statuses": status(9002), "created_at": "2026-10-20T10:04:00Z"},
        {
            "id": 5, "environment": "qa", "created_at": "2026-10-20T10:04:00Z",
            "statuses": [{"log_url": "https://ci.example/runs/9001"}]
        },
        {"id": 6, "environment": "dev", "created_at": "2026-10-20T10:04:00Z"},
        {"id": 7, "environment": "", "statuses": status(9001), "created_at": "2026-10-20T10:04:00Z"}
    ]))
    .unwrap()
}

fn at(value: &str) -> chrono::DateTime<chrono::Utc> {
    value.parse().unwrap()
}

#[test]
fn only_the_deployments_created_by_the_run_become_sorted_targets() {
    let cluster = ClusterId::from_host("github.test/acme/app").unwrap();

    let targets = deployment_targets(&cluster, 9001, &deployments());

    assert_eq!(
        targets,
        [
            TargetObservation {
                cluster: cluster.clone(),
                namespace: Some("preview-7".to_string()),
                name: "preview-7".to_string(),
                lifetime: TargetLifetime::ShortLived,
            },
            TargetObservation {
                cluster,
                namespace: Some("production".to_string()),
                name: "production".to_string(),
                lifetime: TargetLifetime::Standing,
            },
        ]
    );
}

#[test]
fn a_run_whose_id_only_shares_a_prefix_gets_no_targets() {
    let cluster = ClusterId::from_host("github.test/acme/app").unwrap();

    assert!(deployment_targets(&cluster, 900, &deployments()).is_empty());
}

#[test]
fn the_target_url_alone_links_a_deployment_to_its_run() {
    let deployment: types::Deployment = serde_json::from_value(serde_json::json!({
        "id": 1, "environment": "production", "created_at": "2026-10-20T10:05:00Z",
        "statuses": [
            {"log_url": "", "target_url": "https://github.test/acme/app/actions/runs/9001"}
        ]
    }))
    .unwrap();

    assert!(created_by_run(9001, &deployment));
    assert!(!created_by_run(9002, &deployment));
}

#[test]
fn a_pipeline_without_a_repository_has_no_sources() {
    assert_eq!(
        pipeline_correlation(None, Vec::new()),
        Correlation::default()
    );
    let repo = RepoId::from_host_path("github.test", "acme/app");

    let correlation = pipeline_correlation(repo.clone(), vec![PathScope::new("src")]);

    assert_eq!(
        correlation.sources,
        [SourceObservation {
            repo: repo.unwrap(),
            path_scopes: vec![PathScope::new("src")],
            commit: None,
        }]
    );
}

fn commit(files: serde_json::Value) -> types::CommitResponse {
    serde_json::from_value(serde_json::json!({
        "sha": "0123456789abcdef0123456789abcdef01234567",
        "commit": {
            "message": "ship it",
            "author": {"name": "Ada", "date": "2026-10-20T09:00:00Z"},
            "committer": {"name": "Bob", "date": "2026-10-20T09:30:00Z"}
        },
        "parents": [{"sha": "89abcdef0123456789abcdef0123456789abcdef"}, {"sha": "short"}],
        "files": files
    }))
    .unwrap()
}

#[test]
fn commit_info_keeps_both_dates_and_valid_parents() {
    let info = commit_info(commit(serde_json::json!([]))).unwrap();

    assert_eq!(
        info,
        CommitInfo {
            sha: CommitSha::parse("0123456789abcdef0123456789abcdef01234567").unwrap(),
            authored_at: at("2026-10-20T09:00:00Z"),
            committed_at: at("2026-10-20T09:30:00Z"),
            message: "ship it".to_string(),
            parents: vec![CommitSha::parse("89abcdef0123456789abcdef0123456789abcdef").unwrap()],
        }
    );
}

#[test]
fn commit_info_without_a_date_is_an_api_error() {
    let commit: types::CommitResponse = serde_json::from_value(serde_json::json!({
        "sha": "0123456789abcdef0123456789abcdef01234567",
        "commit": {"message": "m", "author": {"date": "2026-10-20T09:00:00Z"}, "committer": null}
    }))
    .unwrap();

    assert!(matches!(commit_info(commit), Err(PluginError::ApiError(_))));
}

#[test]
fn changed_files_keep_paths_and_patches() {
    let files = changed_files(commit(serde_json::json!([
        {"filename": "deploy/values.yaml", "patch": "+image: ghcr.io/acme/app:1"},
        {"filename": "logo.png"}
    ])));

    assert_eq!(
        files,
        [
            ChangedFile {
                path: "deploy/values.yaml".to_string(),
                patch: Some("+image: ghcr.io/acme/app:1".to_string()),
            },
            ChangedFile {
                path: "logo.png".to_string(),
                patch: None,
            },
        ]
    );
}

#[test]
fn comparison_maps_counts_and_valid_commits() {
    let comparison: types::Comparison = serde_json::from_value(serde_json::json!({
        "ahead_by": 2, "behind_by": 1,
        "commits": [
            {"sha": "0123456789abcdef0123456789abcdef01234567"},
            {"sha": "nope"}
        ]
    }))
    .unwrap();

    assert_eq!(
        commit_comparison(comparison),
        CommitComparison {
            ahead: 2,
            behind: 1,
            commits: vec![CommitSha::parse("0123456789abcdef0123456789abcdef01234567").unwrap()],
        }
    );
}
