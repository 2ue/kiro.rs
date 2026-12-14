//! One immutable policy for a business request, independent from pool scheduling.
//! A typed control crosses internal response/error boundaries. It is never
//! reconstructed from a public error message. A risk transfer is monotone.
use super::{request_screening, risk_error::RiskError, session_protection::ProtectionContext};
use crate::model::{
    config::ReasoningExtractionGuard,
    request_screening::{RequestScreeningConfig, ScreeningAction},
};
use axum::{http::StatusCode, response::Response};
use bytes::Bytes;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PoolSide {
    Local,
    External,
}
impl PoolSide {
    pub fn other(self) -> Self {
        match self {
            Self::Local => Self::External,
            Self::External => Self::Local,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PoolScreeningControl {
    pub from: PoolSide,
    pub to: Option<PoolSide>,
    pub cause: &'static str,
    pub risk: RiskError,
    pub receipt_id: String,
}
impl std::fmt::Display for PoolScreeningControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("request content risk policy control")
    }
}
impl std::error::Error for PoolScreeningControl {}
impl PoolScreeningControl {
    pub fn public_status(&self) -> StatusCode {
        if self.cause == "evaluation_unavailable" {
            StatusCode::SERVICE_UNAVAILABLE
        } else if self.risk.is_non_retryable_request() {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::FORBIDDEN
        }
    }
    pub fn public_type(&self) -> &'static str {
        if self.cause == "evaluation_unavailable" {
            "api_error"
        } else {
            "permission_error"
        }
    }
    pub fn response(&self, request_id: &str) -> Response {
        let mut response = if self.cause == "evaluation_unavailable" {
            super::envelope::error_response_with_id(
                self.public_status(),
                self.public_type(),
                self.public_risk().message,
                request_id,
            )
        } else {
            self.public_risk()
                .response(self.public_status(), request_id)
        };
        response.extensions_mut().insert(self.clone());
        response
    }
    pub fn public_risk(&self) -> RiskError {
        let mut risk = self.risk.clone();
        risk.rule_ids.clear();
        risk.tags.retain(|tag| !tag.starts_with("local:rule:"));
        if self.cause != "evaluation_unavailable" {
            risk.message="Request blocked by the content risk protection policy. Review the request or contact the service operator.".into();
        }
        risk
    }
    pub fn from_error(error: &anyhow::Error) -> Option<Self> {
        error
            .chain()
            .find_map(|e| e.downcast_ref::<Self>())
            .cloned()
    }
}

#[derive(Debug, Clone)]
struct Facts {
    hits: Vec<request_screening::ScreeningHit>,
    guard: bool,
    error: Option<String>,
    hold: Option<String>,
    third_party: Option<Value>,
}

#[derive(Debug)]
pub(crate) struct RequestPoolScreening {
    pub config: RequestScreeningConfig,
    body: Bytes,
    guard: ReasoningExtractionGuard,
    route: String,
    key: Option<String>,
    request_id: String,
    allowed_local: bool,
    allowed_external: bool,
    facts: tokio::sync::OnceCell<Facts>,
    state: Mutex<PolicyState>,
    pub public_committed: AtomicBool,
    replay_unsafe: AtomicBool,
    upstream_hold: AtomicBool,
    websearch_budget_raised: AtomicBool,
}
#[derive(Debug, Default)]
struct PolicyState {
    target: Option<PoolSide>,
    pending: Option<PoolScreeningControl>,
    handled: bool,
    metadata: Option<Value>,
    source_evidence: Vec<Value>,
}
impl RequestPoolScreening {
    #[allow(clippy::too_many_arguments)]
    #[allow(dead_code)]
    pub fn new(
        config: RequestScreeningConfig,
        body: Bytes,
        guard: ReasoningExtractionGuard,
        route: String,
        key: Option<String>,
        request_id: String,
        allowed_local: bool,
        allowed_external: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            config,
            body,
            guard,
            route,
            key,
            request_id,
            allowed_local,
            allowed_external,
            facts: tokio::sync::OnceCell::new(),
            state: Mutex::new(PolicyState::default()),
            public_committed: AtomicBool::new(false),
            replay_unsafe: AtomicBool::new(false),
            upstream_hold: AtomicBool::new(false),
            websearch_budget_raised: AtomicBool::new(false),
        })
    }
    pub fn applies(&self, side: PoolSide) -> bool {
        self.config.global_policy.is_some_and(|p| {
            p.enabled
                && match side {
                    PoolSide::Local => p.local_pool_enabled,
                    PoolSide::External => p.external_pool_enabled,
                }
        })
    }
    pub fn target(&self) -> Option<PoolSide> {
        self.state.lock().target
    }
    pub fn pending(&self) -> Option<PoolScreeningControl> {
        let s = self.state.lock();
        (!s.handled).then(|| s.pending.clone()).flatten()
    }
    #[allow(dead_code)]
    pub fn mark_handoff_handled(&self) {
        self.state.lock().handled = true;
    }
    pub fn take_websearch_budget_raise(&self) -> bool {
        !self.websearch_budget_raised.swap(true, Ordering::AcqRel)
    }
    pub fn set_upstream_hold(&self, hold: bool) {
        self.upstream_hold.store(hold, Ordering::Release);
    }
    pub fn upstream_hold_requested(&self) -> bool {
        self.upstream_hold.load(Ordering::Acquire)
    }
    pub fn mark_replay_unsafe(&self) {
        self.replay_unsafe.store(true, Ordering::Release);
    }
    pub fn record_source_evidence(&self, side: PoolSide, evidence: Value) {
        let mut state = self.state.lock();
        if state.source_evidence.len() < 16 {
            state
                .source_evidence
                .push(json!({"side":side,"evidence":evidence}));
        }
    }
    pub fn metadata(&self) -> Option<Value> {
        let state = self.state.lock();
        let mut value = state.metadata.clone()?;
        if !state.source_evidence.is_empty() {
            value["sourceEvidence"] = json!(state.source_evidence);
        }
        Some(value)
    }
    pub fn suppress_intermediate_usage(&self, side: PoolSide) -> bool {
        let state = self.state.lock();
        state.target.is_some_and(|target| target != side)
            || (!state.handled
                && state
                    .pending
                    .as_ref()
                    .is_some_and(|control| control.to.is_some()))
    }
    pub fn permits(&self, side: PoolSide) -> bool {
        self.target().is_none_or(|target| target == side)
    }
    pub fn control(
        &self,
        from: PoolSide,
        cause: &'static str,
        risk: RiskError,
    ) -> PoolScreeningControl {
        let mut state = self.state.lock();
        if let Some(existing) = &state.pending {
            return existing.clone();
        }
        let global = self.config.global_policy.unwrap_or_default();
        let target = from.other();
        let target_allowed = match target {
            PoolSide::Local => self.allowed_local,
            PoolSide::External => self.allowed_external,
        };
        let transfer = self.applies(from)
            && global.single_side()
            && global.risk_fallback_enabled
            && target_allowed
            && !self.public_committed.load(Ordering::Acquire)
            && !self.replay_unsafe.load(Ordering::Acquire);
        let control = PoolScreeningControl {
            from,
            to: transfer.then_some(target),
            cause,
            risk,
            receipt_id: uuid::Uuid::new_v4().to_string(),
        };
        if transfer {
            state.target = Some(target);
        }
        let facts = state.metadata.take();
        state.metadata = Some(
            json!({"facts":facts,"globalMode":self.config.global_mode(),"from":from,"target":control.to,"riskFallbackEnabled":global.risk_fallback_enabled,"riskFallbackEligible":transfer,"cause":cause,"receiptId":control.receipt_id,"targetRouteAllowed":target_allowed,"publicCommitted":self.public_committed.load(Ordering::Acquire),"replayUnsafe":self.replay_unsafe.load(Ordering::Acquire)}),
        );
        state.pending = Some(control.clone());
        control
    }
    async fn check_moderation(&self, facts: &mut Facts) -> Result<(), String> {
        let moderation = &self.config.third_party_moderation;
        if !moderation.enabled
            || facts.hold.is_some()
            || facts.hits.iter().any(|hit| {
                matches!(
                    hit.action,
                    ScreeningAction::Block | ScreeningAction::ExternalOnly
                )
            })
        {
            return Ok(());
        }
        let input = request_screening::extract_third_party_input(
            &self.body,
            &moderation.scopes,
            moderation.max_input_chars,
        )?;
        if input.is_empty() {
            return Ok(());
        }
        let result = super::third_party_moderation::moderate(moderation, &input)
            .await
            .map_err(|error| {
                let reason = super::third_party_moderation::failure_summary(&error);
                tracing::warn!(request_id = %self.request_id, provider = ?moderation.provider, %reason, "第三方审核未完成，停止请求");
                reason
            })?;
        let action = if result.review {
            ScreeningAction::Observe
        } else {
            moderation.action
        };
        facts.third_party = Some(json!({
            "provider": result.provider,
            "model": result.model,
            "flagged": result.flagged,
            "reviewSuggested": result.review,
            "categories": result.categories,
            "scores": result.scores,
            "action": action,
            "scope": moderation.scopes,
        }));
        if result.flagged || result.review {
            let categories = if result.categories.is_empty() {
                vec!["flagged".to_string()]
            } else {
                result.categories
            };
            facts.hits.insert(
                0,
                request_screening::ScreeningHit {
                    rule: format!("third-party-{}", result.provider),
                    name: "第三方内容审核".into(),
                    category: categories.join(", "),
                    action,
                    source: "third_party",
                    match_kind: crate::model::request_screening::ScreeningMatch::Keywords,
                    count: 1,
                    matched_keywords: categories,
                    context: format!("{} · {}", result.provider, result.model),
                    user_condition: None,
                    required_sequence: None,
                },
            );
        }
        Ok(())
    }
    pub async fn gate(
        &self,
        side: PoolSide,
        protection: Option<&Arc<ProtectionContext>>,
    ) -> Result<(), PoolScreeningControl> {
        if !self.permits(side) {
            return Err(self
                .state
                .lock()
                .pending
                .clone()
                .expect("risk target has receipt"));
        }
        // After a risk handoff the target is globally uninspected. No repeat
        // counters, hold lookup or content parsing may run on its retries.
        if self.target().is_some() || !self.applies(side) {
            return Ok(());
        }
        let facts = self
            .facts
            .get_or_init(|| async {
                if (self.config.session_protection.enabled
                    || self.config.third_party_moderation.enabled)
                    && protection.is_none()
                {
                    return Facts {
                        hits: vec![],
                        guard: false,
                        error: Some("审查记录存储不可用".into()),
                        hold: None,
                        third_party: None,
                    };
                }
                let hold = if let Some(p) = protection {
                    match p.existing_block().await {
                        Ok(v) => v,
                        Err(e) => {
                            tracing::warn!(request_id = %self.request_id, error = %e, "会话封禁查询失败");
                            return Facts {
                                hits: vec![],
                                guard: false,
                                error: Some("会话封禁查询失败".into()),
                                hold: None,
                                third_party: None,
                            };
                        }
                    }
                } else {
                    None
                };
                let mut hits = match request_screening::inspect(
                    &self.body,
                    &self.config,
                    &self.route,
                    self.key.as_deref(),
                    false,
                ) {
                    Ok(v) => v,
                    Err(e) => {
                        return Facts {
                            hits: vec![],
                            guard: false,
                            error: Some(e),
                            hold,
                            third_party: None,
                        };
                    }
                };
                let guard = super::reasoning_guard::matched_clause(&self.body, self.guard);
                if let Some(clause) = &guard {
                    hits.push(request_screening::reasoning_guard_hit(clause));
                }
                let mut facts = Facts {
                    hits,
                    guard: guard.is_some(),
                    error: None,
                    hold,
                    third_party: None,
                };
                if let Err(error) = self.check_moderation(&mut facts).await {
                    facts.error = Some(error);
                }
                facts
            })
            .await;
        if facts.error.is_some() {
            let risk = RiskError {
                code: "screening_evaluation_unavailable".into(),
                source: "local".into(),
                tags: vec!["technical:evaluation_unavailable".into()],
                message:
                    "Content review is temporarily unavailable; this request was not sent upstream."
                        .into(),
                rule_ids: vec![],
            };
            let control = PoolScreeningControl {
                from: side,
                to: None,
                cause: "evaluation_unavailable",
                risk,
                receipt_id: uuid::Uuid::new_v4().to_string(),
            };
            let metadata = json!({"globalMode":self.config.global_mode(),"from":side,"cause":"evaluation_unavailable",
                "evaluationFailed":true, "evaluationError":facts.error,"target":null,"riskFallbackEligible":false,
                "moderationProvider": self.config.third_party_moderation.enabled.then_some(self.config.third_party_moderation.provider),
                "hits": facts.hits.iter().take(16).collect::<Vec<_>>(),
            });
            {
                let mut state = self.state.lock();
                state.metadata = Some(metadata.clone());
                state.pending = Some(control.clone());
            }
            if let Some(p) = protection
                && let Err(error) = p
                    .record(
                        &self.request_id,
                        None,
                        "screening_error",
                        json!({"requestScreening":metadata,"poolSide":side}),
                        false,
                    )
                    .await
            {
                tracing::error!(%error, "failed to persist screening error");
            }
            return Err(control);
        }
        let risk = if facts.hold.is_some() {
            Some((
                "existing_session_hold",
                RiskError::blocked_session().with_non_retryable_request(
                    self.config
                        .session_protection
                        .non_retryable_upstream_refusal,
                ),
            ))
        } else if facts.hits.iter().any(|h| {
            matches!(
                h.action,
                ScreeningAction::Block | ScreeningAction::ExternalOnly
            )
        }) {
            Some((
                "local_rule",
                RiskError::local_rules(&facts.hits, facts.guard)
                    .with_non_retryable_local_interception(
                        self.config
                            .session_protection
                            .non_retryable_local_interception,
                    ),
            ))
        } else {
            None
        };
        let mut metadata = request_screening::audit_metadata(&facts.hits);
        metadata["globalMode"] = json!(self.config.global_mode());
        metadata["appliedSide"] = json!(side);
        metadata["sessionBlocked"] = json!(facts.hold.is_some());
        if let Some(third_party) = &facts.third_party {
            metadata["thirdPartyModeration"] = third_party.clone();
        }
        self.state.lock().metadata = Some(metadata);
        if let Some((cause, risk)) = risk {
            let incident_source = if facts.hits.iter().any(|hit| hit.source == "third_party") {
                "third_party_moderation"
            } else {
                cause
            };
            let control = self.control(side, cause, risk.clone());
            if cause == "local_rule"
                && let Some(p) = protection
                && let Err(error) = p.record(
                    &self.request_id,
                    None,
                    incident_source,
                    json!({"riskError":risk,"requestScreening":self.metadata(),"poolSide":side}),
                    p.config.enabled && p.config.block_on_local_rule,
                ).await
            {
                tracing::error!(%error, "failed to persist screening block");
            }
            return Err(control);
        }
        if !facts.hits.is_empty()
            && let Some(p) = protection
        {
            let source = match side {
                PoolSide::Local => "request_screening_observe_local",
                PoolSide::External => "request_screening_observe_external",
            };
            if let Err(error) = p
                .record(
                    &self.request_id,
                    None,
                    source,
                    json!({"requestScreening":self.metadata(),"poolSide":side}),
                    false,
                )
                .await
            {
                tracing::error!(%error, "failed to persist screening observation");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::request_screening::{GlobalScreeningPolicy, ScreeningRule};
    fn policy(
        local: bool,
        external: bool,
        fallback: bool,
        allowed_local: bool,
        allowed_external: bool,
    ) -> Arc<RequestPoolScreening> {
        let config = RequestScreeningConfig {
            global_policy: Some(GlobalScreeningPolicy {
                enabled: true,
                local_pool_enabled: local,
                external_pool_enabled: external,
                risk_fallback_enabled: fallback,
            }),
            rules: vec![ScreeningRule {
                id: "private-rule".into(),
                name: "private-name".into(),
                action: ScreeningAction::Block,
                keyword_groups: vec![vec!["screeningfixture".into()]],
                ignore_discussion: false,
                ..Default::default()
            }],
            ..Default::default()
        };
        RequestPoolScreening::new(config,Bytes::from_static(br#"{"model":"fixture","max_tokens":1,"messages":[{"role":"user","content":"screeningfixture"}]}"#),ReasoningExtractionGuard::default(),"/cc/v1/messages".into(),None,"req_fixture".into(),allowed_local,allowed_external)
    }
    #[tokio::test]
    async fn screening_empty_responses_deduplicate_per_account_and_respect_scope() {
        use super::super::inference_attempt_budget::InferenceAttemptBudget;
        use crate::storage::screening;
        let Some(url) = crate::storage::integration_test_url("KIRO_RS_TEST_POSTGRES_URL") else {
            return;
        };
        let mut config = crate::model::config::Config::default();
        config.postgres.url = Some(url);
        let store = crate::storage::postgres::PostgresStore::connect_test(&config)
            .await
            .unwrap();
        for (local, external, expected) in [
            (false, false, 0),
            (true, false, 1),
            (false, true, 2),
            (true, true, 3),
        ] {
            let p = policy(local, external, false, true, true);
            let budget = InferenceAttemptBudget::new(4);
            let session = uuid::Uuid::new_v4().to_string();
            let mut headers = http::HeaderMap::new();
            headers.insert("x-kiro-session-id", session.parse().unwrap());
            let mut protection = p.config.session_protection.clone();
            protection.enabled = true;
            let ctx = ProtectionContext::new(
                store.pool().clone(),
                protection,
                &headers,
                p.body.clone(),
                p.route.clone(),
                Some("empty-test".into()),
                None,
                None,
                "test-hash",
                &super::super::request_facts::probe_raw_messages_body(&p.body),
            )
            .unwrap();
            budget.set_protection(ctx);
            budget.set_pool_screening(p);
            for _ in 0..2 {
                budget.record_empty_response(PoolSide::Local, Some(7), "usage_only", None);
                for pool in [11, 12] {
                    budget.record_empty_response(
                        PoolSide::External,
                        None,
                        "empty_delivery",
                        Some((pool, "fixture pool")),
                    );
                }
            }
            crate::kiro::token_manager::storage_task::drain_best_effort_storage_tasks(
                std::time::Duration::from_secs(4),
            )
            .await;
            let page = screening::search(
                store.pool(),
                &screening::IncidentQuery {
                    keyword: budget.request_id().to_string(),
                    signal: Some("empty_response".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(page["total"], expected, "{local} {external}");
            assert_eq!(page["summary"]["blocked"], 0);
            assert!(!budget.policy_interrupted());
            assert!(budget.handling_fee().is_none());
            for item in page["items"].as_array().unwrap() {
                assert_eq!(item["data"]["model"], "fixture");
                assert_eq!(item["kind"], "upstream");
                if item["side"] == "external" {
                    assert_eq!(item["data"]["externalPoolName"], "fixture pool");
                }
            }
        }
        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn moderation_respects_scope_local_prechecks_and_request_retries() {
        use axum::{Json, Router, http::HeaderMap, routing::post};
        use std::sync::atomic::AtomicUsize;
        let Some(url) = crate::storage::integration_test_url("KIRO_RS_TEST_POSTGRES_URL") else {
            return;
        };
        let mut config = crate::model::config::Config::default();
        config.postgres.url = Some(url);
        let store = crate::storage::postgres::PostgresStore::connect_test(&config)
            .await
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let app = Router::new().route(
            "/v1/moderations",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let count = counter.clone();
                async move {
                    count.fetch_add(1, Ordering::Relaxed);
                    assert_eq!(headers["authorization"], "Bearer test-key");
                    assert_eq!(body["input"], "screeningfixture");
                    if body["model"] == "bad-response" {
                        return Json(json!({"results":[{}]}));
                    }
                    if body["model"] == "slow-response" {
                        std::future::pending::<()>().await;
                    }
                    Json(json!({"results":[{"flagged":true,"categories":{"hate":true}}]}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let make_policy = |local, external, fallback, local_action, third_action, model: &str| {
            let mut p = policy(local, external, fallback, true, true);
            let mutable = Arc::get_mut(&mut p).unwrap();
            mutable.request_id = uuid::Uuid::new_v4().to_string();
            mutable.config.rules[0].action = local_action;
            let moderation = &mut mutable.config.third_party_moderation;
            moderation.enabled = true;
            moderation.api_key = "test-key".into();
            moderation.action = third_action;
            moderation.base_url = base_url.clone();
            moderation.model = model.into();
            let protection = ProtectionContext::new(
                store.pool().clone(),
                mutable.config.session_protection.clone(),
                &HeaderMap::new(),
                mutable.body.clone(),
                mutable.route.clone(),
                Some("sample-key".into()),
                None,
                None,
                "test-hash",
                &super::super::request_facts::probe_raw_messages_body(&mutable.body),
            )
            .unwrap();
            (p, protection)
        };
        use ScreeningAction::{Block, Observe, Off};
        let (p, ctx) = make_policy(true, false, true, Block, Block, "normal");
        p.gate(PoolSide::External, Some(&ctx)).await.unwrap();
        assert!(p.facts.get().is_none());
        let control = p.gate(PoolSide::Local, Some(&ctx)).await.unwrap_err();
        assert_eq!(control.to, Some(PoolSide::External));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        let (p, ctx) = make_policy(true, true, false, Off, Observe, "normal");
        let (local, external) = tokio::join!(
            p.gate(PoolSide::Local, Some(&ctx)),
            p.gate(PoolSide::External, Some(&ctx))
        );
        local.unwrap();
        external.unwrap();
        p.gate(PoolSide::Local, Some(&ctx)).await.unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(p.metadata().unwrap()["hits"][0]["source"], "third_party");
        let (p, ctx) = make_policy(false, true, true, Observe, Block, "normal");
        p.gate(PoolSide::Local, Some(&ctx)).await.unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        let control = p.gate(PoolSide::External, Some(&ctx)).await.unwrap_err();
        assert_eq!(control.to, Some(PoolSide::Local));
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(
            p.metadata().unwrap()["facts"]["thirdPartyModeration"]["categories"][0],
            "hate"
        );
        let (p, ctx) = make_policy(true, false, true, Off, Block, "bad-response");
        let error = p.gate(PoolSide::Local, Some(&ctx)).await.unwrap_err();
        assert_eq!(error.public_status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.to, None);
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        assert_eq!(
            p.metadata().unwrap()["evaluationError"],
            "第三方审核未返回有效的判定结果"
        );
        let (mut p, ctx) = make_policy(true, false, true, Off, Block, "slow-response");
        let config = &mut Arc::get_mut(&mut p).unwrap().config;
        config.rules.clear();
        config.third_party_moderation.timeout_ms = 250;
        for _ in 0..2 {
            let error = p.gate(PoolSide::Local, Some(&ctx)).await.unwrap_err();
            assert_eq!(error.public_status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(error.to, None);
            assert_eq!(p.metadata().unwrap()["evaluationError"], "第三方审核超时");
        }
        assert_eq!(calls.load(Ordering::Relaxed), 4);
        let (mut p, ctx) = make_policy(true, false, true, Off, Block, "normal");
        Arc::get_mut(&mut p)
            .unwrap()
            .config
            .third_party_moderation
            .max_input_chars = 2;
        let error = p.gate(PoolSide::Local, Some(&ctx)).await.unwrap_err();
        assert_eq!(error.public_status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.to, None);
        assert_eq!(calls.load(Ordering::Relaxed), 4);
        let items = crate::storage::screening::list(store.pool(), 50, None)
            .await
            .unwrap();
        assert!(
            items
                .iter()
                .any(|item| item["source"] == "third_party_moderation")
        );
        assert!(items.iter().any(|item| item["source"] == "screening_error"));
        assert!(!json!(items).to_string().contains("test-key"));
        task.abort();
        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn monotone_single_side_handoff_and_frozen_gate() {
        for source in [PoolSide::Local, PoolSide::External] {
            let p = policy(
                source == PoolSide::Local,
                source == PoolSide::External,
                true,
                true,
                true,
            );
            p.gate(source.other(), None).await.unwrap();
            assert!(p.facts.get().is_none(), "uninspected side never evaluates");
            let control = p.gate(source, None).await.unwrap_err();
            assert_eq!(control.to, Some(source.other()));
            let receipt = control.receipt_id.clone();
            assert!(p.facts.get().is_some());
            p.mark_handoff_handled();
            assert!(p.pending().is_none());
            for _ in 0..3 {
                p.gate(source.other(), None).await.unwrap();
                assert!(!p.permits(source));
                assert_eq!(p.gate(source, None).await.unwrap_err().receipt_id, receipt);
            }
            assert_eq!(p.target(), Some(source.other()));
        }
    }
    #[tokio::test]
    async fn observe_and_off_never_become_reject_actions() {
        for action in [ScreeningAction::Off, ScreeningAction::Observe] {
            let mut p = policy(true, true, false, true, true);
            Arc::get_mut(&mut p).unwrap().config.rules[0].action = action;
            p.gate(PoolSide::Local, None).await.unwrap();
            p.gate(PoolSide::External, None).await.unwrap();
            assert!(p.pending().is_none());
            assert!(p.target().is_none());
        }
        let mut p = policy(true, true, false, true, true);
        Arc::get_mut(&mut p)
            .unwrap()
            .config
            .global_policy
            .as_mut()
            .unwrap()
            .enabled = false;
        p.gate(PoolSide::Local, None).await.unwrap();
        assert!(p.facts.get().is_none());
    }
    #[tokio::test]
    async fn hard_permissions_public_commit_and_side_effects_deny_replay() {
        for boundary in ["route", "both", "disabled", "committed", "side_effect"] {
            let mut p = policy(
                true,
                boundary == "both",
                boundary != "both" && boundary != "disabled",
                true,
                boundary != "route",
            );
            if boundary == "committed" {
                p.public_committed.store(true, Ordering::Release);
            }
            if boundary == "side_effect" {
                p.mark_replay_unsafe();
            }
            let control = p.gate(PoolSide::Local, None).await.unwrap_err();
            assert_eq!(control.to, None, "{boundary}");
            assert!(p.target().is_none(), "{boundary}");
            let public = control.public_risk().public_error().to_string();
            assert!(!public.contains("private-rule") && !public.contains("private-name"));
            assert!(public.contains("risk protection"));
            let _ = &mut p;
        }
    }
    #[tokio::test]
    async fn global_pool_screening_handoff_keeps_original_budget_and_deadlines() {
        use crate::anthropic::inference_attempt_budget::{
            InferenceAttemptBudget, InferenceAttemptKind, InferenceAttemptRejection,
        };
        for source in [PoolSide::Local, PoolSide::External] {
            let p = policy(
                source == PoolSide::Local,
                source == PoolSide::External,
                true,
                true,
                true,
            );
            let budget = InferenceAttemptBudget::new(1);
            budget.set_pool_screening(p.clone());
            budget.set_dispatch_deadline_after(std::time::Duration::from_secs(1));
            budget.set_first_output_deadline_after(1);
            let start = budget.started_at();
            let dispatch = budget.dispatch_deadline();
            let first = budget.first_output_deadline();
            let kind = if source == PoolSide::Local {
                InferenceAttemptKind::LocalCredential
            } else {
                InferenceAttemptKind::ExternalPool
            };
            assert_eq!(budget.reserve(kind, 0), Ok(1));
            assert_eq!(
                p.gate(source, None).await.unwrap_err().to,
                Some(source.other())
            );
            p.mark_handoff_handled();
            budget.begin_risk_handoff_usage();
            budget.set_dispatch_deadline_after(std::time::Duration::from_secs(30));
            budget.set_first_output_deadline_after(30);
            assert_eq!(budget.started_at(), start);
            assert_eq!(budget.dispatch_deadline(), dispatch);
            assert_eq!(budget.first_output_deadline(), first);
            let other = if source == PoolSide::Local {
                InferenceAttemptKind::ExternalPool
            } else {
                InferenceAttemptKind::LocalCredential
            };
            assert_eq!(
                budget.reserve(other, 0),
                Err(InferenceAttemptRejection::Exhausted)
            );
            assert_eq!(budget.snapshot().consumed, 1);
        }
    }

    #[test]
    fn authoritative_refusal_obeys_frozen_scope_actions_and_fee_is_independent() {
        use crate::anthropic::inference_attempt_budget::{
            InferenceAttemptBudget, InferenceAttemptKind, InferenceAttemptRejection,
        };
        use crate::kiro::model::events::MetadataEvent;
        use crate::model::request_screening::UpstreamHandlingFeeConfig;
        let metadata: MetadataEvent =
            serde_json::from_value(json!({"stopReason":"CONTENT_FILTERED"})).unwrap();
        for (enabled, action, expected) in [
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            let mut p = policy(true, false, true, true, true);
            let cfg = Arc::get_mut(&mut p).unwrap();
            cfg.config.global_policy.as_mut().unwrap().enabled = enabled;
            cfg.config.session_protection.enabled = action;
            cfg.config.session_protection.block_content_filtered_session = true;
            let budget = InferenceAttemptBudget::new(4);
            budget.set_pool_screening(p.clone());
            budget.set_handling_fee(Arc::new(super::super::handling_fee::HandlingFeeState::new(
                UpstreamHandlingFeeConfig::default(),
                vec![],
            )));
            assert!(!budget.observe_upstream_refusal(PoolSide::External, &metadata));
            assert_eq!(
                budget.observe_upstream_refusal(PoolSide::Local, &metadata),
                expected
            );
            assert!(
                !budget.policy_stopped(),
                "risk handoff keeps target attempt budget"
            );
            if expected {
                assert_eq!(budget.pool_control().unwrap().to, Some(PoolSide::External));
                assert_eq!(
                    budget.reserve(InferenceAttemptKind::LocalCredential, 0),
                    Err(InferenceAttemptRejection::PolicyBlocked)
                );
                p.mark_handoff_handled();
                assert_eq!(budget.reserve(InferenceAttemptKind::ExternalPool, 0), Ok(1));
                assert_eq!(
                    budget.reserve(InferenceAttemptKind::LocalCredential, 0),
                    Err(InferenceAttemptRejection::PolicyBlocked)
                );
            } else {
                assert!(budget.pool_control().is_none());
            }
        }
    }
}
