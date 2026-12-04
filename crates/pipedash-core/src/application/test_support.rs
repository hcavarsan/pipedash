pub(crate) mod plugins;

use std::collections::{
    HashMap,
    HashSet,
};
use std::sync::atomic::{
    AtomicBool,
    AtomicU64,
    AtomicUsize,
    Ordering,
};
use std::sync::{
    Arc,
    Mutex,
};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use chrono::Utc;
use pipedash_plugin_api::{
    ChangedFile,
    CommitComparison,
    CommitInfo,
    CommitSha,
    ComponentHealth,
    PluginCapabilities,
    Provenance,
    RateLimit,
    RepoId,
    StatusSource,
    TriggerResult,
    WorkflowParameter,
};
use sqlx::SqlitePool;
use tempfile::TempDir;
use tokio::io::{
    AsyncReadExt,
    AsyncWriteExt,
};
use tokio::sync::{
    mpsc,
    watch,
    Notify,
};
use tokio::time::Instant;

use super::services::correlation_service::{
    CorrelationDeps,
    CorrelationService,
};
use super::services::presenter::Presenter;
use super::services::provider_service::{
    ApplicationsConfig,
    ProviderDeps,
};
use super::{
    FetchResult,
    FetchScheduler,
    ForcedClaim,
    HealthHandle,
    HealthInput,
    MetricsService,
    PipelineService,
    ProviderHealthService,
    ProviderService,
    RefreshDispatcher,
    RefreshManager,
    RefreshMode,
};
use crate::domain::{
    DomainError,
    DomainResult,
    LogCursor,
    LogNode,
    LogRead,
    LogSink,
    Pipeline,
    PipelineRun,
    PipelineStatus,
    Provider,
    ProviderConfig,
    TriggerParams,
};
use crate::event::{
    CoreEvent,
    EventBus,
};
use crate::infrastructure::database::{
    init_database,
    DatabasePool,
    MetricsRepository,
    Repository,
};
use crate::infrastructure::run_logs::LogStore;
use crate::infrastructure::{
    ConfigState,
    HttpClientManager,
    MemoryTokenStore,
    PipedashConfig,
    SqliteConfigBackend,
    TokenStore,
};

pub(crate) struct Gate {
    arrived: Notify,
    open: watch::Sender<bool>,
}

impl Gate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            arrived: Notify::new(),
            open: watch::channel(false).0,
        })
    }

    async fn pass(&self) {
        self.arrived.notify_one();
        let mut open = self.open.subscribe();
        let _ = open.wait_for(|open| *open).await;
    }

    pub(crate) async fn arrived(&self) {
        tokio::time::timeout(Duration::from_secs(10), self.arrived.notified())
            .await
            .expect("nothing reached the gate");
    }

    pub(crate) fn open(&self) {
        self.open.send_replace(true);
    }

    pub(crate) fn close(&self) {
        self.open.send_replace(false);
    }
}

pub(crate) fn pipeline(provider_id: i64, name: &str, status: PipelineStatus) -> Pipeline {
    Pipeline {
        id: format!("stub__{provider_id}__{name}"),
        provider_id,
        provider_type: "stub".to_string(),
        name: name.to_string(),
        status,
        last_run: None,
        last_updated: Utc::now(),
        repository: "acme/app".to_string(),
        branch: None,
        workflow_file: None,
        resource_state: None,
        metadata: HashMap::new(),
        overdue_run: None,
        stuck_queue_run: None,
        typical_duration_seconds: None,
        cadence: None,
        actions: Default::default(),
        correlation: Default::default(),
    }
}

pub(crate) fn stub_run(pipeline_id: &str, number: i64, duration_seconds: i64) -> PipelineRun {
    serde_json::from_value(serde_json::json!({
        "id": format!("{pipeline_id}__{number}"), "pipeline_id": pipeline_id,
        "run_number": number, "status": "success", "started_at": Utc::now(),
        "duration_seconds": duration_seconds, "logs_url": ""
    }))
    .unwrap()
}

pub(crate) fn parameter(name: &str) -> WorkflowParameter {
    serde_json::from_value(serde_json::json!({ "name": name, "type": "string" })).unwrap()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StubLogMode {
    Snapshot,
    Resumable,
    Misbehaving,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StubCursor {
    epoch: u64,
    offset: usize,
}

pub(crate) struct StubProvider {
    pub(crate) provider_id: i64,
    pub(crate) gate: Option<Arc<Gate>>,
    pub(crate) run_gate: Option<Arc<Gate>>,
    pub(crate) parameter_gate: Option<Arc<Gate>>,
    pub(crate) fetches: AtomicUsize,
    pub(crate) run_fetches: AtomicUsize,
    pub(crate) history_fetches: AtomicUsize,
    pub(crate) batch_fetches: AtomicUsize,
    pub(crate) batching: bool,
    pub(crate) parameter_fetches: AtomicUsize,
    pub(crate) pipelines: Mutex<DomainResult<Vec<Pipeline>>>,
    pub(crate) runs: Mutex<Vec<PipelineRun>>,
    pub(crate) failing_histories: Mutex<Vec<String>>,
    pub(crate) run_response: Mutex<Option<DomainResult<PipelineRun>>>,
    pub(crate) force_cancel_rejected: AtomicBool,
    pub(crate) cancelled: Mutex<Option<Vec<i64>>>,
    cancel_gates: HashMap<i64, Arc<Gate>>,
    cancels_in_flight: AtomicUsize,
    cancels_peak: AtomicUsize,
    pub(crate) run_action_result: Mutex<DomainResult<()>>,
    pub(crate) rerun_jobs: Mutex<Vec<String>>,
    pub(crate) parameters: Mutex<DomainResult<Vec<WorkflowParameter>>>,
    pub(crate) rate_limit: Mutex<Option<RateLimit>>,
    pub(crate) rate_limit_gate: Option<Arc<Gate>>,
    pub(crate) rate_limit_checks: AtomicUsize,
    pub(crate) capabilities: PluginCapabilities,
    pub(crate) source: Option<StatusSource>,
    pub(crate) health: Mutex<DomainResult<Vec<ComponentHealth>>>,
    pub(crate) health_gate: Option<Arc<Gate>>,
    pub(crate) health_checks: AtomicUsize,
    pub(crate) log_nodes: Mutex<Vec<LogNode>>,
    pub(crate) log_chunks: Mutex<Vec<Bytes>>,
    pub(crate) log_failure: Mutex<Option<DomainError>>,
    pub(crate) log_nodes_failure: Mutex<Option<DomainError>>,
    pub(crate) log_gate: Option<Arc<Gate>>,
    pub(crate) log_nodes_gate: Option<Arc<Gate>>,
    pub(crate) log_reads: AtomicUsize,
    pub(crate) log_node_fetches: AtomicUsize,
    pub(crate) log_tree_version: u32,
    pub(crate) log_mode: Mutex<StubLogMode>,
    pub(crate) log_epoch: AtomicU64,
    pub(crate) log_requests: Mutex<Vec<Option<LogCursor>>>,
    pub(crate) history_policy: pipedash_plugin_api::RunHistoryPolicy,
    pub(crate) hosts: Vec<String>,
    pub(crate) commit: Mutex<Option<CommitInfo>>,
    pub(crate) changes: Mutex<Vec<ChangedFile>>,
    pub(crate) provenance: Mutex<Option<Provenance>>,
    pub(crate) comparison: Mutex<Option<CommitComparison>>,
    pub(crate) commit_calls: AtomicUsize,
    pub(crate) change_calls: AtomicUsize,
    pub(crate) provenance_calls: AtomicUsize,
    pub(crate) source_gate: Option<Arc<Gate>>,
    pub(crate) registry_login: Mutex<Option<pipedash_plugin_api::RegistryAuth>>,
    pub(crate) trigger_result: Mutex<DomainResult<TriggerResult>>,
}

impl StubProvider {
    pub(crate) fn new(provider_id: i64) -> Self {
        Self {
            provider_id,
            gate: None,
            run_gate: None,
            parameter_gate: None,
            fetches: AtomicUsize::new(0),
            run_fetches: AtomicUsize::new(0),
            history_fetches: AtomicUsize::new(0),
            batch_fetches: AtomicUsize::new(0),
            batching: false,
            parameter_fetches: AtomicUsize::new(0),
            pipelines: Mutex::new(Ok(vec![pipeline(
                provider_id,
                "web",
                PipelineStatus::Success,
            )])),
            runs: Mutex::new(Vec::new()),
            failing_histories: Mutex::new(Vec::new()),
            run_response: Mutex::new(None),
            force_cancel_rejected: AtomicBool::new(false),
            cancelled: Mutex::new(None),
            cancel_gates: HashMap::new(),
            cancels_in_flight: AtomicUsize::new(0),
            cancels_peak: AtomicUsize::new(0),
            run_action_result: Mutex::new(Err(DomainError::NotSupported("stub".to_string()))),
            rerun_jobs: Mutex::new(Vec::new()),
            parameters: Mutex::new(Ok(vec![parameter("branch")])),
            rate_limit: Mutex::new(None),
            rate_limit_gate: None,
            rate_limit_checks: AtomicUsize::new(0),
            capabilities: PluginCapabilities::default(),
            source: None,
            health: Mutex::new(Ok(Vec::new())),
            health_gate: None,
            health_checks: AtomicUsize::new(0),
            log_nodes: Mutex::new(Vec::new()),
            log_chunks: Mutex::new(Vec::new()),
            log_failure: Mutex::new(None),
            log_nodes_failure: Mutex::new(None),
            log_gate: None,
            log_nodes_gate: None,
            log_reads: AtomicUsize::new(0),
            log_node_fetches: AtomicUsize::new(0),
            log_tree_version: 0,
            log_mode: Mutex::new(StubLogMode::Snapshot),
            log_epoch: AtomicU64::new(0),
            log_requests: Mutex::new(Vec::new()),
            history_policy: pipedash_plugin_api::RunHistoryPolicy::default(),
            hosts: Vec::new(),
            commit: Mutex::new(None),
            changes: Mutex::new(Vec::new()),
            provenance: Mutex::new(None),
            comparison: Mutex::new(None),
            commit_calls: AtomicUsize::new(0),
            change_calls: AtomicUsize::new(0),
            provenance_calls: AtomicUsize::new(0),
            source_gate: None,
            registry_login: Mutex::new(None),
            trigger_result: Mutex::new(Err(DomainError::NotSupported("stub".to_string()))),
        }
    }

    pub(crate) fn gated(mut self, gate: &Arc<Gate>) -> Self {
        self.gate = Some(Arc::clone(gate));
        self
    }

    pub(crate) fn run_gated(mut self, gate: &Arc<Gate>) -> Self {
        self.run_gate = Some(Arc::clone(gate));
        self
    }

    pub(crate) fn parameter_gated(mut self, gate: &Arc<Gate>) -> Self {
        self.parameter_gate = Some(Arc::clone(gate));
        self
    }

    pub(crate) fn cancel_gated(mut self, run_number: i64, gate: &Arc<Gate>) -> Self {
        self.cancel_gates.insert(run_number, Arc::clone(gate));
        self
    }

    pub(crate) fn cancels_in_flight(&self) -> usize {
        self.cancels_in_flight.load(Ordering::SeqCst)
    }

    pub(crate) fn cancels_peak(&self) -> usize {
        self.cancels_peak.load(Ordering::SeqCst)
    }

    pub(crate) fn rate_limit_gated(mut self, gate: &Arc<Gate>) -> Self {
        self.rate_limit_gate = Some(Arc::clone(gate));
        self
    }

    pub(crate) fn rate_limit_check_count(&self) -> usize {
        self.rate_limit_checks.load(Ordering::SeqCst)
    }

    pub(crate) fn bounded_history(mut self) -> Self {
        self.history_policy = pipedash_plugin_api::RunHistoryPolicy {
            bounded: true,
            order: pipedash_plugin_api::RunHistoryOrder::StartedAt,
            tracks_overdue: false,
        };
        self
    }

    pub(crate) fn retaining_run_history(mut self) -> Self {
        self.capabilities.retains_run_history = true;
        self
    }

    pub(crate) fn returning(self, pipelines: Vec<Pipeline>) -> Self {
        *self.pipelines.lock().unwrap() = Ok(pipelines);
        self
    }

    pub(crate) fn failing(self, error: DomainError) -> Self {
        *self.pipelines.lock().unwrap() = Err(error);
        self
    }

    pub(crate) fn with_runs(self, runs: Vec<PipelineRun>) -> Self {
        *self.runs.lock().unwrap() = runs;
        self
    }

    pub(crate) fn batching(mut self) -> Self {
        self.batching = true;
        self
    }

    pub(crate) fn history_fetch_count(&self) -> usize {
        self.history_fetches.load(Ordering::SeqCst)
    }

    pub(crate) fn batch_fetch_count(&self) -> usize {
        self.batch_fetches.load(Ordering::SeqCst)
    }

    pub(crate) fn set_pipelines(&self, pipelines: Vec<Pipeline>) {
        *self.pipelines.lock().unwrap() = Ok(pipelines);
    }

    pub(crate) fn fetch_count(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }

    pub(crate) fn with_source(mut self, source: StatusSource) -> Self {
        self.source = Some(source);
        self
    }

    pub(crate) fn health_gated(mut self, gate: &Arc<Gate>) -> Self {
        self.health_gate = Some(Arc::clone(gate));
        self
    }

    pub(crate) fn set_health(&self, health: DomainResult<Vec<ComponentHealth>>) {
        *self.health.lock().unwrap() = health;
    }

    pub(crate) fn health_check_count(&self) -> usize {
        self.health_checks.load(Ordering::SeqCst)
    }

    pub(crate) fn with_logs(mut self, nodes: Vec<LogNode>, chunks: &[&str]) -> Self {
        self.capabilities.logs = true;
        *self.log_nodes.lock().unwrap() = nodes;
        *self.log_chunks.lock().unwrap() = chunks
            .iter()
            .map(|chunk| Bytes::copy_from_slice(chunk.as_bytes()))
            .collect();
        self
    }

    pub(crate) fn log_gated(mut self, gate: &Arc<Gate>) -> Self {
        self.log_gate = Some(Arc::clone(gate));
        self
    }

    pub(crate) fn log_nodes_gated(mut self, gate: &Arc<Gate>) -> Self {
        self.log_nodes_gate = Some(Arc::clone(gate));
        self
    }

    pub(crate) fn log_read_count(&self) -> usize {
        self.log_reads.load(Ordering::SeqCst)
    }

    pub(crate) fn log_node_fetch_count(&self) -> usize {
        self.log_node_fetches.load(Ordering::SeqCst)
    }

    pub(crate) fn with_log_mode(self, mode: StubLogMode) -> Self {
        *self.log_mode.lock().unwrap() = mode;
        self
    }

    pub(crate) fn append_log(&self, text: &str) {
        self.log_chunks
            .lock()
            .unwrap()
            .push(Bytes::copy_from_slice(text.as_bytes()));
    }

    pub(crate) fn replace_log(&self, text: &str) {
        self.log_epoch.fetch_add(1, Ordering::SeqCst);
        *self.log_chunks.lock().unwrap() = vec![Bytes::copy_from_slice(text.as_bytes())];
    }

    pub(crate) fn log_requests(&self) -> Vec<Option<LogCursor>> {
        self.log_requests.lock().unwrap().clone()
    }

    pub(crate) fn with_source_hosts(mut self, hosts: &[&str]) -> Self {
        self.hosts = hosts.iter().map(|host| host.to_string()).collect();
        self
    }

    pub(crate) fn with_commit(self, commit: CommitInfo) -> Self {
        *self.commit.lock().unwrap() = Some(commit);
        self
    }

    pub(crate) fn with_changes(self, changes: Vec<ChangedFile>) -> Self {
        *self.changes.lock().unwrap() = changes;
        self
    }

    pub(crate) fn with_provenance(self, provenance: Provenance) -> Self {
        *self.provenance.lock().unwrap() = Some(provenance);
        self
    }

    pub(crate) fn source_gated(mut self, gate: &Arc<Gate>) -> Self {
        self.source_gate = Some(Arc::clone(gate));
        self
    }

    pub(crate) fn with_registry_auth(self, auth: pipedash_plugin_api::RegistryAuth) -> Self {
        *self.registry_login.lock().unwrap() = Some(auth);
        self
    }

    pub(crate) fn with_comparison(self, comparison: CommitComparison) -> Self {
        *self.comparison.lock().unwrap() = Some(comparison);
        self
    }
}

#[async_trait]
impl Provider for StubProvider {
    async fn fetch_pipelines(&self) -> DomainResult<Vec<Pipeline>> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.gate {
            gate.pass().await;
        }
        self.pipelines.lock().unwrap().clone()
    }

    async fn fetch_run_history(
        &self, pipeline_id: &str, limit: usize,
    ) -> DomainResult<Vec<PipelineRun>> {
        self.history_fetches.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.run_gate {
            gate.pass().await;
        }
        if self
            .failing_histories
            .lock()
            .unwrap()
            .iter()
            .any(|id| id == pipeline_id)
        {
            return Err(DomainError::NetworkError(pipeline_id.to_string()));
        }
        Ok(self
            .runs
            .lock()
            .unwrap()
            .iter()
            .take(limit)
            .cloned()
            .collect())
    }

    async fn fetch_recent_runs(
        &self, pipeline_ids: &[String], _limit: usize,
    ) -> DomainResult<HashMap<String, Vec<PipelineRun>>> {
        if !self.batching {
            return Err(DomainError::NotSupported("stub".to_string()));
        }
        self.batch_fetches.fetch_add(1, Ordering::SeqCst);
        let runs = self.runs.lock().unwrap().clone();
        Ok(pipeline_ids
            .iter()
            .map(|id| (id.clone(), runs.clone()))
            .collect())
    }

    async fn fetch_run_details(
        &self, pipeline_id: &str, run_number: i64,
    ) -> DomainResult<PipelineRun> {
        self.run_fetches.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.run_gate {
            gate.pass().await;
        }
        if let Some(response) = self.run_response.lock().unwrap().clone() {
            return response;
        }
        self.runs
            .lock()
            .unwrap()
            .iter()
            .find(|run| run.pipeline_id == pipeline_id && run.run_number == run_number)
            .cloned()
            .ok_or_else(|| DomainError::PipelineNotFound(pipeline_id.to_string()))
    }

    async fn trigger_pipeline(&self, _params: TriggerParams) -> DomainResult<TriggerResult> {
        self.trigger_result.lock().unwrap().clone()
    }

    async fn cancel_run(&self, _pipeline_id: &str, run_number: i64) -> DomainResult<()> {
        let in_flight = self.cancels_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.cancels_peak.fetch_max(in_flight, Ordering::SeqCst);
        if let Some(gate) = self.cancel_gates.get(&run_number) {
            gate.pass().await;
        }
        self.cancels_in_flight.fetch_sub(1, Ordering::SeqCst);
        match self.cancelled.lock().unwrap().as_mut() {
            Some(cancelled) if run_number != 13 => {
                cancelled.push(run_number);
                Ok(())
            }
            Some(_) => Err(DomainError::PermissionDenied(
                "run 13 is locked".to_string(),
            )),
            None => Err(DomainError::NotSupported("stub".to_string())),
        }
    }

    async fn force_cancel_run(&self, _pipeline_id: &str, _run_number: i64) -> DomainResult<()> {
        if self.force_cancel_rejected.load(Ordering::SeqCst) {
            return Err(DomainError::PermissionDenied(
                "force cancellation refused".to_string(),
            ));
        }
        Ok(())
    }

    async fn review_run(
        &self, _pipeline_id: &str, _run_number: i64, _decision: pipedash_plugin_api::ReviewDecision,
    ) -> DomainResult<()> {
        self.run_action_result.lock().unwrap().clone()
    }

    async fn rerun_failed_jobs(&self, _pipeline_id: &str, _run_number: i64) -> DomainResult<()> {
        self.run_action_result.lock().unwrap().clone()
    }

    async fn rerun_job(
        &self, _pipeline_id: &str, _run_number: i64, job_id: &str,
    ) -> DomainResult<()> {
        self.rerun_jobs.lock().unwrap().push(job_id.to_string());
        self.run_action_result.lock().unwrap().clone()
    }

    async fn rerun_run(&self, _pipeline_id: &str, _run_number: i64) -> DomainResult<()> {
        self.run_action_result.lock().unwrap().clone()
    }

    async fn enable_pipeline(&self, _pipeline_id: &str) -> DomainResult<()> {
        Err(DomainError::NotSupported("stub".to_string()))
    }

    async fn get_workflow_parameters(
        &self, _workflow_id: &str,
    ) -> DomainResult<Vec<WorkflowParameter>> {
        self.parameter_fetches.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.parameter_gate {
            gate.pass().await;
        }
        self.parameters.lock().unwrap().clone()
    }

    async fn fetch_rate_limit(&self) -> DomainResult<Option<RateLimit>> {
        self.rate_limit_checks.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.rate_limit_gate {
            gate.pass().await;
        }
        Ok(self.rate_limit.lock().unwrap().clone())
    }

    fn capabilities(&self) -> &PluginCapabilities {
        &self.capabilities
    }

    fn status_source(&self) -> Option<&StatusSource> {
        self.source.as_ref()
    }

    fn run_history_policy(&self) -> pipedash_plugin_api::RunHistoryPolicy {
        self.history_policy
    }

    fn can_archive_run(&self, _pipeline: &Pipeline, run: &PipelineRun) -> bool {
        self.history_policy.bounded
            && run.metadata.get("archivable") == Some(&serde_json::Value::Bool(true))
            && !matches!(
                run.status,
                PipelineStatus::Running | PipelineStatus::Pending
            )
    }

    async fn check_health(&self) -> DomainResult<Vec<ComponentHealth>> {
        self.health_checks.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.health_gate {
            gate.pass().await;
        }
        self.health.lock().unwrap().clone()
    }

    fn log_tree_version(&self) -> u32 {
        self.log_tree_version
    }

    async fn fetch_log_nodes(&self, _run: &PipelineRun) -> DomainResult<Vec<LogNode>> {
        self.log_node_fetches.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.log_nodes_gate {
            gate.pass().await;
        }
        if let Some(failure) = self
            .log_nodes_failure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return Err(failure);
        }
        Ok(self.log_nodes.lock().unwrap().clone())
    }

    async fn read_log(
        &self, _run: &PipelineRun, _node_id: &str, from: Option<&LogCursor>, sink: &mut LogSink,
    ) -> DomainResult<LogRead> {
        self.log_reads.fetch_add(1, Ordering::SeqCst);
        self.log_requests.lock().unwrap().push(from.cloned());
        if let Some(gate) = &self.log_gate {
            gate.pass().await;
        }
        let failure = self.log_failure.lock().unwrap().clone();
        if let Some(failure) = failure {
            return Err(failure);
        }
        let provider_error =
            |e: pipedash_plugin_api::PluginError| DomainError::ProviderError(e.to_string());
        let chunks = self.log_chunks.lock().unwrap().clone();
        let mode = *self.log_mode.lock().unwrap();
        if mode == StubLogMode::Snapshot {
            for chunk in chunks {
                sink.write(chunk).await.map_err(provider_error)?;
            }

            return Ok(LogRead::replace(None));
        }

        let all = chunks.concat();
        let epoch = self.log_epoch.load(Ordering::SeqCst);
        let next = LogCursor::new(&StubCursor {
            epoch,
            offset: all.len(),
        })
        .map_err(provider_error)?;
        if mode == StubLogMode::Misbehaving {
            sink.write(Bytes::from(all)).await.map_err(provider_error)?;

            return Ok(LogRead::append(next));
        }
        let continued = from
            .and_then(LogCursor::parse::<StubCursor>)
            .filter(|cursor| cursor.epoch == epoch && cursor.offset <= all.len());
        match (from, continued) {
            (Some(_), Some(cursor)) => {
                sink.write(Bytes::copy_from_slice(&all[cursor.offset..]))
                    .await
                    .map_err(provider_error)?;

                Ok(LogRead::append(next))
            }
            (Some(_), None) => {
                sink.restart().map_err(provider_error)?;
                sink.write(Bytes::from(all)).await.map_err(provider_error)?;

                Ok(LogRead::replace(Some(next)))
            }
            (None, _) => {
                sink.write(Bytes::from(all)).await.map_err(provider_error)?;

                Ok(LogRead::replace(Some(next)))
            }
        }
    }

    fn source_hosts(&self, _config: &HashMap<String, String>) -> Vec<String> {
        self.hosts.clone()
    }

    async fn resolve_commit(&self, _repo: &RepoId, _rev: &str) -> DomainResult<CommitInfo> {
        self.commit_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.source_gate {
            gate.pass().await;
        }
        self.commit
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| DomainError::NotSupported("stub".to_string()))
    }

    async fn compare_commits(
        &self, _repo: &RepoId, _base: &CommitSha, _head: &CommitSha,
    ) -> DomainResult<CommitComparison> {
        self.comparison
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| DomainError::NotSupported("stub".to_string()))
    }

    async fn commit_changes(
        &self, _repo: &RepoId, _sha: &CommitSha,
    ) -> DomainResult<Vec<ChangedFile>> {
        self.change_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.source_gate {
            gate.pass().await;
        }
        Ok(self.changes.lock().unwrap().clone())
    }

    async fn registry_auth(
        &self, _host: &str,
    ) -> DomainResult<Option<pipedash_plugin_api::RegistryAuth>> {
        Ok(self.registry_login.lock().unwrap().clone())
    }

    async fn artifact_provenance(
        &self, _repository: &pipedash_plugin_api::ArtifactRepository,
        _digest: &pipedash_plugin_api::Digest,
    ) -> DomainResult<Option<Provenance>> {
        self.provenance_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.provenance.lock().unwrap().clone())
    }
}

#[derive(Default)]
pub(crate) struct StubFactory {
    queued: Mutex<HashMap<i64, Vec<Arc<StubProvider>>>>,
    built: Mutex<HashMap<i64, usize>>,
    tokens: Mutex<HashMap<i64, String>>,
    reserved: Mutex<HashSet<String>>,
    failure: Mutex<Option<(usize, DomainError)>>,
}

impl StubFactory {
    pub(crate) fn queue(&self, provider: StubProvider) -> Arc<StubProvider> {
        let provider = Arc::new(provider);
        self.queued
            .lock()
            .unwrap()
            .entry(provider.provider_id)
            .or_default()
            .push(Arc::clone(&provider));
        provider
    }

    pub(crate) fn reserve(&self, name: &str) {
        self.reserved.lock().unwrap().insert(name.to_string());
    }

    pub(crate) fn release(&self, name: &str) {
        self.reserved.lock().unwrap().remove(name);
    }

    pub(crate) fn fail_next_build(&self, error: DomainError) {
        self.fail_build_after(0, error);
    }

    pub(crate) fn fail_build_after(&self, builds: usize, error: DomainError) {
        *self.failure.lock().unwrap() = Some((builds, error));
    }

    pub(crate) fn provide(&self, config: &ProviderConfig) -> DomainResult<Arc<dyn Provider>> {
        let failing = {
            let mut failure = self.failure.lock().unwrap();
            match failure.take() {
                Some((0, error)) => Some(error),
                Some((builds, error)) => {
                    *failure = Some((builds - 1, error));
                    None
                }
                None => None,
            }
        };
        if let Some(error) = failing {
            return Err(error);
        }
        if self.reserved.lock().unwrap().contains(&config.name) {
            return Err(DomainError::ConcurrentModification(format!(
                "Stub provider {} is still being registered",
                config.name
            )));
        }
        let id = config.id.unwrap_or(0);
        self.tokens.lock().unwrap().insert(id, config.token.clone());
        let mut built = self.built.lock().unwrap();
        let index = built.entry(id).or_default();
        let queued = self.queued.lock().unwrap();
        let provider = match queued.get(&id) {
            Some(providers) => Arc::clone(&providers[(*index).min(providers.len() - 1)]),
            None => Arc::new(StubProvider::new(id)),
        };
        *index += 1;

        Ok(provider)
    }

    pub(crate) fn token_of(&self, id: i64) -> Option<String> {
        self.tokens.lock().unwrap().get(&id).cloned()
    }
}

#[derive(Default)]
pub(crate) struct FailOnceTokenStore {
    inner: MemoryTokenStore,
    fail_next_store: AtomicBool,
    fail_next_delete: AtomicBool,
    delete_gate: Mutex<Option<Arc<Gate>>>,
}

impl FailOnceTokenStore {
    pub(crate) fn fail_next_store(&self) {
        self.fail_next_store.store(true, Ordering::SeqCst);
    }

    pub(crate) fn fail_next_delete(&self) {
        self.fail_next_delete.store(true, Ordering::SeqCst);
    }

    pub(crate) fn gate_delete(&self, gate: Arc<Gate>) {
        *self.delete_gate.lock().unwrap() = Some(gate);
    }
}

#[async_trait]
impl TokenStore for FailOnceTokenStore {
    async fn store_token(&self, provider_id: i64, token: &str) -> DomainResult<()> {
        if self.fail_next_store.swap(false, Ordering::SeqCst) {
            return Err(DomainError::DatabaseError(
                "token store unavailable".to_string(),
            ));
        }
        self.inner.store_token(provider_id, token).await
    }

    async fn get_token(&self, provider_id: i64) -> DomainResult<String> {
        self.inner.get_token(provider_id).await
    }

    async fn delete_token(&self, provider_id: i64) -> DomainResult<()> {
        if self.fail_next_delete.swap(false, Ordering::SeqCst) {
            return Err(DomainError::DatabaseError(
                "token deletion unavailable".into(),
            ));
        }
        let gate = self.delete_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.pass().await;
        }
        self.inner.delete_token(provider_id).await
    }

    async fn get_all_tokens(&self) -> DomainResult<HashMap<i64, String>> {
        self.inner.get_all_tokens().await
    }
}

#[derive(Default)]
pub(crate) struct RecordingBus {
    events: Mutex<Vec<CoreEvent>>,
}

impl RecordingBus {
    pub(crate) fn events(&self) -> Vec<CoreEvent> {
        self.events.lock().unwrap().clone()
    }

    pub(crate) fn names(&self) -> Vec<&'static str> {
        self.events().iter().map(CoreEvent::event_name).collect()
    }

    pub(crate) fn count(&self, name: &str) -> usize {
        self.names().iter().filter(|event| **event == name).count()
    }

    pub(crate) async fn wait_for(&self, what: &str, found: impl Fn(&[CoreEvent]) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !found(&self.events()) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[async_trait]
impl EventBus for RecordingBus {
    async fn emit(&self, event: CoreEvent) {
        self.events.lock().unwrap().push(event);
    }

    async fn emit_to(&self, _target: &str, event: CoreEvent) {
        self.events.lock().unwrap().push(event);
    }
}

#[derive(Default)]
pub(crate) struct CommitHook {
    gate: Mutex<Option<Arc<Gate>>>,
    failure: Mutex<Option<DomainError>>,
}

impl CommitHook {
    pub(crate) fn pause(&self, gate: Arc<Gate>) {
        *self.gate.lock().unwrap() = Some(gate);
    }

    pub(crate) fn fail_after_pause(&self, error: DomainError) {
        *self.failure.lock().unwrap() = Some(error);
    }
}

struct HookedApplications {
    inner: Arc<CorrelationService>,
    hook: Arc<CommitHook>,
}

#[async_trait]
impl ApplicationsConfig for HookedApplications {
    async fn check(&self, loaded: &PipedashConfig) -> DomainResult<()> {
        self.inner.check(loaded).await
    }

    async fn commit(&self, loaded: &PipedashConfig) -> DomainResult<()> {
        let gate = self.hook.gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.pass().await;
        }
        let failure = self.hook.failure.lock().unwrap().take();
        if let Some(error) = failure {
            return Err(error);
        }

        self.inner.commit(loaded).await
    }

    async fn announce(&self) {
        self.inner.announce().await;
    }

    async fn failed(&self, message: String) {
        self.inner.failed(message).await;
    }

    async fn provider_removed(&self, provider_id: i64) {
        self.inner.provider_removed(provider_id).await;
    }
}

pub(crate) struct Harness {
    pub(crate) _temp_dir: TempDir,
    pub(crate) token_store: Arc<FailOnceTokenStore>,
    pub(crate) pool: SqlitePool,
    pub(crate) repository: Arc<Repository>,
    pub(crate) bus: Arc<RecordingBus>,
    pub(crate) scheduler: Arc<FetchScheduler>,
    pub(crate) health: HealthHandle,
    pub(crate) health_service: Option<Arc<ProviderHealthService>>,
    pub(crate) config_state: Arc<ConfigState>,
    health_inputs: Option<Mutex<mpsc::UnboundedReceiver<HealthInput>>>,
    pub(crate) provider_service: Arc<ProviderService>,
    pub(crate) pipeline_service: Arc<PipelineService>,
    pub(crate) presenter: Arc<Presenter>,
    pub(crate) refresh_manager: Arc<RefreshManager>,
    pub(crate) metrics: Option<Arc<MetricsService>>,
    pub(crate) log_store: Arc<LogStore>,
    pub(crate) log_service: Arc<super::LogService>,
    pub(crate) correlation_service: Arc<CorrelationService>,
    pub(crate) commit_hook: Arc<CommitHook>,
    pub(crate) stubs: Arc<StubFactory>,
    clock: AtomicU64,
    names: AtomicU64,
}

impl Harness {
    pub(crate) async fn new() -> Self {
        Self::build(true, false, false).await
    }

    pub(crate) async fn with_metrics() -> Self {
        Self::build(true, true, false).await
    }

    pub(crate) async fn with_real_plugins() -> Self {
        Self::build(false, false, false).await
    }

    pub(crate) async fn with_health() -> Self {
        Self::build(true, false, true).await
    }

    async fn build(stubbed: bool, metrics: bool, actor: bool) -> Self {
        let temp_dir = TempDir::new().unwrap();
        let pool = init_database(temp_dir.path().join("harness.db"))
            .await
            .unwrap();
        let token_store = Arc::new(FailOnceTokenStore::default());
        let repository = Arc::new(Repository::new(
            Arc::new(SqliteConfigBackend::new(pool.clone())),
            DatabasePool::Sqlite(pool.clone()),
            token_store.clone(),
        ));
        let bus = Arc::new(RecordingBus::default());
        let metrics = metrics.then(|| {
            Arc::new(MetricsService::new(
                Arc::new(MetricsRepository::new_from_pool(DatabasePool::Sqlite(
                    pool.clone(),
                ))),
                bus.clone(),
            ))
        });
        let scheduler = Arc::new(FetchScheduler::default());
        let (health, receivers) = HealthHandle::channel();
        let (dispatcher, commands) = RefreshDispatcher::channel();
        let (mode_tx, mode_rx) = watch::channel(RefreshMode::Active);
        let stubs = Arc::new(StubFactory::default());
        let http = Arc::new(HttpClientManager::new().unwrap());
        let correlation_http = Arc::clone(&http);
        let plugin_registry = plugins::registry();
        let config_state = ConfigState::from_config(
            PipedashConfig::default(),
            temp_dir.path().join("config.toml"),
            token_store.clone(),
            Arc::clone(&plugin_registry),
        );
        config_state.attach_health(health.clone());

        let log_store = LogStore::open(temp_dir.path().join("run-logs"), u64::MAX)
            .await
            .unwrap();
        let mut provider_service = ProviderService::new(
            ProviderDeps {
                repository: Arc::clone(&repository),
                http_client_manager: Arc::clone(&http),
                config_state: Arc::clone(&config_state),
                log_store: Arc::clone(&log_store),
                plugin_registry: Arc::clone(&plugin_registry),
            },
            bus.clone(),
            Arc::clone(&scheduler),
            health.clone(),
            dispatcher,
        );
        if stubbed {
            let stubs = Arc::clone(&stubs);
            provider_service = provider_service
                .with_provider_factory(Arc::new(move |config| stubs.provide(config)));
        }
        let provider_service = Arc::new(provider_service);
        let (health_service, health_inputs) = if actor {
            let service = ProviderHealthService::new(
                receivers,
                Arc::clone(&provider_service),
                http,
                bus.clone(),
                Arc::clone(&config_state),
                mode_tx.subscribe(),
            );
            (Some(Arc::new(service)), None)
        } else {
            (None, Some(Mutex::new(receivers.inputs)))
        };
        let presenter = Arc::new(Presenter::new(
            Arc::clone(&plugin_registry),
            Arc::clone(&provider_service),
        ));
        let pipeline_service = Arc::new(PipelineService::new(
            Arc::clone(&repository),
            Arc::clone(&provider_service),
            metrics.clone(),
            bus.clone(),
            mode_rx,
            Arc::clone(&presenter),
        ));
        let refresh_manager = Arc::new(RefreshManager::new(
            Arc::clone(&pipeline_service),
            metrics.clone(),
            mode_tx,
            commands,
        ));
        let log_service = Arc::new(super::LogService::new(
            Arc::clone(&log_store),
            Arc::clone(&provider_service),
            Arc::clone(&repository),
            bus.clone(),
            Arc::clone(&presenter),
        ));
        let correlation_service = CorrelationService::new(CorrelationDeps {
            repository: Arc::clone(&repository),
            provider_service: Arc::clone(&provider_service),
            pipeline_service: Arc::clone(&pipeline_service),
            log_service: Arc::clone(&log_service),
            config_state: Arc::clone(&config_state),
            event_bus: bus.clone(),
            presenter: Arc::clone(&presenter),
            http: correlation_http,
            event_interval: None,
        });
        let commit_hook = Arc::new(CommitHook::default());
        provider_service.set_applications(Arc::new(HookedApplications {
            inner: correlation_service.clone(),
            hook: Arc::clone(&commit_hook),
        }));

        Self {
            _temp_dir: temp_dir,
            token_store,
            pool,
            repository,
            bus,
            scheduler,
            health,
            health_service,
            config_state,
            health_inputs,
            provider_service,
            pipeline_service,
            presenter,
            refresh_manager,
            metrics,
            log_store,
            log_service,
            correlation_service,
            commit_hook,
            stubs,
            clock: AtomicU64::new(0),
            names: AtomicU64::new(0),
        }
    }

    pub(crate) async fn start(&self) {
        self.refresh_manager.start().await;
    }

    pub(crate) fn config(&self, name: &str, refresh_interval: i64) -> ProviderConfig {
        ProviderConfig {
            id: None,
            name: name.to_string(),
            provider_type: "stub".to_string(),
            token: "token".to_string(),
            config: HashMap::new(),
            refresh_interval,
            version: None,
        }
    }

    pub(crate) async fn add_provider(&self, name: &str) -> i64 {
        self.repository
            .add_provider(&self.config(name, 30))
            .await
            .unwrap()
    }

    pub(crate) async fn add_stub(
        &self, build: impl FnOnce(i64) -> StubProvider,
    ) -> (i64, Arc<StubProvider>) {
        self.add_stub_every(30, build).await
    }

    pub(crate) async fn add_stub_every(
        &self, refresh_interval: i64, build: impl FnOnce(i64) -> StubProvider,
    ) -> (i64, Arc<StubProvider>) {
        let name = format!("stub-{}", self.names.fetch_add(1, Ordering::SeqCst));
        self.stubs.reserve(&name);
        let id = self
            .repository
            .add_provider(&self.config(&name, refresh_interval))
            .await
            .unwrap();
        let stub = self.stubs.queue(build(id));
        self.stubs.release(&name);

        (id, stub)
    }

    pub(crate) async fn spawn_fetch(&self, id: i64) -> tokio::task::JoinHandle<FetchResult> {
        let lease = self.provider_service.acquire(id).await.unwrap();
        let offset = self.clock.fetch_add(60, Ordering::SeqCst) + 60;
        let ForcedClaim::Claimed(claim) = self.scheduler.claim_forced(
            id,
            lease.generation,
            Instant::now() + Duration::from_secs(offset),
        ) else {
            panic!("expected a fresh claim for provider {id}");
        };
        let service = Arc::clone(&self.pipeline_service);

        tokio::spawn(async move {
            service
                .fetch_provider(claim, super::ClaimKind::Forced)
                .await
        })
    }

    pub(crate) async fn fetch_directly(&self, id: i64) -> FetchResult {
        self.spawn_fetch(id).await.await.unwrap()
    }

    pub(crate) fn health_inputs(&self) -> Vec<HealthInput> {
        let Some(inputs) = &self.health_inputs else {
            return Vec::new();
        };
        let mut inputs = inputs.lock().unwrap();
        std::iter::from_fn(|| inputs.try_recv().ok()).collect()
    }

    pub(crate) async fn cached_names(&self, id: i64) -> Vec<String> {
        let mut names: Vec<String> = self
            .repository
            .get_cached_pipelines(Some(id))
            .await
            .unwrap()
            .into_iter()
            .map(|pipeline| pipeline.name)
            .collect();
        names.sort();
        names
    }
}

#[derive(Debug, Clone)]
pub(crate) struct FeedRequest {
    pub(crate) path: String,
    pub(crate) if_none_match: Option<String>,
    pub(crate) accept: Option<String>,
    pub(crate) at: Instant,
}

struct StubResponse {
    status: u16,
    body: Vec<u8>,
    headers: Vec<(String, String)>,
}

struct StubState {
    response: StubResponse,
    etag: Option<String>,
    gate: Option<Arc<Gate>>,
    requests: Vec<FeedRequest>,
    delay: Duration,
}

pub(crate) struct FeedStub {
    pub(crate) base_url: String,
    state: Arc<Mutex<StubState>>,
}

impl FeedStub {
    pub(crate) async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(StubState {
            response: StubResponse {
                status: 200,
                body: statuspage_body(&[("web", "operational")], serde_json::json!([]))
                    .to_string()
                    .into_bytes(),
                headers: Vec::new(),
            },
            etag: None,
            gate: None,
            requests: Vec::new(),
            delay: Duration::ZERO,
        }));
        let shared = Arc::clone(&state);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(serve_feed(stream, Arc::clone(&shared)));
            }
        });

        Self { base_url, state }
    }

    pub(crate) fn feed_url(&self) -> reqwest::Url {
        reqwest::Url::parse(&format!("{}/api/v2/summary.json", self.base_url)).unwrap()
    }

    pub(crate) fn respond(&self, status: u16, body: impl Into<Vec<u8>>) {
        let mut state = self.state.lock().unwrap();
        state.response = StubResponse {
            status,
            body: body.into(),
            headers: Vec::new(),
        };
    }

    pub(crate) fn respond_json(&self, body: serde_json::Value) {
        self.respond(200, body.to_string());
    }

    pub(crate) fn with_header(&self, name: &str, value: &str) {
        self.state
            .lock()
            .unwrap()
            .response
            .headers
            .push((name.to_string(), value.to_string()));
    }

    pub(crate) fn set_etag(&self, etag: Option<&str>) {
        self.state.lock().unwrap().etag = etag.map(str::to_string);
    }

    pub(crate) fn set_gate(&self, gate: Option<&Arc<Gate>>) {
        self.state.lock().unwrap().gate = gate.map(Arc::clone);
    }

    pub(crate) fn delay_responses(&self, delay: Duration) {
        self.state.lock().unwrap().delay = delay;
    }

    pub(crate) fn requests(&self) -> Vec<FeedRequest> {
        self.state.lock().unwrap().requests.clone()
    }

    pub(crate) fn request_count(&self) -> usize {
        self.state.lock().unwrap().requests.len()
    }
}

async fn serve_feed(mut stream: tokio::net::TcpStream, state: Arc<Mutex<StubState>>) {
    let mut request = Vec::new();
    let mut buffer = [0; 4096];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(count) => request.extend_from_slice(&buffer[..count]),
        }
    }
    let head = String::from_utf8_lossy(&request).to_string();
    let mut lines = head.lines();
    let path = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or_default()
        .to_string();
    let header = |name: &str| {
        head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case(name)
                .then(|| value.trim().to_string())
        })
    };
    let if_none_match = header("if-none-match");
    let (gate, delay) = {
        let mut state = state.lock().unwrap();
        state.requests.push(FeedRequest {
            path,
            if_none_match: if_none_match.clone(),
            accept: header("accept"),
            at: Instant::now(),
        });
        (state.gate.clone(), state.delay)
    };
    if let Some(gate) = gate {
        gate.pass().await;
    }
    if !delay.is_zero() {
        let _ = tokio::task::spawn_blocking(move || std::thread::sleep(delay)).await;
    }

    let (status, body, mut headers) = {
        let state = state.lock().unwrap();
        let matches = state.etag.is_some() && state.etag == if_none_match;
        let mut headers = state.response.headers.clone();
        if let Some(etag) = &state.etag {
            headers.push(("ETag".to_string(), etag.clone()));
        }
        if matches && state.response.status == 200 {
            (304, Vec::new(), headers)
        } else {
            (state.response.status, state.response.body.clone(), headers)
        }
    };
    headers.push(("Content-Type".to_string(), "application/json".to_string()));
    headers.push(("Content-Length".to_string(), body.len().to_string()));
    headers.push(("Connection".to_string(), "close".to_string()));
    let mut response = format!("HTTP/1.1 {status} Stub\r\n");
    for (name, value) in headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str("\r\n");
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.write_all(&body).await;
    let _ = stream.shutdown().await;
}

pub(crate) fn statuspage_body(
    components: &[(&str, &str)], incidents: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "components": components
            .iter()
            .map(|(id, status)| serde_json::json!({
                "id": id, "name": format!("Component {id}"), "status": status
            }))
            .collect::<Vec<_>>(),
        "incidents": incidents,
        "scheduled_maintenances": [],
    })
}

pub(crate) fn unreachable_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}
