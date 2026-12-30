//! Optional, capped risk refusal charge expressed as additional billable output tokens.
//! Charge eligibility is an explicit content-reason allowlist, separate from session risk
//! markers; only the final attempt can produce the immutable request decision.
use super::{envelope, middleware::AppState, pricing::PricingCatalog};
use crate::{
    common::auth::RequestApiKeyIdentity,
    kiro::model::events::{
        CONTENT_FILTERED_STOP_REASON, MetadataEvent, MetadataRefusal, MetadataStopDetails,
        MetadataUpstreamError,
    },
    model::request_screening::{
        MAX_HANDLING_FEE_ADDED_OUTPUT_TOKENS, UpstreamHandlingFeeConfig, UpstreamHandlingFeeMode,
        UpstreamHandlingFeeReason,
    },
};
use axum::{
    Extension, Json,
    extract::{Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HandlingFeeError {
    pub code: &'static str,
    pub message: &'static str,
}
impl std::fmt::Display for HandlingFeeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for HandlingFeeError {}
fn invalid(code: &'static str, message: &'static str) -> HandlingFeeError {
    HandlingFeeError { code, message }
}

pub(crate) fn chargeable_http_status(status: Option<u16>) -> bool {
    match status {
        // An unknown status does not prove that the final outcome is billable.
        None => false,
        // Successful responses need their own terminal refusal contract; a
        // pre-commit HTTP refusal is chargeable only for the explicit 403 path.
        Some(200 | 403) => true,
        _ => false,
    }
}

/// Technical/account failures take precedence over overlapping content codes.
/// Check structured type and code independently; marker text never overrides it.
pub(crate) fn non_chargeable_error_kind(kind: &str) -> bool {
    matches!(
        kind.trim().to_ascii_lowercase().as_str(),
        "authentication_error"
            | "auth_error"
            | "unauthorized"
            | "permission_error"
            | "invalid_request_error"
            | "model_access_restricted"
            | "rate_limit_error"
            | "rate_limit"
            | "overloaded_error"
            | "timeout"
            | "timeout_error"
            | "network_error"
            | "api_error"
            | "internal_error"
            | "server_error"
            | "invalidstate"
            | "invalid_state"
    ) || kind.trim().to_ascii_lowercase().ends_with("exception")
}

fn merge_positive_usage(
    mut current: super::cache::CacheUsage,
    incoming: super::cache::CacheUsage,
) -> super::cache::CacheUsage {
    if incoming.input_tokens > 0 {
        current.input_tokens = incoming.input_tokens;
    }
    if incoming.output_tokens > 0 {
        current.output_tokens = incoming.output_tokens;
    }
    if incoming.cache_read_input_tokens > 0 {
        current.cache_read_input_tokens = incoming.cache_read_input_tokens;
    }
    if incoming.cache_creation_input_tokens > 0 {
        current.cache_creation_input_tokens = incoming.cache_creation_input_tokens;
        current.cache_creation_5m_input_tokens = incoming.cache_creation_5m_input_tokens;
        current.cache_creation_1h_input_tokens = incoming.cache_creation_1h_input_tokens;
    }
    current.total_input_tokens = current
        .input_tokens
        .saturating_add(current.cache_read_input_tokens)
        .saturating_add(current.cache_creation_input_tokens);
    current
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HandlingFeeCharge {
    pub raw_output_tokens: i32,
    pub requested_added_output_tokens: u64,
    pub max_added_output_tokens: u64,
    pub added_output_tokens: i32,
    pub billable_output_tokens: i32,
    pub pricing_model: String,
    pub output_cost_per_token: Option<f64>,
    pub matched_markers: Vec<String>,
    pub reason_code: String,
    pub configured_amount_units: u64,
    pub mode: UpstreamHandlingFeeMode,
    pub chargeable_reason: UpstreamHandlingFeeReason,
}
impl HandlingFeeCharge {
    pub(crate) fn is_screening(&self) -> bool {
        matches!(
            self.chargeable_reason,
            UpstreamHandlingFeeReason::LocalRule
                | UpstreamHandlingFeeReason::ThirdPartyModeration
                | UpstreamHandlingFeeReason::ExistingSessionHold
        )
    }

    /// Internal diagnostics only; the normal usage contains just billable tokens.
    pub(crate) fn audit_json(&self) -> Value {
        json!({"version":3,"settlement":"billable_output_tokens","mode":self.mode,
            "configuredAmountUnits":self.configured_amount_units,"currency":"USD","scale":8,
            "pricingModel":self.pricing_model,"outputCostPerToken":self.output_cost_per_token,
            "matchedMarkers":self.matched_markers,"reasonCode":self.reason_code,
            "chargeableReason":self.chargeable_reason,
            "rawOutputTokens":self.raw_output_tokens,
            "requestedAddedOutputTokens":self.requested_added_output_tokens,
            "requestedAddedOutputTokensSaturated":self.requested_added_output_tokens == u64::MAX,
            "maxAddedOutputTokens":self.max_added_output_tokens,
            "addedOutputTokens":self.added_output_tokens,
            "appliedAddedOutputTokens":self.added_output_tokens,
            "billableOutputTokens":self.billable_output_tokens,"rawTokenUsageUnchanged":true,
            "oncePerRequest":true,"applied":true})
    }
}

#[derive(Debug, Default)]
struct FeeObservation {
    /// Current-attempt evidence. Historical markers are retained separately for
    /// audit and never authorize a later physical attempt.
    matched_markers: BTreeSet<String>,
    historical_markers: BTreeSet<String>,
    reason_code: Option<String>,
    chargeable_reason: Option<UpstreamHandlingFeeReason>,
    observed_upstream_refusal: bool,
    upstream_usage: Option<super::cache::CacheUsage>,
    public_refusal: Option<super::risk_error::RiskError>,
    terminal_public_refusal: Option<super::risk_error::RiskError>,
    charge: Option<HandlingFeeCharge>,
    /// An explicit final non-chargeable outcome cannot be reopened by an
    /// adapter parsing this same attempt's public error projection.
    finalized_no_charge: Option<&'static str>,
    error: Option<HandlingFeeError>,
}

/// One instance belongs to the shared inference budget, not to a credential attempt.
#[derive(Debug)]
pub(crate) struct HandlingFeeState {
    config: UpstreamHandlingFeeConfig,
    markers: Vec<String>,
    trusted_internal_probe: bool,
    inner: Mutex<FeeObservation>,
}
impl HandlingFeeState {
    pub(crate) fn new(config: UpstreamHandlingFeeConfig, markers: Vec<String>) -> Self {
        Self {
            config,
            markers,
            trusted_internal_probe: false,
            inner: Mutex::new(FeeObservation::default()),
        }
    }
    pub(crate) fn set_trusted_internal_probe(&mut self, trusted: bool) {
        self.trusted_internal_probe = trusted;
    }
    /// Call only for a parsed authoritative upstream error/metadata event. Neither
    /// prompt text nor locally generated session/rule refusals enter this API.
    pub(crate) fn observe_trusted(&self, metadata: &MetadataEvent) -> bool {
        self.observe_trusted_with_public_refusal(metadata, None)
    }

    fn observe_trusted_with_public_refusal(
        &self,
        metadata: &MetadataEvent,
        public_refusal: Option<super::risk_error::RiskError>,
    ) -> bool {
        if !self.config.configured_positive() {
            return false;
        }
        let matched = metadata.matching_error_markers(&self.markers);
        let fee_reason = (!self.trusted_internal_probe)
            .then(|| chargeable_reason(metadata))
            .flatten();
        if matched.is_empty() && fee_reason.is_none() {
            if metadata.upstream_error.is_some()
                || metadata.model_access_restricted()
                || metadata.selected_model_cannot_continue()
            {
                // A later authoritative failure supersedes a content candidate
                // even when the operator's independent risk markers omit it.
                self.clear_current_charge_eligibility();
            }
            return false;
        }
        let mut effective = metadata.clone();
        effective.matched_error_markers = matched.clone();
        let mut state = self.inner.lock();
        state.historical_markers.extend(matched.iter().cloned());
        state.matched_markers.extend(matched);
        // A new trusted observation supersedes any result finalized against an
        // earlier event in the same attempt. The response adapter can then
        // freeze a decision only after the attempt's terminal result is known.
        state.charge = None;
        state.error = None;
        state.observed_upstream_refusal = true;
        // The latest trusted refusal in this physical attempt owns fee eligibility.
        // A later permission/technical refusal clears an earlier content candidate.
        state.chargeable_reason = fee_reason;
        if let Some(token_usage) = metadata
            .token_usage
            .as_ref()
            .filter(|usage| super::cache::metadata_usage_has_signal(usage))
        {
            let incoming = super::cache::usage_from_metadata_or_estimate(Some(token_usage), 0, 0);
            state.upstream_usage = Some(match state.upstream_usage {
                Some(previous) => merge_positive_usage(previous, incoming),
                None => incoming,
            });
        }
        let risk = public_refusal
            .unwrap_or_else(|| super::risk_error::RiskError::from_metadata(&effective));
        state.reason_code.get_or_insert_with(|| risk.code.clone());
        let risk = risk.with_policy_stop(true);
        // Keep the public policy decision first-observation stable, but bind
        // billing to the latest trusted terminal refusal in this attempt.
        state.terminal_public_refusal = Some(risk.clone());
        state.public_refusal.get_or_insert(risk);
        true
    }
    #[cfg(test)]
    pub(crate) fn public_refusal(&self) -> Option<super::risk_error::RiskError> {
        self.inner.lock().public_refusal.clone()
    }
    /// A source attempt's marker remains in audit history but cannot charge a
    /// replacement attempt. The target must produce its own allowlisted refusal.
    /// The source's risk evidence can still add the configured fee, but never
    /// replaces the target channel's independent result.
    #[allow(dead_code)]
    pub(crate) fn begin_risk_handoff(&self) {
        let mut state = self.inner.lock();
        state.matched_markers.clear();
        state.reason_code = None;
        state.chargeable_reason = None;
        state.observed_upstream_refusal = false;
        state.terminal_public_refusal = None;
        state.public_refusal = None;
        state.upstream_usage = None;
        state.charge = None;
        state.finalized_no_charge = None;
        state.error = None;
    }
    /// A replacement attempt is an explicit final-owner handoff. Intermediate
    /// usage may have provisionally selected raw=0; the eventual target owns its
    /// raw usage and price. Historical markers remain and the fee is still one
    /// additive amount, never accumulated across attempts.
    pub(crate) fn begin_new_attempt(&self) {
        let mut state = self.inner.lock();
        state.matched_markers.clear();
        state.reason_code = None;
        state.chargeable_reason = None;
        state.observed_upstream_refusal = false;
        state.terminal_public_refusal = None;
        state.public_refusal = None;
        state.upstream_usage = None;
        state.charge = None;
        state.finalized_no_charge = None;
        state.error = None;
    }
    pub(crate) fn terminal_public_refusal(&self) -> Option<super::risk_error::RiskError> {
        self.inner.lock().terminal_public_refusal.clone()
    }
    pub(crate) fn set_observed_upstream_usage(&self, usage: super::cache::CacheUsage) {
        self.inner.lock().upstream_usage = Some(usage);
    }
    /// Token usage from the matched authoritative upstream event. A risk fee is
    /// additive: refusal adapters use this snapshot to retain input and cache
    /// usage instead of publishing only the extra output-token charge.
    pub(crate) fn observed_upstream_usage(&self) -> Option<super::cache::CacheUsage> {
        self.inner.lock().upstream_usage
    }
    /// Inspect only an actual upstream HTTP-error body or SSE `error` frame.
    /// The caller establishes transport provenance; this parser never visits
    /// content, choices, output, tool payloads or arbitrary nested JSON strings.
    pub(crate) fn observe_upstream_error_json(&self, value: &Value) -> bool {
        let Some(object) = value.as_object() else {
            return false;
        };
        if [
            "content",
            "choices",
            "output",
            "messages",
            "role",
            "completion",
        ]
        .iter()
        .any(|key| object.contains_key(*key))
        {
            return false;
        }
        let top_error = object.get("type").and_then(Value::as_str) == Some("error");
        let Some(error) = object
            .get("error")
            .filter(|error| error.is_object() || error.is_string())
            .or_else(|| top_error.then_some(value))
        else {
            return false;
        };
        if object
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind != "error")
        {
            return false;
        }
        if [error.get("source"), object.get("source")]
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|source| source.eq_ignore_ascii_case("local"))
        {
            return false;
        }
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .or_else(|| error.get("type").and_then(Value::as_str))
            .unwrap_or_default();
        let error_type = error
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if matches!(error_type, "permission_error" | "invalid_request_error")
            || error.get("status").and_then(Value::as_u64).is_some()
        {
            // Refusal objects produced by this service or a gateway are a
            // projection of earlier evidence, not a second upstream decision.
            return false;
        }
        if non_chargeable_error_kind(error_type)
            || (non_chargeable_error_kind(code)
                && !code.eq_ignore_ascii_case("model_access_restricted"))
        {
            self.clear_current_charge_eligibility();
            return false;
        }
        if code.to_ascii_lowercase().starts_with("local_") {
            return false;
        }
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| error.as_str())
            .unwrap_or_default();
        let string = |camel: &str, snake: &str| {
            error
                .get(camel)
                .or_else(|| error.get(snake))
                .or_else(|| object.get(camel))
                .or_else(|| object.get(snake))
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        let details = error
            .get("stopDetails")
            .or_else(|| error.get("stop_details"))
            .or_else(|| object.get("stopDetails"))
            .or_else(|| object.get("stop_details"));
        let refusal = details.and_then(|details| details.get("refusal"));
        let stop_details = refusal
            .and_then(Value::as_object)
            .map(|refusal| MetadataStopDetails {
                refusal: Some(MetadataRefusal {
                    category: refusal
                        .get("category")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    explanation: refusal
                        .get("explanation")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                }),
            });
        // Keep the original marker matching and first-observation semantics.
        // Only this exact raw error pair supplies a more specific public reason;
        // a projected public frame has a different type and cannot enter here.
        let public_refusal = (error.get("type").and_then(Value::as_str)
            == Some("content_filtered")
            && code == "session_cannot_continue")
            .then(|| super::risk_error::RiskError {
                code: "session_cannot_continue".into(),
                source: "upstream".into(),
                tags: vec!["upstream_error".into(), "upstream:content_filtered".into(), "upstream:session_cannot_continue".into()],
                message: "The upstream rejected this conversation due to content filtering. The conversation cannot continue (session_cannot_continue).".into(),
                rule_ids: vec![],
            });
        let content_filtered_stop = public_refusal.is_some();
        self.observe_trusted_with_public_refusal(
            &MetadataEvent {
                stop_reason: string("stopReason", "stop_reason").or_else(|| {
                    content_filtered_stop.then(|| CONTENT_FILTERED_STOP_REASON.to_string())
                }),
                stop_details,
                upstream_error: Some(MetadataUpstreamError {
                    event_type: "error".into(),
                    code: code.into(),
                    message: message.into(),
                }),
                ..Default::default()
            },
            public_refusal,
        )
    }
    pub(crate) fn matched(&self) -> bool {
        self.config.configured_positive() && self.inner.lock().observed_upstream_refusal
    }
    pub(crate) fn chargeable(&self) -> bool {
        let state = self.inner.lock();
        self.config.configured_positive()
            && state.finalized_no_charge.is_none()
            && state.observed_upstream_refusal
            && state.terminal_public_refusal.is_some()
            && state
                .chargeable_reason
                .is_some_and(|reason| self.config.chargeable_reasons.contains(&reason))
    }
    pub(crate) fn clear_current_charge_eligibility(&self) {
        let mut state = self.inner.lock();
        state.chargeable_reason = None;
        state.observed_upstream_refusal = false;
        state.terminal_public_refusal = None;
        state.charge = None;
        state.error = None;
    }
    /// The immutable decision selected by the response finalizer, if one exists.
    /// Usage recorders consume this value; they never run a second calculation.
    pub(crate) fn finalized_charge(&self) -> Option<HandlingFeeCharge> {
        self.inner.lock().charge.clone()
    }
    /// Only a final usage owner may seal this outcome. New physical attempts
    /// and risk handoffs reset it; ordinary evidence updates do not.
    pub(crate) fn finalize_without_charge(&self, reason: &'static str) {
        if !self.config.configured_positive() {
            return;
        }
        let mut state = self.inner.lock();
        if state.charge.is_none() {
            state.finalized_no_charge.get_or_insert(reason);
        }
    }
    pub(crate) fn assessment(&self) -> Option<Value> {
        let state = self.inner.lock();
        if state.historical_markers.is_empty()
            && !state.observed_upstream_refusal
            && state.chargeable_reason.is_none()
            && state.finalized_no_charge.is_none()
        {
            return None;
        }
        Some(
            json!({"version":3,"settlement":"billable_output_tokens","mode":self.config.mode,
            "configuredAmountUnits":self.config.amount_units().unwrap_or(0),"scale":8,"currency":"USD",
            "configuredOutputTokens":self.config.output_tokens,
            "maxAddedOutputTokens":self.config.max_added_output_tokens.min(MAX_HANDLING_FEE_ADDED_OUTPUT_TOKENS),
            "chargeableReasons":self.config.chargeable_reasons,
            "chargeableReason":state.chargeable_reason,
            "observedUpstreamRefusal":state.observed_upstream_refusal,
            "chargeEligible":state.finalized_no_charge.is_none() && state.terminal_public_refusal.is_some() && state.chargeable_reason.is_some_and(|reason| self.config.chargeable_reasons.contains(&reason)),
            "finalDecision":if state.charge.is_some(){"charge"}else if state.finalized_no_charge.is_some(){"no_charge"}else{"pending"},
            "noChargeReason":state.finalized_no_charge,
            "matchedMarkers":state.historical_markers,
            "currentAttemptMatchedMarkers":state.matched_markers,
            "reasonCode":state.reason_code,"rawTokenUsageUnchanged":true,"oncePerRequest":true,
            "applied":state.charge.is_some(),"calculationError":state.error.as_ref().map(|e|e.code)}),
        )
    }

    /// Only the server's terminal gate decision may authorize a local fee.
    /// Never derive these reasons from request text or a public error body.
    pub(crate) fn charge_screening(
        &self,
        cause: &str,
        risk: &super::risk_error::RiskError,
        pricing: &PricingCatalog,
        model: &str,
        raw_output_tokens: i32,
    ) {
        let reason = match cause {
            "local_rule" => UpstreamHandlingFeeReason::LocalRule,
            "third_party_moderation" => UpstreamHandlingFeeReason::ThirdPartyModeration,
            "existing_session_hold" => UpstreamHandlingFeeReason::ExistingSessionHold,
            _ => return,
        };
        if self.trusted_internal_probe
            || !self.config.configured_positive()
            || !self.config.chargeable_reasons.contains(&reason)
        {
            return;
        }
        let mut state = self.inner.lock();
        if state.finalized_no_charge.is_some() || state.charge.is_some() {
            return;
        }
        state.observed_upstream_refusal = false;
        state.matched_markers.clear();
        state.chargeable_reason = Some(reason);
        state.reason_code = Some(risk.code.clone());
        state.terminal_public_refusal = Some(risk.clone());
        if self
            .calculate_charge(&mut state, pricing, model, raw_output_tokens)
            .is_err()
        {
            state.finalized_no_charge = Some("screening_calculation_failed");
        }
    }

    pub(crate) fn apply_screening_charge(&self, record: &mut super::usage::UsageRecord) {
        let Some(charge) = self
            .finalized_charge()
            .filter(HandlingFeeCharge::is_screening)
        else {
            return;
        };
        let metadata = record.error_metadata.get_or_insert_with(|| json!({}));
        if metadata.get("upstreamTokenSurcharge").is_some() {
            return;
        }
        metadata["upstreamTokenSurcharge"] = charge.audit_json();
        metadata["handlingFeeAssessment"] = json!(self.assessment());
        metadata["screeningRejectionStatus"] =
            json!(record.public_error_status_code.or(record.error_status_code));
        if metadata.get("sampled").is_some() {
            metadata["sampled"] = json!(false);
            metadata["observedCountIsExact"] = json!(true);
        }
        record.output_tokens = charge.billable_output_tokens;
        if let Some(price) = charge.output_cost_per_token {
            record.estimated_cost_usd += f64::from(charge.added_output_tokens) * price;
            record.pricing_available = true;
            record.pricing_model = Some(charge.pricing_model);
        }
        record.public_error_status_code = None;
        record.public_error_type = None;
        record.public_error_message = None;
    }

    /// Select the additive amount once at the final public model's output price.
    /// The first terminal caller supplies canonical unadjusted raw tokens. That
    /// finalization is immutable: all later protocol/record projections receive
    /// the identical charge even if they pass a different or already-billable
    /// value. Original upstream raw-usage details remain on the usage record.
    pub(crate) fn charge(
        &self,
        pricing: &PricingCatalog,
        model: &str,
        raw_output_tokens: i32,
    ) -> Result<Option<HandlingFeeCharge>, HandlingFeeError> {
        if !self.config.configured_positive() {
            return Ok(None);
        }
        let mut state = self.inner.lock();
        if state.finalized_no_charge.is_some()
            || !state.observed_upstream_refusal
            || state.terminal_public_refusal.is_none()
            || !state
                .chargeable_reason
                .is_some_and(|reason| self.config.chargeable_reasons.contains(&reason))
        {
            return Ok(None);
        }
        if let Some(previous) = state.charge.as_ref() {
            return Ok(Some(previous.clone()));
        }
        self.calculate_charge(&mut state, pricing, model, raw_output_tokens)
            .map(Some)
    }

    fn calculate_charge(
        &self,
        state: &mut FeeObservation,
        pricing: &PricingCatalog,
        model: &str,
        raw_output_tokens: i32,
    ) -> Result<HandlingFeeCharge, HandlingFeeError> {
        if raw_output_tokens < 0 {
            let error = invalid(
                "handling_fee_invalid_raw_output",
                "Raw output tokens must be nonnegative.",
            );
            state.error = Some(error.clone());
            return Err(error);
        }
        let amount = match self.config.amount_units() {
            Ok(amount) => amount,
            Err(_) => {
                let error = invalid(
                    "handling_fee_invalid_amount",
                    "Configured handling amount is invalid.",
                );
                state.error = Some(error.clone());
                return Err(error);
            }
        };
        let price = pricing
            .model_pricing(model)
            .map(|p| p.output_cost_per_token);
        let requested_added = match self.config.mode {
            UpstreamHandlingFeeMode::OutputTokens => self.config.output_tokens,
            UpstreamHandlingFeeMode::Usd => match price {
                Some(price) => match usd_units_to_output_tokens_capped(
                    amount,
                    price,
                    self.config
                        .max_added_output_tokens
                        .min(MAX_HANDLING_FEE_ADDED_OUTPUT_TOKENS),
                ) {
                    Ok(value) => value,
                    Err(error) => {
                        state.error = Some(error.clone());
                        return Err(error);
                    }
                },
                None => {
                    let error = invalid(
                        "handling_fee_output_price_unavailable",
                        "No output-token price is available for the final response model.",
                    );
                    state.error = Some(error.clone());
                    return Err(error);
                }
            },
        };
        let max_added = self
            .config
            .max_added_output_tokens
            .min(MAX_HANDLING_FEE_ADDED_OUTPUT_TOKENS);
        let added = requested_added.min(max_added);
        let added = match i32::try_from(added) {
            Ok(tokens) => tokens,
            Err(_) => {
                let error = invalid(
                    "handling_fee_output_overflow",
                    "Configured handling output tokens exceed the supported signed 32-bit range.",
                );
                state.error = Some(error.clone());
                return Err(error);
            }
        };
        let billable = match raw_output_tokens.checked_add(added) {
            Some(tokens) => tokens,
            None => {
                let error = invalid(
                    "handling_fee_output_overflow",
                    "Billable output tokens exceed the supported signed 32-bit range.",
                );
                state.error = Some(error.clone());
                return Err(error);
            }
        };
        let charge = HandlingFeeCharge {
            raw_output_tokens,
            requested_added_output_tokens: requested_added,
            max_added_output_tokens: max_added,
            added_output_tokens: added,
            billable_output_tokens: billable,
            pricing_model: model.to_string(),
            output_cost_per_token: price.filter(|p| p.is_finite() && *p > 0.0),
            matched_markers: state.matched_markers.iter().cloned().collect(),
            reason_code: state
                .terminal_public_refusal
                .as_ref()
                .map(|risk| risk.code.clone())
                .or_else(|| state.reason_code.clone())
                .unwrap_or_default(),
            configured_amount_units: amount,
            mode: self.config.mode,
            chargeable_reason: state.chargeable_reason.expect("charge reason was checked"),
        };
        state.error = None;
        state.charge = Some(charge.clone());
        Ok(charge)
    }
    #[cfg(test)]
    pub(crate) fn audit(&self) -> Option<Value> {
        let state = self.inner.lock();
        if let Some(charge) = &state.charge {
            return Some(charge.audit_json());
        }
        drop(state);
        self.assessment()
    }
}

fn chargeable_reason(metadata: &MetadataEvent) -> Option<UpstreamHandlingFeeReason> {
    // Model-access and selected-model continuation failures are account/session
    // state, not billable content risk. This exclusion wins even if another
    // marker or stop reason overlaps. A content_filtered envelope can still
    // qualify when its authoritative type is explicitly mapped to CONTENT_FILTERED.
    if metadata.model_access_restricted()
        || metadata.selected_model_cannot_continue()
        || metadata.upstream_error.as_ref().is_some_and(|error| {
            non_chargeable_error_kind(&error.event_type) || non_chargeable_error_kind(&error.code)
        })
    {
        return None;
    }
    if metadata.cyber_refusal() {
        return Some(UpstreamHandlingFeeReason::Cyber);
    }
    if metadata
        .stop_reason
        .as_deref()
        .is_some_and(|reason| reason.eq_ignore_ascii_case(CONTENT_FILTERED_STOP_REASON))
        || metadata.upstream_error.as_ref().is_some_and(|error| {
            error.code.eq_ignore_ascii_case("content_filtered")
                || error.code.eq_ignore_ascii_case("content_filter")
                || error
                    .message
                    .trim()
                    .eq_ignore_ascii_case(CONTENT_FILTERED_STOP_REASON)
        })
    {
        return Some(UpstreamHandlingFeeReason::ContentFiltered);
    }
    None
}

/// Ceiling of configured decimal USD / configured decimal output price. Parsing
/// the finite f64's canonical decimal avoids float rounding at exact boundaries.
fn usd_units_to_output_tokens(
    amount_units: u64,
    output_price: f64,
) -> Result<u64, HandlingFeeError> {
    if !output_price.is_finite() || output_price <= 0.0 {
        return Err(invalid(
            "handling_fee_output_price_unavailable",
            "The final model's output price must be finite and positive.",
        ));
    }
    let text = output_price.to_string();
    let (mantissa, exponent) = text
        .split_once(['e', 'E'])
        .map_or((text.as_str(), 0), |(m, e)| {
            (m, e.parse::<i32>().unwrap_or(i32::MIN))
        });
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    let numerator = digits.parse::<u128>().map_err(|_| {
        invalid(
            "handling_fee_price_precision",
            "Output price exceeds supported exact decimal precision.",
        )
    })?;
    let scale = (fraction.len() as i32)
        .checked_sub(exponent)
        .ok_or_else(|| {
            invalid(
                "handling_fee_price_precision",
                "Output price exponent is unsupported.",
            )
        })?;
    let (price_numerator, price_denominator) = if scale >= 0 {
        (numerator, 10u128.checked_pow(scale as u32))
    } else {
        (
            numerator
                .checked_mul(10u128.checked_pow(scale.unsigned_abs()).ok_or_else(|| {
                    invalid(
                        "handling_fee_price_precision",
                        "Output price exponent is unsupported.",
                    )
                })?)
                .ok_or_else(|| {
                    invalid(
                        "handling_fee_price_precision",
                        "Output price exponent is unsupported.",
                    )
                })?,
            Some(1),
        )
    };
    let price_denominator = price_denominator.ok_or_else(|| {
        invalid(
            "handling_fee_price_precision",
            "Output price exponent is unsupported.",
        )
    })?;
    let numerator = (amount_units as u128)
        .checked_mul(price_denominator)
        .ok_or_else(|| {
            invalid(
                "handling_fee_output_overflow",
                "Handling output token conversion overflowed.",
            )
        })?;
    let denominator = 100_000_000u128
        .checked_mul(price_numerator)
        .filter(|d| *d > 0)
        .ok_or_else(|| {
            invalid(
                "handling_fee_price_precision",
                "Output price exceeds supported exact decimal precision.",
            )
        })?;
    let value = numerator / denominator + u128::from(numerator % denominator != 0);
    u64::try_from(value).map_err(|_| {
        invalid(
            "handling_fee_output_overflow",
            "Handling output token conversion overflowed.",
        )
    })
}

/// Avoid converting an enormous USD/token ratio before applying the hard cap.
/// The guard is deliberately a little above the cap; values near the boundary
/// still use the exact decimal implementation so ceil behavior stays exact.
fn usd_units_to_output_tokens_capped(
    amount_units: u64,
    output_price: f64,
    cap: u64,
) -> Result<u64, HandlingFeeError> {
    if !output_price.is_finite() || output_price <= 0.0 {
        return usd_units_to_output_tokens(amount_units, output_price);
    }
    let approximate = (amount_units as f64 / 100_000_000.0) / output_price;
    if !approximate.is_finite() {
        return Ok(u64::MAX);
    }
    if approximate > cap as f64 + 1.0 {
        return Ok(if approximate >= u64::MAX as f64 {
            u64::MAX
        } else {
            approximate.ceil() as u64
        });
    }
    match usd_units_to_output_tokens(amount_units, output_price) {
        Ok(value) => Ok(value),
        Err(_error) if approximate > cap as f64 => Ok(cap.saturating_add(1)),
        Err(error) => Err(error),
    }
}

async fn receipt(
    pool: &sqlx::PgPool,
    request_id: &str,
    key_id: &str,
) -> Result<Option<serde_json::Value>, sqlx::Error> {
    Ok(sqlx::query_as::<_,(String,serde_json::Value)>("SELECT id,data->'handlingFee' FROM screening_incidents WHERE request_id=$1 AND request_key_id=$2 AND jsonb_typeof(data->'handlingFee')='object' ORDER BY created_at,id LIMIT 1")
        .bind(request_id).bind(key_id).fetch_optional(pool).await?
        .map(|(id,fee)|json!({"requestId":request_id,"receiptId":id,"fee":fee})))
}

pub(crate) async fn lookup_receipt(
    State(state): State<AppState>,
    identity: Option<Extension<RequestApiKeyIdentity>>,
    Path(request_id): Path<String>,
) -> Response {
    let Some(Extension(identity)) = identity else {
        return envelope::error_response(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "A request API key is required.",
        );
    };
    if request_id.len() > 128
        || !request_id.starts_with("req_")
        || !request_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return envelope::error_response(
            StatusCode::NOT_FOUND,
            "not_found_error",
            "No handling-fee receipt exists for this request.",
        );
    }
    let Some(pool) = state
        .kiro_provider
        .as_ref()
        .and_then(|provider| provider.screening_pool())
    else {
        return envelope::error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            "Fee receipt storage is unavailable.",
        );
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        receipt(&pool, &request_id, &identity.stable_id()),
    )
    .await;
    let mut response = match result {
        Ok(Ok(Some(receipt))) => (StatusCode::OK, Json(receipt)).into_response(),
        Ok(Ok(None)) => envelope::error_response(
            StatusCode::NOT_FOUND,
            "not_found_error",
            "No handling-fee receipt exists for this request.",
        ),
        _ => envelope::error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "api_error",
            "Fee receipt storage is unavailable.",
        ),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Legacy receipt hints are intentionally no longer emitted. Billing is carried
/// by the normal protocol usage emitted by the request finalizer.
pub(crate) async fn receipt_hint(
    State(_state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::super::pricing::ModelPricing;
    use super::*;
    use crate::kiro::model::events::{MetadataRefusal, MetadataStopDetails, MetadataTokenUsage};
    use std::sync::Arc;

    fn configuration(mode: UpstreamHandlingFeeMode) -> UpstreamHandlingFeeConfig {
        UpstreamHandlingFeeConfig {
            enabled: true,
            amount_usd: "0.05".into(),
            mode,
            output_tokens: 19,
            max_added_output_tokens: MAX_HANDLING_FEE_ADDED_OUTPUT_TOKENS,
            chargeable_reasons: vec![
                UpstreamHandlingFeeReason::ContentFiltered,
                UpstreamHandlingFeeReason::Cyber,
            ],
        }
    }
    fn metadata() -> MetadataEvent {
        MetadataEvent {
            stop_reason: Some("CONTENT_FILTERED".into()),
            stop_details: Some(MetadataStopDetails {
                refusal: Some(MetadataRefusal {
                    category: Some("CYBER".into()),
                    explanation: Some("The upstream refused a cyber-risk request.".into()),
                }),
            }),
            ..Default::default()
        }
    }
    fn state(config: UpstreamHandlingFeeConfig) -> HandlingFeeState {
        HandlingFeeState::new(config, vec!["CONTENT_FILTERED".into(), "CYBER".into()])
    }

    #[test]
    fn trusted_refusal_keeps_upstream_input_cache_and_output_as_fee_base() {
        let mut event = metadata();
        event.token_usage = Some(MetadataTokenUsage {
            uncached_input_tokens: 1_000,
            output_tokens: 900,
            cache_read_input_tokens: 250,
            cache_write_input_tokens: 500,
            ..Default::default()
        });
        let fee = state(configuration(UpstreamHandlingFeeMode::OutputTokens));
        assert!(fee.observe_trusted(&event));
        let upstream = fee.observed_upstream_usage().unwrap();
        assert_eq!(upstream.input_tokens, 1_000);
        assert_eq!(upstream.cache_read_input_tokens, 250);
        assert_eq!(upstream.cache_creation_input_tokens, 500);
        assert_eq!(upstream.output_tokens, 900);

        let charge = fee
            .charge(
                &PricingCatalog::default(),
                "claude-sonnet-5",
                upstream.output_tokens,
            )
            .unwrap()
            .unwrap();
        assert_eq!(charge.raw_output_tokens, 900);
        assert_eq!(charge.billable_output_tokens, 919);
    }

    #[test]
    fn risk_retry_clears_attempt_fee_candidate_and_does_not_charge_fallback_success() {
        for handoff in [false, true] {
            let fee = state(configuration(UpstreamHandlingFeeMode::OutputTokens));
            let mut event = metadata();
            event.token_usage = Some(MetadataTokenUsage {
                uncached_input_tokens: 1_000,
                output_tokens: 900,
                cache_read_input_tokens: 250,
                cache_write_input_tokens: 500,
                ..Default::default()
            });
            assert!(fee.observe_trusted(&event));
            assert!(fee.observed_upstream_usage().is_some());
            if handoff {
                fee.begin_risk_handoff();
            } else {
                fee.begin_new_attempt();
            }
            assert!(!fee.matched());
            assert!(fee.terminal_public_refusal().is_none());
            assert!(fee.observed_upstream_usage().is_none());
            assert!(!fee.chargeable());
            assert!(
                fee.charge(&PricingCatalog::default(), "claude-sonnet-5", 0)
                    .unwrap()
                    .is_none()
            );
            let assessment = fee.assessment().unwrap();
            assert_eq!(assessment["matchedMarkers"].as_array().unwrap().len(), 2);
            assert!(
                assessment["currentAttemptMatchedMarkers"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn handling_fee_default_serialization_keeps_existing_off_config_hash() {
        assert_eq!(
            serde_json::to_value(UpstreamHandlingFeeConfig::default()).unwrap(),
            json!({"enabled":false,"amountUsd":"0"})
        );
        let old: UpstreamHandlingFeeConfig =
            serde_json::from_value(json!({"enabled":true,"amountUsd":"0.05"})).unwrap();
        assert_eq!(old.mode, UpstreamHandlingFeeMode::Usd);
        assert_eq!(old.output_tokens, 0);
        assert_eq!(
            serde_json::to_value(old).unwrap(),
            json!({"enabled":true,"amountUsd":"0.05"})
        );
        assert!(
            serde_json::from_value::<UpstreamHandlingFeeConfig>(json!({"outputTokens":-1}))
                .is_err()
        );
        assert!(
            serde_json::from_value::<UpstreamHandlingFeeConfig>(json!({"mode":"unknown"})).is_err()
        );
        let bad = UpstreamHandlingFeeConfig {
            output_tokens: i32::MAX as u64 + 1,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn handling_fee_http_status_must_be_known_and_excludes_technical_failures() {
        for status in [
            None,
            Some(400),
            Some(401),
            Some(408),
            Some(404),
            Some(429),
            Some(500),
            Some(503),
        ] {
            assert!(!chargeable_http_status(status), "status={status:?}");
        }
        assert!(chargeable_http_status(Some(200)));
        assert!(chargeable_http_status(Some(403)));
    }

    #[test]
    fn handling_fee_amounts_use_fixed_precision_and_reject_invalid_values() {
        for (text, expected) in [
            ("0", 0),
            ("0.00000001", 1),
            ("0.05", 5_000_000),
            ("12.345", 1_234_500_000),
            ("1000", 100_000_000_000),
        ] {
            assert_eq!(
                UpstreamHandlingFeeConfig {
                    amount_usd: text.into(),
                    ..Default::default()
                }
                .amount_units()
                .unwrap(),
                expected
            );
        }
        for text in [
            "-1",
            "NaN",
            "1e3",
            "1000.00000001",
            "0.000000001",
            "1.2.3",
            "美元1",
        ] {
            assert!(
                UpstreamHandlingFeeConfig {
                    amount_usd: text.into(),
                    ..Default::default()
                }
                .amount_units()
                .is_err()
            );
        }
    }

    #[test]
    fn handling_fee_usd_conversion_is_exact_ceiling_at_model_price_boundaries() {
        for (units, price, expected) in [
            (5_000_000, 0.000025, 2000),
            (5_000_000, 0.000015, 3334),
            (1, 0.000015, 1),
            (3, 0.00000001, 3),
            (100_000_000, 0.5, 2),
            (100_000_001, 0.5, 3),
            (100_000_000, 10.0, 1),
        ] {
            assert_eq!(
                usd_units_to_output_tokens(units, price).unwrap(),
                expected,
                "{units}/{price}"
            );
        }
        for price in [0.0, -0.000015, f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            assert!(usd_units_to_output_tokens(5_000_000, price).is_err());
        }
        assert!(usd_units_to_output_tokens(u64::MAX, 1e-300).is_err());
    }

    #[test]
    fn handling_fee_off_zero_and_unmatched_metadata_leave_output_unchanged() {
        let pricing = PricingCatalog::new();
        for config in [
            UpstreamHandlingFeeConfig::default(),
            UpstreamHandlingFeeConfig {
                enabled: true,
                ..Default::default()
            },
            UpstreamHandlingFeeConfig {
                enabled: true,
                mode: UpstreamHandlingFeeMode::OutputTokens,
                ..Default::default()
            },
        ] {
            let state = state(config);
            assert!(!state.observe_trusted(&metadata()));
            assert!(!state.matched());
            assert!(
                state
                    .charge(&pricing, "claude-sonnet-5", 27)
                    .unwrap()
                    .is_none()
            );
            assert!(state.audit().is_none());
        }
        let state = state(configuration(UpstreamHandlingFeeMode::OutputTokens));
        // A prepopulated `matched_error_markers` vector is not authoritative input.
        let injected = MetadataEvent {
            matched_error_markers: vec!["CYBER".into()],
            ..Default::default()
        };
        assert!(!state.observe_trusted(&injected));
        assert!(!state.matched());
        assert!(state.charge(&pricing, "unknown", 10).unwrap().is_none());
    }

    #[test]
    fn handling_fee_final_model_price_controls_conversion_and_audit_separates_raw() {
        let pricing = PricingCatalog::new();
        pricing
            .upsert_manual_price(
                "manual-final",
                ModelPricing {
                    input_cost_per_token: 0.000001,
                    output_cost_per_token: 0.000025,
                    ..Default::default()
                },
            )
            .unwrap();
        let state = state(configuration(UpstreamHandlingFeeMode::Usd));
        assert!(state.observe_trusted(&metadata()));
        let charge = state.charge(&pricing, "manual-final", 7).unwrap().unwrap();
        assert_eq!(
            (
                charge.raw_output_tokens,
                charge.added_output_tokens,
                charge.billable_output_tokens
            ),
            (7, 2000, 2007)
        );
        assert_eq!(charge.pricing_model, "manual-final");
        let audit = charge.audit_json();
        assert_eq!(audit["rawOutputTokens"], 7);
        assert_eq!(audit["addedOutputTokens"], 2000);
        assert_eq!(audit["rawTokenUsageUnchanged"], true);
        assert_eq!(audit["settlement"], "billable_output_tokens");
        // Later catalogue/model changes cannot charge the request again.
        pricing
            .upsert_manual_price(
                "manual-final",
                ModelPricing {
                    input_cost_per_token: 0.000001,
                    output_cost_per_token: 0.000001,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            state.charge(&pricing, "other-model", 7).unwrap().unwrap(),
            charge
        );
    }

    #[test]
    fn handling_fee_direct_token_mode_does_not_require_a_known_model_price() {
        let state = state(configuration(UpstreamHandlingFeeMode::OutputTokens));
        state.observe_trusted(&metadata());
        let pricing = PricingCatalog::new();
        let charge = state
            .charge(&pricing, "definitely-unknown-unpriced-model", 4)
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                charge.raw_output_tokens,
                charge.added_output_tokens,
                charge.billable_output_tokens
            ),
            (4, 19, 23)
        );
        assert_eq!(charge.output_cost_per_token, None);
    }

    #[test]
    fn configured_amount_and_direct_tokens_are_both_clamped_by_the_hard_cap() {
        let pricing = PricingCatalog::new();
        pricing
            .upsert_manual_price(
                "cheap-model",
                ModelPricing {
                    input_cost_per_token: 0.0,
                    output_cost_per_token: 0.0000005,
                    ..Default::default()
                },
            )
            .unwrap();
        let mut usd_config = configuration(UpstreamHandlingFeeMode::Usd);
        usd_config.amount_usd = "10".into();
        let usd = state(usd_config);
        assert!(usd.observe_trusted(&metadata()));
        let charge = usd.charge(&pricing, "cheap-model", 1).unwrap().unwrap();
        assert_eq!(charge.requested_added_output_tokens, 20_000_000);
        assert_eq!(charge.max_added_output_tokens, 100_000);
        assert_eq!(charge.added_output_tokens, 100_000);
        assert_eq!(charge.billable_output_tokens, 100_001);
        assert_eq!(charge.audit_json()["appliedAddedOutputTokens"], 100_000);

        let mut token_config = configuration(UpstreamHandlingFeeMode::OutputTokens);
        token_config.output_tokens = 500_000;
        token_config.max_added_output_tokens = 123;
        let direct = state(token_config);
        assert!(direct.observe_trusted(&metadata()));
        let charge = direct
            .charge(&PricingCatalog::new(), "unpriced", 7)
            .unwrap()
            .unwrap();
        assert_eq!(charge.requested_added_output_tokens, 500_000);
        assert_eq!(charge.added_output_tokens, 123);
        assert_eq!(charge.billable_output_tokens, 130);
    }

    #[test]
    fn zero_cap_means_zero_addition_and_old_config_gets_finite_default() {
        let old: UpstreamHandlingFeeConfig =
            serde_json::from_value(json!({"enabled":true,"amountUsd":"10"})).unwrap();
        assert_eq!(old.max_added_output_tokens, 100_000);
        assert_eq!(
            old.chargeable_reasons,
            vec![
                UpstreamHandlingFeeReason::ContentFiltered,
                UpstreamHandlingFeeReason::Cyber
            ]
        );
        assert!(old.validate().is_ok());

        let mut config = configuration(UpstreamHandlingFeeMode::OutputTokens);
        config.max_added_output_tokens = 0;
        assert!(!config.configured_positive());
        let fee = state(config);
        assert!(!fee.observe_trusted(&metadata()));
        assert!(
            fee.charge(&PricingCatalog::new(), "unpriced", 1)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn permission_and_selected_model_errors_are_not_chargeable_even_if_markers_match() {
        for metadata in [
            MetadataEvent {
                stop_reason: Some("CONTENT_FILTERED".into()),
                upstream_error: Some(MetadataUpstreamError {
                    event_type: "error".into(),
                    code: "model_access_restricted".into(),
                    message: "Your access to this model is restricted.".into(),
                }),
                ..Default::default()
            },
            MetadataEvent {
                stop_reason: Some("CONTENT_FILTERED".into()),
                stop_details: Some(MetadataStopDetails {
                    refusal: Some(MetadataRefusal {
                        category: Some("CYBER".into()),
                        explanation: Some(
                            "The selected model cannot continue this conversation.".into(),
                        ),
                    }),
                }),
                ..Default::default()
            },
        ] {
            let fee = state(configuration(UpstreamHandlingFeeMode::OutputTokens));
            assert!(fee.observe_trusted(&metadata));
            assert!(!fee.chargeable());
            assert!(
                fee.charge(&PricingCatalog::default(), "claude-sonnet-5", 7)
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[test]
    fn explicitly_trusted_internal_probe_is_never_chargeable() {
        let mut config = configuration(UpstreamHandlingFeeMode::OutputTokens);
        config
            .chargeable_reasons
            .push(UpstreamHandlingFeeReason::ExistingSessionHold);
        let mut fee = state(config);
        fee.set_trusted_internal_probe(true);
        fee.charge_screening(
            "existing_session_hold",
            &super::super::risk_error::RiskError::blocked_session(),
            &PricingCatalog::default(),
            "claude-sonnet-5",
            0,
        );
        assert!(fee.finalized_charge().is_none());
        assert!(fee.observe_trusted(&metadata()));
        assert!(!fee.chargeable());
        assert!(
            fee.charge(&PricingCatalog::default(), "claude-sonnet-5", 7)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn final_no_charge_cannot_reopen_from_later_evidence_or_projection() {
        let fee = state(configuration(UpstreamHandlingFeeMode::OutputTokens));
        assert!(fee.observe_trusted(&metadata()));
        let raw = fee.observed_upstream_usage();
        fee.finalize_without_charge("policy_abort_unconfirmed_terminal");
        assert!(!fee.chargeable());
        assert!(
            fee.charge(&PricingCatalog::default(), "claude-sonnet-5", 900)
                .unwrap()
                .is_none()
        );
        for _ in 0..3 {
            fee.clear_current_charge_eligibility();
            assert!(fee.observe_trusted(&metadata()));
            assert!(!fee.chargeable());
            assert!(
                fee.charge(&PricingCatalog::default(), "claude-sonnet-5", 0)
                    .unwrap()
                    .is_none()
            );
        }
        fee.finalize_without_charge("later_reason_must_not_replace_first");
        assert_eq!(fee.observed_upstream_usage(), raw);
        let audit = fee.assessment().unwrap();
        assert_eq!(audit["finalDecision"], "no_charge");
        assert_eq!(audit["noChargeReason"], "policy_abort_unconfirmed_terminal");
        assert_eq!(audit["applied"], false);
        assert_eq!(audit["chargeEligible"], false);
    }

    #[test]
    fn only_new_attempt_or_handoff_resets_final_no_charge() {
        for handoff in [false, true] {
            let fee = state(configuration(UpstreamHandlingFeeMode::OutputTokens));
            assert!(fee.observe_trusted(&metadata()));
            fee.finalize_without_charge("technical_or_non_billable_terminal");
            if handoff {
                fee.begin_risk_handoff();
            } else {
                fee.begin_new_attempt();
            }
            assert!(!fee.chargeable());
            assert!(fee.observe_trusted(&metadata()));
            assert!(fee.chargeable());
            let charge = fee
                .charge(&PricingCatalog::default(), "claude-sonnet-5", 900)
                .unwrap()
                .unwrap();
            assert_eq!(charge.raw_output_tokens, 900);
            fee.finalize_without_charge("cannot_replace_existing_charge");
            assert_eq!(fee.finalized_charge(), Some(charge));
            assert_eq!(fee.assessment().unwrap()["finalDecision"], "charge");
        }
    }

    #[test]
    fn handling_fee_once_state_coalesces_multiple_markers_retries_and_concurrent_finalizers() {
        let state = Arc::new(state(configuration(UpstreamHandlingFeeMode::OutputTokens)));
        let pricing = Arc::new(PricingCatalog::new());
        for _attempt in 0..4 {
            assert!(state.observe_trusted(&metadata()));
        }
        let workers = (0..12)
            .map(|_| {
                let s = state.clone();
                let p = pricing.clone();
                std::thread::spawn(move || s.charge(&p, "claude-sonnet-5", 10).unwrap().unwrap())
            })
            .collect::<Vec<_>>();
        let charges = workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .collect::<Vec<_>>();
        assert!(
            charges
                .iter()
                .all(|c| c.added_output_tokens == 19 && c.billable_output_tokens == 29)
        );
        assert_eq!(
            state
                .charge(&pricing, "claude-opus-5", 29)
                .unwrap()
                .unwrap()
                .billable_output_tokens,
            29
        );
        let projected = state
            .charge(&pricing, "claude-opus-5", 15)
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                projected.raw_output_tokens,
                projected.added_output_tokens,
                projected.billable_output_tokens
            ),
            (10, 19, 29)
        );
        assert_eq!(projected.matched_markers.len(), 2);
    }

    #[test]
    fn handling_fee_overflow_negative_and_missing_price_fail_explicitly() {
        let pricing = PricingCatalog::new();
        let usd = state(configuration(UpstreamHandlingFeeMode::Usd));
        usd.observe_trusted(&metadata());
        assert_eq!(
            usd.charge(&pricing, "definitely-unknown-unpriced-model", 0)
                .unwrap_err()
                .code,
            "handling_fee_output_price_unavailable"
        );
        let direct = state(configuration(UpstreamHandlingFeeMode::OutputTokens));
        direct.observe_trusted(&metadata());
        assert_eq!(
            direct.charge(&pricing, "m", -1).unwrap_err().code,
            "handling_fee_invalid_raw_output"
        );
        assert_eq!(
            direct.charge(&pricing, "m", i32::MAX).unwrap_err().code,
            "handling_fee_output_overflow"
        );
        assert!(
            direct
                .audit()
                .unwrap()
                .get("billableOutputTokens")
                .is_none()
        );
    }
    #[test]
    fn handling_fee_error_envelope_parser_only_uses_trusted_public_error_fields() {
        let pricing = PricingCatalog::new();
        for (index, envelope) in [
            json!({"error":{"code":"model_access_restricted","message":"Your access to this model is restricted."}}),
            json!({"type":"error","error":{"type":"permission_error","message":"model_access_restricted"}}),
            json!({"type":"error","code":"model_access_restricted","message":"not allowed"}),
            json!({"type":"error","error":{"type":"content_filtered","message":"stop","stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{"category":"CYBER"}}}}),
        ]
        .into_iter()
        .enumerate()
        {
            let state = HandlingFeeState::new(
                configuration(UpstreamHandlingFeeMode::OutputTokens),
                vec![
                    "model_access_restricted".into(),
                    "CONTENT_FILTERED".into(),
                    "CYBER".into(),
                ],
            );
            let observed = state.observe_upstream_error_json(&envelope);
            assert_eq!(observed, index != 1, "{envelope}");
            if index == 1 {
                assert!(state.public_refusal().is_none());
                assert!(state.audit().is_none());
                continue;
            }
            assert!(
                state
                    .public_refusal()
                    .unwrap()
                    .tags
                    .iter()
                    .any(|tag| tag == "policy:request_stopped")
            );
            let charge = state.charge(&pricing, "unknown", 0).unwrap();
            if index == 3 {
                assert_eq!(charge.unwrap().added_output_tokens, 19);
            } else {
                assert!(charge.is_none(), "account permission errors are not billable");
            }
        }
        for body in [
            json!({"type":"message","content":[{"type":"text","text":"model_access_restricted"}]}),
            json!({"choices":[{"message":{"content":"model_access_restricted"}}],"error":{"code":"model_access_restricted"}}),
            json!({"content":"model_access_restricted","error":{"message":"model_access_restricted"}}),
            json!({"error":{"message":"no result","content":{"message":"model_access_restricted"}}}),
            json!({"error":{"source":"local","code":"model_access_restricted","message":"model_access_restricted"}}),
            json!({"type":"error","error":{"code":"local_session_blocked","message":"model_access_restricted"}}),
            json!({"type":"message_delta","error":{"code":"model_access_restricted"}}),
            json!({"message":"model_access_restricted"}),
        ] {
            let state = HandlingFeeState::new(
                configuration(UpstreamHandlingFeeMode::OutputTokens),
                vec!["model_access_restricted".into()],
            );
            assert!(!state.observe_upstream_error_json(&body), "{body}");
            assert!(state.public_refusal().is_none());
        }
    }

    #[test]
    fn unconfigured_failure_markers_clear_an_earlier_content_candidate() {
        let pricing = PricingCatalog::new();
        for markers in [vec![], vec!["operator_specific_marker".into()]] {
            for failure in [
                json!({"upstreamError":{"eventType":"error","code":"model_access_restricted","message":"not allowed"}}),
                json!({"upstreamError":{"eventType":"Exception","code":"api_error","message":"network fault"}}),
                json!({"stopDetails":{"refusal":{"explanation":"The selected model cannot continue this conversation."}}}),
            ] {
                let fee = HandlingFeeState::new(
                    configuration(UpstreamHandlingFeeMode::OutputTokens),
                    markers.clone(),
                );
                assert!(fee.observe_trusted(&metadata()));
                assert!(fee.charge(&pricing, "unknown", 7).unwrap().is_some());
                let failure: MetadataEvent = serde_json::from_value(failure).unwrap();
                assert!(!fee.observe_trusted(&failure));
                assert!(!fee.chargeable());
                assert!(fee.finalized_charge().is_none());
                assert!(fee.charge(&pricing, "unknown", 7).unwrap().is_none());
            }
        }
    }

    #[test]
    fn structured_technical_error_type_wins_over_a_content_code() {
        let pricing = PricingCatalog::new();
        for kind in [
            "authentication_error",
            "rate_limit_error",
            "timeout",
            "network_error",
            "api_error",
            "internal_error",
            "server_error",
            "overloaded_error",
        ] {
            let fee =
                HandlingFeeState::new(configuration(UpstreamHandlingFeeMode::OutputTokens), vec![]);
            assert!(fee.observe_trusted(&metadata()));
            assert!(fee.charge(&pricing, "unknown", 7).unwrap().is_some());
            let envelope = json!({"type":"error","error":{
                "type":kind,"code":"content_filtered","message":"CONTENT_FILTERED",
                "stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{"category":"CYBER"}}
            }});
            assert!(!fee.observe_upstream_error_json(&envelope), "{kind}");
            assert!(!fee.chargeable(), "{kind}");
            assert!(fee.finalized_charge().is_none(), "{kind}");
            assert!(
                fee.charge(&pricing, "unknown", 7).unwrap().is_none(),
                "{kind}"
            );
        }
        // A usage-only metadata update must keep a genuine content candidate.
        let fee = state(configuration(UpstreamHandlingFeeMode::OutputTokens));
        fee.observe_trusted(&metadata());
        assert!(!fee.observe_trusted(&MetadataEvent::default()));
        assert!(fee.charge(&pricing, "unknown", 7).unwrap().is_some());
    }

    #[test]
    fn handling_fee_authoritative_session_reason_keeps_original_markers_and_first_observation() {
        let original = json!({"type":"error","error":{"type":"content_filtered","code":"session_cannot_continue","message":"上游拒绝此会话 PRIVATE_ACCOUNT_291"}});
        for (enabled, tokens, marker) in [
            (false, 19, "session_cannot_continue"),
            (true, 0, "session_cannot_continue"),
            (true, 19, "CONTENT_FILTERED"),
            (true, 19, "session_cannot_continue"),
        ] {
            let mut config = configuration(UpstreamHandlingFeeMode::OutputTokens);
            config.enabled = enabled;
            config.output_tokens = tokens;
            let fee = HandlingFeeState::new(config, vec![marker.into()]);
            let matched = enabled && tokens > 0;
            assert_eq!(fee.observe_upstream_error_json(&original), matched);
            if matched {
                let risk = fee.public_refusal().unwrap();
                assert_eq!(risk.code, "session_cannot_continue");
                assert_eq!(risk.source, "upstream");
                assert!(risk.message.contains("content filtering"));
                assert!(!risk.message.contains("PRIVATE_ACCOUNT_291"));
                assert!(fee.observe_upstream_error_json(&original));
                let pricing = PricingCatalog::new();
                assert_eq!(
                    fee.charge(&pricing, "unknown", 0)
                        .unwrap()
                        .unwrap()
                        .added_output_tokens,
                    19,
                    "the explicit content-filter reason is independent of marker configuration"
                );
                assert_eq!(
                    fee.audit().unwrap()["reasonCode"],
                    "session_cannot_continue"
                );
                assert_eq!(fee.audit().unwrap()["applied"], true);
            } else {
                assert!(fee.public_refusal().is_none());
                assert!(fee.audit().is_none());
            }
        }

        let fee = HandlingFeeState::new(
            configuration(UpstreamHandlingFeeMode::OutputTokens),
            vec![
                "model_access_restricted".into(),
                "session_cannot_continue".into(),
            ],
        );
        assert!(fee.observe_upstream_error_json(&json!({"type":"error","error":{"code":"model_access_restricted","message":"Your access to this model is restricted."}})));
        let pricing = PricingCatalog::new();
        let before = fee.charge(&pricing, "unknown", 0).unwrap();
        assert!(fee.observe_upstream_error_json(&original));
        assert_eq!(
            fee.public_refusal().unwrap().code,
            "model_access_restricted"
        );
        assert_eq!(
            fee.audit().unwrap()["reasonCode"],
            "model_access_restricted"
        );
        assert!(before.is_none());
        let charge = fee.charge(&pricing, "unknown", 19).unwrap().unwrap();
        assert_eq!(charge.raw_output_tokens, 19);
        assert_eq!(charge.added_output_tokens, 19);
        assert_eq!(
            charge.chargeable_reason,
            UpstreamHandlingFeeReason::ContentFiltered
        );

        // A public projection retains the existing generic error parser contract;
        // it does not pretend to contain the original exact upstream error type.
        let projected = json!({"type":"error","error":{"type":"invalid_request_error","code":"session_cannot_continue","source":"upstream","message":"specific safe refusal","status":400}});
        let fee = HandlingFeeState::new(
            configuration(UpstreamHandlingFeeMode::OutputTokens),
            vec!["session_cannot_continue".into()],
        );
        assert!(!fee.observe_upstream_error_json(&projected));
        assert!(fee.public_refusal().is_none());
    }
}
