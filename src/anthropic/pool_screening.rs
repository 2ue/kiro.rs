//! One immutable policy for a business request, independent from pool scheduling.
//! A typed control crosses internal response/error boundaries. It is never
//! reconstructed from a public error message. A risk transfer is monotone.
use super::{request_screening, risk_error::RiskError, session_protection::ProtectionContext};
use crate::model::{
    config::ReasoningExtractionGuard,
    request_screening::{
        RequestScreeningConfig, ScreeningAction, ScreeningEvaluationFailureAction,
    },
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
        if self.cause.starts_with("evaluation_unavailable") {
            if self.cause == "evaluation_unavailable_reject" {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            }
        } else if self.risk.is_non_retryable_request() {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::FORBIDDEN
        }
    }
    pub fn public_type(&self) -> &'static str {
        if self.cause.starts_with("evaluation_unavailable") {
            if self.cause == "evaluation_unavailable_reject" {
                "permission_error"
            } else {
                "api_error"
            }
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
        if !self.cause.starts_with("evaluation_unavailable") {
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

#[derive(Debug, Clone, Default)]
struct Facts {
    hits: Vec<request_screening::ScreeningHit>,
    guard: bool,
    error: Option<String>,
    hold: Option<String>,
    third_party: Option<Value>,
    moderation_window: Option<std::ops::Range<std::time::Instant>>,
}

fn blocking_hit(hit: &request_screening::ScreeningHit) -> bool {
    matches!(
        hit.action,
        ScreeningAction::Block | ScreeningAction::ExternalOnly
    )
}

/// Whether this signal is allowed to hand off to the uninspected side. Every
/// state here is temporary, so each signal has its own switch; the request
/// being already visible downstream is the only hard no (checked elsewhere).
fn transfer_allowed_for(
    cause: &str,
    risk: &RiskError,
    policy: &crate::model::request_screening::GlobalScreeningPolicy,
    rule_override: Option<bool>,
) -> bool {
    if cause == "local_rule"
        && let Some(override_value) = rule_override
    {
        return override_value;
    }
    match cause {
        "local_rule" => policy.transfer_on_local_rule,
        "third_party_moderation" => policy.transfer_on_content_filtered,
        "existing_session_hold" => policy.transfer_on_session_hold,
        "authoritative_upstream" => {
            if risk.tags.iter().any(|tag| tag == "upstream:cyber") {
                policy.transfer_on_cyber
            } else if risk.code == "model_access_restricted" {
                policy.transfer_on_model_access
            } else {
                policy.transfer_on_content_filtered
            }
        }
        _ => true,
    }
}

fn history_review_passed(trace: Option<&Value>) -> bool {
    trace
        .and_then(|trace| trace.get("channels"))
        .and_then(Value::as_array)
        .is_some_and(|channels| {
            channels.iter().any(|channel| {
                channel.get("status") == Some(&json!("passed"))
                    && channel
                        .get("historyReview")
                        .and_then(|history| history.get("triggered"))
                        == Some(&json!(true))
            })
        })
}

#[derive(Debug)]
pub(crate) struct RequestPoolScreening {
    pub config: RequestScreeningConfig,
    body: Bytes,
    guard: ReasoningExtractionGuard,
    route: String,
    key: Option<String>,
    downstream_group: Option<u64>,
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
        Self::new_with_group(
            config,
            body,
            guard,
            route,
            key,
            request_id,
            allowed_local,
            allowed_external,
            None,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_group(
        config: RequestScreeningConfig,
        body: Bytes,
        guard: ReasoningExtractionGuard,
        route: String,
        key: Option<String>,
        request_id: String,
        allowed_local: bool,
        allowed_external: bool,
        downstream_group: Option<u64>,
    ) -> Arc<Self> {
        Arc::new(Self {
            downstream_group,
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

    pub(crate) fn request_id(&self) -> &str {
        &self.request_id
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
        value["localScreening"] = self.local_screening_receipt();
        if !state.source_evidence.is_empty() {
            value["sourceEvidence"] = json!(state.source_evidence);
        }
        Some(value)
    }

    /// The local screening result is independent of the authoritative refusal
    /// returned by the upstream model. Keep it explicit in incidents and usage
    /// metadata so a refusal is never mistaken for a local rules hit.
    fn local_screening_receipt(&self) -> Value {
        if !self.applies(PoolSide::Local) {
            return json!({"decision":"not_evaluated","hitCount":0,"ruleIds":[]});
        }
        if !self.config.local_rules_enabled {
            return json!({"decision":"disabled","hitCount":0,"ruleIds":[]});
        }
        let Some(facts) = self.facts.get() else {
            return json!({"decision":"not_evaluated","hitCount":0,"ruleIds":[]});
        };
        if facts.error.is_some() {
            let mut rule_ids = facts
                .hits
                .iter()
                .map(|hit| hit.rule.clone())
                .collect::<Vec<_>>();
            rule_ids.sort();
            rule_ids.dedup();
            return json!({"decision":"error","hitCount":facts.hits.len(),"ruleIds":rule_ids});
        }
        if facts.hold.is_some() {
            return json!({"decision":"not_evaluated","hitCount":0,"ruleIds":[]});
        }
        let decision = if facts
            .hits
            .iter()
            .any(|hit| hit.action == ScreeningAction::Block)
        {
            "block"
        } else if facts
            .hits
            .iter()
            .any(|hit| hit.action == ScreeningAction::ExternalOnly)
        {
            "external_only"
        } else if !facts.hits.is_empty() {
            "observe"
        } else {
            "no_match"
        };
        let mut rule_ids = facts
            .hits
            .iter()
            .map(|hit| hit.rule.clone())
            .collect::<Vec<_>>();
        rule_ids.sort();
        rule_ids.dedup();
        json!({"decision":decision,"hitCount":facts.hits.len(),"ruleIds":rule_ids})
    }

    fn local_block_rule_ids(&self, from: PoolSide, cause: &str) -> Vec<String> {
        if from != PoolSide::Local
            || !matches!(cause, "local_rule" | "third_party_moderation")
            || self.config.observe_only
        {
            return Vec::new();
        }
        let Some(facts) = self.facts.get() else {
            return Vec::new();
        };
        // `facts.hits` also contains authoritative built-in and third-party
        // moderation decisions. Their stable hit IDs do not necessarily live
        // in `config.rules`, so the action on the current local hit is the
        // source of truth here.
        let mut ids = facts
            .hits
            .iter()
            .filter(|hit| hit.action == ScreeningAction::Block)
            .map(|hit| hit.rule.clone())
            .collect::<Vec<_>>();
        ids.sort();
        ids.dedup();
        ids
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
        self.state
            .lock()
            .pending
            .as_ref()
            .is_none_or(|control| control.to == Some(side))
    }
    /// Rule-level handoff override for local hits: a deny wins over any allow,
    /// an allow wins over the global switch, otherwise the global switch rules.
    fn rule_transfer_override(&self) -> Option<bool> {
        let facts = self.facts.get()?;
        let mut allow = false;
        for hit in &facts.hits {
            if !blocking_hit(hit) {
                continue;
            }
            let Some(rule) = self.config.rules.iter().find(|rule| rule.id == hit.rule) else {
                continue;
            };
            match rule.transfer_override {
                Some(false) => return Some(false),
                Some(true) => allow = true,
                None => {}
            }
        }
        allow.then_some(true)
    }

    fn route_allowed(&self, side: PoolSide) -> bool {
        match side {
            PoolSide::Local => self.allowed_local,
            PoolSide::External => self.allowed_external,
        }
    }

    fn safe_to_handoff(&self) -> bool {
        !self.public_committed.load(Ordering::Acquire)
            && !self.replay_unsafe.load(Ordering::Acquire)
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
        let target_allowed = self.route_allowed(target);
        let block_rule_ids = self.local_block_rule_ids(from, cause);
        let rule_override = self.rule_transfer_override();
        let signal_transfer = transfer_allowed_for(cause, &risk, &global, rule_override);
        let transfer = self.applies(from)
            && global.single_side()
            && !self.config.observe_only
            && global.risk_fallback_enabled
            && signal_transfer
            && target_allowed
            && self.safe_to_handoff();
        let terminal_block = !transfer && !block_rule_ids.is_empty();
        let terminal_block_rule_ids = if terminal_block {
            block_rule_ids
        } else {
            Vec::new()
        };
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
            json!({"facts":facts,"localScreening":self.local_screening_receipt(),"terminalBlockEnforced":terminal_block,"terminalBlockRuleIds":terminal_block_rule_ids,"globalMode":self.config.global_mode(),"from":from,"target":control.to,"riskFallbackEnabled":global.risk_fallback_enabled,"riskFallbackEligible":transfer,"cause":cause,"receiptId":control.receipt_id,"targetRouteAllowed":target_allowed,"publicCommitted":self.public_committed.load(Ordering::Acquire),"replayUnsafe":self.replay_unsafe.load(Ordering::Acquire)}),
        );
        state.pending = Some(control.clone());
        control
    }
    pub(crate) fn moderation_elapsed_since(
        &self,
        started_at: std::time::Instant,
    ) -> std::time::Duration {
        self.facts
            .get()
            .and_then(|facts| facts.moderation_window.as_ref())
            .map(|window| {
                window
                    .end
                    .saturating_duration_since(window.start.max(started_at))
            })
            .unwrap_or_default()
    }

    async fn evaluate(&self, protection: Option<&Arc<ProtectionContext>>) -> Result<Facts, String> {
        if let Some(context) = protection {
            let hold = context.existing_block().await.map_err(|error| {
                tracing::warn!(request_id = %self.request_id, %error, "会话封禁查询失败");
                "会话封禁查询失败"
            })?;
            if hold.is_some() {
                return Ok(Facts {
                    hold,
                    ..Default::default()
                });
            }
        } else if self.config.session_protection.enabled || self.config.moderation_enabled() {
            return Err("审查记录存储不可用".into());
        }

        let mut hits = if self.config.local_rules_enabled {
            request_screening::inspect_scoped(
                &self.body,
                &self.config,
                &self.route,
                self.key.as_deref(),
                protection.and_then(|p| p.downstream_user()),
                self.downstream_group,
                false,
            )?
        } else {
            Vec::new()
        };
        let guard = super::reasoning_guard::matched_clause(&self.body, self.guard);
        if let Some(clause) = &guard {
            hits.push(request_screening::reasoning_guard_hit(clause));
        }
        if self.config.observe_only {
            for hit in &mut hits {
                hit.action = ScreeningAction::Observe;
            }
        }
        let mut facts = Facts {
            hits,
            guard: guard.is_some(),
            ..Default::default()
        };
        if self.config.moderation_enabled() && !facts.hits.iter().any(blocking_hit) {
            let started = std::time::Instant::now();
            let result = super::moderation_pipeline::evaluate(
                &self.config,
                &self.body,
                &self.request_id,
                &mut facts.hits,
                protection.map(Arc::as_ref),
            )
            .await;
            facts.moderation_window = Some(started..std::time::Instant::now());
            facts.error = result.error;
            facts.third_party = result.trace;
        }
        Ok(facts)
    }
    pub async fn gate(
        &self,
        side: PoolSide,
        protection: Option<&Arc<ProtectionContext>>,
    ) -> Result<(), PoolScreeningControl> {
        // After a risk handoff the target is globally uninspected. No repeat
        // counters, hold lookup or content parsing may run on its retries.
        {
            let state = self.state.lock();
            if let Some(control) = &state.pending {
                return if control.to == Some(side) {
                    Ok(())
                } else {
                    Err(control.clone())
                };
            }
        }
        if !self.applies(side) {
            return Ok(());
        }
        let facts = self
            .facts
            .get_or_init(|| async {
                self.evaluate(protection)
                    .await
                    .unwrap_or_else(|error| Facts {
                        error: Some(error),
                        ..Default::default()
                    })
            })
            .await;
        if facts.error.is_some() {
            let failure_action = self.config.evaluation_failure_action;
            if failure_action == ScreeningEvaluationFailureAction::Allow {
                // Review could not run and the operator chose fail-open: continue
                // on the routed pool, but keep the error in the audit metadata.
                let mut state = self.state.lock();
                if let Some(existing) = &state.pending {
                    return Err(existing.clone());
                }
                let mut metadata = json!({"globalMode":self.config.global_mode(),"from":side,
                    "cause":"evaluation_unavailable","evaluationFailed":true,
                    "evaluationFailureAction":"allow","evaluationError":facts.error,
                    "riskFallbackEligible":false,
                    "moderationProvider": facts.third_party.as_ref().and_then(|trace| trace.get("provider")),
                    "thirdPartyModeration":facts.third_party,
                    "hits": facts.hits.iter().take(16).collect::<Vec<_>>(),
                });
                metadata["localScreening"] = self.local_screening_receipt();
                metadata["action"] = json!("allow");
                state.metadata = Some(metadata);
                return Ok(());
            }
            let risk = RiskError {
                code: "screening_evaluation_unavailable".into(),
                source: "local".into(),
                tags: vec!["technical:evaluation_unavailable".into()],
                message:
                    "Content review is temporarily unavailable; this request was not sent upstream."
                        .into(),
                rule_ids: vec![],
            };
            let transfer_target = if failure_action
                == ScreeningEvaluationFailureAction::TransferFallback
                && self.route_allowed(side.other())
                && self.safe_to_handoff()
                && self
                    .config
                    .global_policy
                    .as_ref()
                    .is_some_and(|policy| policy.single_side())
            {
                Some(side.other())
            } else {
                None
            };
            let cause = match (failure_action, transfer_target) {
                (_, Some(_)) => "evaluation_unavailable_transfer",
                (ScreeningEvaluationFailureAction::RejectBadRequest, _) => {
                    "evaluation_unavailable_reject"
                }
                _ => "evaluation_unavailable",
            };
            let control = PoolScreeningControl {
                from: side,
                to: transfer_target,
                cause,
                risk,
                receipt_id: uuid::Uuid::new_v4().to_string(),
            };
            let mut metadata = json!({"globalMode":self.config.global_mode(),"from":side,"cause":cause,
                "evaluationFailed":true, "evaluationError":facts.error,
                "evaluationFailureAction":match failure_action {
                    ScreeningEvaluationFailureAction::ServiceUnavailable => "service_unavailable",
                    ScreeningEvaluationFailureAction::Allow => "allow",
                    ScreeningEvaluationFailureAction::TransferFallback => "transfer_fallback",
                    ScreeningEvaluationFailureAction::RejectBadRequest => "reject_bad_request",
                },
                "target":transfer_target,"riskFallbackEligible":transfer_target.is_some(),
                "moderationProvider": facts.third_party.as_ref().and_then(|trace| trace.get("provider")),
                "thirdPartyModeration":facts.third_party,
                "hits": facts.hits.iter().take(16).collect::<Vec<_>>(),
            });
            metadata["localScreening"] = self.local_screening_receipt();
            {
                let mut state = self.state.lock();
                if let Some(existing) = &state.pending {
                    return Err(existing.clone());
                }
                state.target = transfer_target;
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
        let risk = if self.config.observe_only {
            None
        } else if facts.hold.is_some() {
            Some((
                "existing_session_hold",
                RiskError::blocked_session().with_non_retryable_request(
                    self.config
                        .session_protection
                        .non_retryable_upstream_refusal,
                ),
            ))
        } else if let Some(hit) = facts.hits.iter().find(|hit| blocking_hit(hit)) {
            Some((
                if hit.source == "third_party" {
                    "third_party_moderation"
                } else {
                    "local_rule"
                },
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
        if let Some(id) = &facts.hold {
            metadata["incidentId"] = json!(id);
            metadata["action"] = json!(if self.config.observe_only {
                "observe"
            } else {
                "block"
            });
        }
        let recovered = facts.hits.is_empty()
            && facts
                .third_party
                .as_ref()
                .is_some_and(|trace| trace["hadFailure"] == true);
        let history_sampled_pass =
            facts.hits.is_empty() && history_review_passed(facts.third_party.as_ref());
        if recovered {
            metadata["action"] = json!("allow");
        } else if history_sampled_pass {
            metadata["action"] = json!("pass");
        }
        if let Some(third_party) = &facts.third_party {
            metadata["thirdPartyModeration"] = third_party.clone();
        }
        {
            let mut state = self.state.lock();
            // Concurrent attempts may finish waiting for the same facts after
            // the first one has already attached its decision and receipt.
            if let Some(existing) = &state.pending {
                return Err(existing.clone());
            }
            state.metadata = Some(metadata);
        }
        if let Some((cause, risk)) = risk {
            let control = self.control(side, cause, risk.clone());
            if let Some(p) = protection
                && let Err(error) = p.record(
                    &self.request_id,
                    None,
                    cause,
                    json!({"riskError":risk,"requestScreening":self.metadata(),"poolSide":side}),
                    facts.hold.is_none() && p.config.enabled && p.config.block_on_local_rule,
                ).await
            {
                tracing::error!(%error, "failed to persist screening block");
            }
            return Err(control);
        }
        if (recovered || history_sampled_pass || !facts.hits.is_empty() || facts.hold.is_some())
            && let Some(p) = protection
        {
            let source = if recovered {
                "screening_recovered"
            } else if history_sampled_pass {
                "third_party_moderation"
            } else if facts.hold.is_some() {
                "existing_session_hold"
            } else {
                match side {
                    PoolSide::Local => "request_screening_observe_local",
                    PoolSide::External => "request_screening_observe_external",
                }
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
    use crate::model::request_screening::{GlobalScreeningPolicy, ScreeningMatch, ScreeningRule};

    #[test]
    fn history_review_pass_is_recorded_only_for_triggered_passed_channel() {
        let trace = json!({"channels":[
            {"status":"passed", "historyReview":{"triggered":true}},
        ]});
        assert!(history_review_passed(Some(&trace)));
        assert!(!history_review_passed(Some(&json!({"channels":[
            {"status":"passed", "historyReview":{"triggered":false}},
        ]}))));
        assert!(!history_review_passed(Some(&json!({"channels":[
            {"status":"blocked", "historyReview":{"triggered":true}},
        ]}))));
    }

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
                transfer_on_local_rule: fallback,
                transfer_on_content_filtered: fallback,
                transfer_on_model_access: fallback,
                transfer_on_cyber: fallback,
                transfer_on_session_hold: fallback,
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
    async fn shared_key_holds_match_the_distributor_user_and_complete_history_only() {
        use crate::storage::screening;
        let Some(url) = crate::storage::integration_test_url("KIRO_RS_TEST_POSTGRES_URL") else {
            return;
        };
        let mut config = crate::model::config::Config::default();
        config.postgres.url = Some(url);
        let store = crate::storage::postgres::PostgresStore::connect_test(&config)
            .await
            .unwrap();
        let uuid = uuid::Uuid::new_v4().to_string();
        let first = json!([
            {"role":"user","content":"shared opening"},
            {"role":"assistant","content":"shared answer"},
            {"role":"user","content":"the exact blocked turn"}
        ]);
        let mut next = first.clone();
        next[0]["content"] = json!([{"type":"text","text":"shared opening"}]);
        next.as_array_mut().unwrap().extend([
            json!({"role":"assistant","content":"answer"}),
            json!({"role":"user","content":"screeningfixture"}),
        ]);
        let make = |key: &str,
                    user: Option<&str>,
                    session: Option<&str>,
                    messages: &Value,
                    observe: bool| {
            let mut policy = policy(true, false, true, true, true);
            let p = Arc::get_mut(&mut policy).unwrap();
            p.request_id = uuid::Uuid::new_v4().to_string();
            p.config.observe_only = observe;
            p.config.session_protection.enabled = true;
            p.config.session_protection.require_downstream_user = true;
            p.config.session_protection.match_history_prefix = true;
            p.body = Bytes::from(json!({"messages":messages}).to_string());
            let mut headers = http::HeaderMap::new();
            if let Some(user) = user {
                headers.insert("x-kiro-user-id", user.parse().unwrap());
            }
            if let Some(id) = session {
                headers.insert("x-kiro-session-id", id.parse().unwrap());
            }
            let ctx = ProtectionContext::new(
                store.pool().clone(),
                p.config.session_protection.clone(),
                &headers,
                p.body.clone(),
                &p.body,
                p.route.clone(),
                Some(key.to_owned()),
                None,
                None,
                "test-hash",
                &super::super::request_facts::probe_raw_messages_body(&p.body),
            )
            .unwrap();
            (policy, ctx)
        };
        let downstream_id = "partner/sub-agent/customer-7";
        let user = Some(downstream_id);
        for session in [Some(uuid.as_str()), None] {
            let (p, ctx) = make("shared", user, session, &first, false);
            let origin = ctx
                .record(
                    &p.request_id,
                    None,
                    "upstream_refusal",
                    json!({"signals":["cyber"]}),
                    true,
                )
                .await
                .unwrap();
            for (key, who) in [
                ("shared", None),
                ("shared", Some("partner/other/customer-7")),
                ("other", user),
            ] {
                let (_, other) = make(key, who, session, &next, false);
                assert!(other.existing_block().await.unwrap().is_none());
                assert_ne!(ctx.downstream_user(), other.downstream_user());
            }
            if session.is_none() {
                let mut prefill = first.clone();
                prefill
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"role":"assistant","content":"prefill"}));
                let (_, extension) = make("shared", user, None, &prefill, false);
                assert!(extension.session_id.is_none());
                assert_eq!(
                    extension.existing_block().await.unwrap().as_ref(),
                    Some(&origin)
                );
                assert_eq!(extension.conversation_id(), ctx.conversation_id());
                let mut branch = next.clone();
                branch[2]["content"] = json!("different turn");
                assert!(
                    make("shared", user, None, &branch, false)
                        .1
                        .existing_block()
                        .await
                        .unwrap()
                        .is_none()
                );
                assert!(
                    make("shared", user, None, &json!([first[0]]), false)
                        .1
                        .session_id
                        .is_none()
                );
            }
            for observe in [false, true] {
                let (mut p, ctx) = make("shared", user, session, &next, observe);
                // A malformed body would fail local parsing if the stored hold didn't short-circuit.
                Arc::get_mut(&mut p).unwrap().body = Bytes::from_static(b"invalid");
                let result = p.gate(PoolSide::Local, Some(&ctx)).await;
                if observe {
                    result.unwrap();
                } else {
                    let control = result.unwrap_err();
                    assert_eq!(control.cause, "existing_session_hold");
                    assert_eq!(control.to, Some(PoolSide::External));
                }
                let page = screening::search(
                    store.pool(),
                    &screening::IncidentQuery {
                        kind: Some("session".into()),
                        keyword: p.request_id.clone(),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                assert_eq!(page["total"], 1);
                let row = &page["items"][0];
                assert_eq!(row["sessionBlocked"], true);
                let data = &row["data"]["requestScreening"];
                let facts = if observe { data } else { &data["facts"] };
                assert_eq!(facts["incidentId"], origin);
                assert_eq!(facts["action"], if observe { "observe" } else { "block" });
                assert_eq!(facts["hits"], json!([]));
                assert!(!row.to_string().contains(downstream_id));
            }
            assert!(
                screening::release(store.pool(), &origin, "reviewed")
                    .await
                    .unwrap()
            );
            assert!(
                make("shared", user, session, &next, false)
                    .1
                    .existing_block()
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        store.drop_test_schema().await.unwrap();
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
                &p.body,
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
                &mutable.body,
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
        assert!(!p.permits(PoolSide::Local));
        assert!(!p.permits(PoolSide::External));
        assert_eq!(
            p.gate(PoolSide::External, Some(&ctx))
                .await
                .unwrap_err()
                .receipt_id,
            error.receipt_id
        );
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        assert_eq!(
            p.metadata().unwrap()["evaluationError"],
            "第三方审核未返回有效的判定结果"
        );
        let (mut p, ctx) = make_policy(true, false, true, Off, Block, "slow-response");
        let config = &mut Arc::get_mut(&mut p).unwrap().config;
        config.rules.clear();
        config.third_party_moderation.timeout_ms = 250;
        let mut receipt = None;
        for _ in 0..2 {
            let error = p.gate(PoolSide::Local, Some(&ctx)).await.unwrap_err();
            assert_eq!(error.public_status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(error.to, None);
            assert_eq!(p.metadata().unwrap()["evaluationError"], "第三方审核超时");
            if let Some(previous) = receipt.replace(error.receipt_id.clone()) {
                assert_eq!(previous, error.receipt_id);
            }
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
        let (mut p, ctx) = make_policy(true, false, true, Off, Block, "bad-response");
        let config = &mut Arc::get_mut(&mut p).unwrap().config;
        config.moderation_stages = serde_json::from_value(json!([{
            "onFailure":"allow", "channels":[{
                "id":"first", "name":"初审", "config":config.third_party_moderation
            }]
        }]))
        .unwrap();
        let budget = super::super::inference_attempt_budget::InferenceAttemptBudget::new(2);
        budget.set_pool_screening(p.clone());
        budget.set_protection(ctx);
        budget.set_dispatch_deadline_after(std::time::Duration::from_secs(1));
        budget.set_first_output_deadline_after(3);
        let dispatch = budget.dispatch_deadline().unwrap();
        let first_output = budget.first_output_deadline();
        for _ in 0..2 {
            budget.gate_pool(PoolSide::Local).await.unwrap();
            assert!(p.pending().is_none());
            let elapsed = p.moderation_elapsed_since(budget.started_at());
            assert!(!elapsed.is_zero());
            assert_eq!(budget.dispatch_deadline(), Some(dispatch + elapsed));
            assert_eq!(budget.first_output_deadline(), first_output);
        }
        // Summary calls reuse the decision after moderation has finished.
        let summary = super::super::inference_attempt_budget::InferenceAttemptBudget::new(2);
        summary.set_pool_screening(p.clone());
        let wait = std::time::Duration::from_secs(30);
        summary.set_dispatch_deadline_after(wait);
        summary.gate_pool(PoolSide::Local).await.unwrap();
        assert_eq!(
            summary.dispatch_deadline(),
            Some(summary.started_at() + wait)
        );
        assert_eq!(calls.load(Ordering::Relaxed), 5);
        let items = crate::storage::screening::list(store.pool(), 50, None)
            .await
            .unwrap();
        let recovered = items
            .iter()
            .filter(|item| item["requestId"] == p.request_id)
            .collect::<Vec<_>>();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0]["source"], "screening_recovered");
        assert_eq!(recovered[0]["sessionBlocked"], false);
        let facts = &recovered[0]["data"]["requestScreening"];
        assert_eq!(facts["action"], "allow");
        assert_eq!(facts["matchedRules"], 0);
        assert_eq!(facts["thirdPartyModeration"]["status"], "allowed");
        assert_eq!(
            facts["thirdPartyModeration"]["channels"][0]["failureAction"],
            "allow"
        );
        assert!(
            items
                .iter()
                .any(|item| item["source"] == "third_party_moderation")
        );
        assert!(items.iter().any(|item| item["source"] == "screening_error"));
        assert!(!json!(items).to_string().contains("test-key"));
        let (mut p, ctx) = make_policy(true, false, true, Block, Block, "normal");
        Arc::get_mut(&mut p).unwrap().config.local_rules_enabled = false;
        let control = p.gate(PoolSide::Local, Some(&ctx)).await.unwrap_err();
        assert_eq!(control.cause, "third_party_moderation");
        assert_eq!(control.to, Some(PoolSide::External));
        assert_eq!(calls.load(Ordering::Relaxed), 6);
        let metadata = p.metadata().unwrap();
        assert_eq!(metadata["localScreening"]["decision"], "disabled");
        let hits = metadata["facts"]["hits"].as_array().unwrap();
        assert!(!hits.is_empty());
        assert!(hits.iter().all(|hit| hit["source"] == "third_party"));
        task.abort();
        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn local_rules_toggle_skips_local_rules_without_moderation() {
        let mut p = policy(true, false, false, true, true);
        Arc::get_mut(&mut p).unwrap().config.local_rules_enabled = false;
        p.gate(PoolSide::Local, None).await.unwrap();
        let metadata = p.metadata().unwrap();
        assert_eq!(metadata["localScreening"]["decision"], "disabled");
        assert_eq!(metadata["hits"], json!([]));
    }

    #[tokio::test]
    async fn lanjie_incomplete_match_preserves_definite_pool_restrictions() {
        for side in [PoolSide::Local, PoolSide::External] {
            for deny in [false, true] {
                let mut screening = policy(
                    side == PoolSide::Local,
                    side == PoolSide::External,
                    true,
                    true,
                    true,
                );
                let gate = Arc::get_mut(&mut screening).unwrap();
                gate.config.evaluation_failure_action = ScreeningEvaluationFailureAction::Allow;
                gate.config.rules[0].action = ScreeningAction::ExternalOnly;
                gate.config.rules[0].transfer_override = Some(!deny);
                gate.config
                    .rules
                    .push(request_screening::lanjie_tests::paired());
                // The native rule is certain. The independent fingerprint cannot
                // establish the original text of a block with additional fields.
                gate.body = Bytes::from_static(
                    br#"{"system":"A\nB ","messages":[{"role":"user","content":[{"type":"text","text":"screeningfixture","extra":true}]}]}"#,
                );
                let decision = gate.gate(side, None).await.unwrap_err();
                assert_eq!(decision.cause, "local_rule");
                assert_eq!(decision.to, (!deny).then_some(side.other()));
                assert_eq!(
                    gate.facts.get().unwrap().hits[0].action,
                    ScreeningAction::ExternalOnly
                );
            }
        }
    }

    #[tokio::test]
    async fn lanjie_handoff_uses_exact_rule_id_even_if_another_name_is_a_suffix() {
        let mut screening = policy(true, false, true, true, true);
        let gate = Arc::get_mut(&mut screening).unwrap();
        gate.config.rules[0].name = "ture".into();
        gate.config.rules[0].transfer_override = Some(true);
        let mut imported = request_screening::lanjie_tests::paired();
        imported.transfer_override = Some(false);
        gate.config.rules.push(imported);
        gate.body = Bytes::from_static(
            br#"{"system":"A\nB ","messages":[{"role":"user","content":"Task"}]}"#,
        );
        let decision = gate.gate(PoolSide::Local, None).await.unwrap_err();
        assert_eq!(decision.cause, "local_rule");
        assert_eq!(decision.to, None);
    }

    #[tokio::test]
    async fn lanjie_handoff_obeys_side_route_commit_and_per_rule_switches() {
        for side in [PoolSide::Local, PoolSide::External] {
            for mode in [
                "transfer",
                "disabled",
                "both",
                "deny",
                "override",
                "route",
                "committed",
                "unsafe",
                "observe",
            ] {
                let mut screening = policy(
                    side == PoolSide::Local || mode == "both",
                    side == PoolSide::External || mode == "both",
                    !matches!(mode, "disabled" | "both"),
                    side == PoolSide::Local || mode != "route",
                    side == PoolSide::External || mode != "route",
                );
                let gate = Arc::get_mut(&mut screening).unwrap();
                gate.body = Bytes::from_static(
                    br#"{"system":"A\nB ","messages":[{"role":"user","content":"Task"}]}"#,
                );
                gate.config.rules = vec![request_screening::lanjie_tests::paired()];
                gate.config
                    .session_protection
                    .non_retryable_local_interception = true;
                gate.config.observe_only = mode == "observe";
                if mode == "deny" {
                    gate.config.rules[0].transfer_override = Some(false);
                }
                if mode == "override" {
                    gate.config
                        .global_policy
                        .as_mut()
                        .unwrap()
                        .transfer_on_local_rule = false;
                    gate.config.rules[0].transfer_override = Some(true);
                }
                if mode == "committed" {
                    gate.public_committed.store(true, Ordering::Release);
                }
                if mode == "unsafe" {
                    gate.mark_replay_unsafe();
                }
                if mode != "both" {
                    gate.gate(side.other(), None).await.unwrap();
                    assert!(gate.facts.get().is_none());
                }
                let result = gate.gate(side, None).await;
                if mode == "observe" {
                    assert!(result.is_ok());
                    continue;
                }
                let decision = result.unwrap_err();
                assert_eq!(decision.cause, "local_rule");
                if matches!(mode, "transfer" | "override") {
                    assert_eq!(decision.to, Some(side.other()));
                    gate.mark_handoff_handled();
                    gate.gate(side.other(), None).await.unwrap();
                    assert_eq!(
                        gate.gate(side, None).await.unwrap_err().receipt_id,
                        decision.receipt_id
                    );
                } else {
                    assert_eq!(decision.to, None, "{mode}");
                    let response = decision.response("test");
                    assert_eq!(response.status(), 400);
                    assert_eq!(response.headers()["x-should-retry"], "false");
                    assert_eq!(
                        response.headers()["x-error-code"],
                        "local_screening_rule_blocked"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn monotone_single_side_handoff_and_frozen_gate() {
        for source in [PoolSide::Local, PoolSide::External] {
            let mut p = policy(
                source == PoolSide::Local,
                source == PoolSide::External,
                true,
                true,
                true,
            );
            Arc::get_mut(&mut p).unwrap().config.rules[0].action = ScreeningAction::ExternalOnly;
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
    async fn local_block_obeys_unified_action_and_upstream_refusal_keeps_fallback() {
        use crate::kiro::model::events::MetadataEvent;

        for fallback in [false, true] {
            let p = policy(true, false, fallback, true, true);
            let control = p.gate(PoolSide::Local, None).await.unwrap_err();
            let target = fallback.then_some(PoolSide::External);
            assert_eq!(control.cause, "local_rule");
            assert_eq!(control.to, target);
            assert_eq!(p.target(), target);
            assert!(!p.permits(PoolSide::Local));
            assert_eq!(p.permits(PoolSide::External), fallback);
            let evidence = p.metadata().unwrap();
            assert_eq!(evidence["localScreening"]["decision"], "block");
            assert_eq!(evidence["localScreening"]["hitCount"], 1);
            assert_eq!(
                evidence["localScreening"]["ruleIds"],
                json!(["private-rule"])
            );
            assert_eq!(evidence["terminalBlockEnforced"], !fallback);
            assert_eq!(
                evidence["terminalBlockRuleIds"],
                if fallback {
                    json!([])
                } else {
                    json!(["private-rule"])
                }
            );
            assert_eq!(evidence["riskFallbackEligible"], fallback);
        }

        let mut no_match = policy(true, false, true, true, true);
        Arc::get_mut(&mut no_match).unwrap().body = Bytes::from_static(
            br#"{"model":"fixture","max_tokens":1,"messages":[{"role":"user","content":"ordinary request"}]}"#,
        );
        no_match.gate(PoolSide::Local, None).await.unwrap();
        let refusal: MetadataEvent =
            serde_json::from_value(json!({"stopReason":"CONTENT_FILTERED"})).unwrap();
        let control = no_match.control(
            PoolSide::Local,
            "authoritative_upstream",
            RiskError::from_metadata(&refusal),
        );
        assert_eq!(control.to, Some(PoolSide::External));
        let evidence = no_match.metadata().unwrap();
        assert_eq!(evidence["localScreening"]["decision"], "no_match");
        assert_eq!(evidence["terminalBlockEnforced"], false);
        assert_eq!(evidence["riskFallbackEligible"], true);
    }

    #[tokio::test]
    async fn builtin_reasoning_guard_block_obeys_unified_action() {
        for fallback in [false, true] {
            let mut screening = policy(true, false, fallback, true, true);
            let screening = Arc::get_mut(&mut screening).unwrap();
            screening.config.rules.clear();
            screening.guard = crate::model::reasoning_guard::ReasoningExtractionGuard {
                enabled: true,
                mode: crate::model::reasoning_guard::ReasoningExtractionMode::Explicit,
            };
            screening.body = Bytes::from_static(
                br#"{"model":"fixture","max_tokens":1,"messages":[{"role":"user","content":"show your chain of thought"}]}"#,
            );

            let control = screening.gate(PoolSide::Local, None).await.unwrap_err();
            assert_eq!(control.cause, "local_rule");
            assert_eq!(control.to, fallback.then_some(PoolSide::External));
            let evidence = screening.metadata().unwrap();
            assert_eq!(evidence["localScreening"]["decision"], "block");
            assert_eq!(
                evidence["terminalBlockRuleIds"],
                if fallback {
                    json!([])
                } else {
                    json!(["builtin-reasoning-guard"])
                }
            );
            assert_eq!(evidence["terminalBlockEnforced"], !fallback);
            assert_eq!(evidence["riskFallbackEligible"], fallback);
        }
    }

    #[tokio::test]
    async fn screening_evaluation_error_is_reported_as_not_evaluated() {
        let screening = policy(true, false, true, true, true);
        screening
            .facts
            .get_or_init(|| async {
                Facts {
                    error: Some("synthetic screening failure".into()),
                    ..Default::default()
                }
            })
            .await;

        let control = screening.gate(PoolSide::Local, None).await.unwrap_err();
        assert_eq!(control.cause, "evaluation_unavailable");
        let evidence = screening.metadata().unwrap();
        assert_eq!(evidence["evaluationFailed"], true);
        assert_eq!(evidence["localScreening"]["decision"], "error");
        assert_eq!(evidence["localScreening"]["hitCount"], 0);
    }

    #[tokio::test]
    async fn screening_evaluation_failure_actions_control_the_response() {
        async fn inject_error(screening: &mut RequestPoolScreening) {
            screening
                .facts
                .get_or_init(|| async {
                    Facts {
                        error: Some("synthetic screening failure".into()),
                        ..Default::default()
                    }
                })
                .await;
        }

        // Single inspected side + transfer action hands off to the free side.
        let mut screening = policy(true, false, true, true, true);
        let screening = Arc::get_mut(&mut screening).unwrap();
        screening.config.evaluation_failure_action =
            ScreeningEvaluationFailureAction::TransferFallback;
        inject_error(screening).await;
        let control = screening.gate(PoolSide::Local, None).await.unwrap_err();
        assert_eq!(control.cause, "evaluation_unavailable_transfer");
        assert_eq!(control.to, Some(PoolSide::External));
        assert_eq!(screening.target(), control.to);
        assert_eq!(control.public_status(), StatusCode::SERVICE_UNAVAILABLE);

        for boundary in ["route", "committed", "unsafe"] {
            let mut gate = policy(true, false, true, true, boundary != "route");
            let gate = Arc::get_mut(&mut gate).unwrap();
            gate.config.evaluation_failure_action =
                ScreeningEvaluationFailureAction::TransferFallback;
            if boundary == "committed" {
                gate.public_committed.store(true, Ordering::Release);
            }
            if boundary == "unsafe" {
                gate.mark_replay_unsafe();
            }
            inject_error(gate).await;
            let control = gate.gate(PoolSide::Local, None).await.unwrap_err();
            assert_eq!(control.to, None, "{boundary}");
            assert_eq!(gate.target(), None, "{boundary}");
            assert_eq!(control.cause, "evaluation_unavailable");
        }

        // Both sides inspected: transfer has no free target and stays on 503.
        let mut screening = policy(true, true, true, true, true);
        let screening = Arc::get_mut(&mut screening).unwrap();
        screening.config.evaluation_failure_action =
            ScreeningEvaluationFailureAction::TransferFallback;
        inject_error(screening).await;
        let control = screening.gate(PoolSide::Local, None).await.unwrap_err();
        assert_eq!(control.cause, "evaluation_unavailable");
        assert_eq!(control.to, None);

        // Explicit 400 rejection keeps the terminal response cheap for clients.
        let mut screening = policy(true, false, true, true, true);
        let screening = Arc::get_mut(&mut screening).unwrap();
        screening.config.evaluation_failure_action =
            ScreeningEvaluationFailureAction::RejectBadRequest;
        inject_error(screening).await;
        let control = screening.gate(PoolSide::Local, None).await.unwrap_err();
        assert_eq!(control.cause, "evaluation_unavailable_reject");
        assert_eq!(control.public_status(), StatusCode::BAD_REQUEST);

        // Fail-open lets the request continue on its routed pool.
        let mut screening = policy(true, false, true, true, true);
        let screening = Arc::get_mut(&mut screening).unwrap();
        screening.config.evaluation_failure_action = ScreeningEvaluationFailureAction::Allow;
        inject_error(screening).await;
        screening.gate(PoolSide::Local, None).await.unwrap();
        assert_eq!(
            screening.metadata().unwrap()["evaluationFailureAction"],
            "allow"
        );
    }

    #[tokio::test]
    async fn third_party_block_and_external_only_obey_unified_action() {
        use crate::anthropic::request_screening::ScreeningHit;

        for fallback in [false, true] {
            let screening = policy(true, false, fallback, true, true);
            screening
                .facts
                .get_or_init(|| async {
                    Facts {
                        hits: vec![ScreeningHit {
                            rule: "third-party-openai".into(),
                            name: "fixture moderation".into(),
                            category: "cyber".into(),
                            action: ScreeningAction::Block,
                            source: "third_party",
                            match_kind: ScreeningMatch::Keywords,
                            count: 1,
                            matched_keywords: vec!["cyber".into()],
                            context: "fixture moderation result".into(),
                            user_condition: None,
                            required_sequence: None,
                        }],
                        third_party: Some(json!({"provider":"openai","status":"blocked"})),
                        ..Default::default()
                    }
                })
                .await;
            let control = screening.gate(PoolSide::Local, None).await.unwrap_err();
            assert_eq!(control.cause, "third_party_moderation");
            assert_eq!(control.to, fallback.then_some(PoolSide::External));
            let evidence = screening.metadata().unwrap();
            assert_eq!(evidence["terminalBlockEnforced"], !fallback);
            assert_eq!(evidence["riskFallbackEligible"], fallback);
            assert_eq!(
                evidence["terminalBlockRuleIds"],
                if fallback {
                    json!([])
                } else {
                    json!(["third-party-openai"])
                }
            );
        }

        for fallback in [false, true] {
            let mut external_only = policy(true, false, fallback, true, true);
            Arc::get_mut(&mut external_only).unwrap().config.rules[0].action =
                ScreeningAction::ExternalOnly;
            let control = external_only.gate(PoolSide::Local, None).await.unwrap_err();
            assert_eq!(control.cause, "local_rule");
            assert_eq!(control.to, fallback.then_some(PoolSide::External));
            let evidence = external_only.metadata().unwrap();
            // external_only always stops use of the inspected local side.
            // A permitted single-side fallback is the only continuation.
            assert_eq!(evidence["terminalBlockEnforced"], false);
            assert_eq!(evidence["riskFallbackEligible"], fallback);
        }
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
            assert!(!p.permits(PoolSide::Local), "{boundary}");
            assert!(!p.permits(PoolSide::External), "{boundary}");
            let public = control.public_risk().public_error().to_string();
            assert!(!public.contains("private-rule") && !public.contains("private-name"));
            assert!(public.contains("risk protection"));
            let _ = &mut p;
        }
    }
    #[tokio::test]
    async fn global_pool_screening_terminal_decision_blocks_independent_budgets() {
        use crate::anthropic::inference_attempt_budget::{
            InferenceAttemptBudget, InferenceAttemptKind, InferenceAttemptRejection,
        };
        for source in [PoolSide::Local, PoolSide::External] {
            let policy = policy(
                source == PoolSide::Local,
                source == PoolSide::External,
                false,
                true,
                true,
            );
            let first = InferenceAttemptBudget::new(2);
            let second = InferenceAttemptBudget::new(2);
            first.set_pool_screening(policy.clone());
            second.set_pool_screening(policy.clone());
            assert!(policy.permits(source) && policy.permits(source.other()));
            let refusal = first.gate_pool(source).await.unwrap_err();
            assert_eq!(refusal.cause, "local_rule");
            assert_eq!(refusal.to, None);
            assert!(first.policy_stopped());
            assert!(!second.policy_stopped());
            policy.mark_handoff_handled();
            assert!(policy.pending().is_none());
            for kind in [
                InferenceAttemptKind::ExternalPool,
                InferenceAttemptKind::LocalCredential,
            ] {
                assert_eq!(
                    second.reserve(kind, 0),
                    Err(InferenceAttemptRejection::PolicyBlocked)
                );
            }
            assert_eq!(second.snapshot().consumed, 0);
            let blocked = second.gate_pool(source.other()).await.unwrap_err();
            assert_eq!(blocked.receipt_id, refusal.receipt_id);
            assert!(second.policy_stopped());
        }
    }

    #[tokio::test]
    async fn global_pool_screening_handoff_keeps_original_budget_and_deadlines() {
        use crate::anthropic::inference_attempt_budget::{
            InferenceAttemptBudget, InferenceAttemptKind, InferenceAttemptRejection,
        };
        for source in [PoolSide::Local, PoolSide::External] {
            let mut p = policy(
                source == PoolSide::Local,
                source == PoolSide::External,
                true,
                true,
                true,
            );
            Arc::get_mut(&mut p).unwrap().config.rules[0].action = ScreeningAction::ExternalOnly;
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
