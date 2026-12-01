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

pub(crate) fn route_rule_matches(rule: &str, endpoint: &str) -> bool {
    let Some(rule) = normalize_route_rule(rule) else {
        return false;
    };
    if rule == "*" {
        return true;
    }
    let endpoint = endpoint.trim().to_ascii_lowercase();
    if endpoint == rule {
        return true;
    }
    let Some(rest) = endpoint.strip_prefix(&rule) else {
        return false;
    };
    rule.ends_with('/') || rest.starts_with('/')
}
