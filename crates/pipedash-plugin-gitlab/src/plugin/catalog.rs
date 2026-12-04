use std::collections::HashMap;

use pipedash_plugin_api::config::selected_items;
use pipedash_plugin_api::support::{
    join_buffered,
    try_buffered,
};
use pipedash_plugin_api::utils::collect_partial;
use pipedash_plugin_api::*;

use super::GitLabPlugin;
use crate::{
    config,
    mapper,
    types,
};

pub(super) fn namespace_of(project: &types::Project) -> Option<String> {
    let parts: Vec<&str> = project.name_with_namespace.split('/').collect();
    (parts.len() >= 2).then(|| parts[..parts.len() - 1].join("/"))
}

fn selection_path(project: &types::Project) -> String {
    project.name_with_namespace.replace(' ', "")
}

pub(super) fn available_page(
    response: PaginatedResponse<types::Project>,
) -> PaginatedResponse<AvailablePipeline> {
    PaginatedResponse::new(
        response
            .items
            .iter()
            .map(mapper::map_available_pipeline)
            .collect(),
        response.page,
        response.page_size,
        response.total_count,
    )
}

impl GitLabPlugin {
    pub(super) async fn fetch_all_projects(&self) -> PluginResult<Vec<types::Project>> {
        let Some(mut selected_paths) = selected_items(&self.config) else {
            return self.list_member_projects().await;
        };
        selected_paths.sort();
        selected_paths.dedup();
        let mut projects = self.projects_by_path(&selected_paths).await?;
        if projects.len() == selected_paths.len() {
            return Ok(projects);
        }
        let found: Vec<String> = projects.iter().map(selection_path).collect();
        projects.extend(self.list_member_projects().await?.into_iter().filter(|p| {
            let path = selection_path(p);
            selected_paths.contains(&path) && !found.contains(&path)
        }));
        Ok(projects)
    }

    async fn projects_by_path(&self, paths: &[String]) -> PluginResult<Vec<types::Project>> {
        let client = self.client()?;
        let requests: Vec<_> = paths
            .iter()
            .map(|path| async move {
                match client.get_project_by_path(path).await {
                    Ok(project) => Ok(Some(project).filter(|p| selection_path(p) == *path)),
                    Err(PluginError::PipelineNotFound(_)) => Ok(None),
                    Err(error) => Err(error),
                }
            })
            .collect();
        Ok(try_buffered(requests, 8)
            .await?
            .into_iter()
            .flatten()
            .collect())
    }

    async fn list_member_projects(&self) -> PluginResult<Vec<types::Project>> {
        let client = self.client()?;
        let mut all_projects = Vec::new();
        let mut page = 1;

        loop {
            let params = PaginationParams {
                page,
                page_size: 100,
            };
            let response = client.list_projects(&params).await?;
            if response.items.is_empty() {
                break;
            }
            all_projects.extend(response.items);

            if !response.has_more || page > 100 {
                break;
            }
            page += 1;
        }

        Ok(all_projects)
    }

    pub(super) async fn fetch_projects_paginated(
        &self, params: &PaginationParams,
    ) -> PluginResult<PaginatedResponse<types::Project>> {
        let client = self.client()?;
        let response = client.list_projects(params).await?;

        if let Some(selected_paths) = selected_items(&self.config) {
            let filtered_items: Vec<_> = response
                .items
                .into_iter()
                .filter(|p| selected_paths.contains(&selection_path(p)))
                .collect();
            let filtered_count = filtered_items.len();
            Ok(PaginatedResponse::new(
                filtered_items,
                params.page,
                params.page_size,
                filtered_count,
            ))
        } else {
            Ok(response)
        }
    }
}

impl GitLabPlugin {
    pub(super) async fn fetch_pipelines_impl(&self) -> PluginResult<Vec<Pipeline>> {
        let projects = self.fetch_all_projects().await?;

        let requests: Vec<_> = projects
            .iter()
            .map(|project| self.project_pipeline(project))
            .collect();
        let results: Vec<_> = join_buffered(requests, 8).await;

        Ok(collect_partial(
            results,
            |error| tracing::warn!(%error, item = "project", "Skipping failed GitLab item"),
        )?
        .into_iter()
        .flatten()
        .collect())
    }

    async fn project_pipeline(&self, project: &types::Project) -> PluginResult<Option<Pipeline>> {
        let client = self.client()?;
        let pipelines = client.get_project_pipelines(project.id, 1).await?;
        let latest_pipeline = pipelines.first();
        if latest_pipeline.is_none() && !client.has_ci_config(project).await.unwrap_or(true) {
            return Ok(None);
        }
        Ok(Some(mapper::map_pipeline(project, latest_pipeline)))
    }

    pub(super) async fn run_targets(
        &self, project: &types::Project, limit: usize,
    ) -> PluginResult<HashMap<i64, Vec<TargetObservation>>> {
        let client = self.client()?;
        let deployments = readable(client.project_deployments(project.id, limit).await)?;
        if deployments.is_empty() {
            return Ok(HashMap::new());
        }
        let environments = readable(client.project_environments(project.id).await)?;
        Ok(mapper::targets::run_targets(
            project,
            &deployments,
            &environments,
        ))
    }

    pub(super) async fn fetch_run_history_impl(
        &self, pipeline_id: &str, limit: usize,
    ) -> PluginResult<Vec<PipelineRun>> {
        let project_id = config::parse_pipeline_id(pipeline_id)?;
        let client = self.client()?;

        let project = client.get_project(project_id).await?;

        let pipeline_list = client.get_project_pipelines(project_id, limit).await?;

        let namespace = namespace_of(&project);

        let requests: Vec<_> = pipeline_list
            .iter()
            .map(|p| client.get_pipeline(project_id, p.id))
            .collect();
        let detailed_results: Vec<_> = join_buffered(requests, 8).await;
        let detailed_pipelines = collect_partial(
            detailed_results,
            |error| tracing::warn!(%error, item = "pipeline run", "Skipping failed GitLab item"),
        )?;
        let mut targets = self.run_targets(&project, limit).await?;

        Ok(detailed_pipelines
            .into_iter()
            .map(|p| {
                let run_targets = targets.remove(&p.id).unwrap_or_default();
                mapper::map_pipeline_run(&p, &project, namespace.as_deref(), run_targets)
            })
            .collect())
    }
}

fn readable<T>(result: PluginResult<Vec<T>>) -> PluginResult<Vec<T>> {
    match result {
        Err(error) if !error.is_transient() => {
            tracing::warn!(%error, "GitLab deployments are not readable");
            Ok(Vec::new())
        }
        other => other,
    }
}
