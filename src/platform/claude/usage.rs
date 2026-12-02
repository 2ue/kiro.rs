use serde_json::json;

use crate::common::contracts::usage::CacheUsage;

pub(crate) fn write_projected_usage(
    usage: &mut serde_json::Value,
    projected: CacheUsage,
) -> Option<()> {
    let projected_json = projected.to_anthropic_usage_json();
    let obj = usage.as_object_mut()?;
    let projected_obj = projected_json.as_object()?;
    for (key, value) in projected_obj {
        obj.insert(key.clone(), value.clone());
    }
    obj.remove("cache_creation_5m_input_tokens");
    obj.remove("cache_creation_1h_input_tokens");
    apply_projected_cache_creation_breakdown(obj, projected);
    Some(())
}

pub(crate) fn apply_projected_cache_creation_breakdown(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    usage: CacheUsage,
) {
    match usage.cache_creation_breakdown_json() {
        Some(breakdown) => {
            obj.insert("cache_creation".to_string(), breakdown);
        }
        None => {
            obj.remove("cache_creation");
        }
    }
}

impl CacheUsage {
    pub fn to_anthropic_usage_json(self) -> serde_json::Value {
        self.to_anthropic_usage_json_with_thinking_tokens(None)
    }

    pub fn to_anthropic_usage_json_with_thinking_tokens(
        self,
        thinking_tokens: Option<i32>,
    ) -> serde_json::Value {
        let mut usage = json!({
            "input_tokens": self.input_tokens,
            "output_tokens": self.output_tokens,
            "cache_creation_input_tokens": self.cache_creation_input_tokens,
            "cache_read_input_tokens": self.cache_read_input_tokens,
            // Anthropic's MessageDeltaUsage schema keeps these optional payloads
            // present as null when the request did not use thinking or server tools.
            "output_tokens_details": null,
            "server_tool_use": null
        });
        if let Some(breakdown) = self.cache_creation_breakdown_json() {
            usage["cache_creation"] = breakdown;
        }

        if let Some(thinking_tokens) = thinking_tokens.filter(|tokens| *tokens > 0) {
            usage["output_tokens_details"] = json!({
                "thinking_tokens": thinking_tokens,
            });
        }

        usage
    }

    /// The standard `cache_creation` object (`ephemeral_5m_input_tokens` /
    /// `ephemeral_1h_input_tokens`), present only when there is a cache write. The two fields
    /// always add up to `cache_creation_input_tokens`; any unassigned remainder counts as 5m.
    pub fn cache_creation_breakdown_json(self) -> Option<serde_json::Value> {
        let creation = self.cache_creation_input_tokens.max(0);
        if creation == 0 {
            return None;
        }
        let one_hour = self.cache_creation_1h_input_tokens.max(0).min(creation);
        Some(json!({
            "ephemeral_5m_input_tokens": creation - one_hour,
            "ephemeral_1h_input_tokens": one_hour,
        }))
    }
}
