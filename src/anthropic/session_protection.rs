//! Holds use the request key and a scoped session. Only opt-in, user-scoped
//! history matching may stand in for a missing UUID.
use bytes::Bytes;
use http::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::sync::Arc;

use crate::kiro::model::events::MetadataEvent;
use crate::model::request_screening::{HistoryReview, SessionProtectionConfig};
use crate::storage::screening::{self, NewIncident};

pub(crate) const SESSION_HEADER: &str = "x-kiro-session-id";
const STORE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

fn canonical_uuid(value: &str) -> Option<String> {
    let uuid = uuid::Uuid::parse_str(value.trim()).ok()?;
    (!uuid.is_nil()).then(|| uuid.hyphenated().to_string())
}

fn metadata_session_id(metadata: &Value) -> Result<Option<String>, &'static str> {
    let session = metadata
        .get("session_id")
        .and_then(Value::as_str)
        .and_then(canonical_uuid);
    let embedded = embedded_session_id(metadata);
    if session.is_some() && embedded.is_some() && session != embedded {
        return Err("Conflicting session UUIDs in metadata.");
    }
    Ok(session.or(embedded))
}

fn embedded_session_id(metadata: &Value) -> Option<String> {
    let user = metadata.get("user_id").and_then(Value::as_str)?;
    if let Ok(value) = serde_json::from_str::<Value>(user)
        && let Some(id) = value
            .get("session_id")
            .and_then(Value::as_str)
            .and_then(canonical_uuid)
    {
        return Some(id);
    }
    let (_, suffix) = user.split_once("session_")?;
    suffix.get(..36).and_then(canonical_uuid)
}

pub(crate) fn explicit_session_id(
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Option<String>, &'static str> {
    #[derive(Deserialize)]
    struct Identity<'a> {
        #[serde(borrow)]
        metadata: Option<&'a RawValue>,
    }
    let metadata = serde_json::from_slice::<Identity<'_>>(body)
        .ok()
        .and_then(|v| v.metadata)
        .and_then(|v| serde_json::from_str::<Value>(v.get()).ok())
        .map(|v| metadata_session_id(&v))
        .transpose()?
        .flatten();
    let mut values = headers.get_all(SESSION_HEADER).iter();
    let header = values
        .next()
        .map(|v| v.to_str().ok().and_then(canonical_uuid));
    if values.next().is_some() || matches!(header, Some(None)) {
        return Err("Invalid or repeated x-kiro-session-id; supply one nonzero UUID.");
    }
    let header = header.flatten();
    if header.is_some() && metadata.is_some() && header != metadata {
        return Err("Session header and metadata disagree.");
    }
    Ok(header.or(metadata))
}

/// Preserve only explicit session identity when translating OpenAI protocols.
pub(crate) fn translated_metadata(request: &serde_json::Map<String, Value>) -> Option<Value> {
    let session = metadata_session_id(request.get("metadata")?).ok()??;
    Some(json!({"user_id":json!({"session_id":session}).to_string()}))
}

pub(crate) struct ProtectionContext {
    pub config: SessionProtectionConfig,
    pool: PgPool,
    pub session_id: Option<String>,
    key_id: Option<String>,
    subject: Option<String>,
    identity_status: &'static str,
    history_prefixes: Vec<String>,
    matched_prefix: std::sync::OnceLock<String>,
    raw_body: Bytes,
    rules_hash: String,
    model: Option<String>,
    stream: Option<bool>,
    endpoint: String,
    ingress_id: Option<String>,
    user_agent: Option<String>,
    forwarded_address: Option<String>,
    created_ms: i64,
    key_name: Option<String>,
    reports: tokio::sync::Mutex<std::collections::HashSet<String>>,
}

impl std::fmt::Debug for ProtectionContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProtectionContext")
            .field("session_id", &self.session_id)
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

impl ProtectionContext {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        pool: PgPool,
        config: SessionProtectionConfig,
        headers: &HeaderMap,
        body: Bytes,
        normalized: &[u8],
        endpoint: String,
        key_id: Option<String>,
        key_name: Option<String>,
        ingress_id: Option<String>,
        rules_hash: &str,
        probe: &super::request_facts::RawMessagesBodyProbe,
    ) -> Result<Arc<Self>, &'static str> {
        let bounded_header = |name| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.chars().take(1024).collect::<String>())
        };
        let identity = super::screening_identity::resolve(
            headers,
            &body,
            normalized,
            key_id.as_deref(),
            &config,
        )?;
        Ok(Arc::new(Self {
            session_id: identity.session,
            subject: identity.subject,
            identity_status: identity.status,
            history_prefixes: identity.prefixes,
            matched_prefix: Default::default(),
            config,
            pool,
            key_id,
            key_name,
            model: probe.model.clone(),
            stream: probe.stream,
            rules_hash: rules_hash.to_owned(),
            raw_body: body,
            endpoint,
            ingress_id,
            user_agent: bounded_header("user-agent"),
            forwarded_address: bounded_header("x-forwarded-for")
                .or_else(|| bounded_header("x-real-ip")),
            created_ms: chrono::Utc::now().timestamp_millis(),
            reports: tokio::sync::Mutex::new(Default::default()),
        }))
    }

    pub(crate) fn downstream_user(&self) -> Option<&str> {
        self.subject.as_deref()
    }

    pub(crate) fn conversation_id(&self) -> Option<&String> {
        self.matched_prefix.get().or(self.session_id.as_ref())
    }

    pub(crate) async fn history_counts(
        &self,
        request_id: &str,
        policies: &[HistoryReview],
    ) -> anyhow::Result<Option<Vec<u32>>> {
        let (Some(key), Some(subject)) = (self.key_id.as_deref(), self.subject.as_deref()) else {
            return Ok(None);
        };
        if key.trim().is_empty() || subject.is_empty() {
            return Ok(None);
        }
        // A distributor may reuse a bare UUID for unrelated downstream users.
        let sessions = match (&self.session_id, self.identity_status) {
            (Some(session), "downstream_uuid") => std::slice::from_ref(session),
            _ if !self.history_prefixes.is_empty() => self.history_prefixes.as_slice(),
            _ => return Ok(None),
        };
        let counts = tokio::time::timeout(
            STORE_TIMEOUT,
            screening::history_counts(&self.pool, key, subject, sessions, request_id, policies),
        )
        .await??;
        Ok(Some(counts))
    }

    pub(crate) async fn existing_block(&self) -> anyhow::Result<Option<String>> {
        if !self.config.enabled {
            return Ok(None);
        }
        let Some(key) = &self.key_id else {
            return Ok(None);
        };
        if !self.history_prefixes.is_empty() {
            let found = tokio::time::timeout(
                STORE_TIMEOUT,
                screening::blocked_prefix(&self.pool, key, &self.history_prefixes),
            )
            .await??;
            return Ok(found.map(|(prefix, incident)| {
                self.matched_prefix.get_or_init(|| prefix);
                incident
            }));
        }
        let Some(session) = &self.session_id else {
            return Ok(None);
        };
        tokio::time::timeout(STORE_TIMEOUT, screening::blocked(&self.pool, key, session)).await?
    }

    pub(crate) async fn record(
        &self,
        request: &str,
        credential: Option<u64>,
        source: &str,
        mut data: Value,
        hold: bool,
    ) -> anyhow::Result<String> {
        let mut identity = format!("{request}/{credential:?}/{source}");
        if let Some(id) = data["externalPoolId"].as_u64() {
            identity.push_str(&format!("/{id}/{hold}"));
        }
        let fingerprint = hex::encode(Sha256::digest(identity.as_bytes()));
        let id = format!("inc_{:013}_{}", self.created_ms, &fingerprint[..32]);
        let mut reports = self.reports.lock().await;
        if reports.contains(&id) {
            return Ok(id);
        }
        data["model"] = json!(self.model);
        data["stream"] = json!(self.stream);
        data["rulesSha256"] = json!(self.rules_hash);
        data["endpoint"] = json!(self.endpoint);
        data["ingressId"] = json!(self.ingress_id);
        data["requestKeyName"] = json!(self.key_name);
        data["userAgent"] = json!(self.user_agent);
        data["forwardedAddress"] = json!(self.forwarded_address);
        data["addressSource"] = json!("untrusted_forwarded_header_not_peer_ip");
        data["sessionIdentityStatus"] = if self.matched_prefix.get().is_some() {
            json!("downstream_history")
        } else {
            json!(self.identity_status)
        };
        if let Some(user) = &self.subject {
            data["downstreamUserHash"] = json!(user);
        }
        let hold = hold && self.matched_prefix.get().is_none();
        data["sessionBlockRequested"] = json!(hold);
        data["sessionBlockApplied"] =
            json!(hold && self.session_id.is_some() && self.key_id.is_some());
        data["reviewStatus"] = json!("pending_human_and_ai");
        let item = NewIncident {
            id: id.clone(),
            request_id: request.to_string(),
            request_key_id: self.key_id.clone(),
            conversation_id: self.conversation_id().cloned(),
            credential_id: credential,
            source: source.to_string(),
            data,
            raw_body: String::from_utf8_lossy(&self.raw_body).into_owned(),
        };
        tokio::time::timeout(STORE_TIMEOUT, screening::record(&self.pool, item, hold)).await??;
        reports.insert(id.clone());
        Ok(id)
    }

    pub(crate) fn handling_fee_assessment(&self, metadata: &MetadataEvent) -> Option<Value> {
        // This is an observation receipt, not a second settlement path. The
        // shared inference budget projects billable output tokens exactly once
        // at final public-model pricing; it retains the actual raw usage.
        let state = super::handling_fee::HandlingFeeState::new(
            self.config.handling_fee.clone(),
            self.config.upstream_error_markers.clone(),
        );
        state
            .observe_trusted(metadata)
            .then(|| state.assessment())
            .flatten()
    }

    pub(crate) async fn upstream(
        &self,
        request: &str,
        credential: u64,
        label: Option<String>,
        metadata: &MetadataEvent,
        screening: Option<Value>,
    ) -> anyhow::Result<String> {
        let local_screening = local_screening_receipt(screening.as_ref());
        let local_screening_miss = local_screening["decision"] == "no_match";
        let hold = self.config.enabled
            && (metadata.session_block_signal(
                self.config.block_content_filtered_session,
                self.config.block_cyber_session,
                self.config.block_model_access_restricted_session,
            ) || (self.config.block_matched_error_session
                && !metadata.matched_error_markers.is_empty()));
        let account_tag = metadata.account_protection_tag(
            self.config.enabled && self.config.disable_selected_model_account,
            self.config.enabled && self.config.disable_model_access_restricted_account,
        );
        self.record(request,Some(credential),"upstream_refusal",json!({"upstreamRefusal":metadata, "requestScreening":screening,
            "riskError":super::risk_error::RiskError::from_metadata(metadata)
                .with_policy_stop(hold || account_tag.is_some())
                .with_non_retryable_request(self.config.non_retryable_upstream_refusal),
            "matchedErrorMarkers":metadata.matched_error_markers,
            "handlingFee":self.handling_fee_assessment(metadata),
            "credentialLabel":label,
            "riskKind":if metadata.model_access_restricted() {"model_access_restricted"} else if metadata.upstream_error.is_some() {"upstream_error_marker"} else {"content_refusal"},
            "poolSide":"local",
            "localScreening":local_screening.clone(),
            "localScreeningDecision":local_screening["decision"],
            "localScreeningHitCount":local_screening["hitCount"],
            "localScreeningRuleIds":local_screening["ruleIds"],
            "localScreeningMiss":local_screening_miss,
            "signals":refusal_signals(metadata),
            "inputViolationProven":false,
            "origin":if metadata.upstream_error.is_some() {"authoritative_upstream_error"} else {"authoritative_upstream_metadata"},
            "accountDisableRequested":account_tag.is_some(),
            "accountTag":account_tag,"policyOptions":self.config}),hold).await
    }
}

fn local_screening_receipt(screening: Option<&Value>) -> Value {
    let Some(screening) = screening else {
        return json!({"decision":"not_evaluated","hitCount":0,"ruleIds":[]});
    };
    if let Some(receipt) = screening
        .get("localScreening")
        .filter(|value| value.is_object())
    {
        return receipt.clone();
    }
    if let Some(facts) = screening.get("facts").filter(|value| value.is_object()) {
        return local_screening_receipt(Some(facts));
    }

    // Older callers can pass the flat audit receipt directly. Reconstruct the
    // same fields when possible while leaving missing evidence explicitly
    // unknown instead of inferring a local miss from an upstream error code.
    let hits = screening.get("hits").and_then(Value::as_array);
    let count = screening
        .get("matchedRules")
        .and_then(Value::as_u64)
        .or_else(|| hits.map(|values| values.len() as u64));
    let Some(count) = count else {
        return json!({"decision":"not_evaluated","hitCount":0,"ruleIds":[]});
    };
    let mut rule_ids = hits
        .into_iter()
        .flatten()
        .filter_map(|hit| hit.get("rule").and_then(Value::as_str).map(str::to_owned))
        .collect::<Vec<_>>();
    rule_ids.sort();
    rule_ids.dedup();
    let decision = if screening.get("evaluationFailed").and_then(Value::as_bool) == Some(true) {
        "error"
    } else if count == 0 {
        "no_match"
    } else {
        match screening.get("action").and_then(Value::as_str) {
            Some("block") => "block",
            Some("external_only") => "external_only",
            _ => "observe",
        }
    };
    json!({"decision":decision,"hitCount":count,"ruleIds":rule_ids})
}

/// Additional evidence only. Never feed these inferred signals back into the
/// session, account or handling-fee decision.
pub(crate) fn review_stop_reason(reason: &str) -> Option<&'static str> {
    match reason.trim().to_ascii_lowercase().as_str() {
        "refusal" => Some("refusal"),
        "content_filter" | "content_filtered" => Some("CONTENT_FILTERED"),
        "cyber" => Some("CYBER"),
        _ => None,
    }
}

pub(crate) fn refusal_signals(metadata: &MetadataEvent) -> Vec<&'static str> {
    if metadata.model_access_restricted() {
        return vec!["model_access_restricted"];
    }
    let mut signals = Vec::new();
    let matched = |term: &str| {
        metadata
            .matched_error_markers
            .iter()
            .any(|s| s.eq_ignore_ascii_case(term))
    };
    let reason = metadata.stop_reason.as_deref().and_then(review_stop_reason);
    if metadata.cyber_refusal() || matched("CYBER") || reason == Some("CYBER") {
        signals.push("cyber");
    }
    if reason == Some("CONTENT_FILTERED") || matched("CONTENT_FILTERED") {
        signals.push("content_filtered");
    }
    if metadata.selected_model_cannot_continue() {
        signals.push("selected_model");
    }
    if metadata.upstream_error.is_some() && signals.is_empty() {
        signals.push("upstream_error_marker");
    } else {
        signals.push("refusal");
    }
    signals
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_screening_receipt_distinguishes_miss_hits_and_unknown() {
        let unknown = local_screening_receipt(None);
        assert_eq!(unknown["decision"], "not_evaluated");
        assert_eq!(unknown["hitCount"], 0);

        let missed = local_screening_receipt(Some(&json!({
            "globalMode":"local_only",
            "facts":{"action":"observe","matchedRules":0,"hits":[]}
        })));
        assert_eq!(missed["decision"], "no_match");

        let legacy_flat_miss = local_screening_receipt(Some(&json!({
            "action":"observe","matchedRules":0,"hits":[]
        })));
        assert_eq!(legacy_flat_miss["decision"], "no_match");
        assert_eq!(legacy_flat_miss["hitCount"], 0);

        let hit = local_screening_receipt(Some(&json!({
            "action":"block","matchedRules":3,"hits":[
                {"rule":"rule-b"},{"rule":"rule-a"},{"rule":"rule-b"}
            ]
        })));
        assert_eq!(hit["decision"], "block");
        assert_eq!(hit["hitCount"], 3);
        assert_eq!(hit["ruleIds"], json!(["rule-a", "rule-b"]));
    }

    #[test]
    fn identity_is_explicit_canonical_and_does_not_use_prompt_hashes() {
        let id = "0B4445E1-F5BE-49E1-87CE-62BBC28AD705";
        let body =
            json!({"metadata":{"user_id":json!({"session_id":id}).to_string()},"messages":[]});
        assert_eq!(
            explicit_session_id(&HeaderMap::new(), body.to_string().as_bytes()).unwrap(),
            Some(id.to_ascii_lowercase())
        );
        assert_eq!(
            explicit_session_id(
                &HeaderMap::new(),
                br#"{"messages":[{"role":"user","content":"hello"}]}"#
            )
            .unwrap(),
            None
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            SESSION_HEADER,
            "00000000-0000-0000-0000-000000000000".parse().unwrap(),
        );
        assert!(explicit_session_id(&headers, b"{}").is_err());
        headers.insert(
            SESSION_HEADER,
            "11111111-1111-4111-8111-111111111111".parse().unwrap(),
        );
        assert!(explicit_session_id(&headers, body.to_string().as_bytes()).is_err());
        headers.append(
            SESSION_HEADER,
            "22222222-2222-4222-8222-222222222222".parse().unwrap(),
        );
        assert!(explicit_session_id(&headers, b"{}").is_err());
    }
    #[test]
    fn openai_identity_is_preserved_without_copying_unrelated_metadata() {
        let r = json!({"metadata":{"session_id":"0b4445e1-f5be-49e1-87ce-62bbc28ad705","private":"not forwarded"}});
        let m = translated_metadata(r.as_object().unwrap()).unwrap();
        assert_eq!(
            metadata_session_id(&m).unwrap(),
            Some("0b4445e1-f5be-49e1-87ce-62bbc28ad705".into())
        );
        assert!(!m.to_string().contains("private"));
        let mut conflicting = m;
        conflicting["session_id"] = json!(uuid::Uuid::new_v4().to_string());
        let body = serde_json::to_vec(&json!({"metadata": conflicting})).unwrap();
        assert!(explicit_session_id(&HeaderMap::new(), &body).is_err());
    }

    async fn record_history_fixtures(ctx: &ProtectionContext) {
        let hit = json!({"hits":[{"name":"fixture"}]});
        let clean = json!({"hits":[],"matchedRules":0,"thirdPartyModeration":{
            "reviewSuggested":true,"historyReview":{"count":5}}});
        for (request, source, facts) in [
            ("recent", "local_rule", json!({"facts":hit})),
            ("recent", "request_screening_observe_external", hit.clone()),
            (
                "older",
                "third_party_moderation",
                json!({"matchedRules":1,"hits":[],"truncated":true}),
            ),
            ("expired", "local_rule", hit.clone()),
            ("current", "local_rule", hit.clone()),
            ("mixed", "screening_error", hit.clone()),
            ("failed", "screening_error", clean.clone()),
            ("recovered", "screening_recovered", clean.clone()),
            ("passed", "request_screening_observe_local", clean),
            ("held", "existing_session_hold", hit.clone()),
        ] {
            ctx.record(
                request,
                None,
                source,
                json!({"requestScreening":facts}),
                false,
            )
            .await
            .unwrap();
        }
        sqlx::query(
            "UPDATE screening_incidents SET created_at=now()-
            CASE request_id WHEN 'older' THEN interval '30 minutes' ELSE interval '90 minutes' END
            WHERE request_id IN ('older','expired')",
        )
        .execute(&ctx.pool)
        .await
        .unwrap();
        let reviewed = ctx
            .record(
                "reviewed",
                None,
                "local_rule",
                json!({"requestScreening":hit}),
                true,
            )
            .await
            .unwrap();
        for (actor, verdict) in [
            ("human", "confirm"),
            ("human", "false_positive"),
            ("ai", "confirm"),
        ] {
            screening::review(&ctx.pool, &reviewed, actor, verdict, "fixture", None)
                .await
                .unwrap();
        }
        assert!(
            screening::release(&ctx.pool, &reviewed, "fixture")
                .await
                .unwrap()
        );

        for (request, metadata) in [
            ("older", json!({"stopReason":"content_filter"})),
            ("filtered", json!({"stopReason":"CONTENT_FILTERED"})),
            ("refusal", json!({"stopReason":"refusal"})),
            (
                "marker",
                json!({"stopReason":"refusal","matchedErrorMarkers":["CYBER"]}),
            ),
            (
                "permission",
                json!({"stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{
                "explanation":"Your access to this model is restricted."}}}),
            ),
            (
                "selected",
                json!({"stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{
                "explanation":"The selected model cannot continue this conversation."}}}),
            ),
        ] {
            ctx.upstream(
                request,
                123,
                None,
                &serde_json::from_value(metadata).unwrap(),
                None,
            )
            .await
            .unwrap();
        }
        ctx.record(
            "external",
            None,
            "external_upstream_refusal",
            json!({
                "upstreamRefusal":{"stopDetails":{"refusal":{"category":"cyber"}}},
                "poolScreening":{"facts":hit}
            }),
            false,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn screening_history_counts_isolate_and_count_distinct_risk_requests() {
        let Some(url) = crate::storage::integration_test_url("KIRO_RS_TEST_POSTGRES_URL") else {
            return;
        };
        let mut config = crate::model::config::Config::default();
        config.postgres.url = Some(url);
        let store = crate::storage::postgres::PostgresStore::connect_test(&config)
            .await
            .unwrap();
        let make = |key: &str, user: Option<&str>, session: Option<&str>, messages: &Value| {
            let mut headers = HeaderMap::new();
            if let Some(user) = user {
                headers.insert("x-kiro-user-id", user.parse().unwrap());
            }
            if let Some(session) = session {
                headers.insert(SESSION_HEADER, session.parse().unwrap());
            }
            let body = Bytes::from(json!({"messages":messages}).to_string());
            ProtectionContext::new(
                store.pool().clone(),
                SessionProtectionConfig {
                    enabled: session.is_none(),
                    match_history_prefix: true,
                    ..Default::default()
                },
                &headers,
                body.clone(),
                &body,
                "/v1/messages".into(),
                Some(key.into()),
                None,
                None,
                "fixture",
                &super::super::request_facts::probe_raw_messages_body(&body),
            )
            .unwrap()
        };
        let policies = [(60, false), (10, true), (10, false), (60, true)].map(
            |(window_minutes, include_upstream)| HistoryReview {
                window_minutes,
                include_upstream,
                min_requests: 1,
                sample_percent: 100,
            },
        );
        let session = Some("0b4445e1-f5be-49e1-87ce-62bbc28ad705");
        let user = Some("customer");
        let first = json!([
            {"role":"user","content":"opening"},
            {"role":"assistant","content":"answer"},
            {"role":"user","content":"first branch"}
        ]);
        let ctx = make("key", user, session, &first);
        record_history_fixtures(&ctx).await;
        assert_eq!(
            ctx.history_counts("current", &policies).await.unwrap(),
            Some(vec![3, 5, 2, 5])
        );
        assert_eq!(
            ctx.history_counts("current", &[]).await.unwrap(),
            Some(vec![])
        );
        for other in [
            make("other", user, session, &first),
            make("key", Some("other"), session, &first),
            make(
                "key",
                user,
                Some("11111111-1111-4111-8111-111111111111"),
                &first,
            ),
        ] {
            assert_eq!(
                other.history_counts("new", &policies).await.unwrap(),
                Some(vec![0; 4])
            );
        }
        for missing in [
            make("", user, session, &first),
            make("key", None, session, &first),
            make(
                "key",
                user,
                None,
                &json!([{"role":"user","content":"opening"}]),
            ),
        ] {
            assert_eq!(
                missing.history_counts("new", &policies).await.unwrap(),
                None
            );
        }
        let parent = make("key", user, None, &first);
        parent
            .record(
                "parent",
                None,
                "request_screening_observe",
                json!({
                    "requestScreening":{"matchedRules":1}
                }),
                false,
            )
            .await
            .unwrap();
        let mut next = first;
        next.as_array_mut().unwrap().extend([
            json!({"role":"assistant","content":"reply"}),
            json!({"role":"user","content":"next turn"}),
        ]);
        let child = make("key", user, None, &next);
        assert_eq!(
            child.history_counts("new", &policies).await.unwrap(),
            Some(vec![1; 4])
        );
        next[2]["content"] = json!("other branch");
        let sibling = make("key", user, None, &next);
        assert_eq!(
            sibling.history_counts("new", &policies).await.unwrap(),
            Some(vec![0; 4])
        );
        store.drop_test_schema().await.unwrap();
    }

    #[test]
    fn independent_options_apply_both_actions_to_the_same_refusal() {
        for bits in 0u8..8 {
            let selected = bits & 1 != 0;
            let filtered = bits & 2 != 0;
            let cyber = bits & 4 != 0;
            let metadata:MetadataEvent=serde_json::from_value(json!({
                "stopReason":if filtered{"CONTENT_FILTERED"}else{"END_TURN"},
                "stopDetails":{"refusal":{"category":if cyber{"CYBER"}else{"OTHER"},
                    "explanation":if selected{"The selected model cannot continue this conversation. Please select a different model."}else{"Fixture refusal"}}}})).unwrap();
            for options in 0u8..8 {
                let disable = options & 1 != 0;
                let on_filter = options & 2 != 0;
                let on_cyber = options & 4 != 0;
                assert_eq!(
                    disable && metadata.selected_model_cannot_continue(),
                    disable && selected
                );
                assert_eq!(
                    metadata.session_block_signal(on_filter, on_cyber, false),
                    (on_filter && filtered) || (on_cyber && cyber)
                );
            }
        }
        let permission:MetadataEvent=serde_json::from_value(json!({"stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{"explanation":"Your access to this model is restricted."}}})).unwrap();
        assert!(permission.model_access_restricted());
        assert!(!permission.session_block_signal(true, false, false));
        assert!(!permission.session_block_signal(false, true, false));
        assert!(permission.session_block_signal(true, true, true));
        assert!(!permission.selected_model_cannot_continue());
    }
}
