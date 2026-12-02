pub mod bounded;
pub(crate) mod cost_floor;
pub mod creation_control;
pub mod hit_shaping;
pub(crate) mod policy;
pub mod prefix_tool_plus;
pub(crate) mod projection;
pub(crate) mod projection_template;
pub mod reported;
pub mod simulation;
pub(crate) mod tracker;
pub mod ttl;
pub(crate) mod zero_usage;

pub use crate::common::contracts::usage::{
    CacheUsage, CacheWriteTtl, RawUsage, RequestCacheTtl, UpstreamUsage, UsageCapabilities,
};
pub(crate) use hit_shaping::normalize_shaped_cache_usage;
pub use reported::ReportedCacheUsagePolicy;
pub use simulation::{CacheAmplification, CacheSimulation};

impl CacheUsage {
    /// Puts the whole cache write into one TTL bucket. This is the only place the final 5m/1h
    /// split is set: every shaping step before it may move the split around, so the route's
    /// cache TTL mode is applied last.
    /// 上报的 input 永远不为 0：官方在最后一个缓存断点之后总会剩下几个 token。
    ///
    /// 有读取或写入、但 input 为 0 时，从读取（没有读取时从写入）挪 1 个 token 到 input，
    /// 总输入不变。全部为 0 时（例如没有任何输入统计）保持原样。
    pub fn with_nonzero_input(mut self) -> Self {
        if self.input_tokens > 0 {
            return self;
        }
        self.input_tokens = 0;
        if self.cache_read_input_tokens > 0 {
            self.cache_read_input_tokens -= 1;
        } else if self.cache_creation_input_tokens > 0 {
            self.cache_creation_input_tokens -= 1;
            if self.cache_creation_1h_input_tokens > 0 {
                self.cache_creation_1h_input_tokens -= 1;
            } else if self.cache_creation_5m_input_tokens > 0 {
                self.cache_creation_5m_input_tokens -= 1;
            }
        } else {
            return self;
        }
        self.input_tokens = 1;
        self
    }

    #[cfg(test)]
    fn raw_projection(self) -> RawUsage {
        RawUsage {
            input_tokens: self.input_tokens.max(0),
            output_tokens: self.output_tokens.max(0),
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        }
    }

    pub(super) fn from_raw_usage(raw: RawUsage) -> Self {
        Self {
            total_input_tokens: raw.total_input_tokens(),
            input_tokens: raw.input_tokens,
            output_tokens: raw.output_tokens,
            cache_creation_input_tokens: raw.cache_creation_input_tokens,
            cache_read_input_tokens: raw.cache_read_input_tokens,
            cache_creation_5m_input_tokens: raw.cache_creation_5m_input_tokens,
            cache_creation_1h_input_tokens: raw.cache_creation_1h_input_tokens,
        }
    }

    pub(crate) fn reported_total_input_tokens(self) -> i32 {
        self.input_tokens
            .max(0)
            .saturating_add(self.cache_read_input_tokens.max(0))
            .saturating_add(self.cache_creation_input_tokens.max(0))
    }
}
impl RawUsage {
    pub fn uncached(input_tokens: i32, output_tokens: i32) -> Self {
        Self {
            input_tokens: input_tokens.max(0),
            output_tokens: output_tokens.max(0),
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        }
    }

    pub fn to_cache_usage(self) -> CacheUsage {
        CacheUsage::from_raw_usage(self.normalized())
    }

    pub(super) fn normalized(self) -> Self {
        Self {
            input_tokens: self.input_tokens.max(0),
            output_tokens: self.output_tokens.max(0),
            cache_creation_input_tokens: self.cache_creation_input_tokens.max(0),
            cache_read_input_tokens: self.cache_read_input_tokens.max(0),
            cache_creation_5m_input_tokens: self
                .cache_creation_5m_input_tokens
                .max(0)
                .min(self.cache_creation_input_tokens.max(0)),
            cache_creation_1h_input_tokens: self.cache_creation_1h_input_tokens.max(0).min(
                self.cache_creation_input_tokens
                    .max(0)
                    .saturating_sub(self.cache_creation_5m_input_tokens.max(0)),
            ),
        }
    }

    fn total_input_tokens(self) -> i32 {
        self.input_tokens
            .max(0)
            .saturating_add(self.cache_read_input_tokens.max(0))
            .saturating_add(self.cache_creation_input_tokens.max(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D1：上报的 input 永远不为 0；从读取（没有时从写入）挪 1 个 token，总输入不变。
    #[test]
    fn reported_input_is_never_zero() {
        let from_read = CacheUsage {
            total_input_tokens: 1000,
            input_tokens: 0,
            output_tokens: 5,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 1000,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        }
        .with_nonzero_input();
        assert_eq!(from_read.input_tokens, 1);
        assert_eq!(from_read.cache_read_input_tokens, 999);
        assert_eq!(from_read.reported_total_input_tokens(), 1000);

        let from_creation = CacheUsage {
            total_input_tokens: 500,
            input_tokens: 0,
            output_tokens: 5,
            cache_creation_input_tokens: 500,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 500,
        }
        .with_nonzero_input();
        assert_eq!(from_creation.input_tokens, 1);
        assert_eq!(from_creation.cache_creation_input_tokens, 499);
        assert_eq!(from_creation.cache_creation_1h_input_tokens, 499);

        let untouched = CacheUsage {
            total_input_tokens: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        };
        assert_eq!(untouched.with_nonzero_input(), untouched);
        let normal = CacheUsage {
            input_tokens: 7,
            ..from_read
        };
        assert_eq!(normal.with_nonzero_input(), normal);
    }
}

#[cfg(test)]
mod legacy_cache_tests;

#[cfg(test)]
pub(crate) mod legacy_tracker_test_support;
