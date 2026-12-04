//! 上游返回 200 但 usage 里输入或输出为 0 时的估算修复（路由缓存策略 `zeroUsageRepair`）。
//!
//! 只在上游 usage 进入本系统的入口改一次：把估算值写回上游 usage，之后的整形、采集都当作上游
//! 本来就给了这个值，所以照常按路由整形并受最终上下限约束；路由本次不整形（原样转发上游 usage）
//! 时，补出来的输出在这里按路由最终输出上限裁剪，输入与上游真实输入一样原样转发（输入字段的
//! sample-max 是把超出部分挪进缓存的整形规则，不是截断上限）。只对按路由策略整形 usage 的账号生效。
//! 绝大多数请求 usage 正常，这里只做几次整数比较；请求输入要现数 token 时才解析请求体。

use super::*;
use crate::config::ZeroUsageRepairPolicy;
pub(super) use crate::shaping::zero_usage::ZeroUsageRepairOutcome;
use crate::shaping::zero_usage::final_output_cap;

#[derive(Debug, Clone)]
pub(super) struct ZeroUsageRepairContext {
    policy: ZeroUsageRepairPolicy,
    /// 已经算好的请求输入估算；没有时按需从请求体现数。
    known_request_input_tokens: Option<i32>,
    request_body: Bytes,
    platform: crate::platform::Platform,
    output_cap: Option<i32>,
}

impl ZeroUsageRepairContext {
    /// 账号透传上游 usage、或路由两侧都关闭时返回 `None`。
    pub(super) fn for_attempt(
        route: &DispatchRequest,
        pool: &Account,
        projection: Option<&ExternalUsageProjectionContext>,
    ) -> Option<Self> {
        if pool.usage_projection_mode != UsageProjectionMode::CurrentPathPolicy {
            return None;
        }
        let policy = route.zero_usage_repair;
        if !policy.is_active() {
            return None;
        }
        let reported = route.reported_usage.policy_for_path(&route.ctx.endpoint);
        Some(Self {
            policy,
            known_request_input_tokens: projection
                .map(|projection| projection.raw_input_tokens)
                .filter(|tokens| *tokens > 0)
                .or_else(|| (route.request_input_tokens > 0).then_some(route.request_input_tokens)),
            request_body: route.effective_raw_body.clone(),
            platform: route.ctx.facts.platform,
            output_cap: final_output_cap(&reported),
        })
    }

    pub(super) fn with_known_request_input_tokens(mut self, tokens: Option<i32>) -> Self {
        if let Some(tokens) = tokens.filter(|tokens| *tokens > 0) {
            self.known_request_input_tokens = Some(tokens);
        }
        self
    }

    fn request_input_tokens(&self) -> i32 {
        self.known_request_input_tokens
            .unwrap_or_else(|| {
                crate::platform::adapter(self.platform)
                    .request_cache()
                    .raw_input_tokens(&self.request_body)
            })
            .max(0)
    }
}

/// 修一个 usage 对象：`prior` 是同一响应前面事件给出的用量（流式 message_start），
/// `output_estimate` 是按回复内容估算的输出。输入以输入、缓存读、缓存写之和判断是否为 0。
pub(super) fn repair_usage_value(
    usage: &mut serde_json::Value,
    prior: Option<CacheUsage>,
    output_estimate: i32,
    ctx: &ZeroUsageRepairContext,
) -> ZeroUsageRepairOutcome {
    let outcome = ZeroUsageRepairOutcome::default();
    if !usage.is_object() {
        return outcome;
    }
    let merged = match (
        prior,
        crate::platform::adapter(ctx.platform)
            .usage_codec()
            .read_usage_value(usage),
    ) {
        (prior, Some(current)) => crate::platform::adapter(ctx.platform)
            .usage_codec()
            .merge(prior, current),
        (Some(prior), None) => prior,
        (None, None) => zero_cache_usage(),
    };
    let repaired = crate::shaping::zero_usage::repair(
        merged,
        || ctx.request_input_tokens(),
        output_estimate,
        &ctx.policy,
        ctx.output_cap,
    );
    crate::platform::adapter(ctx.platform)
        .usage_codec()
        .repair_usage_fields(usage, repaired.input, repaired.output);
    repaired.outcome
}

/// 流式：只修最终用量事件（顶层 `usage`，或 `delta.usage`），`message_start` 不动——它的输出
/// 本来就是 0 或 1，下游也会用 message_delta 里大于 0 的值覆盖它。不需要修时返回 `None`。
#[cfg(test)]
pub(super) fn repair_sse_event(
    event: &[u8],
    capture: &Arc<SyncMutex<ExternalUsageCapture>>,
) -> Option<Vec<u8>> {
    if !event.windows(7).any(|window| window == b"\"usage\"") {
        return None;
    }
    let (ctx, prior, output_estimate) = {
        let capture = capture.lock();
        (
            capture.zero_usage_repair.clone()?,
            capture.raw,
            capture.estimated_output_tokens,
        )
    };
    let text = std::str::from_utf8(event).ok()?;
    let mut outcome = ZeroUsageRepairOutcome::default();
    let mut out = String::with_capacity(text.len() + 32);
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let ending = &line[body.len()..];
        let rewritten = body.strip_prefix("data:").and_then(|data| {
            let mut value = serde_json::from_str::<serde_json::Value>(data.trim()).ok()?;
            let usage = if value.get("usage").is_some_and(serde_json::Value::is_object) {
                value.get_mut("usage")?
            } else {
                value.get_mut("delta")?.get_mut("usage")?
            };
            let repaired = repair_usage_value(usage, prior, output_estimate, &ctx);
            if !repaired.any() {
                return None;
            }
            outcome.input |= repaired.input;
            outcome.output |= repaired.output;
            serde_json::to_string(&value).ok()
        });
        match rewritten {
            Some(data) => {
                out.push_str("data: ");
                out.push_str(&data);
                out.push_str(ending);
            }
            None => out.push_str(line),
        }
    }
    if !outcome.any() {
        return None;
    }
    mark_estimated(&mut capture.lock(), outcome);
    Some(out.into_bytes())
}

#[cfg(test)]
pub(super) fn repair_parsed_event(
    event: &mut crate::common::contracts::sse::ParsedSseEvent,
    capture: &Arc<SyncMutex<ExternalUsageCapture>>,
) {
    repair_parsed_event_with_adapter(
        crate::platform::adapter(crate::platform::Platform::Claude),
        event,
        capture,
    )
}

pub(super) fn repair_parsed_event_with_adapter(
    adapter: &'static dyn crate::platform::PlatformAdapter,
    event: &mut crate::common::contracts::sse::ParsedSseEvent,
    capture: &Arc<SyncMutex<ExternalUsageCapture>>,
) {
    let codec = adapter.usage_codec();
    if !codec.event_may_have_usage(&event.original) {
        return;
    }
    let once = codec.stream_usage_commit_policy()
        == crate::platform::usage::StreamUsageCommitPolicy::OnceAfterTerminal;
    let (ctx, prior, output_estimate) = {
        let capture = capture.lock();
        if once && !capture.stream_usage.should_commit() {
            return;
        }
        let Some(ctx) = capture.zero_usage_repair.clone() else {
            return;
        };
        (
            ctx,
            if once { None } else { capture.raw },
            capture.estimated_output_tokens,
        )
    };
    if adapter.stream_semantics().uses_joined_data() {
        crate::dispatch::sse::ensure_joined(event);
        let Some(mut value) = event.joined_value().cloned() else {
            return;
        };
        let output_estimate = output_estimate
            .saturating_add(adapter.stream_semantics().estimate_output_tokens(&value));
        let Some(usage) = codec.repair_slot_mut(&mut value) else {
            return;
        };
        let outcome = repair_usage_value(usage, prior, output_estimate, &ctx);
        if outcome.any() {
            crate::dispatch::sse::write_joined_json_deferred(event, value);
            mark_estimated(&mut capture.lock(), outcome);
        }
        return;
    }
    let mut outcome = ZeroUsageRepairOutcome::default();
    let indexes = event
        .data_values()
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    for index in indexes {
        let mut value = event.line_value(index).expect("parsed data line").clone();
        let Some(usage) = codec.repair_slot_mut(&mut value) else {
            continue;
        };
        let repaired = repair_usage_value(usage, prior, output_estimate, &ctx);
        if repaired.any() {
            outcome.input |= repaired.input;
            outcome.output |= repaired.output;
            crate::dispatch::sse::write_line_json_deferred(
                event,
                index,
                value,
                crate::common::contracts::sse::SseRewriteStyle::FixedSpace,
            );
        }
    }
    if outcome.any() {
        mark_estimated(&mut capture.lock(), outcome);
    }
}

/// 非流式上游 usage 全为 0 时已按“缺失用量”估算写回响应体；估算结果里仍为 0 的一侧
/// （回复内容为空等）再按兜底规则补值，并同步到采集的原始与上报用量。
pub(super) fn apply_fallback_to_estimated_body(
    value: &mut serde_json::Value,
    capture: &mut ExternalUsageCapture,
    ctx: &ZeroUsageRepairContext,
) {
    let Some(usage) = crate::platform::adapter(ctx.platform)
        .usage_codec()
        .body_usage_mut(value)
    else {
        return;
    };
    let outcome = repair_usage_value(usage, None, 0, ctx);
    if !outcome.any() {
        return;
    }
    let repaired = crate::platform::adapter(ctx.platform)
        .usage_codec()
        .read_usage_value(usage);
    capture.reported = repaired.or(capture.reported);
    if let (Some(raw), Some(repaired)) = (capture.raw.as_mut(), repaired) {
        if outcome.input {
            raw.input_tokens = repaired.input_tokens;
            raw.total_input_tokens = repaired.total_input_tokens;
        }
        if outcome.output {
            raw.output_tokens = repaired.output_tokens;
        }
    }
    if outcome.output {
        capture.estimated_output_tokens = capture
            .estimated_output_tokens
            .max(repaired.map_or(0, |usage| usage.output_tokens));
    }
}

pub(super) fn mark_estimated(capture: &mut ExternalUsageCapture, outcome: ZeroUsageRepairOutcome) {
    capture.usage_estimated = true;
    capture.usage_estimate_reason = Some(outcome.reason().to_string());
}

fn zero_cache_usage() -> CacheUsage {
    CacheUsage {
        total_input_tokens: 0,
        input_tokens: 0,
        output_tokens: 0,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
        cache_creation_5m_input_tokens: 0,
        cache_creation_1h_input_tokens: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ReportedUsagePathPolicy, ZeroUsageFallback, ZeroUsageSidePolicy};
    use serde_json::json;

    fn ctx(policy: ZeroUsageRepairPolicy, known_input: Option<i32>) -> ZeroUsageRepairContext {
        ZeroUsageRepairContext {
            policy,
            known_request_input_tokens: known_input,
            request_body: Bytes::new(),
            platform: crate::platform::Platform::Claude,
            output_cap: None,
        }
    }

    fn side(fallback: ZeroUsageFallback, min: i32, max: i32, ratio: f64) -> ZeroUsageSidePolicy {
        ZeroUsageSidePolicy {
            enabled: true,
            fallback,
            min_tokens: min,
            max_tokens: max,
            ratio_percent: ratio,
        }
    }

    #[test]
    fn zero_input_and_output_use_request_and_reply_estimates() {
        let mut usage = json!({"input_tokens": 0, "output_tokens": 0});
        let outcome = repair_usage_value(
            &mut usage,
            None,
            37,
            &ctx(ZeroUsageRepairPolicy::default(), Some(1_200)),
        );
        assert_eq!(
            outcome,
            ZeroUsageRepairOutcome {
                input: true,
                output: true
            }
        );
        assert_eq!(outcome.reason(), "zero_upstream_input_output");
        assert_eq!(usage["input_tokens"], 1_200);
        assert_eq!(usage["output_tokens"], 37);
    }

    #[test]
    fn normal_usage_and_cache_only_input_are_left_untouched() {
        let policy = ZeroUsageRepairPolicy::default();
        let mut normal = json!({"input_tokens": 5, "output_tokens": 9});
        assert!(!repair_usage_value(&mut normal, None, 50, &ctx(policy, Some(100))).any());
        assert_eq!(normal, json!({"input_tokens": 5, "output_tokens": 9}));
        // input_tokens 为 0 但缓存读不为 0：输入不算 0。
        let mut cached =
            json!({"input_tokens": 0, "cache_read_input_tokens": 800, "output_tokens": 3});
        assert!(!repair_usage_value(&mut cached, None, 50, &ctx(policy, Some(100))).any());
        assert_eq!(cached["input_tokens"], 0);
    }

    #[test]
    fn disabled_side_keeps_upstream_zero() {
        let mut policy = ZeroUsageRepairPolicy::default();
        policy.input.enabled = false;
        let mut usage = json!({"input_tokens": 0, "output_tokens": 0});
        let outcome = repair_usage_value(&mut usage, None, 12, &ctx(policy, Some(900)));
        assert_eq!(
            outcome,
            ZeroUsageRepairOutcome {
                input: false,
                output: true
            }
        );
        assert_eq!(outcome.reason(), "zero_upstream_output");
        assert_eq!(usage["input_tokens"], 0);
        assert_eq!(usage["output_tokens"], 12);
    }

    #[test]
    fn zero_estimate_with_keep_fallback_changes_nothing() {
        let mut usage = json!({"input_tokens": 300, "output_tokens": 0});
        let outcome = repair_usage_value(
            &mut usage,
            None,
            0,
            &ctx(ZeroUsageRepairPolicy::default(), None),
        );
        assert!(!outcome.any());
        assert_eq!(usage["output_tokens"], 0);
    }

    #[test]
    fn zero_estimate_with_range_fallback_stays_inside_range() {
        let policy = ZeroUsageRepairPolicy {
            output: side(ZeroUsageFallback::Range, 3, 9, 0.5),
            ..ZeroUsageRepairPolicy::default()
        };
        for _ in 0..200 {
            let mut usage = json!({"input_tokens": 300, "output_tokens": 0});
            assert!(repair_usage_value(&mut usage, None, 0, &ctx(policy, None)).output);
            let value = usage["output_tokens"].as_i64().unwrap();
            assert!((3..=9).contains(&value), "{value}");
        }
    }

    #[test]
    fn zero_estimate_with_ratio_fallback_scales_other_side_within_range() {
        let policy = ZeroUsageRepairPolicy {
            output: side(ZeroUsageFallback::Ratio, 1, 100, 0.5),
            ..ZeroUsageRepairPolicy::default()
        };
        let mut usage = json!({"input_tokens": 10_000, "output_tokens": 0});
        assert!(repair_usage_value(&mut usage, None, 0, &ctx(policy, None)).output);
        assert_eq!(usage["output_tokens"], 50);
        // 比例结果超出范围时收在范围内。
        let mut large = json!({"input_tokens": 1_000_000, "output_tokens": 0});
        repair_usage_value(&mut large, None, 0, &ctx(policy, None));
        assert_eq!(large["output_tokens"], 100);
        let mut small = json!({"input_tokens": 10, "output_tokens": 0});
        repair_usage_value(&mut small, None, 0, &ctx(policy, None));
        assert_eq!(small["output_tokens"], 1);
    }

    #[test]
    fn repaired_values_respect_route_final_caps() {
        let mut capped = ctx(ZeroUsageRepairPolicy::default(), Some(50_000));
        capped.output_cap = Some(64);
        let mut usage = json!({"input_tokens": 0, "output_tokens": 0});
        repair_usage_value(&mut usage, None, 9_000, &capped);
        // 输出按最终输出上限裁剪；输入与上游真实输入一样不截断。
        assert_eq!(usage["input_tokens"], 50_000);
        assert_eq!(usage["output_tokens"], 64);
        // 兜底生成的值同样受上限约束。
        let mut fallback = ctx(
            ZeroUsageRepairPolicy {
                output: side(ZeroUsageFallback::Range, 100, 200, 0.5),
                ..ZeroUsageRepairPolicy::default()
            },
            None,
        );
        fallback.output_cap = Some(64);
        let mut usage = json!({"input_tokens": 10, "output_tokens": 0});
        repair_usage_value(&mut usage, None, 0, &fallback);
        assert_eq!(usage["output_tokens"], 64);

        let policy = ReportedUsagePathPolicy {
            final_output_guard_enabled: true,
            final_output_max_tokens: 1_000,
            final_output_jitter_min_tokens: 20,
            final_output_jitter_max_tokens: 50,
            ..ReportedUsagePathPolicy::default()
        };
        assert_eq!(final_output_cap(&policy), Some(950));
        assert_eq!(
            final_output_cap(&ReportedUsagePathPolicy {
                enabled: false,
                ..policy.clone()
            }),
            None
        );
    }

    #[test]
    fn openai_style_usage_gets_both_field_names() {
        let mut usage = json!({"prompt_tokens": 0, "completion_tokens": 0});
        repair_usage_value(
            &mut usage,
            None,
            8,
            &ctx(ZeroUsageRepairPolicy::default(), Some(640)),
        );
        assert_eq!(usage["prompt_tokens"], 640);
        assert_eq!(usage["input_tokens"], 640);
        assert_eq!(usage["completion_tokens"], 8);
        assert_eq!(usage["output_tokens"], 8);
    }

    #[test]
    fn prior_message_start_input_counts_toward_the_zero_check() {
        let prior = CacheUsage {
            input_tokens: 2_000,
            total_input_tokens: 2_000,
            output_tokens: 1,
            ..zero_cache_usage()
        };
        let mut usage = json!({"output_tokens": 0});
        let outcome = repair_usage_value(
            &mut usage,
            Some(prior),
            40,
            &ctx(ZeroUsageRepairPolicy::default(), Some(9)),
        );
        // message_start 已给出输入、输出 1：两侧都不算 0。
        assert!(!outcome.any());

        let prior_zero = CacheUsage {
            output_tokens: 0,
            ..zero_cache_usage()
        };
        let mut usage = json!({"output_tokens": 0});
        let outcome = repair_usage_value(
            &mut usage,
            Some(prior_zero),
            40,
            &ctx(ZeroUsageRepairPolicy::default(), Some(900)),
        );
        assert_eq!(
            outcome,
            ZeroUsageRepairOutcome {
                input: true,
                output: true
            }
        );
        assert_eq!(usage, json!({"output_tokens": 40, "input_tokens": 900}));
    }

    #[test]
    fn unknown_request_input_is_counted_from_the_request_body_on_demand() {
        let mut lazy = ctx(ZeroUsageRepairPolicy::default(), None);
        lazy.request_body = Bytes::from_static(
            br#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"Summarize the following paragraph about distributed systems in two sentences."}]}"#,
        );
        assert!(lazy.request_input_tokens() > 0);
        let known = lazy.clone().with_known_request_input_tokens(Some(77));
        assert_eq!(known.request_input_tokens(), 77);
        assert_eq!(
            lazy.clone()
                .with_known_request_input_tokens(Some(0))
                .known_request_input_tokens,
            None
        );
    }

    #[test]
    fn policy_validation_rejects_invalid_ranges() {
        let valid = ZeroUsageRepairPolicy::default();
        assert!(valid.validate("p").is_ok());
        let mut bad = valid;
        bad.output.min_tokens = 0;
        assert!(bad.validate("p").unwrap_err().contains("minTokens"));
        let mut bad = valid;
        bad.input.max_tokens = 0;
        assert!(bad.validate("p").unwrap_err().contains("maxTokens"));
        let mut bad = valid;
        bad.output.ratio_percent = 0.0;
        assert!(bad.validate("p").unwrap_err().contains("ratioPercent"));
    }
}

#[cfg(test)]
mod gemini_commit_repair_tests {
    use super::*;
    use crate::platform::{Platform, adapter};
    use serde_json::json;

    fn process(
        value: serde_json::Value,
        capture: &Arc<SyncMutex<ExternalUsageCapture>>,
    ) -> serde_json::Value {
        let mut plan =
            ExternalStreamProcessingPlan::from_mode(StreamResponseMode::EventPassthrough);
        plan.platform = Platform::Gemini;
        let mut result = process_parsed_sse_event_with_plan_and_transcript(
            crate::dispatch::sse::parse(Bytes::from(format!("data: {value}\n\n"))),
            None,
            Some(capture),
            None,
            plan,
            None,
            None,
        );
        crate::dispatch::sse::ensure_joined(&mut result.events[0]);
        result.events[0].joined_value().unwrap().clone()
    }

    #[test]
    fn gemini_commit_repair_counts_text_in_the_same_terminal_event() {
        let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
            platform: Platform::Gemini,
            zero_usage_repair: Some(ZeroUsageRepairContext {
                policy: ZeroUsageRepairPolicy::default(),
                known_request_input_tokens: Some(42),
                request_body: Bytes::new(),
                platform: Platform::Gemini,
                output_cap: None,
            }),
            ..Default::default()
        }));
        let terminal = json!({"candidates":[{"finishReason":"STOP","content":{"parts":[{"text":"this text belongs to the final event"}]}}],"usageMetadata":{"promptTokenCount":0,"candidatesTokenCount":0}});
        let expected = adapter(Platform::Gemini)
            .stream_semantics()
            .estimate_output_tokens(&terminal);
        assert!(expected > 0);
        let result = process(terminal, &capture);
        assert_eq!(result["usageMetadata"]["candidatesTokenCount"], expected);
        assert_eq!(capture.lock().estimated_output_tokens, expected);
    }

    #[test]
    fn gemini_zero_repair_only_runs_at_first_commit_after_raw_snapshot() {
        let mut policy = ZeroUsageRepairPolicy::default();
        policy.input.min_tokens = 7;
        policy.input.max_tokens = 7;
        policy.output.fallback = crate::config::ZeroUsageFallback::Range;
        policy.output.min_tokens = 7;
        policy.output.max_tokens = 7;
        let capture = Arc::new(SyncMutex::new(ExternalUsageCapture {
            platform: Platform::Gemini,
            zero_usage_repair: Some(ZeroUsageRepairContext {
                policy,
                known_request_input_tokens: Some(42),
                request_body: Bytes::new(),
                platform: Platform::Gemini,
                output_cap: None,
            }),
            ..Default::default()
        }));
        let zero = json!({"usageMetadata":{"promptTokenCount":0,"candidatesTokenCount":0}});
        let preview = process(zero.clone(), &capture);
        assert_eq!(preview["usageMetadata"]["promptTokenCount"], 0);
        assert!(!capture.lock().usage_estimated);
        process(json!({"candidates":[{"finishReason":"STOP"}]}), &capture);
        let final_value = process(zero.clone(), &capture);
        assert_eq!(final_value["usageMetadata"]["promptTokenCount"], 42);
        assert_eq!(final_value["usageMetadata"]["candidatesTokenCount"], 7);
        assert!(capture.lock().usage_estimated);
        assert_eq!(
            capture
                .lock()
                .upstream_usage
                .snapshot()
                .unwrap()
                .input_tokens,
            0
        );
        let committed = capture.lock().stream_usage.committed.unwrap();
        capture.lock().usage_estimated = false;
        let duplicate = process(zero, &capture);
        assert_eq!(duplicate, final_value);
        assert!(!capture.lock().usage_estimated);
        assert_eq!(capture.lock().reported, Some(committed.reported));
        assert_eq!(
            adapter(Platform::Gemini)
                .usage_codec()
                .read_usage_value(&final_value["usageMetadata"])
                .unwrap()
                .cache_creation_input_tokens,
            0
        );
    }
}
