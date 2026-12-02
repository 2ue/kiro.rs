#[cfg(test)]
use serde_json::json;

pub use crate::shaping::{
    CacheAmplification, CacheSimulation, CacheUsage, CacheWriteTtl, RawUsage,
    ReportedCacheUsagePolicy, RequestCacheTtl,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn cache_ttl_request(
        markers: &[serde_json::Value],
    ) -> crate::anthropic::types::MessagesRequest {
        let content: Vec<serde_json::Value> = markers
            .iter()
            .map(|marker| json!({"type": "text", "text": "x", "cache_control": marker}))
            .collect();
        serde_json::from_value(json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 16,
            "messages": [{"role": "user", "content": content}]
        }))
        .unwrap()
    }

    #[test]
    fn cache_ttl_request_marker_reads_explicit_ttl_only() {
        use CacheWriteTtl::*;
        let read = |markers: &[serde_json::Value]| {
            RequestCacheTtl::from_request(&cache_ttl_request(markers)).0
        };
        // A bare cache_control does not specify a duration.
        assert_eq!(read(&[json!({"type": "ephemeral"})]), None);
        assert_eq!(
            read(&[json!({"type": "ephemeral", "ttl": "5m"})]),
            Some(FiveMinutes)
        );
        assert_eq!(
            read(&[json!({"type": "ephemeral", "ttl": "1h"})]),
            Some(OneHour)
        );
        // Any 1h breakpoint wins, even when a later breakpoint is 5m.
        assert_eq!(
            read(&[
                json!({"type": "ephemeral", "ttl": "1h"}),
                json!({"type": "ephemeral", "ttl": "5m"})
            ]),
            Some(OneHour)
        );
        assert_eq!(
            read(&[json!({"type": "ephemeral", "ttl": 3600})]),
            Some(OneHour)
        );
        // Top-level automatic caching merges in.
        assert_eq!(
            RequestCacheTtl(None).with_top_level(Some(OneHour)),
            RequestCacheTtl(Some(OneHour))
        );
    }

    #[test]
    fn cache_ttl_output_uses_standard_ephemeral_fields() {
        let usage = CacheUsage {
            total_input_tokens: 10_000,
            input_tokens: 100,
            output_tokens: 5,
            cache_creation_input_tokens: 9_000,
            cache_read_input_tokens: 900,
            // Split left by earlier shaping steps; the TTL mode replaces it.
            cache_creation_5m_input_tokens: 4_000,
            cache_creation_1h_input_tokens: 5_000,
        };
        let five = usage
            .with_cache_creation_ttl(CacheWriteTtl::FiveMinutes)
            .to_anthropic_usage_json();
        assert_eq!(five["cache_creation_input_tokens"], 9_000);
        assert_eq!(five["cache_creation"]["ephemeral_5m_input_tokens"], 9_000);
        assert_eq!(five["cache_creation"]["ephemeral_1h_input_tokens"], 0);
        assert_eq!(five["output_tokens_details"], json!(null));
        assert_eq!(five["server_tool_use"], json!(null));

        let hour = usage
            .with_cache_creation_ttl(CacheWriteTtl::OneHour)
            .to_anthropic_usage_json();
        assert_eq!(hour["cache_creation"]["ephemeral_5m_input_tokens"], 0);
        assert_eq!(hour["cache_creation"]["ephemeral_1h_input_tokens"], 9_000);

        // No write: no cache_creation object, as in Anthropic responses without writes.
        let no_write = CacheUsage {
            cache_creation_input_tokens: 0,
            ..usage
        }
        .with_cache_creation_ttl(CacheWriteTtl::OneHour)
        .to_anthropic_usage_json();
        assert!(no_write.get("cache_creation").is_none());
    }
}
