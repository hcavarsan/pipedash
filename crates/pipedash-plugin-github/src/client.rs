use chrono::{
    DateTime,
    NaiveDateTime,
    Utc,
};
use octocrab::Octocrab;
use pipedash_plugin_api::{
    http,
    PermissionStatus,
    PluginError,
    PluginResult,
    RateLimit,
    RetryPolicy,
};
use reqwest::header::RETRY_AFTER;
use secrecy::{
    ExposeSecret,
    SecretString,
};

use crate::permissions::PermissionChecker;

mod actions;
mod catalog;
mod runs;
mod workflows;

fn api_error(
    context: &str, status: u16, detail: &str, headers: Option<&reqwest::header::HeaderMap>,
) -> PluginError {
    let rate_limited =
        status == 429 || (status == 403 && detail.to_ascii_lowercase().contains("rate limit"));
    let retry_after = headers
        .filter(|headers| rate_limited || headers.contains_key(RETRY_AFTER))
        .and_then(|headers| http::retry_after(headers, Utc::now()));
    let message = format!("{context}: {status} {detail}");
    if rate_limited {
        PluginError::RateLimited {
            message,
            retry_after,
        }
    } else {
        http::from_status(status, message, retry_after)
    }
}

pub(crate) fn map_octocrab_error(context: &str, error: octocrab::Error) -> PluginError {
    match error {
        octocrab::Error::GitHub { source, .. } => api_error(
            context,
            source.status_code.as_u16(),
            &source.message,
            source.headers.as_ref(),
        ),
        octocrab::Error::Hyper { .. }
        | octocrab::Error::Reqwest { .. }
        | octocrab::Error::Service { .. } => {
            PluginError::NetworkError(format!("{context}: {error}"))
        }
        _ => PluginError::ApiError(format!("{context}: {error}")),
    }
}

pub(crate) struct GitHubClient {
    pub(crate) octocrab: Octocrab,
    pub(crate) retry_policy: RetryPolicy,
    permission_checker: PermissionChecker,
    http: reqwest::Client,
    token: SecretString,
    api_url: String,
    expiry: std::sync::Mutex<Option<DateTime<Utc>>>,
}

impl GitHubClient {
    pub fn new(
        octocrab: Octocrab, http_client: reqwest::Client, token: String, api_url: &str,
    ) -> PluginResult<Self> {
        let token_secret: SecretString = token.into();
        let permission_checker = PermissionChecker::new(
            octocrab.clone(),
            http_client.clone(),
            token_secret.clone(),
            api_url,
        )?;

        Ok(Self {
            octocrab,
            retry_policy: RetryPolicy::default(),
            permission_checker,
            http: http_client,
            token: token_secret,
            expiry: std::sync::Mutex::default(),
            api_url: api_url.trim_end_matches('/').to_string(),
        })
    }

    pub(crate) fn token_expires_at(&self) -> Option<DateTime<Utc>> {
        *self.expiry.lock().ok()?
    }

    pub async fn fetch_rate_limit(&self) -> PluginResult<RateLimit> {
        let url = http::parse_http_url(&format!("{}/rate_limit", self.api_url), "GitHub")?;
        self.retry_policy.retry(|| self.read_quota(&url)).await
    }

    async fn read_quota(&self, url: &reqwest::Url) -> PluginResult<RateLimit> {
        #[derive(serde::Deserialize)]
        struct Quota {
            resources: Resources,
        }
        #[derive(serde::Deserialize)]
        struct Resources {
            core: Core,
        }
        #[derive(serde::Deserialize)]
        struct Core {
            limit: u64,
            remaining: u64,
            reset: i64,
        }

        let request = self
            .http
            .get(url.clone())
            .bearer_auth(self.token.expose_secret())
            .header(reqwest::header::USER_AGENT, "Pipedash")
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        let response = http::send(url, request).await?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            let body = http::body_preview(response).await;
            let error = serde_json::from_str::<serde_json::Value>(&body).ok();
            let detail = error
                .as_ref()
                .and_then(|value| value["message"].as_str())
                .unwrap_or(&body);
            return Err(api_error(
                "Failed to fetch rate limit",
                status,
                detail,
                Some(&headers),
            ));
        }
        let expiry = response
            .headers()
            .get("github-authentication-token-expiration")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S UTC").ok());
        if let (Some(date), Ok(mut cached)) = (expiry, self.expiry.lock()) {
            *cached = Some(date.and_utc());
        }
        let quota: Quota = http::decode_json(response, "GitHub rate limit").await?;
        let rate = quota.resources.core;
        let reset_at = DateTime::from_timestamp(rate.reset, 0).ok_or_else(|| {
            PluginError::ApiError(format!("Invalid rate limit reset time: {}", rate.reset))
        })?;

        Ok(RateLimit {
            limit: rate.limit,
            remaining: rate.remaining,
            reset_at,
        })
    }

    pub async fn check_token_permissions(
        &self, repositories: &[String],
    ) -> PluginResult<PermissionStatus> {
        self.permission_checker
            .check_token_permissions(repositories)
            .await
    }
}

#[cfg(test)]
mod tests;
