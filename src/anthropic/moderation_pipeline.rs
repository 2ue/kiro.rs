use super::{
    request_screening::{ScreeningHit, extract_third_party_input},
    session_protection::ProtectionContext,
    third_party_moderation::{ModerationResult, failure_summary, moderate},
};
use crate::model::request_screening::{
    ModerationChannel, ModerationFailurePolicy, ModerationMediaMode, ModerationMode,
    ModerationStage, QwenAction, QwenVerdict, RequestScreeningConfig, ScreeningAction,
    ScreeningMatch, ScreeningScope, ThirdPartyInputError, ThirdPartyModerationProvider,
};
use futures::future::join_all;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Arc};

type ChannelInput = Result<Arc<str>, ThirdPartyInputError>;
type ChannelPermits = std::sync::Mutex<HashMap<(String, u32), Arc<tokio::sync::Semaphore>>>;

/// Process-wide in-flight caps per channel, keyed by channel id and cap. A
/// full channel skips its review for that request so traffic overflows to the
/// other channels instead of queueing and adding latency.
fn channel_permit(channel_id: &str, max_concurrent: u32) -> Option<Arc<tokio::sync::Semaphore>> {
    use std::sync::OnceLock;
    static PERMITS: OnceLock<ChannelPermits> = OnceLock::new();
    if max_concurrent == 0 {
        return None;
    }
    let map = PERMITS.get_or_init(Default::default);
    let mut map = map.lock().ok()?;
    Some(
        map.entry((channel_id.to_string(), max_concurrent))
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(max_concurrent as usize)))
            .clone(),
    )
}

#[derive(Default)]
pub(super) struct ModerationEvaluation {
    pub trace: Option<Value>,
    pub error: Option<String>,
}

fn legacy_stage(config: &RequestScreeningConfig) -> ModerationStage {
    ModerationStage {
        mode: ModerationMode::Parallel,
        on_failure: ModerationFailurePolicy::Reject,
        sample_percent: 100,
        include_suspicious: false,
        history_review: None,
        channels: vec![ModerationChannel {
            id: "legacy".into(),
            name: "第三方内容审核".into(),
            weight: 1,
            review_threshold_percent: None,
            qwen_actions: None,
            config: config.third_party_moderation.clone(),
        }],
    }
}

// Sampling and weighted routing need independent draws. Sharing one would
// systematically starve channels when a stage samples only a small fraction.
fn draws(request_id: &str, stage: usize) -> (u32, u32) {
    let digest = Sha256::new()
        .chain_update(request_id)
        .chain_update((stage as u64).to_be_bytes())
        .finalize();
    (
        u32::from_be_bytes(digest[..4].try_into().unwrap()),
        u32::from_be_bytes(digest[4..8].try_into().unwrap()),
    )
}

type InputCache<'a> = HashMap<
    (&'a [ScreeningScope], usize, ModerationMediaMode),
    Result<Arc<str>, ThirdPartyInputError>,
>;

fn channel_input<'a, 'cache>(
    channel: &'a ModerationChannel,
    body: &[u8],
    inputs: &'cache mut InputCache<'a>,
) -> &'cache ChannelInput {
    let key = (
        channel.config.scopes.as_slice(),
        channel.config.max_input_chars,
        channel.config.media_mode,
    );
    inputs.entry(key).or_insert_with(|| {
        extract_third_party_input(body, key.0, key.1, channel.config.media_mode).map(Arc::from)
    })
}

fn weighted_channel<'a>(
    stage: &'a ModerationStage,
    draw: u32,
    body: &[u8],
    inputs: &mut InputCache<'a>,
) -> Option<&'a str> {
    let candidates: Vec<_> = stage
        .channels
        .iter()
        .filter(|channel| channel.config.enabled)
        // Overflow channels whose input exceeds their own limit so traffic can
        // reach a channel with a higher limit; malformed bodies stay eligible
        // so a selected invalid input still fails closed.
        .filter(|channel| match channel_input(channel, body, inputs) {
            Ok(text) => !text.is_empty(),
            Err(ThirdPartyInputError::TooLong { .. }) => false,
            Err(ThirdPartyInputError::Malformed(_)) => true,
        })
        .collect();
    let total: u32 = candidates
        .iter()
        .map(|channel| u32::from(channel.weight))
        .sum();
    if total == 0 {
        return None;
    }
    let mut ticket = draw % total;
    for channel in candidates {
        let weight = u32::from(channel.weight);
        if ticket < weight {
            return Some(&channel.id);
        }
        ticket -= weight;
    }
    None
}

enum Outcome {
    Empty,
    Skipped(&'static str),
    InvalidInput(String),
    Failed(String),
    Judged(ModerationResult),
}

async fn check_stage<'a>(
    stage: &'a ModerationStage,
    body: &[u8],
    inputs: &mut InputCache<'a>,
    route: u32,
    skip_stage: Option<&'static str>,
    forced: bool,
) -> Vec<Outcome> {
    let selected = if stage.mode == ModerationMode::Weighted && skip_stage.is_none() {
        weighted_channel(stage, route, body, inputs)
    } else {
        None
    };
    let mut prepare = |channel: &'a ModerationChannel, stop: Option<&'static str>| {
        let settings = &channel.config;
        let mut skip = if !settings.enabled {
            Some("渠道未启用")
        } else {
            skip_stage.or(stop)
        };
        let permit = channel_permit(&channel.id, settings.max_concurrent);
        if permit.is_none() && settings.max_concurrent > 0 {
            skip = Some("渠道并发许可不可用");
        }
        let input = if skip.is_none() {
            let owned = channel_input(channel, body, inputs).clone();
            if selected.is_some_and(|id| id != channel.id)
                && !matches!(&owned, Ok(text) if text.is_empty())
            {
                skip = Some("分流至其他渠道");
            }
            // Overflow: a channel whose own limit rejects this input is skipped
            // when another enabled channel can still take it; a lone channel
            // keeps the error so the evaluation failure policy decides.
            if skip.is_none() && matches!(owned, Err(ThirdPartyInputError::TooLong { .. })) {
                let has_alternative = stage.channels.iter().any(|other| {
                    other.config.enabled
                        && other.id != channel.id
                        && matches!(
                            channel_input(other, body, inputs),
                            Ok(text) if !text.is_empty()
                        )
                });
                if has_alternative {
                    skip = Some("超过该渠道输入上限，已溢出到其他渠道");
                }
            }
            owned
        } else {
            Ok(Arc::default())
        };
        check(channel, input, skip, permit)
    };
    let mut outcomes = if stage.mode == ModerationMode::Failover {
        let mut stop = None;
        let mut outcomes = Vec::with_capacity(stage.channels.len());
        for channel in &stage.channels {
            let outcome = prepare(channel, stop).await;
            match outcome {
                Outcome::Judged(_) => stop = Some("前序渠道已完成审核"),
                Outcome::InvalidInput(_) => stop = Some("审核输入异常"),
                _ => {}
            }
            outcomes.push(outcome);
        }
        outcomes
    } else {
        join_all(stage.channels.iter().map(|channel| prepare(channel, None))).await
    };
    // A forced handoff must produce a judgment or use its own failure policy.
    if forced
        && outcomes
            .iter()
            .all(|outcome| matches!(outcome, Outcome::Empty | Outcome::Skipped(_)))
        && let Some(index) = outcomes
            .iter()
            .position(|outcome| matches!(outcome, Outcome::Empty))
    {
        outcomes[index] = Outcome::Failed("强制送审后所选范围无文本，未完成审核".into());
    }
    outcomes
}

async fn check(
    channel: &ModerationChannel,
    input: ChannelInput,
    skip: Option<&'static str>,
    permit: Option<Arc<tokio::sync::Semaphore>>,
) -> Outcome {
    if let Some(reason) = skip {
        return Outcome::Skipped(reason);
    }
    let input = match input {
        Ok(text) if text.is_empty() => return Outcome::Empty,
        Ok(text) => text,
        Err(error) => return Outcome::InvalidInput(error.to_string()),
    };
    let _permit = match permit
        .as_ref()
        .map(|semaphore| semaphore.clone().try_acquire_owned())
    {
        Some(Ok(guard)) => Some(guard),
        Some(Err(_)) => return Outcome::Skipped("渠道并发已满，流量溢出到其他渠道"),
        None => None,
    };
    let mut result = match moderate(&channel.config, &input).await {
        Ok(result) => result,
        Err(error) => return Outcome::Failed(failure_summary(&error)),
    };
    if !result.flagged
        && let Some(threshold) = channel.review_threshold_percent
    {
        if result.scores.is_empty() {
            return Outcome::Failed("第三方审核未返回复核所需的分数".into());
        }
        let cutoff = f64::from(threshold) / 100.0;
        result.categories = result
            .scores
            .iter()
            .filter(|(_, score)| **score >= cutoff)
            .map(|(name, _)| name.clone())
            .collect();
        result.review = !result.categories.is_empty();
    }
    Outcome::Judged(result)
}

fn hit(
    channel: &ModerationChannel,
    result: &ModerationResult,
    action: ScreeningAction,
) -> ScreeningHit {
    let categories = if result.categories.is_empty() {
        vec![if result.review { "review" } else { "flagged" }.to_string()]
    } else {
        result.categories.iter().take(16).cloned().collect()
    };
    ScreeningHit {
        rule: format!("third-party-{}", result.provider),
        name: channel.name.clone(),
        category: categories.join(", "),
        action,
        source: "third_party",
        match_kind: ScreeningMatch::Keywords,
        count: 1,
        matched_keywords: categories,
        context: format!("{} · {}", result.provider, result.model),
        user_condition: None,
        required_sequence: None,
    }
}

fn channel_trace(stage: usize, mode: ModerationMode, channel: &ModerationChannel) -> Value {
    let config = &channel.config;
    let provider = match config.provider {
        ThirdPartyModerationProvider::OpenAi => "openai",
        ThirdPartyModerationProvider::TypeSafe => "typesafe",
        ThirdPartyModerationProvider::Qwen3Guard => "qwen3guard",
        ThirdPartyModerationProvider::AliyunGuardrails => "aliyun_guardrails",
        ThirdPartyModerationProvider::SafetyGateway => "safety_gateway",
    };
    let model = if config.provider == ThirdPartyModerationProvider::SafetyGateway
        && config.model.trim().is_empty()
    {
        "safety-gateway"
    } else {
        config.model.as_str()
    };
    json!({
        "stage": stage, "mode": mode,
        "channelId": channel.id, "channelName": channel.name,
        "provider": provider, "model": model, "scope": config.scopes,
    })
}

// One snapshot for all stages, loaded only if history could change the draw.
async fn history_counts(
    stages: &[ModerationStage],
    request_id: &str,
    protection: Option<&ProtectionContext>,
) -> Result<HashMap<usize, u32>, ()> {
    let Some(context) = protection else {
        return Ok(HashMap::new());
    };
    let (indices, policies): (Vec<_>, Vec<_>) = stages
        .iter()
        .enumerate()
        .filter_map(|(index, stage)| stage.history_review.map(|policy| (index, policy)))
        .unzip();
    match context.history_counts(request_id, &policies).await {
        Ok(Some(counts)) => Ok(indices.into_iter().zip(counts).collect()),
        Ok(None) => Ok(HashMap::new()),
        Err(error) => {
            tracing::warn!(%request_id, %error, "历史风险查询失败，按配置的较高比例抽检");
            Err(())
        }
    }
}

fn judgment(
    channel: &ModerationChannel,
    result: &mut ModerationResult,
    observe_only: bool,
    entry: &mut Value,
) -> (ScreeningAction, bool) {
    let mut action = if result.review {
        ScreeningAction::Observe
    } else {
        channel.config.action
    };
    let mut force_review = false;
    if let Some(verdict) = result.qwen_verdict {
        entry["qwenVerdict"] = json!(verdict);
        if let Some(actions) = channel.qwen_actions {
            let selected = actions.action(verdict);
            entry["qwenAction"] = json!(selected);
            force_review = selected == QwenAction::ForceReview;
            result.flagged = selected == QwenAction::Block;
            // A Safe verdict may request another check without creating a risk hit.
            result.review = verdict != QwenVerdict::Safe && !result.flagged;
            action = match selected {
                QwenAction::Block => ScreeningAction::Block,
                QwenAction::Observe | QwenAction::ForceReview => ScreeningAction::Observe,
                QwenAction::Pass => ScreeningAction::Off,
            };
        }
    }
    if observe_only && action == ScreeningAction::Block {
        action = ScreeningAction::Observe;
    }
    (action, force_review)
}

pub(super) async fn evaluate(
    config: &RequestScreeningConfig,
    body: &[u8],
    request_id: &str,
    hits: &mut Vec<ScreeningHit>,
    protection: Option<&ProtectionContext>,
) -> ModerationEvaluation {
    if !config.moderation_enabled() {
        return ModerationEvaluation::default();
    }
    let legacy;
    let stages = if config.moderation_stages.is_empty() {
        legacy = legacy_stage(config);
        std::slice::from_ref(&legacy)
    } else {
        config.moderation_stages.as_slice()
    };
    let mut inputs = HashMap::new();
    let mut records = Vec::new();
    let mut model_hits = Vec::new();
    let mut suspicious = !hits.is_empty();
    let mut blocked = false;
    let mut error = None;
    let mut failure_target = None;
    let mut review_target = None;
    let history = tokio::sync::OnceCell::new();
    let mut had_failure = false;

    for (index, stage) in stages.iter().enumerate() {
        let (sample, route) = draws(request_id, index);
        let forced = error.is_none()
            && !blocked
            && (failure_target == Some(index) || review_target == Some(index));
        let mut history_trace = None;
        let draw = (sample % 100) as u8;
        let skip_stage = if error.is_some() {
            Some("前序阶段审核异常")
        } else if blocked {
            Some("前序阶段已拦截")
        } else if forced || (stage.include_suspicious && suspicious) || draw < stage.sample_percent
        {
            None
        } else if let Some(policy) = stage.history_review
            && stage.has_enabled_channel()
            && draw < policy.sample_percent
        {
            let counts = history
                .get_or_init(|| history_counts(stages, request_id, protection))
                .await;
            let count = counts.as_ref().ok().and_then(|counts| counts.get(&index));
            let triggered = counts.is_err()
                || count.is_some_and(|count| *count >= u32::from(policy.min_requests));
            history_trace = Some(json!({
                "windowMinutes": policy.window_minutes, "minRequests": policy.min_requests,
                "samplePercent": policy.sample_percent, "includeUpstream": policy.include_upstream,
                "count": count, "unavailable": counts.is_err(), "triggered": triggered
            }));
            match count {
                None if counts.is_err() => None,
                None => Some("缺少可靠的下游用户或会话标识，沿用基础抽检比例"),
                Some(n) if *n < u32::from(policy.min_requests) => Some("历史风险请求数未达阈值"),
                Some(_) => None,
            }
        } else if stage.sample_percent == 0 && stage.history_review.is_none() {
            Some("前序未发现可疑内容")
        } else {
            Some("未抽中")
        };
        let outcomes = check_stage(stage, body, &mut inputs, route, skip_stage, forced).await;
        let invalid_input = outcomes
            .iter()
            .any(|o| matches!(o, Outcome::InvalidInput(_)));
        let mut failures = Vec::new();
        let mut judged = false;
        let mut force_review = false;
        for (channel, outcome) in stage.channels.iter().zip(outcomes) {
            let mut entry = channel_trace(index + 1, stage.mode, channel);
            if channel.config.enabled {
                if forced && failure_target == Some(index) {
                    entry["forcedByFailure"] = json!(true);
                }
                if forced && review_target == Some(index) {
                    entry["forcedByVerdict"] = json!(true);
                }
                if let Some(history) = &history_trace {
                    entry["historyReview"] = history.clone();
                }
            }
            match outcome {
                Outcome::Empty => {
                    entry["status"] = json!("skipped");
                    entry["reason"] = json!("所选范围无文本");
                }
                Outcome::Skipped(reason) => {
                    entry["status"] = json!("skipped");
                    entry["reason"] = json!(reason);
                }
                Outcome::InvalidInput(reason) | Outcome::Failed(reason) => {
                    entry["status"] = json!("failed");
                    entry["reason"] = json!(reason);
                    failures.push((records.len(), reason));
                }
                Outcome::Judged(mut result) => {
                    judged = true;
                    let (action, review) =
                        judgment(channel, &mut result, config.observe_only, &mut entry);
                    force_review |= review;
                    let matched = result.flagged || result.review;
                    entry["status"] = if !matched {
                        json!("passed")
                    } else if action == ScreeningAction::Block {
                        blocked = true;
                        json!("blocked")
                    } else {
                        json!("observed")
                    };
                    entry["flagged"] = json!(result.flagged);
                    entry["reviewSuggested"] = json!(result.review || review);
                    entry["categories"] = json!(result.categories);
                    entry["scores"] = json!(result.scores);
                    entry["action"] = json!(action);
                    if matched {
                        suspicious = true;
                        model_hits.push(hit(channel, &result, action));
                    }
                }
            }
            records.push(entry);
        }
        let next_enabled = || {
            stages
                .iter()
                .enumerate()
                .skip(index + 1)
                .find(|(_, stage)| stage.has_enabled_channel())
                .map(|(index, _)| index)
        };
        if force_review && !blocked {
            review_target = next_enabled();
            if review_target.is_none() {
                error = Some("强制复核缺少后续启用渠道".to_string());
            }
        }
        if failures.is_empty() {
            continue;
        }
        had_failure = true;
        // Only the last attempted backup can exhaust a failover stage.
        let action = if stage.mode == ModerationMode::Failover && judged {
            "failover"
        } else if invalid_input || stage.on_failure == ModerationFailurePolicy::Reject {
            // Strict parallel review requires every requested judgment.
            "reject"
        } else if blocked {
            "blocked"
        } else if stage.on_failure == ModerationFailurePolicy::Allow {
            "allow"
        } else {
            failure_target = next_enabled();
            if failure_target.is_some() {
                "next_stage"
            } else {
                "reject"
            }
        };
        let failure_count = failures.len();
        for (attempt, (record, reason)) in failures.into_iter().enumerate() {
            let action = if stage.mode == ModerationMode::Failover && attempt + 1 < failure_count {
                "failover"
            } else {
                action
            };
            tracing::warn!(%request_id, channel_id = %records[record]["channelId"], %reason, action, "第三方审核渠道异常");
            if action == "reject" {
                error.get_or_insert(reason);
            }
            records[record]["failureAction"] = json!(action);
        }
    }
    // Preserve the historical summary while keeping recovered failures in the trace.
    let mut summary = records
        .iter()
        .find(|record| record["failureAction"] == "reject")
        .or_else(|| {
            ["blocked", "observed"]
                .iter()
                .find_map(|&status| records.iter().find(|record| record["status"] == status))
        })
        .or_else(|| {
            records
                .iter()
                .find(|record| record["failureAction"] == "allow")
        })
        .or_else(|| records.iter().find(|record| record["status"] == "passed"))
        .or_else(|| records.first())
        .cloned()
        .unwrap_or_else(|| json!({}));
    if had_failure {
        summary["hadFailure"] = json!(true);
    }
    if summary["failureAction"] == "allow" {
        summary["status"] = json!("allowed");
    }
    summary["channels"] = Value::Array(records);
    model_hits.sort_by_key(|hit| hit.action != ScreeningAction::Block);
    hits.splice(..0, model_hits);
    ModerationEvaluation {
        trace: Some(summary),
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::post};
    use parking_lot::Mutex;
    use tokio::sync::Barrier;

    const BODY: &[u8] = br#"{"system":"internal","messages":[{"role":"user","content":"prompt"}]}"#;

    async fn fixture() -> (String, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let captured = calls.clone();
        let barrier = Arc::new(Barrier::new(2));
        let app = Router::new().route(
            "/v1/moderations",
            post(move |Json(body): Json<Value>| {
                let gate = barrier.clone();
                let captured = captured.clone();
                async move {
                    captured.lock().push(body.clone());
                    let model = body["model"].as_str().unwrap();
                    if model.starts_with("pair-") {
                        gate.wait().await;
                    }
                    let result = match model {
                        "pair-block" | "block" => {
                            json!({"flagged":true,"categories":{"flag":true}})
                        }
                        "review" => json!({"flagged":false,"category_scores":{"check":0.35}}),
                        "bad" | "bad-backup" => json!({"error":"raw-provider-error"}),
                        _ => json!({"flagged":false}),
                    };
                    Json(json!({"results":[result]}))
                }
            }),
        );
        let qwen_calls = calls.clone();
        let app = app.route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let captured = qwen_calls.clone();
                async move {
                    let verdict = body["model"].as_str().unwrap().to_string();
                    captured.lock().push(body);
                    let category = if verdict == "Safe" { "None" } else { "PII" };
                    Json(json!({"choices":[{"message":{
                        "content":format!("Safety: {verdict}\nCategories: {category}")
                    }}]}))
                }
            }),
        );
        let app = app.route(
            "/v1/safety/review",
            post(|Json(body): Json<Value>| async move {
                let response = match body["text"].as_str().unwrap_or_default() {
                    "block" => json!({
                        "decision":"block","risk_level":"risky","blocked":true,
                        "categories":["violence"],"score":0.91
                    }),
                    "suspicious" => json!({
                        "decision":"allow","risk_level":"suspicious","blocked":false,
                        "categories":["pii"],"score":0.42
                    }),
                    "unavailable" => json!({
                        "decision":"allow","risk_level":"unavailable","blocked":false,
                        "categories":[]
                    }),
                    "error" => json!({
                        "decision":"error","risk_level":"unavailable","blocked":false,
                        "categories":[],"code":"review_unavailable"
                    }),
                    _ => json!({
                        "decision":"allow","risk_level":"none","blocked":false,"categories":[]
                    }),
                };
                Json(response)
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, calls, task)
    }

    fn channel(base: &str, model: &str) -> Value {
        json!({"id":model,"name":model,"config":{"enabled":true,"apiKey":"fixture-key","model":model,"baseUrl":base}})
    }

    fn policy(stages: Value) -> RequestScreeningConfig {
        let mut config = RequestScreeningConfig::new_install();
        config.moderation_stages = serde_json::from_value(stages).unwrap();
        config.validate().unwrap();
        config
    }

    #[tokio::test]
    async fn safety_gateway_decisions_drive_blocks_suspicion_and_channel_failures() {
        let (base, _calls, task) = fixture().await;
        let safety = json!({
            "id":"safety","name":"Safety Gateway",
            "config":{
                "enabled":true,"provider":"safety_gateway","model":"",
                "baseUrl":base,"apiKey":""
            }
        });
        let config = policy(json!([
            {"channels":[safety]},
            {"samplePercent":0,"includeSuspicious":true,"channels":[channel(&base,"pass")]}
        ]));
        let body = |text: &str| {
            serde_json::to_vec(&json!({"messages":[{"role":"user","content":text}]})).unwrap()
        };
        let mut hits = Vec::new();
        let result = evaluate(&config, &body("block"), "block", &mut hits, None).await;
        assert_eq!(result.error, None);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rule, "third-party-safety_gateway");
        assert_eq!(hits[0].action, ScreeningAction::Block);
        let trace = result.trace.unwrap();
        assert_eq!(trace["channels"][0]["provider"], "safety_gateway");
        assert_eq!(trace["channels"][0]["model"], "safety-gateway");
        assert_eq!(trace["channels"][0]["status"], "blocked");
        assert_eq!(trace["channels"][0]["flagged"], true);
        assert_eq!(trace["channels"][0]["categories"], json!(["violence"]));
        assert_eq!(trace["channels"][0]["scores"], json!({"score":0.91}));
        assert_eq!(trace["channels"][1]["status"], "skipped");
        hits.clear();
        let result = evaluate(&config, &body("suspicious"), "suspicious", &mut hits, None).await;
        assert_eq!(result.error, None);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].action, ScreeningAction::Observe);
        assert_eq!(hits[0].matched_keywords, ["pii"]);
        let trace = result.trace.unwrap();
        assert_eq!(trace["channels"][0]["status"], "observed");
        assert_eq!(trace["channels"][0]["reviewSuggested"], true);
        assert_eq!(trace["channels"][1]["status"], "passed");
        hits.clear();
        let result = evaluate(
            &config,
            &body("unavailable"),
            "unavailable",
            &mut hits,
            None,
        )
        .await;
        assert_eq!(
            result.error.as_deref(),
            Some("第三方审核未返回有效的判定结果")
        );
        assert!(hits.is_empty());
        let trace = result.trace.unwrap();
        assert_eq!(trace["channels"][0]["status"], "failed");
        assert_eq!(trace["channels"][1]["status"], "skipped");
        hits.clear();
        let result = evaluate(&config, &body("error"), "error", &mut hits, None).await;
        assert_eq!(
            result.error.as_deref(),
            Some("第三方审核未返回有效的判定结果")
        );
        assert!(hits.is_empty());
        hits.clear();
        let result = evaluate(&config, &body("pass"), "pass", &mut hits, None).await;
        assert_eq!(result.error, None);
        assert!(hits.is_empty());
        let trace = result.trace.unwrap();
        assert_eq!(trace["channels"][0]["status"], "passed");
        assert_eq!(trace["channels"][1]["status"], "skipped");
        task.abort();
    }

    #[tokio::test]
    async fn qwen_verdict_can_force_one_full_review_without_creating_a_safe_hit() {
        let (base, calls, task) = fixture().await;
        let mut off = channel(&base, "disabled");
        off["config"]["enabled"] = json!(false);
        let text = "完整输入🙂".repeat(1800);
        let body =
            serde_json::to_vec(&json!({"messages":[{"role":"user","content":text}]})).unwrap();
        for (verdict, action, expected_calls, hit_count) in [
            ("Safe", "force_review", 2, 0),
            ("Safe", "pass", 1, 0),
            ("Controversial", "force_review", 2, 1),
            ("Controversial", "block", 1, 1),
            ("Unsafe", "force_review", 2, 1),
            ("Unsafe", "block", 1, 1),
        ] {
            let mut first = channel(&base, verdict);
            first["config"]["provider"] = json!("qwen3_guard");
            let mut actions = json!({"safe":"pass","controversial":"observe","unsafe":"block"});
            actions[verdict.to_lowercase()] = json!(action);
            first["qwenActions"] = actions;
            let config = policy(json!([
                {"channels":[first]}, {"channels":[off]},
                {"samplePercent":1, "channels":[channel(&base,"second")]},
                {"samplePercent":1, "channels":[channel(&base,"third")]}
            ]));
            let mut hits = Vec::new();
            let request_id = "no-sample";
            assert!(draws(request_id, 2).0 % 100 >= 1 && draws(request_id, 3).0 % 100 >= 1);
            let result = evaluate(&config, &body, request_id, &mut hits, None).await;
            assert_eq!(result.error, None);
            assert_eq!(hits.len(), hit_count);
            let trace = result.trace.unwrap();
            assert_eq!(trace["channels"][0]["qwenVerdict"], verdict.to_lowercase());
            assert_eq!(trace["channels"][0]["qwenAction"], action);
            assert_eq!(trace["channels"][3]["status"], "skipped");
            if let Some(hit) = hits.first() {
                assert_eq!(hit.action == ScreeningAction::Block, action == "block");
            }
            let sent = std::mem::take(&mut *calls.lock());
            assert_eq!(sent.len(), expected_calls);
            assert_eq!(sent[0]["messages"][0]["content"], text);
            if expected_calls == 2 {
                assert_eq!(trace["channels"][2]["forcedByVerdict"], true);
                assert!(trace["channels"][2].get("forcedByFailure").is_none());
                assert_eq!(sent[1]["input"], text);
            }
        }
        task.abort();
    }

    #[tokio::test]
    async fn qwen_actions_respect_observation_and_missing_identity_keeps_base_sampling() {
        let (base, calls, task) = fixture().await;
        let mut qwen = channel(&base, "Unsafe");
        qwen["config"]["provider"] = json!("qwen3_guard");
        qwen["qwenActions"] = json!({"safe":"pass","controversial":"block","unsafe":"observe"});
        let mut config = policy(json!([
            {"channels":[qwen]},
            {"includeSuspicious":true,"samplePercent":0,"channels":[channel(&base,"pass")],
             "historyReview":{"windowMinutes":10,"minRequests":1,"samplePercent":100}}
        ]));
        let mut hits = Vec::new();
        evaluate(&config, BODY, "observe", &mut hits, None).await;
        assert_eq!(hits[0].action, ScreeningAction::Observe);
        assert_eq!(calls.lock().drain(..).count(), 2);
        config.moderation_stages[0].channels[0].config.model = "Controversial".into();
        config.observe_only = true;
        hits.clear();
        evaluate(&config, BODY, "global", &mut hits, None).await;
        assert_eq!(hits[0].action, ScreeningAction::Observe);
        assert_eq!(calls.lock().drain(..).count(), 2);
        config.moderation_stages[0].channels[0].config.model = "Safe".into();
        hits.clear();
        let result = evaluate(&config, BODY, "anonymous", &mut hits, None).await;
        assert!(hits.is_empty());
        assert_eq!(calls.lock().len(), 1);
        assert_eq!(result.trace.unwrap()["channels"][1]["status"], "skipped");
        task.abort();
    }

    #[tokio::test]
    async fn parallel_checks_are_concurrent_and_skip_later_stages_after_block() {
        let (base, calls, task) = fixture().await;
        let mut system = channel(&base, "pair-pass");
        system["config"]["scopes"] = json!(["system"]);
        let config = policy(json!([
            {"channels":[system,channel(&base,"pair-block")]},
            {"channels":[channel(&base,"paid")]}
        ]));
        let mut hits = Vec::new();
        let result = evaluate(&config, BODY, "request", &mut hits, None).await;
        assert_eq!(result.error, None);
        let trace = result.trace.unwrap();
        assert_eq!(trace["channelId"], "pair-block");
        assert_eq!(trace["channels"][0]["status"], "passed");
        assert_eq!(trace["channels"][1]["status"], "blocked");
        assert_eq!(trace["channels"][2]["status"], "skipped");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].action, ScreeningAction::Block);
        let captured = calls.lock();
        assert_eq!(captured.len(), 2);
        for body in captured.iter() {
            let expected = if body["model"] == "pair-pass" {
                "internal"
            } else {
                "prompt"
            };
            assert_eq!(body["input"], expected);
        }
        task.abort();
    }

    #[tokio::test]
    async fn serial_review_keeps_earlier_evidence_and_honors_observe_only() {
        let (base, calls, task) = fixture().await;
        let mut front = channel(&base, "review");
        front["reviewThresholdPercent"] = json!(35);
        let mut config = policy(json!([
            {"channels":[front]},
            {"samplePercent":0,"includeSuspicious":true,"channels":[channel(&base,"block")]},
            {"channels":[channel(&base,"final")]}
        ]));
        config.observe_only = true;
        let mut hits = Vec::new();
        let result = evaluate(&config, BODY, "request", &mut hits, None).await;
        assert_eq!(result.error, None);
        assert_eq!(calls.lock().len(), 3);
        assert!(
            hits.iter()
                .all(|hit| hit.action == ScreeningAction::Observe)
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].matched_keywords, ["check"]);
        let trace = result.trace.unwrap();
        assert_eq!(trace["channels"][0]["reviewSuggested"], true);
        assert_eq!(trace["channels"][1]["flagged"], true);
        assert_eq!(trace["channels"][2]["status"], "passed");
        config.moderation_stages[0].channels[0].review_threshold_percent = Some(36);
        hits.clear();
        let result = evaluate(&config, BODY, "request", &mut hits, None).await;
        assert!(hits.is_empty());
        assert_eq!(result.trace.unwrap()["channels"][1]["status"], "skipped");
        assert_eq!(calls.lock().len(), 5);
        task.abort();
    }

    #[tokio::test]
    async fn incomplete_parallel_judgments_fail_closed_without_charging_next_stage() {
        let (base, calls, task) = fixture().await;
        let config = policy(json!([
            {"channels":[channel(&base,"block"),channel(&base,"bad")]},
            {"channels":[channel(&base,"paid")]}
        ]));
        let mut hits = Vec::new();
        let result = evaluate(&config, BODY, "request", &mut hits, None).await;
        assert_eq!(
            result.error.as_deref(),
            Some("第三方审核未返回有效的判定结果")
        );
        assert_eq!(calls.lock().len(), 2);
        let trace = result.trace.unwrap();
        assert_eq!(trace["channelId"], "bad");
        assert_eq!(trace["channels"][0]["status"], "blocked");
        assert_eq!(trace["channels"][2]["status"], "skipped");
        for text in [
            "fixture-key",
            "raw-provider-error",
            "prompt",
            "internal",
            &base,
        ] {
            assert!(!trace.to_string().contains(text));
        }
        task.abort();
    }

    #[tokio::test]
    async fn full_review_sends_passed_requests_to_a_second_model() {
        let (base, calls, task) = fixture().await;
        let config = policy(json!([
            {"channels":[channel(&base, "pass")]},
            {"channels":[channel(&base, "block")]},
            {"channels":[channel(&base, "unused")]}
        ]));
        let mut hits = Vec::new();
        let result = evaluate(&config, BODY, "request", &mut hits, None).await;
        assert_eq!(result.error, None);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "block");
        assert_eq!(
            result.trace.unwrap()["channels"][2]["reason"],
            "前序阶段已拦截"
        );
        let calls = calls.lock();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["model"], "pass");
        assert_eq!(calls[1]["model"], "block");
        assert_eq!(calls[1]["input"], calls[0]["input"]);
        task.abort();
    }

    #[tokio::test]
    async fn failover_stops_at_first_judgment_and_applies_policy_once_exhausted() {
        let (base, calls, task) = fixture().await;
        let mut no_text = channel(&base, "tools");
        no_text["config"]["scopes"] = json!(["tool_results"]);
        for (backup, status) in [
            ("pass", "passed"),
            ("block", "blocked"),
            ("bad-backup", "allowed"),
        ] {
            let config = policy(json!([{"mode":"failover","onFailure":"allow",
                "channels":[channel(&base,"bad"),no_text,channel(&base,backup)]}]));
            let mut hits = Vec::new();
            let result = evaluate(&config, BODY, "request", &mut hits, None).await;
            assert_eq!(result.error, None);
            let trace = result.trace.unwrap();
            assert_eq!(trace["status"], status);
            assert_eq!(trace["hadFailure"], true);
            assert_eq!(trace["channels"][0]["failureAction"], "failover");
            assert_eq!(trace["channels"][1]["status"], "skipped");
            if status == "allowed" {
                assert_eq!(trace["channels"][2]["failureAction"], "allow");
            }
            assert_eq!(hits.len(), usize::from(backup == "block"));
            assert_eq!(calls.lock().drain(..).count(), 2);
        }
        let config = policy(
            json!([{"mode":"failover","channels":[channel(&base,"pass"),channel(&base,"block")]}]),
        );
        let result = evaluate(&config, BODY, "request", &mut Vec::new(), None).await;
        assert_eq!(result.trace.unwrap()["channels"][1]["status"], "skipped");
        assert_eq!(calls.lock().len(), 1);
        task.abort();
    }

    #[tokio::test]
    async fn forced_handoff_bypasses_sampling_once_and_requires_an_actual_review() {
        let (base, calls, task) = fixture().await;
        let mut off = channel(&base, "off");
        off["config"]["enabled"] = json!(false);
        let mut config = policy(json!([
            {"onFailure":"next_stage","channels":[channel(&base,"bad")]},
            {"channels":[off]},
            {"includeSuspicious":true,"samplePercent":0,"channels":[channel(&base,"pass")]},
            {"includeSuspicious":true,"samplePercent":0,"channels":[channel(&base,"block")]}
        ]));
        let result = evaluate(&config, BODY, "request", &mut Vec::new(), None).await;
        assert_eq!(result.error, None);
        let trace = result.trace.unwrap();
        assert_eq!(trace["status"], "passed");
        assert_eq!(trace["channels"][0]["failureAction"], "next_stage");
        assert_eq!(trace["channels"][2]["forcedByFailure"], true);
        assert_eq!(trace["channels"][3]["status"], "skipped");
        assert_eq!(calls.lock().len(), 2);
        config.moderation_stages[2].channels[0].config.scopes = vec![ScreeningScope::ToolResults];
        let result = evaluate(&config, BODY, "request", &mut Vec::new(), None).await;
        assert!(result.error.unwrap().contains("无文本"));
        assert_eq!(result.trace.unwrap()["status"], "failed");
        assert_eq!(calls.lock().len(), 3);
        task.abort();
    }

    #[tokio::test]
    async fn allowing_failure_keeps_other_judgments_and_later_stages() {
        let (base, calls, task) = fixture().await;
        for (sibling, last, status) in [
            ("pass", "unused", "allowed"),
            ("block", "unused", "blocked"),
            ("pass", "block", "blocked"),
        ] {
            let config = policy(json!([
                {"onFailure":"allow","channels":[channel(&base,sibling), channel(&base,"bad")]},
                {"includeSuspicious":true,"samplePercent":if last == "unused" {0} else {100},"channels":[channel(&base,last)]}
            ]));
            let result = evaluate(&config, BODY, "request", &mut Vec::new(), None).await;
            assert_eq!(result.error, None);
            assert_eq!(result.trace.unwrap()["status"], status);
        }
        assert_eq!(calls.lock().len(), 7);
        task.abort();
    }

    #[tokio::test]
    async fn invalid_input_is_not_a_channel_outage() {
        let (base, calls, task) = fixture().await;
        let mut small = channel(&base, "small");
        small["config"]["maxInputChars"] = json!(2);
        let config = policy(json!([{"mode":"failover","onFailure":"allow",
            "channels":[small.clone(), channel(&base,"unused")]}]));
        // An oversized body overflows to the sibling channel instead of failing.
        let result = evaluate(&config, BODY, "request", &mut Vec::new(), None).await;
        assert_eq!(result.error, None);
        let trace = result.trace.unwrap();
        assert_eq!(trace["channels"][0]["status"], "skipped");
        assert_eq!(trace["channels"][1]["status"], "passed");
        // A malformed body keeps its channel error and rejects without failover.
        let result = evaluate(&config, b"{}", "request", &mut Vec::new(), None).await;
        assert!(result.error.is_some());
        assert_eq!(result.trace.unwrap()["failureAction"], "reject");
        assert_eq!(calls.lock().len(), 1);
        // A channel outage stays a failure; the oversized sibling just skips out.
        let mixed = policy(json!([{"onFailure":"allow","channels":[channel(&base,"bad"),small]}]));
        let result = evaluate(&mixed, BODY, "request", &mut Vec::new(), None).await;
        assert_eq!(result.error, None);
        let trace = result.trace.unwrap();
        assert_eq!(trace["channelId"], "bad");
        assert_eq!(trace["channels"][1]["status"], "skipped");
        assert_eq!(
            trace["channels"][1]["reason"],
            "超过该渠道输入上限，已溢出到其他渠道"
        );
        task.abort();
    }

    #[tokio::test]
    async fn weighted_review_excludes_empty_scopes_even_on_forced_handoff() {
        let (base, calls, task) = fixture().await;
        let mut tools = channel(&base, "tools");
        tools["config"]["scopes"] = json!(["tool_results"]);
        let config = policy(json!([
            {"mode":"weighted","channels":[tools,channel(&base,"block")]}
        ]));
        let stage = &config.moderation_stages[0];
        for forced in [false, true] {
            let outcomes = check_stage(stage, BODY, &mut InputCache::new(), 0, None, forced).await;
            assert!(matches!(outcomes[0], Outcome::Empty));
            assert!(matches!(&outcomes[1], Outcome::Judged(result) if result.flagged));
        }
        let captured = calls.lock();
        assert_eq!(captured.len(), 2);
        assert!(
            captured
                .iter()
                .all(|call| call["model"] == "block" && call["input"] == "prompt")
        );
        task.abort();
    }

    #[tokio::test]
    async fn media_placeholder_reaches_channel_when_not_stripped() {
        let (base, calls, task) = fixture().await;
        let mut seen = channel(&base, "block");
        seen["config"]["mediaMode"] = json!("placeholder");
        let config = policy(json!([{"channels":[seen]}]));
        let body = serde_json::to_vec(&json!({"messages":[{"role":"user","content":[
            {"type":"text","text":"look at this"},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"aGVsbG8gd29ybGQ="}}
        ]}]}))
        .unwrap();
        let outcomes = check_stage(
            &config.moderation_stages[0],
            &body,
            &mut InputCache::new(),
            0,
            None,
            false,
        )
        .await;
        assert!(matches!(&outcomes[0], Outcome::Judged(result) if result.flagged));
        let captured = calls.lock();
        assert_eq!(captured.len(), 1);
        let input = captured[0]["input"].as_str().unwrap();
        assert!(input.contains("[media]"), "占位段落缺失: {input}");
        assert!(input.contains("image/png"), "媒体类型缺失: {input}");
        task.abort();
    }

    #[tokio::test]
    async fn oversized_channel_overflows_to_sibling() {
        let (base, calls, task) = fixture().await;
        let mut small = channel(&base, "review");
        small["config"]["maxInputChars"] = json!(2);
        let config = policy(json!([{"channels":[small, channel(&base, "block")]}]));
        let outcomes = check_stage(
            &config.moderation_stages[0],
            BODY,
            &mut InputCache::new(),
            0,
            None,
            false,
        )
        .await;
        assert!(
            matches!(&outcomes[0], Outcome::Skipped(reason) if reason.contains("输入上限")),
            "小上限渠道应被溢出跳过"
        );
        assert!(matches!(&outcomes[1], Outcome::Judged(result) if result.flagged));
        let captured = calls.lock();
        assert!(captured.iter().all(|call| call["model"] == "block"));
        task.abort();
    }

    #[test]
    fn channel_permit_caps_in_flight_reviews() {
        assert!(channel_permit("unlimited", 0).is_none());
        let permit = channel_permit("capped", 2).unwrap();
        let first = permit.clone().try_acquire_owned().unwrap();
        let second = permit.clone().try_acquire_owned().unwrap();
        assert!(
            permit.clone().try_acquire_owned().is_err(),
            "第三个并发应被拒绝"
        );
        drop(first);
        drop(second);
        assert!(
            permit.clone().try_acquire_owned().is_ok(),
            "释放后应可再次获取"
        );
    }

    #[tokio::test]
    async fn weighted_routing_reuses_one_enabled_channel_and_skips_empty_scopes() {
        let (base, calls, task) = fixture().await;
        let mut disabled = channel(&base, "disabled");
        disabled["config"]["enabled"] = json!(false);
        let mut a = channel(&base, "a");
        a["weight"] = json!(3);
        let mut tools = channel(&base, "tools");
        tools["config"]["scopes"] = json!(["tool_results"]);
        let config = policy(json!([
            {"mode":"weighted","channels":[disabled,a,channel(&base,"b")]},
            {"channels":[tools]}
        ]));
        let stage = &config.moderation_stages[0];
        for draw in 0..4 {
            assert_eq!(
                weighted_channel(stage, draw, BODY, &mut InputCache::new()),
                Some(if draw == 3 { "b" } else { "a" })
            );
        }
        let mut hits = Vec::new();
        let result = evaluate(&config, BODY, "request", &mut hits, None).await;
        assert_eq!(result.error, None);
        assert_eq!(
            result.trace.unwrap()["channels"][3]["reason"],
            "所选范围无文本"
        );
        evaluate(&config, BODY, "request", &mut hits, None).await;
        let captured = calls.lock();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0], captured[1]);
        task.abort();
    }
}
