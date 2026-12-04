use std::time::Duration;

use reqwest::header::RANGE;
use reqwest::{
    RequestBuilder,
    Response,
    Url,
};

use super::LOG_CHUNK_STALL_TIMEOUT;
use crate::error::{
    PluginError,
    PluginResult,
};
use crate::utils::RetryPolicy;

pub const LOG_REQUEST_TIMEOUT: Duration = Duration::from_secs(900);

pub async fn send_log(
    retry: &RetryPolicy, url: &Url, from: Option<u64>, gone: &str,
    build: impl Fn() -> RequestBuilder,
) -> PluginResult<Response> {
    let attempts = retry.retry_unsent(url, || {
        let request = build().timeout(LOG_REQUEST_TIMEOUT);
        match from {
            Some(from) => request.header(RANGE, format!("bytes={from}-")),
            None => request,
        }
        .send()
    });
    let response = tokio::time::timeout(LOG_CHUNK_STALL_TIMEOUT, attempts)
        .await
        .map_err(|_| {
            PluginError::NetworkError("Log server did not respond for 60 seconds".into())
        })??;

    if matches!(response.status().as_u16(), 404 | 410) {
        return Err(PluginError::PipelineNotFound(gone.to_string()));
    }
    Ok(response)
}

#[cfg(test)]
mod tests;
