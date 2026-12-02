use super::CacheUsage;
pub use crate::common::contracts::usage::{CacheWriteTtl, RequestCacheTtl};

impl CacheUsage {
    pub fn with_cache_creation_ttl(mut self, ttl: CacheWriteTtl) -> Self {
        let creation = self.cache_creation_input_tokens.max(0);
        let (five_minutes, one_hour) = match ttl {
            CacheWriteTtl::FiveMinutes => (creation, 0),
            CacheWriteTtl::OneHour => (0, creation),
        };
        self.cache_creation_5m_input_tokens = five_minutes;
        self.cache_creation_1h_input_tokens = one_hour;
        self
    }
}

/// Resolves the reported TTL for a cache write from the route's mode. `upstream_has_1h` is true
/// only when an external channel reported a non-zero `ephemeral_1h_input_tokens`.
pub fn resolve_cache_write_ttl(
    mode: crate::config::CacheTtlMode,
    request: RequestCacheTtl,
    upstream_has_1h: bool,
) -> CacheWriteTtl {
    use crate::config::CacheTtlMode;
    match mode {
        CacheTtlMode::FollowRequestDefault5m => request.0.unwrap_or(CacheWriteTtl::FiveMinutes),
        CacheTtlMode::FollowRequestDefault1h => request.0.unwrap_or(CacheWriteTtl::OneHour),
        CacheTtlMode::Force5m => CacheWriteTtl::FiveMinutes,
        CacheTtlMode::Force1h => CacheWriteTtl::OneHour,
        CacheTtlMode::UpstreamThenRequestDefault5m if upstream_has_1h => CacheWriteTtl::OneHour,
        CacheTtlMode::UpstreamThenRequestDefault5m => {
            request.0.unwrap_or(CacheWriteTtl::FiveMinutes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cache_ttl_modes_resolve_as_documented() {
        use crate::config::CacheTtlMode::*;
        use CacheWriteTtl::*;
        let unset = RequestCacheTtl(None);
        let asked_5m = RequestCacheTtl(Some(FiveMinutes));
        let asked_1h = RequestCacheTtl(Some(OneHour));
        let cases = [
            (FollowRequestDefault5m, unset, false, FiveMinutes),
            (FollowRequestDefault5m, asked_1h, false, OneHour),
            (FollowRequestDefault1h, unset, false, OneHour),
            (FollowRequestDefault1h, asked_5m, false, FiveMinutes),
            (Force5m, asked_1h, true, FiveMinutes),
            (Force1h, asked_5m, false, OneHour),
            // Channel-first: a channel 1h write wins over the request.
            (UpstreamThenRequestDefault5m, asked_5m, true, OneHour),
            // A channel that reported only 5m (or nothing) falls back to the request.
            (UpstreamThenRequestDefault5m, asked_1h, false, OneHour),
            (UpstreamThenRequestDefault5m, unset, false, FiveMinutes),
        ];
        for (mode, request, upstream_1h, expected) in cases {
            assert_eq!(
                resolve_cache_write_ttl(mode, request, upstream_1h),
                expected,
                "{mode:?} {request:?} upstream_1h={upstream_1h}"
            );
        }
    }

    #[test]
    fn cache_ttl_modes_use_the_wire_names_the_ui_sends() {
        use crate::config::{CacheTtlMode, CacheTtlPolicy};
        for (wire, mode) in [
            (
                "follow_request_default_5m",
                CacheTtlMode::FollowRequestDefault5m,
            ),
            (
                "follow_request_default_1h",
                CacheTtlMode::FollowRequestDefault1h,
            ),
            ("force_5m", CacheTtlMode::Force5m),
            ("force_1h", CacheTtlMode::Force1h),
            (
                "upstream_then_request_default_5m",
                CacheTtlMode::UpstreamThenRequestDefault5m,
            ),
        ] {
            assert_eq!(serde_json::to_value(mode).unwrap(), json!(wire));
            assert_eq!(
                serde_json::from_value::<CacheTtlMode>(json!(wire)).unwrap(),
                mode
            );
        }
        let policy: CacheTtlPolicy =
            serde_json::from_value(json!({"account": "upstream_then_request_default_5m"})).unwrap();
        assert_eq!(policy.account, CacheTtlMode::UpstreamThenRequestDefault5m);
    }
}
