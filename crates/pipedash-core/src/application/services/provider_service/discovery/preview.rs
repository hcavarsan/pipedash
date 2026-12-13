use pipedash_plugin_api::{
    PaginatedAvailablePipelines,
    PaginationParams,
    Plugin as PluginTrait,
};

use super::MATCHING_MAX_PAGES;
use crate::domain::DomainResult;
use crate::infrastructure::providers::PluginAdapter;

pub(super) async fn first_page_with_items(
    plugin: &dyn PluginTrait, org: Option<String>, search: Option<String>,
    mut params: PaginationParams,
) -> DomainResult<PaginatedAvailablePipelines> {
    loop {
        let response = plugin
            .fetch_available_pipelines_filtered(org.clone(), search.clone(), Some(params.clone()))
            .await
            .map_err(PluginAdapter::map_error)?;
        if !response.items.is_empty() || !response.has_more || params.page >= MATCHING_MAX_PAGES {
            return Ok(response);
        }
        params.page += 1;
    }
}
