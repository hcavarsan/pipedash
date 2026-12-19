use std::sync::Mutex;
use std::time::{
    Duration,
    Instant,
};

use chrono::{
    DateTime,
    NaiveDate,
    Utc,
};
use pipedash_plugin_api::http::{
    decode_json,
    parse_http_url,
    send,
    send_checked,
};
use pipedash_plugin_api::utils::Cached;
use pipedash_plugin_api::{
    check_response,
    Organization,
    PaginatedResponse,
    PaginationParams,
    PluginError,
    PluginResult,
    RetryPolicy,
};
use reqwest::{
    Method,
    Url,
};

use crate::types::{
    Pipeline,
    PipelineVariable,
    Project,
    TriggerPipelineRequest,
    User,
};

mod logs;

pub struct GitLabClient {
    http_client: std::sync::Arc<reqwest::Client>,
    api_url: String,
    token: String,
    retry_policy: RetryPolicy,
    user_cache: Cached<User>,
    expiry_checked: Mutex<Option<Instant>>,
    expiry: Mutex<Option<DateTime<Utc>>>,
}

impl GitLabClient {
    pub fn new(
        http_client: std::sync::Arc<reqwest::Client>, api_url: String, token: String,
    ) -> Self {
        Self {
            http_client,
            api_url: api_url.trim_end_matches('/').to_string(),
            token,
            retry_policy: RetryPolicy::default(),
            user_cache: Cached::default(),
            expiry_checked: Mutex::default(),
            expiry: Mutex::default(),
        }
    }

    pub(crate) fn token_expires_at(&self) -> Option<DateTime<Utc>> {
        *self.expiry.lock().ok()?
    }

    pub(crate) async fn refresh_token_expiry(&self) {
        {
            let Ok(mut checked) = self.expiry_checked.lock() else {
                return;
            };
            if checked.is_some_and(|last| last.elapsed() < Duration::from_secs(86_400)) {
                return;
            }
            *checked = Some(Instant::now());
        }
        let Some(expiry) = self.fetch_token_expiry().await else {
            return;
        };
        if let Ok(mut cached) = self.expiry.lock() {
            *cached = Some(expiry);
        }
    }

    async fn fetch_token_expiry(&self) -> Option<DateTime<Utc>> {
        #[derive(serde::Deserialize)]
        struct Token {
            expires_at: Option<NaiveDate>,
        }

        let url = Self::parse_url(&format!("{}/personal_access_tokens/self", self.api_url)).ok()?;
        let request = self
            .authorized(Method::GET, &url)
            .timeout(Duration::from_secs(3));
        let response = send(&url, request).await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let token: Token = decode_json(response, "token expiry").await.ok()?;
        Some(token.expires_at?.and_hms_opt(0, 0, 0)?.and_utc())
    }

    pub async fn get_user(&self) -> PluginResult<User> {
        self.user_cache
            .get_or_fetch(|| self.get_json(format!("{}/user", self.api_url)))
            .await
    }

    pub async fn list_groups(&self) -> PluginResult<Vec<pipedash_plugin_api::Organization>> {
        let user = self.get_user().await?;
        let mut orgs = vec![pipedash_plugin_api::Organization {
            id: user.id.to_string(),
            name: user.username.clone(),
            description: Some(user.name.clone()),
        }];

        match self.list_all_groups().await {
            Ok(mut groups) => orgs.append(&mut groups),
            Err(e) => tracing::warn!(error = %e, "Failed to list GitLab groups"),
        }

        Ok(orgs)
    }

    async fn list_all_groups(&self) -> PluginResult<Vec<pipedash_plugin_api::Organization>> {
        let mut groups = Vec::new();
        let mut page = Some(1);

        while let Some(current) = page {
            let (mut items, next_page) = self
                .retry_policy
                .retry(|| async {
                    let response = self
                        .get(&format!(
                            "{}/groups?per_page=100&page={current}",
                            self.api_url
                        ))
                        .await?;
                    let next_page = Self::next_page(&response);
                    let items: Vec<serde_json::Value> =
                        decode_json(response, "GitLab API response").await?;

                    Ok((
                        items
                            .iter()
                            .map(organization_from_value)
                            .collect::<Vec<_>>(),
                        next_page,
                    ))
                })
                .await?;
            groups.append(&mut items);
            page = next_page.filter(|next| *next > current);
        }

        Ok(groups)
    }

    pub async fn list_projects(
        &self, params: &PaginationParams,
    ) -> PluginResult<PaginatedResponse<Project>> {
        self.retry_policy
            .retry(|| async {
                let url = format!(
                    "{}/projects?membership=true&per_page={}&page={}",
                    self.api_url, params.page_size, params.page
                );
                self.project_page(&url, params).await
            })
            .await
    }

    pub async fn list_projects_filtered(
        &self, group_id: Option<String>, search: Option<String>, params: &PaginationParams,
    ) -> PluginResult<PaginatedResponse<Project>> {
        let user = self.get_user().await?;
        let is_personal_account = group_id
            .as_ref()
            .map(|gid| gid == &user.id.to_string())
            .unwrap_or(false);

        self.retry_policy
            .retry(|| async {
                let mut url = if let Some(gid) = &group_id {
                    if is_personal_account {
                        format!(
                            "{}/users/{}/projects?per_page={}&page={}",
                            self.api_url, user.id, params.page_size, params.page
                        )
                    } else {
                        format!(
                            "{}/groups/{}/projects?include_subgroups=true&per_page={}&page={}",
                            self.api_url, gid, params.page_size, params.page
                        )
                    }
                } else {
                    format!(
                        "{}/projects?membership=true&per_page={}&page={}",
                        self.api_url, params.page_size, params.page
                    )
                };

                if let Some(search_term) = &search {
                    let encoded = search_term.replace(" ", "%20").replace("&", "%26");
                    url.push_str(&format!("&search={}", encoded));
                }

                self.project_page(&url, params).await
            })
            .await
    }

    pub async fn get_project(&self, project_id: i64) -> PluginResult<Project> {
        self.get_json(format!("{}/projects/{}", self.api_url, project_id))
            .await
    }

    pub async fn get_project_by_path(&self, full_path: &str) -> PluginResult<Project> {
        let mut url = Self::parse_url(&format!("{}/projects", self.api_url))?;
        url.path_segments_mut()
            .map_err(|()| PluginError::InvalidConfig("Invalid GitLab URL".to_string()))?
            .push(full_path);
        self.get_json(url.to_string()).await
    }

    pub async fn get_project_pipelines(
        &self, project_id: i64, limit: usize,
    ) -> PluginResult<Vec<Pipeline>> {
        let per_page = limit.clamp(1, 100);
        let mut pipelines = Vec::new();
        let mut page = Some(1);

        while let Some(current) = page.filter(|_| pipelines.len() < limit) {
            let (mut items, next_page) = self
                .retry_policy
                .retry(|| async {
                    let response = self
                        .get(&format!(
                            "{}/projects/{}/pipelines?per_page={}&page={}&order_by=updated_at",
                            self.api_url, project_id, per_page, current
                        ))
                        .await?;
                    let next_page = Self::next_page(&response);
                    let items: Vec<Pipeline> = decode_json(response, "GitLab API response").await?;

                    Ok((items, next_page))
                })
                .await?;
            pipelines.append(&mut items);
            page = next_page.filter(|next| *next > current);
        }

        pipelines.truncate(limit);
        Ok(pipelines)
    }

    pub async fn has_ci_config(&self, project: &Project) -> PluginResult<bool> {
        if project
            .ci_config_path
            .as_deref()
            .is_some_and(|path| !path.is_empty())
        {
            return Ok(true);
        }
        let url = format!(
            "{}/projects/{}/repository/files/.gitlab-ci.yml?ref=HEAD",
            self.api_url, project.id
        );
        match self.retry_policy.retry(|| self.get(&url)).await {
            Ok(_) => Ok(true),
            Err(PluginError::PipelineNotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub async fn get_pipeline(&self, project_id: i64, pipeline_id: i64) -> PluginResult<Pipeline> {
        self.get_json(format!(
            "{}/projects/{}/pipelines/{}",
            self.api_url, project_id, pipeline_id
        ))
        .await
    }

    pub async fn trigger_pipeline(
        &self, project_id: i64, ref_name: String, variables: Option<Vec<PipelineVariable>>,
    ) -> PluginResult<Pipeline> {
        let url = Self::parse_url(&format!(
            "{}/projects/{}/pipeline",
            self.api_url, project_id
        ))?;
        let request_body = TriggerPipelineRequest {
            ref_name,
            variables,
        };

        let response = send_checked(&self.retry_policy, &url, || {
            self.authorized(Method::POST, &url).json(&request_body)
        })
        .await?;

        decode_json(response, "GitLab API response").await
    }

    pub async fn cancel_pipeline(
        &self, project_id: i64, pipeline_id: i64,
    ) -> PluginResult<Pipeline> {
        let url = Self::parse_url(&format!(
            "{}/projects/{}/pipelines/{}/cancel",
            self.api_url, project_id, pipeline_id
        ))?;

        let response = send_checked(&self.retry_policy, &url, || {
            self.authorized(Method::POST, &url)
        })
        .await?;

        decode_json(response, "GitLab API response").await
    }

    async fn project_page(
        &self, url: &str, params: &PaginationParams,
    ) -> PluginResult<PaginatedResponse<Project>> {
        let response = self.get(url).await?;
        let total_count = response
            .headers()
            .get("x-total")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok());

        let items: Vec<Project> = decode_json(response, "GitLab API response").await?;
        let count = total_count.unwrap_or(items.len());

        Ok(PaginatedResponse::new(
            items,
            params.page,
            params.page_size,
            count,
        ))
    }

    fn next_page(response: &reqwest::Response) -> Option<usize> {
        response
            .headers()
            .get("x-next-page")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok())
    }

    fn parse_url(url: &str) -> PluginResult<Url> {
        parse_http_url(url, "GitLab")
    }

    async fn get(&self, url: &str) -> PluginResult<reqwest::Response> {
        let url = Self::parse_url(url)?;
        check_response(send(&url, self.authorized(Method::GET, &url)).await?).await
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, url: String) -> PluginResult<T> {
        self.retry_policy
            .retry(|| async { decode_json(self.get(&url).await?, "GitLab API response").await })
            .await
    }

    fn authorized(&self, method: Method, url: &Url) -> reqwest::RequestBuilder {
        self.http_client
            .request(method, url.clone())
            .header("PRIVATE-TOKEN", &self.token)
    }
}

fn organization_from_value(value: &serde_json::Value) -> Organization {
    Organization {
        id: value["id"].as_i64().unwrap_or(0).to_string(),
        name: value["full_path"]
            .as_str()
            .or_else(|| value["name"].as_str())
            .unwrap_or("")
            .to_string(),
        description: value["description"].as_str().map(|s| s.to_string()),
    }
}

#[cfg(test)]
mod tests;
