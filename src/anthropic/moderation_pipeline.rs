use super::{
    request_screening::{ScreeningHit, extract_third_party_input},
    third_party_moderation::{ModerationResult, failure_summary, moderate},
};
use crate::model::request_screening::{
    ModerationChannel, ModerationMode, ModerationStage, RequestScreeningConfig, ScreeningAction,
    ScreeningMatch, ThirdPartyModerationProvider,
};
use futures::future::join_all;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Arc};

#[derive(Default)]
pub(super) struct ModerationEvaluation {
    pub trace: Option<Value>,
    pub error: Option<String>,
}

fn legacy_stage(config: &RequestScreeningConfig) -> ModerationStage {
    ModerationStage {
        mode: ModerationMode::Parallel,
        sample_percent: 100,
        include_suspicious: false,
        channels: vec![ModerationChannel {
            id: "legacy".into(),
            name: "第三方内容审核".into(),
            weight: 1,
            review_threshold_percent: None,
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

fn weighted_channel(stage: &ModerationStage, draw: u32) -> Option<&str> {
    let enabled = stage
        .channels
        .iter()
        .filter(|channel| channel.config.enabled);
    let total: u32 = enabled
        .clone()
        .map(|channel| u32::from(channel.weight))
        .sum();
    if stage.mode != ModerationMode::Weighted || total == 0 {
        return None;
    }
    let mut ticket = draw % total;
    for channel in enabled {
        let weight = u32::from(channel.weight);
        if ticket < weight {
            return Some(&channel.id);
        }
        ticket -= weight;
    }
    None
}

enum Outcome {
    Skipped(&'static str),
    Failed(String),
    Judged(ModerationResult),
}

async fn check(
    channel: &ModerationChannel,
    input: Result<Arc<str>, String>,
    skip: Option<&'static str>,
) -> Outcome {
    if let Some(reason) = skip {
        return Outcome::Skipped(reason);
    }
    let input = match input {
        Ok(text) if text.is_empty() => return Outcome::Skipped("所选范围无文本"),
        Ok(text) => text,
        Err(error) => return Outcome::Failed(error),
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
    };
    json!({
        "stage": stage, "mode": mode,
        "channelId": channel.id, "channelName": channel.name,
        "provider": provider, "model": config.model, "scope": config.scopes,
    })
}

pub(super) async fn evaluate(
    config: &RequestScreeningConfig,
    body: &[u8],
    request_id: &str,
    hits: &mut Vec<ScreeningHit>,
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

    for (index, stage) in stages.iter().enumerate() {
        let (sample, route) = draws(request_id, index);
        let selected = weighted_channel(stage, route);
        let skip_stage = if error.is_some() {
            Some("前序阶段审核异常")
        } else if blocked {
            Some("前序阶段已拦截")
        } else if (stage.include_suspicious && suspicious)
            || sample % 100 < u32::from(stage.sample_percent)
        {
            None
        } else if stage.sample_percent == 0 {
            Some("前序未发现可疑内容")
        } else {
            Some("未抽中")
        };
        let checks = stage.channels.iter().map(|channel| {
            let settings = &channel.config;
            let skip = if !settings.enabled {
                Some("渠道未启用")
            } else if skip_stage.is_some() {
                skip_stage
            } else if selected.is_some_and(|id| id != channel.id) {
                Some("分流至其他渠道")
            } else {
                None
            };
            let input = if skip.is_none() {
                let key = (settings.scopes.as_slice(), settings.max_input_chars);
                inputs
                    .entry(key)
                    .or_insert_with(|| extract_third_party_input(body, key.0, key.1).map(Arc::from))
                    .clone()
            } else {
                Ok(Arc::default())
            };
            check(channel, input, skip)
        });

        // Retain configuration order and every result, including siblings of
        // a failed call. An incomplete parallel check must fail closed.
        let outcomes = join_all(checks).await;
        for (channel, outcome) in stage.channels.iter().zip(outcomes) {
            let mut entry = channel_trace(index + 1, stage.mode, channel);
            match outcome {
                Outcome::Skipped(reason) => {
                    entry["status"] = json!("skipped");
                    entry["reason"] = json!(reason);
                }
                Outcome::Failed(reason) => {
                    tracing::warn!(%request_id, channel_id = %channel.id, %reason, "第三方审核未完成，停止请求");
                    entry["status"] = json!("failed");
                    entry["reason"] = json!(reason);
                    error.get_or_insert(reason);
                }
                Outcome::Judged(result) => {
                    let action = if result.review || config.observe_only {
                        ScreeningAction::Observe
                    } else {
                        channel.config.action
                    };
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
                    entry["reviewSuggested"] = json!(result.review);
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
    }
    // Preserve the existing summary used by historical search and detail views.
    let mut summary = ["failed", "blocked", "observed", "passed", "skipped"]
        .iter()
        .find_map(|&status| records.iter().find(|record| record["status"] == status))
        .cloned()
        .unwrap_or_else(|| json!({}));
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
                        "bad" => json!({"error":"raw-provider-error"}),
                        _ => json!({"flagged":false}),
                    };
                    Json(json!({"results":[result]}))
                }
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
    async fn parallel_checks_are_concurrent_and_skip_later_stages_after_block() {
        let (base, calls, task) = fixture().await;
        let mut system = channel(&base, "pair-pass");
        system["config"]["scopes"] = json!(["system"]);
        let config = policy(json!([
            {"channels":[system,channel(&base,"pair-block")]},
            {"channels":[channel(&base,"paid")]}
        ]));
        let mut hits = Vec::new();
        let result = evaluate(&config, BODY, "request", &mut hits).await;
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
        let result = evaluate(&config, BODY, "request", &mut hits).await;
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
        let result = evaluate(&config, BODY, "request", &mut hits).await;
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
        let result = evaluate(&config, BODY, "request", &mut hits).await;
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
                weighted_channel(stage, draw),
                Some(if draw == 3 { "b" } else { "a" })
            );
        }
        let mut hits = Vec::new();
        let result = evaluate(&config, BODY, "request", &mut hits).await;
        assert_eq!(result.error, None);
        assert_eq!(
            result.trace.unwrap()["channels"][3]["reason"],
            "所选范围无文本"
        );
        evaluate(&config, BODY, "request", &mut hits).await;
        let captured = calls.lock();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0], captured[1]);
        task.abort();
    }
}
