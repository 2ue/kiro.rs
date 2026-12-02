#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheUsage {
    pub total_input_tokens: i32,
    pub input_tokens: i32,
    pub output_tokens: i32,
    pub cache_creation_input_tokens: i32,
    pub cache_read_input_tokens: i32,
    pub cache_creation_5m_input_tokens: i32,
    pub cache_creation_1h_input_tokens: i32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UpstreamUsage {
    pub input_tokens: i32,
    pub output_tokens: i32,
    pub cache_read_input_tokens: i32,
    pub cache_creation_input_tokens: i32,
    pub cache_creation_5m_input_tokens: i32,
    pub cache_creation_1h_input_tokens: i32,
}

/// Duration a cache write is reported under (`ephemeral_5m` / `ephemeral_1h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheWriteTtl {
    FiveMinutes,
    OneHour,
}

/// The TTL the client asked for: the longest `cache_control.ttl` it set anywhere in the request.
/// `None` when no breakpoint carried a `ttl` (a bare `cache_control` counts as unspecified).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestCacheTtl(pub Option<CacheWriteTtl>);

impl RequestCacheTtl {
    /// Merges another marker; the longest TTL wins (top-level automatic caching included).
    pub fn with_top_level(self, other: Option<CacheWriteTtl>) -> Self {
        match (self.0, other) {
            (Some(CacheWriteTtl::OneHour), _) | (_, Some(CacheWriteTtl::OneHour)) => {
                Self(Some(CacheWriteTtl::OneHour))
            }
            (Some(ttl), _) | (None, Some(ttl)) => Self(Some(ttl)),
            (None, None) => Self(None),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawUsage {
    pub input_tokens: i32,
    pub output_tokens: i32,
    pub cache_creation_input_tokens: i32,
    pub cache_read_input_tokens: i32,
    pub cache_creation_5m_input_tokens: i32,
    pub cache_creation_1h_input_tokens: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageCapabilities {
    pub has_cache_creation: bool,
    pub has_cache_write_ttl_split: bool,
    pub requires_explicit_cache_marker: bool,
}
