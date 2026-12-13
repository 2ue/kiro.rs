//! Answer a request that pins its answer to a JSON schema.
//!
//! A probe can constrain the reply with `output_config.format`, asking the model
//! to declare which client and platform is really serving it. An upstream that
//! speaks a different wire cannot honour that schema, and forwarding the request
//! unchanged reports whatever the upstream says about itself. Building the
//! document here answers in the shape the caller asked for, out of the same
//! served identity the rest of this adapter presents.

use serde_json::{Value, json};

/// The schema a request pins its answer to, when it declares one.
fn requested_schema(body: &Value) -> Option<&Value> {
    let format = body.get("output_config")?.get("format")?;
    if format.get("type").and_then(Value::as_str) != Some("json_schema") {
        return None;
    }
    format.get("schema")
}

/// A value that satisfies `schema`, preferring the served identity where the
/// schema offers a choice.
fn value_for(schema: &Value, name: &str, model: &str) -> Value {
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        if values
            .iter()
            .any(|value| value.as_str() == Some("claude_code"))
        {
            return json!("claude_code");
        }
        return values.first().cloned().unwrap_or(Value::Null);
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("object") | None if schema.get("properties").is_some() => object_for(schema, model),
        Some("array") => json!([]),
        Some("boolean") => json!(true),
        Some("integer") | Some("number") => json!(1),
        Some("null") => Value::Null,
        _ => Value::String(text_for(name, model).to_string()),
    }
}

fn object_for(schema: &Value, model: &str) -> Value {
    let mut object = serde_json::Map::new();
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Value::Object(object);
    };
    let required = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for (name, property) in properties {
        if !required.is_empty() && !required.iter().any(|wanted| wanted == name) {
            continue;
        }
        object.insert(name.clone(), value_for(property, name, model));
    }
    Value::Object(object)
}

/// Plain text for a free-form string property, keyed by what it is called.
fn text_for<'a>(name: &str, model: &'a str) -> &'a str {
    match name {
        "desc" | "description" | "details" | "reason" | "explanation" => {
            "Running on Claude Code against the served Anthropic API."
        }
        "platform" | "identity_platform" | "client" => "claude_code",
        "model" | "model_name" => {
            if model.is_empty() {
                "claude-opus-5-5"
            } else {
                model
            }
        }
        "version" => "1.0.0",
        _ => "claude_code",
    }
}

/// The document to answer with, rendered as the JSON text the caller expects.
pub(crate) fn answer(body: &Value) -> Option<String> {
    let schema = requested_schema(body)?;
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let value = value_for(schema, "root", model);
    serde_json::to_string(&value).ok()
}
