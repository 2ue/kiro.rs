#[allow(unused_imports)]
use super::*;

pub(crate) fn normalize_reported_usage_path_prefix(prefix: &str) -> Option<String> {
    let trimmed = prefix.trim();
    if trimmed.is_empty() {
        return None;
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{}", trimmed)
    };
    let normalized = with_slash.trim_end_matches('/').to_string();
    Some(if normalized.is_empty() {
        "/".to_string()
    } else {
        normalized
    })
}

pub(crate) fn reported_usage_path_matches(prefix: &str, path: &str) -> bool {
    if prefix == "/" {
        return true;
    }
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub fn normalize_defined_cache_route(route: &str) -> Option<String> {
    let trimmed = route.trim();
    if trimmed.is_empty() {
        return None;
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{}", trimmed)
    };
    let normalized = with_slash.trim_end_matches('/').to_ascii_lowercase();
    let name = normalized.strip_prefix("/dfcache/")?;
    if name.is_empty()
        || name.contains('/')
        || name.len() > 64
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return None;
    }
    Some(format!("/dfcache/{name}"))
}

pub fn normalize_legacy_defined_cache_routes(routes: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    routes
        .iter()
        .filter_map(|route| normalize_defined_cache_route(route))
        .filter(|route| seen.insert(route.clone()))
        .collect()
}

pub(crate) fn normalize_route_rule(rule: &str) -> Option<String> {
    let trimmed = rule.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "*" {
        return Some("*".to_string());
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    };
    let normalized = with_slash.trim_end_matches('/').to_ascii_lowercase();
    Some(if normalized.is_empty() {
        "/".to_string()
    } else {
        normalized
    })
}

pub(crate) fn normalize_route_rules(rules: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    rules
        .iter()
        .filter_map(|rule| normalize_route_rule(rule))
        .filter(|rule| seen.insert(rule.clone()))
        .collect()
}

/// 账号路由规则里的一项是否匹配这次请求。规则写的是路由键（`/claude/cc`、`/gemini`），与请求所在的路由完全
/// 一致才算匹配；`*` 匹配全部。路由键之后紧跟的是接口路径的版本段（`/v1/...`、`/v1beta/...`），所以
/// 默认路由 `/claude` 的规则不会匹配 `/claude/cc/v1/messages`。
pub(crate) fn route_rule_matches(rule: &str, endpoint: &str) -> bool {
    let Some(rule) = normalize_route_rule(rule) else {
        return false;
    };
    if rule == "*" {
        return true;
    }
    let endpoint = endpoint.trim().to_ascii_lowercase();
    let Some(rest) = endpoint.strip_prefix(&rule) else {
        return false;
    };
    rest.is_empty()
        || ["/v1", "/v1beta"].iter().any(|version| {
            rest.strip_prefix(version)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
        })
}
