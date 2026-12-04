use std::sync::Arc;

use pipedash_core::application::LogService;
use pipedash_core::domain::{
    LogLinesPage,
    LogLinesQuery,
    LogSearchQuery,
    LogSearchResult,
    RunLogDocument,
    RunLogSearch,
    RunLogTree,
};
use tauri::State;

use crate::error::ErrorResponse;
use crate::MaybeCoreContext;

pub(crate) async fn log_service(
    maybe_core: &MaybeCoreContext,
) -> Result<Arc<LogService>, ErrorResponse> {
    let core = maybe_core.get().await.map_err(|e| ErrorResponse {
        error: e,
        details: None,
        code: None,
    })?;
    Ok(Arc::clone(&core.log_service))
}

#[tauri::command]
pub async fn get_run_log_tree(
    maybe_core: State<'_, MaybeCoreContext>, pipeline_id: String, run_number: i64,
) -> Result<RunLogTree, ErrorResponse> {
    let service = log_service(&maybe_core).await?;
    Ok(service.run_log_tree(&pipeline_id, run_number).await?)
}

#[tauri::command]
pub async fn open_run_log(
    maybe_core: State<'_, MaybeCoreContext>, pipeline_id: String, run_number: i64, node_id: String,
    retry: bool,
) -> Result<RunLogDocument, ErrorResponse> {
    let service = log_service(&maybe_core).await?;
    Ok(service
        .open_document(&pipeline_id, run_number, &node_id, retry)
        .await?)
}

#[tauri::command]
pub async fn read_run_log_lines(
    maybe_core: State<'_, MaybeCoreContext>, pipeline_id: String, run_number: i64, node_id: String,
    query: LogLinesQuery,
) -> Result<LogLinesPage, ErrorResponse> {
    let service = log_service(&maybe_core).await?;
    Ok(service
        .read_lines(&pipeline_id, run_number, &node_id, query)
        .await?)
}

#[tauri::command]
pub async fn search_run_log(
    maybe_core: State<'_, MaybeCoreContext>, pipeline_id: String, run_number: i64, node_id: String,
    revision: i64, session_id: String, query: LogSearchQuery,
) -> Result<LogSearchResult, ErrorResponse> {
    let service = log_service(&maybe_core).await?;
    Ok(service
        .search(
            &pipeline_id,
            run_number,
            &node_id,
            revision,
            &session_id,
            &query,
        )
        .await?)
}

#[tauri::command]
pub async fn search_run_logs(
    maybe_core: State<'_, MaybeCoreContext>, pipeline_id: String, run_number: i64,
    session_id: String, query: LogSearchQuery,
) -> Result<RunLogSearch, ErrorResponse> {
    let service = log_service(&maybe_core).await?;
    Ok(service
        .search_run(&pipeline_id, run_number, &session_id, &query)
        .await?)
}

#[tauri::command]
pub async fn clear_run_logs_cache(
    maybe_core: State<'_, MaybeCoreContext>,
) -> Result<(), ErrorResponse> {
    Ok(log_service(&maybe_core).await?.clear().await?)
}
