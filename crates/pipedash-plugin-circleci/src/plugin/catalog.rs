use std::sync::{
    Arc,
    PoisonError,
};
use std::time::{
    Duration,
    Instant,
};

use pipedash_plugin_api::config::selected_items;
use pipedash_plugin_api::pagination::paginate;
use pipedash_plugin_api::support::{
    collect_tolerant,
    try_buffered,
};
use pipedash_plugin_api::{
    AvailablePipeline,
    PaginatedResponse,
    PaginationParams,
    Pipeline,
    PipelineRun,
    PluginResult,
};

use super::{
    CachedProject,
    CircleCIPlugin,
    CONCURRENCY,
};
use crate::types::{
    CirclePipeline,
    Project,
    Workflow,
};
use crate::{
    config,
    mapper,
};

const PROJECT_INFO_TTL: Duration = Duration::from_secs(300);

impl CircleCIPlugin {
    async fn selected_project(&self, slug: String) -> PluginResult<Arc<Project>> {
        let cached = self
            .project_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&slug)
            .filter(|entry| Instant::now() < entry.expires_at)
            .map(|entry| Arc::clone(&entry.project));
        if let Some(project) = cached {
            return Ok(project);
        }

        let project = Arc::new(self.client()?.fetch_project(&slug).await?);
        self.project_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                slug,
                CachedProject {
                    project: Arc::clone(&project),
                    expires_at: Instant::now() + PROJECT_INFO_TTL,
                },
            );
        Ok(project)
    }

    pub(super) async fn to_run(
        &self, pipeline_id: &str, slug: &str, pipeline: &CirclePipeline,
    ) -> PluginResult<PipelineRun> {
        let workflows = self.client()?.fetch_workflows(&pipeline.id).await?;
        Ok(mapper::to_run(
            pipeline_id,
            pipeline,
            &workflows,
            &self.base_url,
            slug,
        ))
    }

    async fn runs(
        &self, pipeline_id: &str, slug: &str, pipelines: &[CirclePipeline],
    ) -> PluginResult<Vec<PipelineRun>> {
        let requests: Vec<_> = pipelines
            .iter()
            .map(|pipeline| self.to_run(pipeline_id, slug, pipeline))
            .collect();
        try_buffered(requests, CONCURRENCY).await
    }

    async fn project_pipeline(&self, project: &Project) -> PluginResult<Pipeline> {
        let pipelines = self.client()?.fetch_pipelines(&project.slug, 1).await?;
        let latest = match pipelines.first() {
            Some(pipeline) => Some(self.to_run(&project.slug, &project.slug, pipeline).await?),
            None => None,
        };
        Ok(mapper::to_pipeline(project, latest.as_ref()))
    }

    pub(super) async fn run_workflows(
        &self, slug: &str, run_number: i64,
    ) -> PluginResult<(CirclePipeline, Vec<Workflow>)> {
        let client = self.client()?;
        let pipeline = client.fetch_pipeline(slug, run_number).await?;
        let workflows = client.fetch_workflows(&pipeline.id).await?;
        Ok((pipeline, workflows))
    }

    pub(super) async fn fetch_available_pipelines_filtered_impl(
        &self, org: Option<String>, search: Option<String>, params: Option<PaginationParams>,
    ) -> PluginResult<PaginatedResponse<AvailablePipeline>> {
        let projects = self.client()?.fetch_projects().await?;
        let search = search.map(|term| term.to_lowercase());
        let matching: Vec<AvailablePipeline> = projects
            .iter()
            .map(mapper::to_available_pipeline)
            .filter(|project| org.is_none() || project.organization == org)
            .filter(|project| {
                search.as_ref().is_none_or(|term| {
                    project.name.to_lowercase().contains(term)
                        || project.id.to_lowercase().contains(term)
                })
            })
            .collect();

        paginate(matching, params.unwrap_or_default())
    }

    pub(super) async fn fetch_pipelines_impl(&self) -> PluginResult<Vec<Pipeline>> {
        let (selected, followed) = if let Some(slugs) = selected_items(&self.config) {
            let requests = slugs
                .into_iter()
                .map(|slug| self.selected_project(slug))
                .collect();
            (
                collect_tolerant(requests, CONCURRENCY, |_| {}).await?,
                Vec::new(),
            )
        } else {
            (Vec::new(), self.client()?.fetch_projects().await?)
        };
        let requests: Vec<_> = selected
            .iter()
            .map(Arc::as_ref)
            .chain(&followed)
            .map(|project| self.project_pipeline(project))
            .collect();
        let pipelines = collect_tolerant(requests, CONCURRENCY, |_| {}).await?;
        tracing::debug!(
            pipelines = pipelines.len(),
            "Mapped CircleCI projects to pipelines"
        );
        Ok(pipelines)
    }

    pub(super) async fn fetch_run_history_impl(
        &self, pipeline_id: &str, limit: usize,
    ) -> PluginResult<Vec<PipelineRun>> {
        let slug = config::parse_pipeline_id(pipeline_id)?;
        let pipelines = self.client()?.fetch_pipelines(slug, limit).await?;
        self.runs(pipeline_id, slug, &pipelines).await
    }

    pub(super) async fn fetch_run_details_impl(
        &self, pipeline_id: &str, run_number: i64,
    ) -> PluginResult<PipelineRun> {
        let slug = config::parse_pipeline_id(pipeline_id)?;
        let pipeline = self.client()?.fetch_pipeline(slug, run_number).await?;
        self.to_run(pipeline_id, slug, &pipeline).await
    }
}
