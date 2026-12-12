//! Raise the outbound output budget when an upstream model cannot produce text
//! under a small `max_tokens`.
//!
//! Some third-party models spend almost the whole budget on reasoning and then
//! return an empty `text` block. The client's requested budget stays untouched
//! until an account opts in with a matching rule, so conformant upstreams are
//! unaffected.

use bytes::Bytes;
use serde::Deserialize;
use serde_json::Value;

/// One `source` -> minimum output budget rule. `source` matches the outbound
/// model name, case-insensitively, and a trailing `*` makes it a prefix match.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelMinMaxTokensRule {
    pub source: String,
    pub min_max_tokens: i32,
}

use serde::Serialize;

impl ModelMinMaxTokensRule {
    fn matches(&self, model: &str) -> bool {
        let source = self.source.trim().to_ascii_lowercase();
        if source.is_empty() {
            return false;
        }
        match source.strip_suffix('*') {
            Some(prefix) => model.starts_with(prefix),
            None => model == source,
        }
    }
}

/// The floor this model needs, or `None` when no rule matches.
pub(crate) fn min_max_tokens_for<'a>(
    rules: &'a [ModelMinMaxTokensRule],
    model: Option<&str>,
) -> Option<i32> {
    let model = model?.trim().to_ascii_lowercase();
    if model.is_empty() {
        return None;
    }
    rules
        .iter()
        .filter(|rule| rule.min_max_tokens > 0 && rule.matches(&model))
        .map(|rule| rule.min_max_tokens)
        .max()
}

/// Raise `max_tokens` to the floor when the body asks for less. Bodies that
/// already meet the floor, or that do not parse, pass through untouched.
pub(crate) fn apply_min_max_tokens(body: Bytes, floor: i32) -> Bytes {
    if floor <= 0 {
        return body;
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(object) = value.as_object_mut() else {
        return body;
    };
    let current = object
        .get("max_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if current >= i64::from(floor) {
        return body;
    }
    object.insert("max_tokens".to_string(), Value::from(floor));
    match serde_json::to_vec(&value) {
        Ok(bytes) => Bytes::from(bytes),
        Err(_) => body,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(source: &str, min: i32) -> ModelMinMaxTokensRule {
        ModelMinMaxTokensRule {
            source: source.to_string(),
            min_max_tokens: min,
        }
    }

    #[test]
    fn exact_and_prefix_rules_match_case_insensitively() {
        let rules = vec![rule("K3", 1024), rule("k3.1-*", 2048)];
        assert_eq!(min_max_tokens_for(&rules, Some("k3")), Some(1024));
        assert_eq!(min_max_tokens_for(&rules, Some("K3.1-PRO")), Some(2048));
        assert_eq!(min_max_tokens_for(&rules, Some("claude-opus-5-5")), None);
        assert_eq!(min_max_tokens_for(&rules, None), None);
    }

    #[test]
    fn the_highest_matching_floor_wins() {
        let rules = vec![rule("k3*", 512), rule("k3.1-pro", 4096)];
        assert_eq!(min_max_tokens_for(&rules, Some("k3.1-pro")), Some(4096));
    }

    #[test]
    fn body_is_raised_to_the_floor_and_left_alone_above_it() {
        let small = Bytes::from_static(br#"{"model":"k3","max_tokens":128}"#);
        let raised = apply_min_max_tokens(small, 2048);
        let value: Value = serde_json::from_slice(&raised).unwrap();
        assert_eq!(value["max_tokens"], Value::from(2048));

        let large = Bytes::from_static(br#"{"model":"k3","max_tokens":8192}"#);
        assert_eq!(apply_min_max_tokens(large.clone(), 2048), large);
    }

    #[test]
    fn missing_max_tokens_gets_the_floor_and_garbage_passes_through() {
        let absent = Bytes::from_static(br#"{"model":"k3"}"#);
        let value: Value = serde_json::from_slice(&apply_min_max_tokens(absent, 1024)).unwrap();
        assert_eq!(value["max_tokens"], Value::from(1024));

        let garbage = Bytes::from_static(b"not json");
        assert_eq!(apply_min_max_tokens(garbage.clone(), 1024), garbage);
    }
}
