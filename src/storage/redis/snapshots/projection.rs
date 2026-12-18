//! 只投影本次筛选实际需要的列。长文本由 Redis 按需检查，不随候选行传回。
use super::super::{UsageRecordQuery, UsageRouteKind, usage_source_value, usage_status_value};
use crate::usage::{normalize_usage_route_filter, usage_route_prefix_for_endpoint};
use chrono::{DateTime, Utc};

const MODELS: [&str; 3] = ["model", "upstreamModel", "externalOutboundModel"];
const SEARCH: [&str; 19] = [
    "id",
    "createdAt",
    "endpoint",
    "model",
    "upstreamModel",
    "externalOutboundModel",
    "modelResolutionSource",
    "conversationId",
    "requestApiKeyId",
    "accountId",
    "accountName",
    "credentialLabel",
    "status",
    "usageSource",
    "errorType",
    "pricingModel",
    "estimatedCostUsd",
    "originalCostUsd",
    "credentialId",
];

pub(super) struct Projection<'a> {
    pub fields: Vec<&'static str>,
    pub search: String,
    query: &'a UsageRecordQuery,
    equals: Vec<(usize, String)>,
    endpoint: String,
    route: Option<String>,
}

pub(super) enum Match {
    Miss,
    Hit,
    SearchDiagnostics,
    Incomplete,
}

impl<'a> Projection<'a> {
    pub fn new(query: &'a UsageRecordQuery) -> Self {
        let normalize = |value: &Option<String>| {
            value
                .as_deref()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
        };
        let endpoint = normalize(&query.endpoint);
        let route = query
            .route
            .as_deref()
            .and_then(normalize_usage_route_filter);
        let search = normalize(&query.q);
        let mut fields = vec!["__fingerprint", "id", "incomplete"];
        let mut equals = Vec::new();
        let mut add = |name, expected: Option<String>| {
            if let Some(expected) = expected {
                equals.push((fields.len(), expected));
                fields.push(name);
            }
        };
        add(
            "platform",
            query.platform.map(|p| format!("s:{}", p.as_str())),
        );
        add(
            "conversationId",
            query.conversation_id.as_ref().map(|s| format!("s:{s}")),
        );
        add(
            "requestApiKeyId",
            query.request_api_key_id.as_ref().map(|s| format!("s:{s}")),
        );
        add(
            "credentialId",
            query.credential_id.map(|id| format!("n:{id}")),
        );
        add("accountId", query.account_id.map(|id| format!("n:{id}")));
        add(
            "routeKind",
            query.route_kind.map(|kind| match kind {
                UsageRouteKind::Account => "s:account".to_owned(),
            }),
        );
        add(
            "status",
            query.status.map(|s| format!("s:{}", usage_status_value(s))),
        );
        add(
            "usageSource",
            query.source.map(|s| format!("s:{}", usage_source_value(s))),
        );
        add("stream", query.stream.map(|s| format!("b:{s}")));

        if !endpoint.is_empty() || route.is_some() {
            fields.push("endpoint");
        }
        if query.model.is_some() {
            fields.extend(MODELS);
        }
        if query.min_cache_read.is_some() {
            fields.push("cacheReadInputTokens");
        }
        if query.min_first_token_latency_ms.is_some() {
            fields.push("firstTokenLatencyMs");
        }
        if query.since.is_some() || query.until.is_some() {
            fields.push("createdAt");
        }
        if !search.is_empty() {
            for name in SEARCH {
                if !fields.contains(&name) {
                    fields.push(name);
                }
            }
        }
        Self {
            fields,
            search,
            query,
            equals,
            endpoint,
            route,
        }
    }

    pub fn classify(&self, row: &[Option<String>]) -> Match {
        if row.len() != self.fields.len() || row[0].is_none() || row[1].is_none() {
            return Match::Miss;
        }
        if self
            .equals
            .iter()
            .any(|(index, expected)| row[*index].as_ref() != Some(expected))
        {
            return Match::Miss;
        }
        let value = |name: &str| {
            let index = self.fields.iter().position(|field| *field == name)?;
            let encoded = row[index].as_deref()?;
            encoded
                .strip_prefix("s:")
                .or_else(|| encoded.strip_prefix("n:"))
        };
        let query = self.query;
        if query
            .request_id
            .as_deref()
            .is_some_and(|id| value("id") != Some(id))
            || (!self.endpoint.is_empty()
                && !value("endpoint")
                    .is_some_and(|path| path.to_ascii_lowercase().contains(&self.endpoint)))
            || self.route.as_ref().is_some_and(|route| {
                !value("endpoint")
                    .is_some_and(|path| usage_route_prefix_for_endpoint(path) == *route)
            })
            || query
                .model
                .as_deref()
                .is_some_and(|model| !MODELS.iter().any(|field| value(field) == Some(model)))
            || query.min_cache_read.is_some_and(|min| {
                value("cacheReadInputTokens")
                    .and_then(|s| s.parse::<i32>().ok())
                    .is_none_or(|v| v < min)
            })
            || query.min_first_token_latency_ms.is_some_and(|min| {
                value("firstTokenLatencyMs")
                    .and_then(|s| s.parse::<u64>().ok())
                    .is_none_or(|v| v < min)
            })
        {
            return Match::Miss;
        }
        if query.since.is_some() || query.until.is_some() {
            let Some(time) = value("createdAt").and_then(|s| s.parse::<DateTime<Utc>>().ok())
            else {
                return Match::Miss;
            };
            if query.since.is_some_and(|since| time < since)
                || query.until.is_some_and(|until| time > until)
            {
                return Match::Miss;
            }
        }
        // 省略过诊断或尝试的快照无法证明全文不匹配，也无法拼出完整详情。
        if row[2].as_deref() == Some("b:true") {
            return Match::Incomplete;
        }
        if self.search.is_empty()
            || self.fields.iter().zip(row).any(|(name, encoded)| {
                if !SEARCH.contains(name) {
                    return false;
                }
                let Some((_, raw)) = encoded.as_deref().and_then(|s| s.split_once(':')) else {
                    return false;
                };
                if matches!(*name, "estimatedCostUsd" | "originalCostUsd") {
                    return raw
                        .parse::<f64>()
                        .is_ok_and(|amount| amount.to_string().contains(&self.search));
                }
                raw.to_ascii_lowercase().contains(&self.search)
            })
        {
            Match::Hit
        } else {
            Match::SearchDiagnostics
        }
    }
}
