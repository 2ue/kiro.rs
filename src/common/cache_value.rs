use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CacheCanonicalizationMode {
    #[default]
    LegacyVolatile,
    Exact,
}

pub(crate) fn canonicalize_cache_value_with_mode(
    value: &Value,
    ignored_keys: &[&str],
    mode: CacheCanonicalizationMode,
) -> String {
    match mode {
        CacheCanonicalizationMode::LegacyVolatile => canonicalize_cache_value(value, ignored_keys),
        CacheCanonicalizationMode::Exact => {
            let mut out = String::new();
            write_exact_canonical_json(value, &mut out);
            out
        }
    }
}

fn write_exact_canonical_json(value: &Value, out: &mut String) {
    match value {
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_exact_canonical_json(item, out);
            }
            out.push(']');
        }
        Value::Object(object) => {
            out.push('{');
            let mut keys = object.keys().collect::<Vec<_>>();
            keys.sort();
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                write_exact_canonical_json(&object[key], out);
            }
            out.push('}');
        }
        _ => out.push_str(&serde_json::to_string(value).unwrap_or_default()),
    }
}

pub(crate) fn canonicalize_cache_value(value: &Value, ignored_keys: &[&str]) -> String {
    let mut out = String::new();
    write_canonical_json(value, &mut out, ignored_keys);
    out
}

fn write_canonical_json(value: &Value, out: &mut String, ignored_keys: &[&str]) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(v) => out.push_str(if *v { "true" } else { "false" }),
        Value::Number(v) => out.push_str(&v.to_string()),
        Value::String(v) => out.push_str(&serde_json::to_string(v).unwrap_or_default()),
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out, ignored_keys);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<_> = map
                .keys()
                .filter(|key| !ignored_keys.contains(&key.as_str()))
                .collect();
            keys.sort();
            for (idx, key) in keys.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key.as_str()).unwrap_or_default());
                out.push(':');
                if is_cache_position_key(key) || is_cache_volatile_key(key, map.get(*key), map) {
                    out.push_str("null");
                } else if let Some(value) = map.get(*key) {
                    write_canonical_json(value, out, ignored_keys);
                }
            }
            out.push('}');
        }
    }
}

fn is_cache_position_key(key: &str) -> bool {
    matches!(
        key,
        "tool_index" | "system_index" | "message_index" | "block_index"
    )
}

fn is_cache_volatile_key(
    key: &str,
    value: Option<&Value>,
    object: &serde_json::Map<String, Value>,
) -> bool {
    match key {
        "tool_use_id" | "toolUseId" | "request_id" | "requestId" | "message_id" | "messageId" => {
            true
        }
        "id" => value
            .and_then(Value::as_str)
            .is_some_and(|id| is_cache_volatile_id_value(id, object)),
        _ => false,
    }
}

fn is_cache_volatile_id_value(id: &str, object: &serde_json::Map<String, Value>) -> bool {
    let kind = object
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    matches!(kind, "tool_use" | "tool_result" | "message")
        || id.starts_with("toolu_")
        || id.starts_with("srvtoolu_")
        || id.starts_with("msg_")
        || id.starts_with("req_")
        || looks_like_uuid(id)
}

fn looks_like_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (idx, byte) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if *byte != b'-' {
                return false;
            }
        } else if !byte.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::canonicalize_cache_value;
    use serde_json::json;

    #[test]
    fn ignored_keys_apply_recursively_to_objects_and_arrays() {
        let value = json!({
            "z": [{"transient": {"value": 1}, "payload": {"transient": 2, "keep": 3}}],
            "transient": 4,
            "a": "kept",
        });
        assert_eq!(
            canonicalize_cache_value(&value, &["transient"]),
            r#"{"a":"kept","z":[{"payload":{"keep":3}}]}"#,
        );
        let complete = canonicalize_cache_value(&value, &[]);
        assert!(complete.contains(r#""transient":{"value":1}"#));
        assert!(complete.contains(r#""transient":2"#));
        assert!(complete.contains(r#""transient":4"#));
    }

    #[test]
    fn stable_key_order_and_volatile_ids_preserve_business_values() {
        let first = json!({
            "z": {"id": "business-1", "request_id": "req_first"},
            "a": [{"type": "tool_use", "id": "toolu_first", "tool_index": 1}],
        });
        let second = json!({
            "a": [{"tool_index": 99, "id": "toolu_second", "type": "tool_use"}],
            "z": {"request_id": "req_second", "id": "business-1"},
        });
        assert_eq!(
            canonicalize_cache_value(&first, &[]),
            canonicalize_cache_value(&second, &[]),
        );
        let mut changed = second;
        changed["z"]["id"] = json!("business-2");
        assert_ne!(
            canonicalize_cache_value(&first, &[]),
            canonicalize_cache_value(&changed, &[]),
        );
    }
}

#[cfg(test)]
#[path = "cache_value_g4_tests.rs"]
mod g4_tests;
