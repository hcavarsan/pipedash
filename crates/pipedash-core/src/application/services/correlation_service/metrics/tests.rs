use std::sync::Arc;

use chrono::{
    DateTime,
    TimeZone,
    Utc,
};
use pipedash_plugin_api::{
    CommitComparison,
    UnitId,
};

use super::super::tests::{
    app_ref,
    builder,
    run_with,
    sha,
    source,
    target,
    unit,
    Fx,
};
use super::super::{
    copy,
    CorrelationDeps,
    CorrelationService,
};
use crate::application::test_support::Harness;
use crate::application::test_support::StubProvider;
use crate::domain::application::metrics::{
    ApplicationMetrics,
    ApplicationMetricsQuery,
    MetricId,
    MetricResult,
};
use crate::domain::metrics::AggregationPeriod;
use crate::domain::PipelineRun;
use crate::infrastructure::database::{
    ApplicationRow,
    ApplicationTargetRow,
    ArtifactObservationRow,
    ChangeRow,
    ChangeStageRow,
    ObservationWindowRow,
    ObservedTransitionRow,
};
use crate::infrastructure::HttpClientManager;

fn at(hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 10, hour, minute, 0).unwrap()
}

struct Fixture {
    _harness: Harness,
    service: Arc<CorrelationService>,
    application: i64,
    provider: i64,
}

impl Fixture {
    async fn new() -> Self {
        let harness = Harness::new().await;
        let service = CorrelationService::new(CorrelationDeps {
            repository: harness.repository.clone(),
            provider_service: harness.provider_service.clone(),
            pipeline_service: harness.pipeline_service.clone(),
            log_service: harness.log_service.clone(),
            config_state: harness.config_state.clone(),
            event_bus: harness.bus.clone(),
            presenter: harness.presenter.clone(),
            http: Arc::new(HttpClientManager::new().unwrap()),
            event_interval: None,
        });
        let provider: i64 = sqlx::query_scalar(
            "INSERT INTO providers (name, provider_type, token_encrypted) \
             VALUES ('ci', 'stub', 'secret') RETURNING id",
        )
        .fetch_one(&harness.pool)
        .await
        .unwrap();
        let mut conn = service.store.conn();
        let application = conn
            .upsert_application(&ApplicationRow {
                id: 0,
                identity_kind: "unit".into(),
                identity_key: format!("{provider}:api"),
                name: "api".into(),
                hidden: false,
                archived_at: None,
                created_at: at(0, 0),
            })
            .await
            .unwrap();
        let targets: Vec<ApplicationTargetRow> = [("prod", false), ("qa", false), ("pr", true)]
            .into_iter()
            .map(|(name, short_lived)| ApplicationTargetRow {
                application_id: application,
                target_key: format!("cluster|{name}"),
                name: name.into(),
                group_key: name.into(),
                lifetime: if short_lived {
                    "short_lived"
                } else {
                    "standing"
                }
                .into(),
            })
            .collect();
        conn.replace_application_targets(application, &targets)
            .await
            .unwrap();
        Self {
            _harness: harness,
            service,
            application,
            provider,
        }
    }

    fn deploy_pipeline(&self) -> String {
        format!("stub__{}__api-prod", self.provider)
    }

    async fn window(&self, from: DateTime<Utc>, to: DateTime<Utc>) {
        self.service
            .store
            .conn()
            .upsert_observation_window(&ObservationWindowRow {
                provider_id: self.provider,
                started_at: from,
                ended_at: to,
            })
            .await
            .unwrap();
    }

    async fn change(
        &self, commit: &str, authored: Option<DateTime<Utc>>, rows: Vec<ChangeStageRow>,
    ) -> i64 {
        let mut conn = self.service.store.conn();
        let id = conn
            .upsert_change(&ChangeRow {
                id: 0,
                application_id: self.application,
                repo: "git.test/shop/api".into(),
                commit_sha: commit.repeat(40),
                authored_at: authored,
            })
            .await
            .unwrap();
        conn.replace_change_stages(id, &rows).await.unwrap();
        id
    }

    async fn consumed(&self, run_number: i64, digest: &str) {
        self.consumed_on(&self.deploy_pipeline(), run_number, digest)
            .await;
    }

    async fn consumed_on(&self, pipeline_id: &str, run_number: i64, digest: &str) {
        let row = ArtifactObservationRow {
            provider_id: self.provider,
            subject_id: pipeline_id.into(),
            run_number,
            relation: "consumed".into(),
            ordinal: 0,
            repository: "registry.test/shop/api".into(),
            digest: Some(format!("sha256:{}", digest.repeat(64))),
            tag: None,
            target_ordinal: None,
            origin: "provider".into(),
        };
        self.service
            .store
            .conn()
            .replace_artifact_observations(pipeline_id, run_number, "provider", &[row])
            .await
            .unwrap();
    }

    async fn transition(&self, when: DateTime<Utc>, before: &str, after: &str, revision: &str) {
        self.service
            .store
            .conn()
            .insert_observed_transition(&ObservedTransitionRow {
                id: 0,
                pipeline_id: self.deploy_pipeline(),
                provider_id: self.provider,
                at: when,
                status_before: Some(before.into()),
                status_after: after.into(),
                health_before: None,
                health_after: None,
                revision: Some(revision.repeat(40)),
                digests_json: "[]".into(),
            })
            .await
            .unwrap();
    }

    fn build(&self, run_number: i64, start: DateTime<Utc>, end: DateTime<Utc>) -> ChangeStageRow {
        stage(
            "build",
            "",
            format!("stub__{}__build", self.provider),
            run_number,
            (start, Some(end)),
            "success",
            (true, true, true),
        )
    }

    fn deploy(
        &self, group: &str, run_number: i64, span: (DateTime<Utc>, Option<DateTime<Utc>>),
        status: &str, flags: (bool, bool, bool),
    ) -> ChangeStageRow {
        stage(
            "deploy",
            group,
            self.deploy_pipeline(),
            run_number,
            span,
            status,
            flags,
        )
    }

    fn success_only(
        &self, group: &str, run_number: i64, deployed: DateTime<Utc>,
    ) -> ChangeStageRow {
        self.deploy(
            group,
            run_number,
            (deployed, Some(deployed)),
            "success",
            (false, false, false),
        )
    }

    async fn metrics(&self) -> ApplicationMetrics {
        self.service
            .metrics(ApplicationMetricsQuery {
                application_id: self.application,
                group_key: None,
                from: at(0, 0),
                to: at(23, 59),
                period: AggregationPeriod::Daily,
            })
            .await
            .unwrap()
    }
}

fn stage(
    kind: &str, group: &str, pipeline_id: String, run_number: i64,
    span: (DateTime<Utc>, Option<DateTime<Utc>>), status: &str, flags: (bool, bool, bool),
) -> ChangeStageRow {
    ChangeStageRow {
        change_id: 0,
        stage: kind.into(),
        group_key: group.into(),
        pipeline_id,
        run_number,
        started_at: span.0,
        concluded_at: span.1,
        status: status.into(),
        outcome_recorded: flags.0,
        timing_recorded: flags.1,
        attempt: flags.2,
    }
}

fn metric(metrics: &ApplicationMetrics, id: MetricId) -> &MetricResult {
    metrics.metrics.iter().find(|m| m.id == id).unwrap()
}

#[tokio::test]
async fn wait_is_five_minutes_deploy_is_ten() {
    let f = Fixture::new().await;
    f.change(
        "a",
        None,
        vec![
            f.build(1, at(9, 50), at(10, 0)),
            f.deploy(
                "prod",
                1,
                (at(10, 5), Some(at(10, 15))),
                "success",
                (true, true, true),
            ),
        ],
    )
    .await;
    let metrics = f.metrics().await;
    assert_eq!(metric(&metrics, MetricId::WaitTime).value, Some(300.0));
    assert_eq!(metric(&metrics, MetricId::DeployTime).value, Some(600.0));
    assert_eq!(metric(&metrics, MetricId::BuildTime).value, Some(600.0));
    assert_eq!(
        metric(&metrics, MetricId::BuildToDeployed).value,
        Some(900.0)
    );
    assert_eq!(metric(&metrics, MetricId::DeliveryTime).value, Some(1500.0));
}

#[tokio::test]
async fn deployed_time_only_makes_wait_unavailable() {
    let f = Fixture::new().await;
    f.change(
        "a",
        None,
        vec![
            f.build(1, at(9, 50), at(10, 0)),
            f.success_only("prod", 1, at(10, 15)),
        ],
    )
    .await;
    let metrics = f.metrics().await;
    let wait = metric(&metrics, MetricId::WaitTime);
    assert_eq!(wait.value, None);
    assert_eq!(wait.unavailable_reason, Some(copy::no_recorded_start()));
    assert_eq!(
        metric(&metrics, MetricId::BuildToDeployed).value,
        Some(900.0)
    );
}

#[tokio::test]
async fn success_only_history_makes_deploy_metrics_unavailable() {
    let f = Fixture::new().await;
    f.window(at(9, 0), at(12, 0)).await;
    f.change("a", None, vec![f.success_only("prod", 1, at(10, 15))])
        .await;
    f.change("b", None, vec![f.success_only("prod", 2, at(11, 0))])
        .await;
    let metrics = f.metrics().await;
    for id in [
        MetricId::DeployTime,
        MetricId::DeployFailures,
        MetricId::RecoveryTime,
    ] {
        let result = metric(&metrics, id);
        assert_eq!(result.value, None, "{id:?}");
        assert!(result.unavailable_reason.is_some(), "{id:?}");
    }
    assert_eq!(
        metric(&metrics, MetricId::DeployTime).unavailable_reason,
        Some(copy::no_attempt_records())
    );
    assert_eq!(metric(&metrics, MetricId::DeployFrequency).value, Some(2.0));
}

#[tokio::test]
async fn short_lived_target_excluded_from_frequency() {
    let f = Fixture::new().await;
    f.change(
        "a",
        None,
        vec![
            f.success_only("prod", 1, at(10, 0)),
            f.success_only("pr", 2, at(10, 5)),
        ],
    )
    .await;
    let metrics = f.metrics().await;
    assert_eq!(metric(&metrics, MetricId::DeployFrequency).value, Some(1.0));
    assert!(metrics.groups.iter().all(|group| group.key != "pr"));
}

#[tokio::test]
async fn failure_rate_counts_only_inside_windows() {
    let f = Fixture::new().await;
    f.window(at(9, 0), at(12, 0)).await;
    let flags = (true, true, true);
    f.change(
        "a",
        None,
        vec![f.deploy("prod", 1, (at(10, 0), Some(at(10, 10))), "failed", flags)],
    )
    .await;
    f.change(
        "b",
        None,
        vec![f.deploy("prod", 2, (at(11, 0), Some(at(11, 10))), "success", flags)],
    )
    .await;
    f.change(
        "c",
        None,
        vec![f.deploy("prod", 3, (at(14, 0), Some(at(14, 10))), "failed", flags)],
    )
    .await;
    let metrics = f.metrics().await;
    let rate = metric(&metrics, MetricId::ChangeFailureRate);
    assert_eq!(rate.value, Some(50.0));
    assert_eq!(rate.coverage.counted, 2);
    assert_eq!(rate.coverage.excluded, 1);
    assert_eq!(rate.coverage.since, Some(at(9, 0)));
}

#[tokio::test]
async fn rollback_marks_change_failed() {
    let f = Fixture::new().await;
    f.window(at(9, 0), at(15, 0)).await;
    f.change(
        "a",
        None,
        vec![
            f.success_only("prod", 1, at(10, 0)),
            f.success_only("prod", 3, at(12, 0)),
        ],
    )
    .await;
    f.change("b", None, vec![f.success_only("prod", 2, at(11, 0))])
        .await;
    f.consumed(1, "a").await;
    f.consumed(2, "b").await;
    f.consumed(3, "a").await;
    let metrics = f.metrics().await;
    let rate = metric(&metrics, MetricId::ChangeFailureRate);
    assert_eq!(rate.value, Some(50.0));
    assert_eq!(rate.coverage.counted, 2);
}

#[tokio::test]
async fn staggered_rollout_across_targets_is_not_a_rollback() {
    let f = Fixture::new().await;
    f.window(at(9, 0), at(15, 0)).await;
    let us = format!("stub__{}__api-us", f.provider);
    let us_deploy = |run_number, deployed| {
        stage(
            "deploy",
            "prod",
            us.clone(),
            run_number,
            (deployed, Some(deployed)),
            "success",
            (false, false, false),
        )
    };
    f.change(
        "a",
        None,
        vec![
            f.success_only("prod", 1, at(10, 0)),
            us_deploy(1, at(12, 0)),
        ],
    )
    .await;
    f.change("b", None, vec![f.success_only("prod", 2, at(11, 0))])
        .await;
    f.consumed(1, "a").await;
    f.consumed(2, "b").await;
    f.consumed_on(&us, 1, "a").await;
    let metrics = f.metrics().await;
    let rate = metric(&metrics, MetricId::ChangeFailureRate);
    assert_eq!(rate.value, Some(0.0));
    assert_eq!(rate.coverage.counted, 2);
}

#[tokio::test]
async fn rollback_on_one_target_counts_while_another_target_rolls_out() {
    let f = Fixture::new().await;
    f.window(at(9, 0), at(15, 0)).await;
    let us = format!("stub__{}__api-us", f.provider);
    let us_deploy = stage(
        "deploy",
        "prod",
        us.clone(),
        1,
        (at(10, 30), Some(at(10, 30))),
        "success",
        (false, false, false),
    );
    f.change(
        "a",
        None,
        vec![
            f.success_only("prod", 1, at(10, 0)),
            f.success_only("prod", 3, at(12, 0)),
            us_deploy,
        ],
    )
    .await;
    f.change("b", None, vec![f.success_only("prod", 2, at(11, 0))])
        .await;
    f.consumed(1, "a").await;
    f.consumed(2, "b").await;
    f.consumed(3, "a").await;
    f.consumed_on(&us, 1, "a").await;
    let metrics = f.metrics().await;
    let rate = metric(&metrics, MetricId::ChangeFailureRate);
    assert_eq!(rate.value, Some(50.0));
    assert_eq!(rate.coverage.counted, 2);
}

#[tokio::test]
async fn degraded_after_deploy_inside_an_hour_marks_change_failed() {
    let f = Fixture::new().await;
    f.window(at(9, 0), at(15, 0)).await;
    f.change("a", None, vec![f.success_only("prod", 1, at(10, 0))])
        .await;
    f.transition(at(10, 20), "success", "degraded", "a").await;
    f.transition(at(10, 50), "degraded", "success", "a").await;
    let metrics = f.metrics().await;
    assert_eq!(
        metric(&metrics, MetricId::ChangeFailureRate).value,
        Some(100.0)
    );
    assert_eq!(metric(&metrics, MetricId::RecoveryTime).value, Some(1800.0));
}

#[tokio::test]
async fn coverage_counts_match() {
    let f = Fixture::new().await;
    for (commit, authored, run) in [
        ("a", Some(at(9, 0)), 1),
        ("b", Some(at(9, 30)), 2),
        ("c", None, 3),
    ] {
        f.change(
            commit,
            authored,
            vec![f.success_only("prod", run, at(10, run as u32 * 10))],
        )
        .await;
    }
    let metrics = f.metrics().await;
    let lead = metric(&metrics, MetricId::LeadTime);
    assert_eq!(lead.coverage.counted, 2);
    assert_eq!(lead.coverage.excluded, 1);
    assert_eq!(lead.coverage.counted + lead.coverage.excluded, 3);
    assert_eq!(lead.value, Some(3600.0));
    assert_eq!(lead.p50, Some(3600.0));
    assert!(lead.p95.is_some());
    assert_eq!(lead.coverage.label, copy::coverage(2, 1));
    let frequency = metric(&metrics, MetricId::DeployFrequency);
    assert_eq!(frequency.coverage.counted, 3);
    assert_eq!(frequency.coverage.excluded, 0);
    assert_eq!(frequency.series.len(), 1);
}

#[tokio::test]
async fn lead_time_without_commit_times_is_unavailable() {
    let f = Fixture::new().await;
    f.change("a", None, vec![f.success_only("prod", 1, at(10, 0))])
        .await;
    let metrics = f.metrics().await;
    let lead = metric(&metrics, MetricId::LeadTime);
    assert_eq!(lead.value, None);
    assert_eq!(lead.unavailable_reason, Some(copy::no_commit_times()));
}

fn timed(mut run: PipelineRun, hour: u32) -> PipelineRun {
    run.started_at = at(hour, 0);
    run.concluded_at = Some(at(hour, 5));
    run.duration_seconds = Some(300);
    run
}

#[tokio::test]
async fn rollback_shows_drift() {
    const REPO: &str = "git.test/shop/api";
    let fx = Fx::new().await;
    let ci = fx.provider("ci").await;
    let gitops = fx.provider("gitops").await;
    let build = builder(ci, "build", vec![source(REPO, &[], None)]);
    fx.apply(ci, vec![build.clone()]).await;
    let mut api = unit(gitops, "api-prod");
    api.correlation.sources = vec![source(REPO, &[], Some('1'))];
    api.correlation.targets = vec![target("1", "shop", "shop")];
    fx.apply(gitops, vec![api.clone()]).await;
    let builds = [('1', 1, 8), ('2', 2, 13)].map(|(commit, number, hour)| {
        timed(
            run_with(
                &build.id,
                number,
                vec![source(REPO, &[], Some(commit))],
                vec![],
            ),
            hour,
        )
    });
    fx.runs(ci, &build.id, builds.into()).await;
    let deploys = [('1', 1, 9), ('2', 2, 14), ('1', 3, 15)].map(|(commit, number, hour)| {
        timed(
            run_with(
                &api.id,
                number,
                vec![source(REPO, &[], Some(commit))],
                vec![],
            ),
            hour,
        )
    });
    fx.runs(gitops, &api.id, deploys.into()).await;
    fx.h.add_stub(|id| {
        StubProvider::new(id)
            .with_source_hosts(&["git.test"])
            .with_comparison(CommitComparison {
                ahead: 1,
                behind: 0,
                commits: vec![sha('2')],
            })
    })
    .await;

    fx.settle().await;
    let application = fx.app("api-prod").await.id;
    let group = fx.svc.application_state(application).await.unwrap().groups[0]
        .key
        .clone();
    assert_eq!(behind_in(&fx, application, &group).await, Some(1));
    let metrics = fx
        .svc
        .metrics(ApplicationMetricsQuery {
            application_id: application,
            group_key: None,
            from: at(0, 0),
            to: at(23, 59),
            period: AggregationPeriod::Daily,
        })
        .await
        .unwrap();
    assert_eq!(metric(&metrics, MetricId::Drift).value, Some(1.0));
}

async fn behind_in(fx: &Fx, application: i64, group: &str) -> Option<u32> {
    let lives = fx.svc.live_of(application).await.unwrap();
    let live = lives.get(group).map_or(&[][..], Vec::as_slice);
    fx.svc.behind_from(application, group, live).await
}

#[tokio::test]
async fn mixed_group_reports_the_largest_gap() {
    const REPO: &str = "git.test/shop/api";
    let fx = Fx::new().await;
    let ci = fx.provider("ci").await;
    let gitops = fx.provider("gitops").await;
    let build = builder(ci, "build", vec![source(REPO, &[], None)]);
    fx.apply(ci, vec![build.clone()]).await;
    let mut units = Vec::new();
    for (name, uid, commit) in [("shop-eu", "1", '2'), ("shop-us", "2", '1')] {
        let mut member = unit(gitops, name);
        member.correlation.app_ref = Some(app_ref("shop"));
        member.correlation.unit_parent = UnitId::new("shop-set");
        member.correlation.sources = vec![source(REPO, &[], Some(commit))];
        member.correlation.targets = vec![target(uid, name, name)];
        units.push(member);
    }
    fx.apply(gitops, units.clone()).await;
    let builds = [('1', 1, 8), ('2', 2, 13)].map(|(commit, number, hour)| {
        timed(
            run_with(
                &build.id,
                number,
                vec![source(REPO, &[], Some(commit))],
                vec![],
            ),
            hour,
        )
    });
    fx.runs(ci, &build.id, builds.into()).await;
    fx.h.add_stub(|id| {
        StubProvider::new(id)
            .with_source_hosts(&["git.test"])
            .with_comparison(CommitComparison {
                ahead: 2,
                behind: 0,
                commits: vec![sha('1'), sha('2')],
            })
    })
    .await;

    fx.settle().await;
    let application = fx.app("shop").await.id;
    let state = fx.svc.application_state(application).await.unwrap();
    assert_eq!(state.groups.len(), 1);
    let group = state.groups[0].key.clone();
    assert_eq!(behind_in(&fx, application, &group).await, Some(2));
}

#[tokio::test]
async fn run_metrics_count_a_run_shared_by_two_changes_once() {
    let f = Fixture::new().await;
    f.window(at(9, 0), at(12, 0)).await;
    let flags = (true, true, true);
    let shared = || {
        vec![
            f.build(1, at(9, 50), at(10, 0)),
            f.deploy("prod", 1, (at(10, 5), Some(at(10, 15))), "success", flags),
        ]
    };
    f.change("a", None, shared()).await;
    let mut rows = shared();
    let mut failed_build = f.build(2, at(10, 20), at(10, 30));
    failed_build.status = "failed".into();
    rows.push(failed_build);
    rows.push(f.deploy("prod", 2, (at(10, 35), Some(at(10, 45))), "failed", flags));
    f.change("b", None, rows).await;

    let metrics = f.metrics().await;
    let frequency = metric(&metrics, MetricId::DeployFrequency);
    assert_eq!(frequency.value, Some(1.0));
    assert_eq!(frequency.coverage.counted, 2);
    assert_eq!(frequency.coverage.excluded, 0);
    assert_eq!(
        metric(&metrics, MetricId::BuildSuccessRate).value,
        Some(50.0)
    );
    assert_eq!(metric(&metrics, MetricId::DeployFailures).value, Some(50.0));
}
