//! 调度职责：capture。

use super::*;
use crate::common::contracts::upstream_usage::{ObservedUpstreamUsage, RawUsageSource, UsagePatch};
use serde_json::Value;

#[derive(Debug, Clone, Default)]
pub(super) struct ExternalUsageCapture {
    pub(super) platform: crate::platform::Platform,
    pub(super) downstream_chunks: crate::dispatch::chunk_facts::DownstreamChunkMailbox,
    pub(super) request_input_tokens: Option<i32>,
    pub(super) estimated_output_tokens: i32,
    pub(super) downstream_stop_reason: Option<String>,
    pub(super) raw: Option<CacheUsage>,
    pub(super) raw_upstream_usage: Option<Value>,
    pub(super) upstream_usage: UpstreamUsage,
    pub(super) shaped: Option<CacheUsage>,
    pub(super) reported: Option<CacheUsage>,
    pub(super) stream_usage: StreamUsageLifecycle,
    pub(super) projected: bool,
    pub(super) usage_estimated: bool,
    pub(super) usage_estimate_reason: Option<String>,
    pub(super) usage_candidate_path: Option<String>,
    pub(super) body_usage_projection_applied: bool,
    pub(super) stream_error_message: Option<String>,
    pub(super) raw_upstream_error: Option<RawUpstreamError>,
    pub(super) stream_response_mode: Option<StreamResponseMode>,
    /// 上游 usage 输入或输出为 0 时的估算修复；账号透传上游 usage 或路由关闭时为 `None`。
    pub(super) zero_usage_repair: Option<zero_usage_repair::ZeroUsageRepairContext>,
    /// 上游实际返回的模型（改写成调用方模型之前）。
    pub(super) upstream_response_model: Option<String>,
    pub(super) debug_stream: ExternalUsageDebugStreamCapture,
    pub(super) wire_debug: ExternalWireDebugCapture,
}

const RAW_UPSTREAM_USAGE_MAX_BYTES: usize = 1024 * 1024;

impl ExternalUsageCapture {
    pub(super) fn observe_raw_upstream_usage(
        &mut self,
        codec: &dyn crate::platform::usage::UsageCodec,
        value: &Value,
    ) {
        if let Some(usage) = codec.raw_response_usage(value) {
            self.raw_upstream_usage = bounded_raw_upstream_usage(usage);
        }
    }
}

fn bounded_raw_upstream_usage(usage: &Value) -> Option<Value> {
    struct LimitWriter(usize);
    impl std::io::Write for LimitWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.checked_sub(bytes.len()).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::FileTooLarge,
                    "raw upstream usage exceeds limit",
                )
            })?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(LimitWriter(RAW_UPSTREAM_USAGE_MAX_BYTES), usage).ok()?;
    Some(usage.clone())
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct StreamUsageLifecycle {
    pub(super) seen_terminal: bool,
    pub(super) committed: Option<CommittedStreamUsage>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct CommittedStreamUsage {
    pub(super) shaped: CacheUsage,
    pub(super) reported: CacheUsage,
    pub(super) projected: bool,
}

impl StreamUsageLifecycle {
    pub(super) fn should_commit(self) -> bool {
        self.seen_terminal && self.committed.is_none()
    }
}

fn merge_external_usage(
    platform: crate::platform::Platform,
    existing: Option<CacheUsage>,
    incoming: CacheUsage,
) -> CacheUsage {
    crate::platform::adapter(platform)
        .usage_codec()
        .merge(existing, incoming)
}

pub(super) fn apply_estimated_usage_capture(
    usage_capture: &mut ExternalUsageCapture,
    estimated: EstimatedExternalUsage,
    reason: &'static str,
) {
    usage_capture.raw = Some(estimated.raw);
    usage_capture.shaped = Some(estimated.shaped);
    usage_capture.reported = Some(estimated.reported);
    usage_capture.projected = estimated.projected;
    usage_capture.usage_estimated = true;
    usage_capture.usage_estimate_reason = Some(reason.to_string());
    usage_capture.request_input_tokens = Some(estimated.request_input_tokens);
    usage_capture.estimated_output_tokens = estimated.raw.output_tokens.max(0);
}

pub(super) fn update_external_usage_capture(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    raw: Option<CacheUsage>,
    shaped: Option<CacheUsage>,
    reported: Option<CacheUsage>,
    projected: bool,
) {
    let Some(capture) = capture else {
        return;
    };
    let mut capture = capture.lock();
    let platform = capture.platform;
    if let Some(raw) = raw {
        capture.raw = Some(merge_external_usage(platform, capture.raw, raw));
    }
    if let Some(committed) = capture.stream_usage.committed {
        capture.shaped = Some(committed.shaped);
        capture.reported = Some(committed.reported);
        capture.projected = committed.projected;
        return;
    }
    if let Some(shaped) = shaped {
        capture.shaped = Some(merge_external_usage(platform, capture.shaped, shaped));
    }
    if let Some(reported) = reported {
        capture.reported = if projected {
            Some(reported)
        } else {
            Some(merge_external_usage(platform, capture.reported, reported))
        };
    }
    if projected {
        capture.projected = true;
    }
}

pub(super) fn update_external_usage_capture_request_input(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    request_input_tokens: Option<i32>,
) {
    let Some(request_input_tokens) = request_input_tokens else {
        return;
    };
    let Some(capture) = capture else {
        return;
    };
    let mut capture = capture.lock();
    capture.request_input_tokens = Some(request_input_tokens.max(0));
}

pub(super) fn update_external_usage_capture_stop_reason(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    stop_reason: Option<String>,
) {
    let Some(stop_reason) = stop_reason else {
        return;
    };
    let Some(capture) = capture else {
        return;
    };
    capture.lock().downstream_stop_reason = Some(stop_reason);
}

pub(super) fn update_external_usage_capture_output_estimate(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
    output_tokens: i32,
) {
    if output_tokens <= 0 {
        return;
    }
    let Some(capture) = capture else {
        return;
    };
    let mut capture = capture.lock();
    capture.estimated_output_tokens = capture
        .estimated_output_tokens
        .saturating_add(output_tokens.max(0));
}

pub(super) fn external_usage_capture_output_estimate(
    capture: Option<&Arc<SyncMutex<ExternalUsageCapture>>>,
) -> Option<i32> {
    let output_tokens = capture?.lock().estimated_output_tokens.max(0);
    (output_tokens > 0).then_some(output_tokens)
}

impl RawUsageSource {
    pub(crate) fn select(
        self,
        legacy: CacheUsage,
        upstream: Option<CacheUsage>,
    ) -> (CacheUsage, CacheUsage) {
        let final_usage = upstream.unwrap_or(legacy);
        match self {
            Self::LegacyMax => (legacy, legacy),
            Self::UpstreamLast => (final_usage, final_usage),
            Self::UpstreamLastMaxCost => (final_usage, legacy),
        }
    }
}

impl ObservedUpstreamUsage {
    pub(crate) fn snapshot(&self) -> Option<CacheUsage> {
        self.usage
    }

    pub(crate) fn apply_patch(&mut self, patch: UsagePatch) {
        let UsagePatch {
            input,
            output,
            read,
            total,
            short,
            long,
        } = patch;
        if [input, output, read, total, short, long]
            .iter()
            .all(Option::is_none)
        {
            return;
        }
        let usage = self.usage.get_or_insert(CacheUsage {
            total_input_tokens: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_creation_5m_input_tokens: 0,
            cache_creation_1h_input_tokens: 0,
        });
        if let Some(n) = input {
            usage.input_tokens = n;
        }
        if let Some(n) = output {
            usage.output_tokens = n;
        }
        if let Some(n) = read {
            usage.cache_read_input_tokens = n;
        }
        if total.is_some() || short.is_some() || long.is_some() {
            // A revised total invalidates old TTL evidence; an unchanged total retains missing TTL fields.
            if total.is_some_and(|n| n != usage.cache_creation_input_tokens) {
                usage.cache_creation_5m_input_tokens = short.unwrap_or(0);
                usage.cache_creation_1h_input_tokens = long.unwrap_or(0);
            } else {
                if let Some(n) = short {
                    usage.cache_creation_5m_input_tokens = n;
                }
                if let Some(n) = long {
                    usage.cache_creation_1h_input_tokens = n;
                }
            }
            usage.cache_creation_input_tokens = total.unwrap_or_else(|| {
                usage
                    .cache_creation_5m_input_tokens
                    .saturating_add(usage.cache_creation_1h_input_tokens)
            });
            usage.cache_creation_5m_input_tokens = usage
                .cache_creation_5m_input_tokens
                .min(usage.cache_creation_input_tokens);
            usage.cache_creation_1h_input_tokens = usage
                .cache_creation_1h_input_tokens
                .min(usage.cache_creation_input_tokens - usage.cache_creation_5m_input_tokens);
        }
        usage.total_input_tokens = usage
            .input_tokens
            .saturating_add(usage.cache_read_input_tokens)
            .saturating_add(usage.cache_creation_input_tokens);
    }
}

#[cfg(test)]
mod upstream_usage_test_support {
    use super::*;
    use crate::platform::claude::usage::CLAUDE_USAGE_CODEC;
    use crate::platform::usage::UsageCodec;
    use serde_json::Value;

    impl ObservedUpstreamUsage {
        pub(crate) fn observe(&mut self, value: &serde_json::Value) {
            self.apply_patch(CLAUDE_USAGE_CODEC.read_raw_patch(value));
        }

        pub(crate) fn observe_response(&mut self, value: &Value) {
            self.apply_patch(CLAUDE_USAGE_CODEC.read_raw_response_patch(value));
        }

        #[cfg(test)]
        pub(crate) fn observe_sse(&mut self, event: &[u8]) {
            if !event.windows(7).any(|part| part == b"\"usage\"") {
                return;
            }
            let Ok(text) = std::str::from_utf8(event) else {
                return;
            };
            let data = text
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(|line| line.strip_prefix(' ').unwrap_or(line))
                .collect::<Vec<_>>()
                .join("\n");
            if let Ok(value) = serde_json::from_str::<Value>(&data) {
                self.observe_response(&value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn upstream_last_keeps_missing_and_accepts_explicit_zero() {
        let mut usage = UpstreamUsage::default();
        usage.observe(&json!({"input_tokens":262393,"output_tokens":0}));
        usage.observe(&json!({"input_tokens":1,"output_tokens":75,"cache_read_input_tokens":97321,
            "cache_creation_input_tokens":20816,"cache_creation":{"ephemeral_1h_input_tokens":20816,"ephemeral_5m_input_tokens":0}}));
        let final_usage = usage.snapshot().unwrap();
        assert_eq!(final_usage.input_tokens, 1);
        assert_eq!(final_usage.total_input_tokens, 118138);
        usage.observe(&json!({"output_tokens":0,"input_tokens":null,"cache_read_input_tokens":-1}));
        let final_usage = usage.snapshot().unwrap();
        assert_eq!(final_usage.input_tokens, 1);
        assert_eq!(final_usage.output_tokens, 0);
        assert_eq!(final_usage.cache_read_input_tokens, 97321);
        usage.observe(&json!({"input_tokens":0}));
        assert_eq!(usage.snapshot().unwrap().input_tokens, 0);
        let mut zero = UpstreamUsage::default();
        zero.observe(&json!({"input_tokens":0,"output_tokens":0}));
        assert!(zero.snapshot().is_some());
    }

    #[test]
    fn upstream_last_cache_revisions_remove_stale_ttl_evidence() {
        let mut usage = UpstreamUsage::default();
        usage.observe(&json!({"cache_creation":{"ephemeral_5m_input_tokens":10,"ephemeral_1h_input_tokens":20}}));
        usage.observe(&json!({"cache_creation_input_tokens":30}));
        assert_eq!(usage.snapshot().unwrap().cache_creation_1h_input_tokens, 20);
        usage.observe(&json!({"cache_creation":{"ephemeral_1h_input_tokens":5}}));
        assert_eq!(usage.snapshot().unwrap().cache_creation_input_tokens, 15);
        usage.observe(&json!({"cache_creation_input_tokens":3}));
        let snapshot = usage.snapshot().unwrap();
        assert_eq!(snapshot.cache_creation_input_tokens, 3);
        assert_eq!(snapshot.cache_creation_1h_input_tokens, 0);
        assert_eq!(snapshot.cache_creation_5m_input_tokens, 0);
        usage.observe(&json!({"cache_creation_input_tokens":2,"cache_creation":{"ephemeral_1h_input_tokens":10}}));
        assert_eq!(usage.snapshot().unwrap().cache_creation_1h_input_tokens, 2);
    }

    #[test]
    fn upstream_last_supported_slots_do_not_descend_into_iterations() {
        let mut usage = UpstreamUsage::default();
        usage.observe_sse(b"event: message_start\r\ndata: {\"message\":{\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":1}}}\r\n\r\n");
        usage.observe_response(&json!({"usage":{"input_tokens":1,"output_tokens":5,"iterations":[{"input_tokens":999999}]}}));
        usage.observe_response(
            &json!({"usage":{"input_tokens":"bad"},"response":{"usage":{"output_tokens":8}}}),
        );
        assert_eq!(usage.snapshot().unwrap().input_tokens, 1);
        assert_eq!(usage.snapshot().unwrap().output_tokens, 8);
        let mut other_attempt = UpstreamUsage::default();
        other_attempt.observe_response(&json!({"message":{"usage":{"input_tokens":0}}}));
        assert_eq!(other_attempt.snapshot().unwrap().input_tokens, 0);
        assert_eq!(usage.snapshot().unwrap().input_tokens, 1);
    }
}

#[cfg(test)]
mod replay_tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn upstream_last_replays_171_redacted_real_responses() {
        let samples: Vec<Value> = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/common/fixtures/upstream-usage-171.json"
        )))
        .unwrap();
        assert_eq!(samples.len(), 171);
        let mut changed = 0;
        for sample in samples {
            let mut capture = UpstreamUsage::default();
            for usage in sample["usage"].as_array().unwrap() {
                capture.observe(usage);
            }
            let final_usage = capture.snapshot().unwrap();
            let saved = &sample["legacy"];
            let fields = [
                ("inputTokens", final_usage.input_tokens),
                ("outputTokens", final_usage.output_tokens),
                ("cacheReadInputTokens", final_usage.cache_read_input_tokens),
                (
                    "cacheCreationInputTokens",
                    final_usage.cache_creation_input_tokens,
                ),
                (
                    "cacheCreation5mInputTokens",
                    final_usage.cache_creation_5m_input_tokens,
                ),
                (
                    "cacheCreation1hInputTokens",
                    final_usage.cache_creation_1h_input_tokens,
                ),
            ];
            let differs = fields
                .iter()
                .any(|(key, value)| saved[*key].as_i64().unwrap_or(0) != i64::from(*value));
            if differs {
                changed += 1;
                assert_eq!(final_usage.input_tokens, 1);
                for (key, value) in &fields[1..] {
                    assert_eq!(
                        saved[*key].as_i64().unwrap_or(0),
                        i64::from(*value),
                        "{key}"
                    );
                }
            }
        }
        assert_eq!(changed, 16);
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn raw_usage_source_selection_has_two_values_for_every_mode_and_fallback() {
        let mut legacy = UpstreamUsage::default();
        legacy.observe(&json!({"input_tokens":100,"output_tokens":20}));
        let legacy = legacy.snapshot().unwrap();
        let mut final_usage = UpstreamUsage::default();
        final_usage.observe(&json!({"input_tokens":0,"output_tokens":2}));
        let final_usage = final_usage.snapshot().unwrap();
        for mode in [
            RawUsageSource::LegacyMax,
            RawUsageSource::UpstreamLast,
            RawUsageSource::UpstreamLastMaxCost,
        ] {
            assert_eq!(mode.select(legacy, None), (legacy, legacy));
            assert_eq!(mode.select(legacy, Some(legacy)), (legacy, legacy));
            assert_eq!(RawUsageSource::parse(mode.as_str()).unwrap(), mode);
        }
        assert_eq!(
            RawUsageSource::LegacyMax.select(legacy, Some(final_usage)),
            (legacy, legacy)
        );
        assert_eq!(
            RawUsageSource::UpstreamLast.select(legacy, Some(final_usage)),
            (final_usage, final_usage)
        );
        assert_eq!(
            RawUsageSource::UpstreamLastMaxCost.select(legacy, Some(final_usage)),
            (final_usage, legacy)
        );
    }
}

#[cfg(test)]
mod raw_patch_tests {
    use super::*;
    use crate::platform::claude::usage::CLAUDE_USAGE_CODEC;
    use crate::platform::usage::UsageCodec;

    #[test]
    fn observed_patch_distinguishes_explicit_zero_from_absent_and_invalid_fields() {
        let mut observed = ObservedUpstreamUsage::default();
        observed.apply_patch(CLAUDE_USAGE_CODEC.read_raw_patch(&json!({
            "input_tokens": 10,
            "output_tokens": 4,
            "cache_creation_input_tokens": 9,
            "cache_creation": {"ephemeral_5m_input_tokens": 3, "ephemeral_1h_input_tokens": 6},
        })));
        observed.apply_patch(CLAUDE_USAGE_CODEC.read_raw_patch(&json!({
            "input_tokens": 0,
            "output_tokens": null,
            "cache_read_input_tokens": -1,
            "cache_creation_input_tokens": 2,
        })));
        let usage = observed.snapshot().unwrap();
        assert_eq!(usage.input_tokens, 0);
        assert_eq!(usage.output_tokens, 4);
        assert_eq!(usage.cache_read_input_tokens, 0);
        assert_eq!(usage.cache_creation_input_tokens, 2);
        assert_eq!(usage.cache_creation_5m_input_tokens, 0);
        assert_eq!(usage.cache_creation_1h_input_tokens, 0);
        assert_eq!(usage.total_input_tokens, 2);
    }
}

#[cfg(test)]
mod g5_raw_object_tests {
    use super::*;
    use crate::platform::{Platform, adapter};
    use serde_json::json;

    #[test]
    fn g5_raw_usage_keeps_only_last_actual_object_and_attempts_are_independent() {
        let codec = adapter(Platform::Gemini).usage_codec();
        let raw = json!({"promptTokenCount":100,"candidatesTokenCount":3,"thoughtsTokenCount":7,"promptTokensDetails":[{"modality":"TEXT","tokenCount":100}],"unknownDetail":{"v":-1}});
        let mut first = ExternalUsageCapture::default();
        first.observe_raw_upstream_usage(
            codec,
            &json!({"usageMetadata":raw,"candidates":[{"text":"not usage"}]}),
        );
        assert_eq!(first.raw_upstream_usage.as_ref(), Some(&raw));
        first.observe_raw_upstream_usage(codec, &json!({"candidates":[]}));
        assert_eq!(first.raw_upstream_usage.as_ref(), Some(&raw));
        let last = json!({"thoughtsTokenCount":9,"details":[]});
        first.observe_raw_upstream_usage(codec, &json!({"usageMetadata":last}));
        assert_eq!(first.raw_upstream_usage, Some(last));
        let second = ExternalUsageCapture::default();
        assert!(second.raw_upstream_usage.is_none());
        for pointer in [
            "/usage",
            "/message/usage",
            "/delta/usage",
            "/data/usage",
            "/response/usage",
        ] {
            let mut body = json!({});
            if pointer == "/usage" {
                body["usage"] = raw.clone();
            } else {
                let parent = pointer.split('/').nth(1).unwrap();
                body[parent] = json!({"usage":raw});
            }
            let mut claude = ExternalUsageCapture::default();
            claude.observe_raw_upstream_usage(adapter(Platform::Claude).usage_codec(), &body);
            assert_eq!(claude.raw_upstream_usage, Some(raw.clone()), "{pointer}");
        }
    }

    #[test]
    fn g5_raw_usage_bound_omits_whole_oversize_last_object_without_stale_value() {
        let mut exact = json!({"pad":""});
        let padding = RAW_UPSTREAM_USAGE_MAX_BYTES - serde_json::to_vec(&exact).unwrap().len();
        exact["pad"] = json!("x".repeat(padding));
        assert!(bounded_raw_upstream_usage(&exact).is_some());
        exact["pad"] = json!("x".repeat(padding + 1));
        assert!(bounded_raw_upstream_usage(&exact).is_none());
        let codec = adapter(Platform::Gemini).usage_codec();
        let mut capture = ExternalUsageCapture::default();
        capture.observe_raw_upstream_usage(codec, &json!({"usageMetadata":{"promptTokenCount":1}}));
        assert!(capture.raw_upstream_usage.is_some());
        capture.observe_raw_upstream_usage(codec, &json!({"usageMetadata":{"promptTokenCount":2,"details":"x".repeat(RAW_UPSTREAM_USAGE_MAX_BYTES)}}));
        assert!(capture.raw_upstream_usage.is_none());
        capture.observe_raw_upstream_usage(codec, &json!({"usageMetadata":{"promptTokenCount":3}}));
        assert_eq!(
            capture.raw_upstream_usage,
            Some(json!({"promptTokenCount":3}))
        );
    }
}
