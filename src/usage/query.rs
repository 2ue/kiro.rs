#[allow(unused_imports)]
use super::*;

#[derive(Debug, Clone)]
pub struct UsageRecordQuery {
    pub platform: Option<crate::platform::Platform>,
    pub limit: usize,
    pub request_id: Option<String>,
    pub q: Option<String>,
    pub endpoint: Option<String>,
    /// 路由前缀（默认路由为 `/`）：只匹配入口的精确路由前缀（`v1` / `v1beta`），
    /// 与总览"路由"页签的分组口径一致。
    pub route: Option<String>,
    pub conversation_id: Option<String>,
    pub request_api_key_id: Option<String>,
    pub credential_id: Option<u64>,
    pub account_id: Option<u64>,
    pub route_kind: Option<UsageRouteKind>,
    pub model: Option<String>,
    pub status: Option<UsageRecordStatus>,
    pub source: Option<UsageSource>,
    pub stream: Option<bool>,
    pub min_cache_read: Option<i32>,
    pub min_first_token_latency_ms: Option<u64>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
}

impl Default for UsageRecordQuery {
    fn default() -> Self {
        Self {
            platform: None,
            limit: DEFAULT_QUERY_LIMIT,
            request_id: None,
            q: None,
            endpoint: None,
            route: None,
            conversation_id: None,
            request_api_key_id: None,
            credential_id: None,
            account_id: None,
            route_kind: None,
            model: None,
            status: None,
            source: None,
            stream: None,
            min_cache_read: None,
            min_first_token_latency_ms: None,
            since: None,
            until: None,
        }
    }
}

/// 版本段之前没有任何前缀的入口路径（`/v1/...`）在统计里的键。现在的地址一律以平台开头，只有没有迁移的
/// 历史记录才会归到这个键。
pub const USAGE_DEFAULT_ROUTE_KEY: &str = "/";

/// 从入口路径取路由前缀（路由键，如 `/claude`、`/claude/cc`、`/gemini/team`）：取最后一个 `/v1/` 或
/// `/v1beta/` 版本段之前的部分。版本段之前为空时返回 `/`，空或 `unknown` 返回 `unknown`，不含版本段的
/// 路径原样返回。
pub fn usage_route_prefix_for_endpoint(endpoint: &str) -> String {
    let endpoint = endpoint.trim();
    if endpoint.is_empty() || endpoint == "unknown" {
        return "unknown".to_string();
    }
    let Some(index) = [
        endpoint.rfind("/v1/"),
        endpoint.rfind("/v1beta/"),
        endpoint.ends_with("/v1").then(|| endpoint.len() - 3),
        endpoint.ends_with("/v1beta").then(|| endpoint.len() - 7),
    ]
    .into_iter()
    .flatten()
    .max() else {
        return endpoint.to_string();
    };
    let prefix = endpoint[..index].trim_end_matches('/');
    if prefix.is_empty() {
        USAGE_DEFAULT_ROUTE_KEY.to_string()
    } else {
        prefix.to_string()
    }
}

/// 路由前缀筛选：`/` 原样保留（见 `USAGE_DEFAULT_ROUTE_KEY`），其余补上开头的斜杠、去掉结尾斜杠；空串表示不筛选。
pub fn normalize_usage_route_filter(route: &str) -> Option<String> {
    let route = route.trim();
    if route.is_empty() {
        return None;
    }
    if route == USAGE_DEFAULT_ROUTE_KEY {
        return Some(USAGE_DEFAULT_ROUTE_KEY.to_string());
    }
    let normalized = route.trim_end_matches('/');
    Some(if normalized.starts_with('/') {
        normalized.to_string()
    } else {
        format!("/{normalized}")
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageRecordsResult {
    pub total: usize,
    pub records: Vec<UsageRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageRecordsPageResult {
    pub page: usize,
    pub limit: usize,
    pub has_next: bool,
    pub records: Vec<UsageRecord>,
}

pub(super) fn normalize_limit(limit: usize) -> usize {
    if limit == 0 {
        DEFAULT_QUERY_LIMIT
    } else {
        limit.min(MAX_QUERY_LIMIT)
    }
}

pub(super) fn normalize_page_limit(limit: usize) -> usize {
    if limit == 0 {
        DEFAULT_PAGE_QUERY_LIMIT
    } else {
        limit.min(MAX_QUERY_LIMIT)
    }
}

pub(super) fn normalize_page(page: usize) -> usize {
    page.max(1)
}

pub(super) fn record_matches(record: &UsageRecord, query: &UsageRecordQuery) -> bool {
    if query
        .platform
        .is_some_and(|platform| record.platform != platform)
    {
        return false;
    }
    if let Some(request_id) = &query.request_id {
        if &record.id != request_id {
            return false;
        }
    }
    if let Some(q) = &query.q {
        if !record_matches_search(record, q) {
            return false;
        }
    }
    if let Some(endpoint) = &query.endpoint {
        let endpoint = endpoint.trim().to_ascii_lowercase();
        if !endpoint.is_empty() && !record.endpoint.to_ascii_lowercase().contains(&endpoint) {
            return false;
        }
    }
    if let Some(route) = query
        .route
        .as_deref()
        .and_then(normalize_usage_route_filter)
        && usage_route_prefix_for_endpoint(&record.endpoint) != route
    {
        return false;
    }
    if let Some(conversation_id) = &query.conversation_id {
        if record.conversation_id.as_ref() != Some(conversation_id) {
            return false;
        }
    }
    if let Some(request_api_key_id) = &query.request_api_key_id {
        if record.request_api_key_id.as_ref() != Some(request_api_key_id) {
            return false;
        }
    }
    if let Some(credential_id) = query.credential_id {
        if record.credential_id != Some(credential_id) {
            return false;
        }
    }
    if let Some(account_id) = query.account_id {
        if record.account_id != Some(account_id) {
            return false;
        }
    }
    if let Some(route_kind) = query.route_kind {
        if record.route_kind != Some(route_kind) {
            return false;
        }
    }
    if let Some(model) = &query.model {
        if &record.model != model
            && record.upstream_model.as_ref() != Some(model)
            && record.external_outbound_model.as_ref() != Some(model)
        {
            return false;
        }
    }
    if let Some(status) = query.status {
        if record.status != status {
            return false;
        }
    }
    if let Some(source) = query.source {
        if record.usage_source != source {
            return false;
        }
    }
    if let Some(stream) = query.stream {
        if record.stream != stream {
            return false;
        }
    }
    if let Some(min_cache_read) = query.min_cache_read {
        if record.cache_read_input_tokens < min_cache_read {
            return false;
        }
    }
    if let Some(min_first_token_latency_ms) = query.min_first_token_latency_ms {
        if record
            .first_token_latency_ms
            .map_or(true, |value| value < min_first_token_latency_ms)
        {
            return false;
        }
    }
    if let Some(since) = query.since {
        let Some(created_at) = parse_record_time(&record.created_at) else {
            return false;
        };
        if created_at < since {
            return false;
        }
    }
    if let Some(until) = query.until {
        let Some(created_at) = parse_record_time(&record.created_at) else {
            return false;
        };
        if created_at > until {
            return false;
        }
    }
    true
}

pub(super) fn record_matches_search(record: &UsageRecord, q: &str) -> bool {
    let q = q.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }

    let status = usage_status_value(record.status);
    let source = usage_source_value(record.usage_source);
    let credential_id = record.credential_id.map(|id| id.to_string());
    let account_id = record.account_id.map(|id| id.to_string());
    let estimated_cost = record.estimated_cost_usd.to_string();
    let original_cost = record.original_cost_usd.to_string();

    [
        Some(record.id.as_str()),
        Some(record.created_at.as_str()),
        Some(record.endpoint.as_str()),
        Some(record.model.as_str()),
        record.upstream_model.as_deref(),
        record.external_outbound_model.as_deref(),
        record.model_resolution_source.as_deref(),
        record.model_resolution_note.as_deref(),
        record.conversation_id.as_deref(),
        record.request_api_key_id.as_deref(),
        account_id.as_deref(),
        record.account_name.as_deref(),
        Some(original_cost.as_str()),
        record.credential_label.as_deref(),
        Some(status),
        Some(source),
        record.error_type.as_deref(),
        record.error_message.as_deref(),
        record.error_detail.as_deref(),
        record.pricing_model.as_deref(),
        Some(estimated_cost.as_str()),
        credential_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|value| value.to_ascii_lowercase().contains(&q))
}

pub(super) fn usage_status_value(status: UsageRecordStatus) -> &'static str {
    match status {
        UsageRecordStatus::Success => "success",
        UsageRecordStatus::Error => "error",
        UsageRecordStatus::StreamError => "stream_error",
        UsageRecordStatus::UpstreamTimeout => "upstream_timeout",
        UsageRecordStatus::ClientDropped => "client_dropped",
    }
}

pub(super) fn usage_source_value(source: UsageSource) -> &'static str {
    match source {
        UsageSource::UpstreamMetadata => "upstream_metadata",
        UsageSource::LocalPromptCache => "local_prompt_cache",
        UsageSource::ContextEstimate => "context_estimate",
        UsageSource::RequestEstimate => "request_estimate",
        UsageSource::None => "none",
    }
}

pub(super) fn parse_record_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}
