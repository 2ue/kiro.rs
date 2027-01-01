use super::*;
use crate::kiro::model::credentials::API_PAYMENT_REQUIRED;
use serde::{Deserialize, Serialize};

const MAX_TRACKED_REFUSALS: usize = 4_096;
const MAX_DEDUP_PER_ACCOUNT: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct RefusalProtectionConfig {
    pub enabled: bool,
    pub cooldown_seconds: u64,
    pub model_discovery_enabled: bool,
    pub discovery_min_interval_seconds: u64,
    pub discovery_timeout_seconds: u64,
    pub raw_detail_max_bytes: usize,
    pub dedup_window_seconds: u64,
}

impl Default for RefusalProtectionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            cooldown_seconds: 30,
            model_discovery_enabled: true,
            discovery_min_interval_seconds: 300,
            discovery_timeout_seconds: 10,
            raw_detail_max_bytes: 4_096,
            dedup_window_seconds: 60,
        }
    }
}

impl RefusalProtectionConfig {
    pub fn normalized(mut self) -> Self {
        self.cooldown_seconds = self.cooldown_seconds.clamp(1, 3_600);
        self.discovery_min_interval_seconds =
            self.discovery_min_interval_seconds.clamp(300, 86_400);
        self.discovery_timeout_seconds = self.discovery_timeout_seconds.clamp(1, 60);
        self.raw_detail_max_bytes = self.raw_detail_max_bytes.clamp(256, 8_192);
        self.dedup_window_seconds = self.dedup_window_seconds.clamp(1, 3_600);
        self
    }
}

#[derive(Default)]
struct RefusalAccountWindow {
    raw_count: u64,
    unique_count: u64,
    window_started_at: Option<Instant>,
    seen: VecDeque<(String, Instant)>,
}

#[derive(Default)]
pub(super) struct RefusalHealthState {
    accounts: HashMap<u64, RefusalAccountWindow>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewSource {
    ModelRejection,
    PaymentRequired,
    AccountSync,
}

impl ReviewSource {
    fn label(self) -> &'static str {
        match self {
            Self::ModelRejection => "model_access_restricted_review",
            Self::PaymentRequired => API_PAYMENT_REQUIRED,
            Self::AccountSync => "sync_credential_supported_models",
        }
    }
}

pub(crate) struct ModelAccessReview {
    pub credential: KiroCredentials,
    pub runtime_generation: u64,
    source: ReviewSource,
}

pub(crate) type ModelAccessObserver = Box<dyn Fn(ModelAccessReview) + Send + Sync>;

fn bounded_detail(detail: &str, max_bytes: usize) -> String {
    let mut end = detail.len().min(max_bytes);
    while !detail.is_char_boundary(end) {
        end -= 1;
    }
    detail[..end].to_string()
}

fn catalog_contains_claude(model_ids: &[String]) -> anyhow::Result<bool> {
    let mut unknown_claude_identifier = false;
    for id in model_ids {
        let id = id.trim();
        if id.is_empty() {
            anyhow::bail!("empty model ID cannot confirm a complete model catalog");
        }
        if crate::anthropic::model_capabilities::is_recognized_claude_model(id) {
            return Ok(true);
        } else if id.to_ascii_lowercase().contains("claude") {
            // The ListAvailableModels transport already validates the complete paginated
            // response. An unfamiliar non-Claude provider name says nothing about whether
            // Claude is present, but an unfamiliar Claude-looking name must not be treated as
            // evidence that the account has lost Claude.
            unknown_claude_identifier = true;
        }
    }
    if unknown_claude_identifier {
        anyhow::bail!("unrecognized Claude model identifier cannot confirm Claude availability");
    }
    Ok(false)
}

fn fresh_verified_catalog_mentions_claude(credential: &KiroCredentials) -> bool {
    let fresh = credential
        .verified_model_catalog_expires_at_ms
        .is_some_and(|expires| expires > Utc::now().timestamp_millis());
    fresh
        && credential
            .verified_model_catalog
            .as_ref()
            .is_some_and(|models| {
                models
                    .iter()
                    .any(|id| id.to_ascii_lowercase().contains("claude"))
            })
}

fn non_claude_catalog_remains_servable(
    config: &Config,
    credential: &KiroCredentials,
    model_ids: &[String],
) -> bool {
    let mapping = &config.forced_model_mapping;
    if !mapping.any_route_enabled() || model_ids.is_empty() {
        return false;
    }
    let supported = |target: &str| {
        !target.trim().is_empty()
            && crate::model::model_support::model_is_supported_by_list(model_ids, &[Some(target)])
    };
    credential
        .forced_target_model
        .as_deref()
        .is_some_and(supported)
        || mapping.targets().iter().any(|target| supported(target))
}

impl MultiTokenManager {
    pub(crate) fn set_model_access_observer(&self, observer: ModelAccessObserver) {
        let _ = self.model_access_observer.set(observer);
    }

    pub(crate) fn request_model_access_review(&self, id: u64) {
        self.start_model_access_review(id, ReviewSource::ModelRejection);
    }

    pub(crate) fn request_payment_required_review(&self, id: u64) {
        self.start_model_access_review(id, ReviewSource::PaymentRequired);
    }

    fn start_model_access_review(&self, id: u64, source: ReviewSource) {
        let enabled = self
            .runtime_config_snapshot()
            .refusal_protection
            .clone()
            .normalized()
            .model_discovery_enabled;
        if enabled
            && let Some(observer) = self.model_access_observer.get()
            && let Some(mut review) = self.model_access_review_snapshot(id)
        {
            review.source = source;
            observer(review);
        }
    }

    pub(crate) fn model_access_review_snapshot(&self, id: u64) -> Option<ModelAccessReview> {
        self.review_snapshot(id, ReviewSource::ModelRejection)
    }

    /// Explicit sync already fetches a new complete catalog. Do not let an older positive
    /// cache suppress it. The adjacent read-only preview never takes this path.
    pub(crate) fn model_sync_snapshot(&self, id: u64) -> Option<ModelAccessReview> {
        if self.postgres_store.is_none()
            || !self
                .runtime_config_snapshot()
                .refusal_protection
                .model_discovery_enabled
        {
            return None;
        }
        self.review_snapshot(id, ReviewSource::AccountSync)
    }

    fn review_snapshot(&self, id: u64, source: ReviewSource) -> Option<ModelAccessReview> {
        self.entries
            .lock()
            .iter()
            .find(|entry| {
                entry.id == id
                    && !entry.disabled
                    // A complete Claude-positive catalog is cached for five minutes by
                    // apply_model_access_review. A refusal during that window is not a reason
                    // to issue another ListAvailableModels fan-out for the same account.
                    && !entry.removal_in_progress
                    && (source == ReviewSource::AccountSync || !fresh_verified_catalog_mentions_claude(&entry.credentials))
            })
            .map(|entry| ModelAccessReview {
                credential: entry.credentials.clone(),
                runtime_generation: entry.runtime_generation,
                source,
            })
    }

    pub(crate) fn refusal_discovery_redis(&self) -> Option<Arc<RedisStore>> {
        self.redis_store.clone()
    }

    #[cfg(test)]
    pub(crate) fn report_refusal(
        &self,
        id: u64,
        request_id: &str,
        raw: serde_json::Value,
        model_access_restricted: bool,
    ) {
        let policy = self
            .runtime_config_snapshot()
            .request_screening
            .session_protection
            .clone();
        self.report_refusal_with_content_policy(
            id,
            request_id,
            raw,
            model_access_restricted,
            Some(policy),
        );
    }

    pub(crate) fn report_refusal_with_content_policy(
        &self,
        id: u64,
        request_id: &str,
        raw: serde_json::Value,
        model_access_restricted: bool,
        content_policy: Option<crate::model::request_screening::SessionProtectionConfig>,
    ) {
        let config = self
            .runtime_config_snapshot()
            .refusal_protection
            .clone()
            .normalized();
        let now = Instant::now();
        let protection = content_policy.unwrap_or_default();
        let metadata =
            serde_json::from_value::<crate::kiro::model::events::MetadataEvent>(raw.clone()).ok();
        if protection.enabled
            && let Some(tag) = metadata.as_ref().and_then(|m| {
                m.account_protection_tag(
                    protection.disable_selected_model_account,
                    protection.disable_model_access_restricted_account,
                )
            })
        {
            let reason = if tag == "上游selected-model拒答" {
                CredentialRiskControlReason::SelectedModelRefusal
            } else {
                CredentialRiskControlReason::ModelAccessRestricted
            };
            // 舰队级风控熔断打开期间：不落隔离标签、不自动禁用，只记事故并转人工。
            // 未打开时走原路径，事故由 report_risk_controlled_outcome_deferred 计入。
            let fleet_breaker_paused = self.record_fleet_risk_incident(id);
            if fleet_breaker_paused {
                tracing::warn!(
                    credential_id = id,
                    reason = reason.event_reason(),
                    "舰队级风控熔断打开期间，跳过账号保护标签与自动禁用，转人工处理"
                );
            } else {
                if let Some(entry) = self.entries.lock().iter_mut().find(|e| e.id == id)
                    && !entry.credentials.tags.iter().any(|t| t == tag)
                    && entry.credentials.tags.len()
                        < crate::kiro::model::credentials::MAX_CREDENTIAL_TAGS
                {
                    entry.credentials.tags.push(tag.into());
                }
                self.report_risk_controlled_outcome_deferred(id,reason,
                serde_json::json!({"requestId":request_id,"rawDetail":raw,"policyAction":"disable_account","upstreamPermanentBanClaimed":false}).to_string());
                if let Some(store) = self.postgres_store.clone() {
                    spawn_best_effort_storage_task("标记上游拒答或访问受限账号", async move {
                        let tagged = if reason == CredentialRiskControlReason::SelectedModelRefusal
                        {
                            crate::storage::screening::tag_selected_model(store.pool(), id).await?
                        } else {
                            crate::storage::screening::tag_upstream_risk(store.pool(), id, tag)
                                .await?
                        };
                        store
                            .record_credential_event(
                                Some(id),
                                if reason == CredentialRiskControlReason::SelectedModelRefusal {
                                    "selected_model_account_tag"
                                } else {
                                    "model_access_restricted_account_tag"
                                },
                                Some(reason.event_reason()),
                                serde_json::json!({"tag":tag,"tagWritten":tagged}),
                            )
                            .await
                    });
                }
            }
        }
        if metadata.as_ref().is_some_and(|m| m.cyber_refusal()) {
            // CYBER 拒答本身也是风控类事故；与保护分支重复上报同凭据时按窗口去重。
            self.record_fleet_risk_incident(id);
        }
        let (unique, raw_count, unique_count) =
            self.record_refusal_window(id, request_id, model_access_restricted, &config, now);
        let detail = bounded_detail(&raw.to_string(), config.raw_detail_max_bytes);
        let detail_truncated = raw.to_string().len() > config.raw_detail_max_bytes;
        let raw_detail = if detail_truncated {
            serde_json::json!({"truncatedJson":detail})
        } else {
            raw
        };
        let reason = if model_access_restricted {
            "model_access_restricted"
        } else {
            "content_refusal"
        };
        if config.enabled {
            let duration = StdDuration::from_secs(config.cooldown_seconds);
            {
                let mut entries = self.entries.lock();
                if let Some(entry) = entries
                    .iter_mut()
                    .find(|entry| entry.id == id && !entry.disabled)
                {
                    let until = now + duration;
                    if entry.cooldown_until.is_none_or(|existing| existing < until) {
                        entry.cooldown_until = Some(until);
                        entry.cooldown_reason = Some(reason.to_string());
                    }
                }
            }
            if let Some(redis) = self.redis_store.clone() {
                spawn_best_effort_storage_task("同步拒答账号保护", async move {
                    redis
                        .set_scheduler_cooldown(id, duration, Some(reason.to_string()))
                        .await?;
                    Ok(())
                });
            }
            self.notify_dispatch_state_changed();
        }
        if let Some(store) = self.postgres_store.clone().filter(|_| unique) {
            let request_id = request_id.to_string();
            spawn_best_effort_storage_task("保存拒答账号原文与窗口计数", async move {
                store
                    .record_credential_event(
                        Some(id),
                        "credential_refusal",
                        Some(reason),
                        serde_json::json!({
                            "requestId": request_id,
                            "rawDetail": raw_detail,
                            "rawDetailTruncated": detail_truncated,
                            "rawCount": raw_count,
                            "deduplicatedCount": unique_count,
                            "windowSeconds": config.dedup_window_seconds,
                        }),
                    )
                    .await
            });
        }
        if model_access_restricted && config.model_discovery_enabled {
            self.request_model_access_review(id);
        }
    }

    fn record_refusal_window(
        &self,
        id: u64,
        request_id: &str,
        model_access_restricted: bool,
        config: &RefusalProtectionConfig,
        now: Instant,
    ) -> (bool, u64, u64) {
        let mut state = self.refusal_health.lock();
        state.accounts.retain(|_, account| {
            account.window_started_at.is_some_and(|at| {
                now.duration_since(at) < StdDuration::from_secs(config.dedup_window_seconds)
            })
        });
        if state.accounts.len() >= MAX_TRACKED_REFUSALS && !state.accounts.contains_key(&id) {
            // Diagnostic capacity must never suppress account protection or discovery.
            (true, 1, 1)
        } else {
            let account = state.accounts.entry(id).or_default();
            account.window_started_at.get_or_insert(now);
            account.raw_count = account.raw_count.saturating_add(1);
            let key = sha256_hex(&format!(
                "{request_id}:{}",
                if model_access_restricted {
                    "model_access"
                } else {
                    "content_refusal"
                }
            ));
            let unique = !account.seen.iter().any(|(seen, _)| seen == &key);
            if unique {
                if account.seen.len() == MAX_DEDUP_PER_ACCOUNT {
                    account.seen.pop_front();
                }
                account.seen.push_back((key, now));
                account.unique_count = account.unique_count.saturating_add(1);
            }
            (unique, account.raw_count, account.unique_count)
        }
    }

    pub(crate) async fn apply_model_access_review(
        &self,
        review: ModelAccessReview,
        model_ids: Vec<String>,
    ) -> anyhow::Result<bool> {
        let id = review
            .credential
            .id
            .ok_or_else(|| anyhow::anyhow!("model access review missing credential id"))?;
        let has_claude = catalog_contains_claude(&model_ids)?;
        let has_servable_models = has_claude
            || non_claude_catalog_remains_servable(
                &self.runtime_config_snapshot(),
                &review.credential,
                &model_ids,
            );
        let Some(store) = self.postgres_store.clone() else {
            return Ok(false);
        };
        if !self.entries.lock().iter().any(|entry| {
            entry.id == id
                && !entry.disabled
                && !entry.removal_in_progress
                && entry.runtime_generation == review.runtime_generation
                && entry.credentials.storage_revision == review.credential.storage_revision
        }) {
            return Ok(false);
        }
        let mut credential = review.credential;
        if review.source == ReviewSource::AccountSync {
            credential.model_filter_mode = crate::model::model_support::ModelFilterMode::Allowlist;
            credential.supported_models =
                crate::model::model_support::normalize_supported_models(model_ids.clone());
        }
        credential.verified_model_catalog = Some(model_ids.clone());
        credential.verified_model_catalog_expires_at_ms =
            Some(Utc::now().timestamp_millis().saturating_add(300_000));
        credential.disabled = !has_servable_models;
        // Persist the observed loss and the optional payment trigger in the same fenced write.
        if credential.disabled {
            credential
                .tags
                .push(DisabledReason::NoClaudeModels.as_str().to_owned());
            if review.source == ReviewSource::PaymentRequired {
                credential.tags.push(API_PAYMENT_REQUIRED.to_owned());
            }
            credential.normalize_tags().map_err(anyhow::Error::msg)?;
        }
        let outcome = store
            .update_credential_with_runtime_patch_cas(
                &credential,
                uuid::Uuid::new_v4(),
                &CredentialRuntimeStatePatch {
                    credential_disabled: (!has_servable_models).then_some(true),
                    disabled_reason: if has_servable_models {
                        CredentialRuntimeDisabledReasonPatch::Preserve
                    } else {
                        CredentialRuntimeDisabledReasonPatch::Set(
                            DisabledReason::NoClaudeModels.as_str().to_string(),
                        )
                    },
                    expected_generation: Some(review.runtime_generation),
                    advance_generation: true,
                    ..Default::default()
                },
            )
            .await?;
        let CredentialWithRuntimePatchCasOutcome::Applied {
            credential,
            runtime,
        } = outcome
        else {
            return Ok(false);
        };
        let clear_disabled_request_state = {
            let mut entries = self.entries.lock();
            entries
                .iter_mut()
                .find(|entry| entry.id == id)
                .is_some_and(|entry| {
                    Self::apply_committed_model_access_review(entry, credential, &runtime)
                })
        };
        if clear_disabled_request_state {
            self.clear_disabled_credential_request_state(id);
            self.select_highest_priority();
            self.record_scheduler_credential_audit(
                "auto_disable_credential",
                id,
                DisabledReason::NoClaudeModels,
                review.source.label(),
                "完整模型目录确认无可用 Claude 模型，已禁用账号",
                serde_json::json!({"modelCount": model_ids.len()}),
            );
        }
        // The transaction has committed even when a newer local Admin update
        // won before this projection. Always publish the committed change;
        // skipping this event would leave other instances on the old catalog.
        self.invalidate_model_capability_cohorts();
        self.publish_credentials_changed(if has_servable_models {
            "credential_model_catalog_updated"
        } else {
            "credential_no_claude_models"
        });
        self.notify_dispatch_state_changed();
        let reason = if has_claude {
            "claude_models_available"
        } else if has_servable_models {
            "non_claude_models_available"
        } else {
            DisabledReason::NoClaudeModels.as_str()
        };
        let source = review.source.label();
        store
            .record_credential_event(
                Some(id),
                "model_access_review",
                Some(reason),
                serde_json::json!({"models":model_ids,"complete":true,"source":source}),
            )
            .await?;
        Ok(true)
    }

    /// Projects a committed CAS result without overwriting a newer local edit.
    /// Neutral runtime updates or a reload can advance the entry while the
    /// catalog transaction is in flight, so matching its original generation
    /// and revision is too strict after commit.
    fn apply_committed_model_access_review(
        entry: &mut CredentialEntry,
        credential: KiroCredentials,
        runtime: &CredentialRuntimeStateMutationResult,
    ) -> bool {
        if credential.storage_revision < entry.credentials.storage_revision
            || runtime.state.generation < entry.runtime_generation
        {
            return false;
        }
        entry.credentials = credential;
        Self::apply_runtime_mutation_result_to_entry(entry, runtime);
        entry.disabled
            && entry.disabled_reason == Some(DisabledReason::NoClaudeModels)
            && entry.runtime_generation == runtime.state.generation
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn manager() -> MultiTokenManager {
        MultiTokenManager::new(
            Config::default(),
            vec![KiroCredentials {
                id: Some(1),
                auth_method: Some("api_key".to_string()),
                kiro_api_key: Some("ksk_refusal_fixture".to_string()),
                ..Default::default()
            }],
            None,
            None,
            false,
        )
        .unwrap()
    }

    #[test]
    fn forced_qcoder_only_catalog_does_not_disable_a_valid_text_account() {
        let mut config = Config::default();
        let mut account = KiroCredentials::default();
        let models = ["qwen3-coder-next".into()];
        let valid = non_claude_catalog_remains_servable;
        assert!(!valid(&config, &account, &models));
        config.forced_model_mapping.enabled = true;
        assert!(!valid(&config, &account, &models));
        account.forced_target_model = Some("qwen3-coder-next".into());
        assert!(valid(&config, &account, &models));
        assert!(!valid(&config, &account, &[]));
        account.forced_target_model = None;
        config.forced_model_mapping.default_target = "qwen3-coder-next".into();
        assert!(valid(&config, &account, &models));
    }

    #[test]
    fn model_discovery_interval_has_a_per_account_five_minute_floor() {
        assert_eq!(
            RefusalProtectionConfig::default()
                .normalized()
                .discovery_min_interval_seconds,
            300
        );
        assert_eq!(
            RefusalProtectionConfig {
                discovery_min_interval_seconds: 30,
                ..Default::default()
            }
            .normalized()
            .discovery_min_interval_seconds,
            300
        );
    }

    #[test]
    fn model_access_review_observer_honors_the_discovery_switch() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let manager = manager();
        manager
            .update_runtime_config(|config| {
                config.refusal_protection.model_discovery_enabled = false;
            })
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        manager.set_model_access_observer(Box::new(move |review| {
            assert_eq!(review.credential.id, Some(1));
            assert!(review.source == ReviewSource::ModelRejection);
            observed.fetch_add(1, Ordering::Relaxed);
        }));
        manager.request_model_access_review(1);
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        manager
            .update_runtime_config(|config| {
                config.refusal_protection.model_discovery_enabled = true;
            })
            .unwrap();
        manager.request_model_access_review(1);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn committed_model_review_reconciles_equal_snapshot_and_preserves_newer_admin_edits() {
        let manager = manager();
        let mut entries = manager.entries.lock();
        let entry = &mut entries[0];
        entry.credentials.storage_revision = 4;
        entry.runtime_generation = 10;
        entry.runtime_revision = 20;

        let mut committed = entry.credentials.clone();
        committed.storage_revision = 5;
        committed.disabled = true;
        committed.verified_model_catalog = Some(vec!["grok-4.7".into(), "amazon-ergo".into()]);
        let runtime = CredentialRuntimeStateMutationResult {
            state: CredentialRuntimeStateRow {
                disabled_reason: Some("NoClaudeModels".into()),
                generation: 11,
                revision: 21,
                ..Default::default()
            },
            credential_disabled: true,
            applied: true,
        };
        assert!(MultiTokenManager::apply_committed_model_access_review(
            entry,
            committed.clone(),
            &runtime,
        ));
        assert!(entry.disabled);
        assert_eq!(entry.disabled_reason, Some(DisabledReason::NoClaudeModels));
        assert_eq!(entry.credentials.storage_revision, 5);

        // A notification reload may already have installed the same committed
        // result. Reapplying it is safe and must not be reported as stale.
        assert!(MultiTokenManager::apply_committed_model_access_review(
            entry,
            committed.clone(),
            &runtime,
        ));

        // A newer Admin enable clears the verified catalog and wins over the
        // older automatic disable, including its Redis dispatch cleanup.
        entry.credentials.storage_revision = 6;
        entry.credentials.disabled = false;
        entry.credentials.verified_model_catalog = None;
        entry.disabled = false;
        entry.disabled_reason = None;
        entry.runtime_generation = 12;
        entry.runtime_revision = 22;
        assert!(!MultiTokenManager::apply_committed_model_access_review(
            entry,
            committed.clone(),
            &runtime,
        ));
        assert!(!entry.disabled);
        assert!(entry.credentials.verified_model_catalog.is_none());
        assert_eq!(entry.credentials.storage_revision, 6);

        // A generation-fenced local mutation must also survive even before
        // its credential revision projection arrives.
        entry.credentials.storage_revision = 4;
        assert!(!MultiTokenManager::apply_committed_model_access_review(
            entry, committed, &runtime,
        ));
        assert!(!entry.disabled);
        assert_eq!(entry.runtime_generation, 12);
    }

    #[test]
    fn model_access_policy_quarantine_is_independent_idempotent_and_does_not_open_pool_circuit() {
        for enabled in [false, true] {
            for disable in [false, true] {
                let manager = manager();
                manager
                    .update_runtime_config(|config| {
                        config.request_screening.session_protection.enabled = enabled;
                        config
                            .request_screening
                            .session_protection
                            .disable_selected_model_account = false;
                        config
                            .request_screening
                            .session_protection
                            .disable_model_access_restricted_account = disable;
                        config.external_pools.local_pool_circuit_enabled = true;
                        config.external_pools.local_pool_circuit_open_after_failures = 1;
                        config
                            .external_pools
                            .local_pool_circuit_require_distinct_credentials = 1;
                    })
                    .unwrap();
                let raw = serde_json::json!({"stopDetails":{"refusal":{"explanation":"model_access_restricted"}}});
                manager.report_refusal(1, "permission-fixture", raw.clone(), true);
                manager.report_refusal(1, "permission-fixture", raw, true);
                let entries = manager.entries.lock();
                let entry = &entries[0];
                assert_eq!(entry.disabled, enabled && disable);
                assert_eq!(
                    entry
                        .credentials
                        .tags
                        .iter()
                        .filter(|t| t.as_str() == "上游模型访问受限")
                        .count(),
                    usize::from(enabled && disable)
                );
                if entry.disabled {
                    assert_eq!(
                        entry.disabled_reason,
                        Some(DisabledReason::ModelAccessRestricted)
                    );
                    assert!(!MultiTokenManager::is_auto_heal_candidate(
                        entry,
                        manager.auto_heal_limits(),
                        Instant::now()
                    ));
                }
                assert!(
                    !manager
                        .local_pool_risk_circuit_snapshot(Instant::now())
                        .open
                );
            }
        }
    }

    #[test]
    fn selected_model_policy_is_independent_and_never_auto_heals_the_account() {
        for enabled in [false, true] {
            for disable in [false, true] {
                for selected in [false, true] {
                    let manager = manager();
                    manager
                        .update_runtime_config(|config| {
                            config.request_screening.session_protection.enabled = enabled;
                            config
                                .request_screening
                                .session_protection
                                .disable_selected_model_account = disable;
                            // The account action is independent of both session switches.
                            config
                                .request_screening
                                .session_protection
                                .block_content_filtered_session = false;
                            config
                                .request_screening
                                .session_protection
                                .block_cyber_session = false;
                        })
                        .unwrap();
                    let raw = serde_json::json!({"stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{"category":"CYBER","explanation":if selected {"The selected model cannot continue this conversation. Please select a different model."} else {"fixture refusal"}}}});
                    manager.report_refusal(1, "selected-fixture", raw.clone(), false);
                    manager.report_refusal(1, "selected-fixture", raw, false);
                    let expected = enabled && disable && selected;
                    let entries = manager.entries.lock();
                    let entry = &entries[0];
                    assert_eq!(entry.disabled, expected);
                    assert_eq!(
                        entry
                            .credentials
                            .tags
                            .iter()
                            .filter(|t| t.as_str() == "上游selected-model拒答")
                            .count(),
                        usize::from(expected)
                    );
                    if expected {
                        assert_eq!(
                            entry.disabled_reason,
                            Some(DisabledReason::SelectedModelRefusal)
                        );
                        assert!(!MultiTokenManager::is_auto_heal_candidate(
                            entry,
                            manager.auto_heal_limits(),
                            Instant::now()
                        ));
                    }
                    assert!(
                        !manager
                            .local_pool_risk_circuit_snapshot(Instant::now())
                            .open
                    );
                }
            }
        }
    }

    #[test]
    fn complete_model_catalog_detection_ignores_unrelated_provider_names() {
        assert!(!catalog_contains_claude(&[]).unwrap());
        assert!(!catalog_contains_claude(&["qwen3-coder".to_string()]).unwrap());
        assert!(
            catalog_contains_claude(&["claude-sonnet-4.6".to_string(), "qwen3-coder".to_string()])
                .unwrap()
        );
        // These exact complete catalogs were observed in K1. The old exhaustive provider
        // allowlist rejected amazon-ergo, grok-4.7, and auto, which prevented both correct
        // Claude-positive and Claude-negative reviews from ever being applied.
        let no_claude = [
            "amazon-ergo",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
            "grok-4.7",
            "kimi-k3",
            "deepseek-3.2",
            "minimax-m2.5",
            "minimax-m2.1",
            "glm-5",
            "qwen3-coder-next",
        ]
        .map(str::to_string)
        .to_vec();
        assert!(!catalog_contains_claude(&no_claude).unwrap());

        let with_claude = [
            "auto",
            "claude-opus-5.5",
            "claude-sonnet-5.5",
            "claude-haiku-5.5",
            "amazon-ergo",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
            "grok-4.7",
            "kimi-k3",
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-opus-4.8",
            "claude-opus-4.7",
            "claude-opus-4.6",
            "claude-sonnet-4.6",
            "claude-opus-4.5",
            "claude-sonnet-4.5",
            "claude-haiku-4.5",
            "deepseek-3.2",
            "minimax-m2.5",
            "minimax-m2.1",
            "glm-5",
            "qwen3-coder-next",
        ]
        .map(str::to_string)
        .to_vec();
        assert!(catalog_contains_claude(&with_claude).unwrap());
        assert!(catalog_contains_claude(&["future-claude-generation".to_string()]).is_err());
        assert!(catalog_contains_claude(&[" ".to_string()]).is_err());
    }

    #[test]
    fn model_access_review_reuses_a_fresh_claude_positive_catalog() {
        let manager = manager();
        {
            let mut entries = manager.entries.lock();
            entries[0].credentials.verified_model_catalog =
                Some(vec!["claude-sonnet-5.5".into(), "amazon-ergo".into()]);
            entries[0].credentials.verified_model_catalog_expires_at_ms =
                Some(Utc::now().timestamp_millis() + 60_000);
        }
        assert!(manager.model_access_review_snapshot(1).is_none());

        manager.entries.lock()[0]
            .credentials
            .verified_model_catalog_expires_at_ms = Some(Utc::now().timestamp_millis() - 1);
        assert!(manager.model_access_review_snapshot(1).is_some());

        manager.entries.lock()[0]
            .credentials
            .verified_model_catalog_expires_at_ms = Some(Utc::now().timestamp_millis() + 60_000);
        manager.entries.lock()[0].credentials.verified_model_catalog =
            Some(vec!["future-claude-generation".into()]);
        // An unfamiliar Claude-looking entry is inconclusive, so keep the account and avoid
        // repeated catalog queries until the saved verification expires.
        assert!(manager.model_access_review_snapshot(1).is_none());
    }

    #[test]
    fn refusal_protection_dedup_window_and_diagnostic_capacity_are_independent() {
        let manager = manager();
        let raw = serde_json::json!({"stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{"category":"CYBER","explanation":"fixture refusal"}}});
        manager.report_refusal(1, "request-a", raw.clone(), false);
        let first_until = manager.entries.lock()[0].cooldown_until.unwrap();
        manager.report_refusal(1, "request-a", raw.clone(), false);
        assert!(manager.entries.lock()[0].cooldown_until.unwrap() >= first_until);
        {
            let state = manager.refusal_health.lock();
            assert_eq!(state.accounts[&1].raw_count, 2);
            assert_eq!(state.accounts[&1].unique_count, 1);
        }
        {
            let mut state = manager.refusal_health.lock();
            state.accounts.get_mut(&1).unwrap().window_started_at =
                Some(Instant::now() - StdDuration::from_secs(61));
        }
        manager.report_refusal(1, "request-a", raw.clone(), false);
        assert_eq!(manager.refusal_health.lock().accounts[&1].raw_count, 1);
        {
            let mut state = manager.refusal_health.lock();
            state.accounts.clear();
            for id in 2..=(MAX_TRACKED_REFUSALS as u64 + 1) {
                state.accounts.insert(
                    id,
                    RefusalAccountWindow {
                        window_started_at: Some(Instant::now()),
                        ..Default::default()
                    },
                );
            }
        }
        manager.entries.lock()[0].cooldown_until = None;
        manager.report_refusal(1, "request-b", raw, false);
        assert!(manager.entries.lock()[0].cooldown_until.is_some());
        assert_eq!(
            manager.refusal_health.lock().accounts.len(),
            MAX_TRACKED_REFUSALS
        );
    }

    #[test]
    fn refusal_does_not_shorten_existing_cooldown_or_record_success() {
        let manager = manager();
        let until = Instant::now() + StdDuration::from_secs(600);
        {
            let mut entries = manager.entries.lock();
            entries[0].cooldown_until = Some(until);
            entries[0].cooldown_reason = Some("quota_fixture".to_string());
        }
        manager.report_refusal(
            1,
            "request-c",
            serde_json::json!({"stopReason":"CONTENT_FILTERED"}),
            false,
        );
        let entries = manager.entries.lock();
        assert_eq!(entries[0].cooldown_until, Some(until));
        assert_eq!(entries[0].cooldown_reason.as_deref(), Some("quota_fixture"));
        assert_eq!(entries[0].success_count, 0);
    }

    #[test]
    fn refusal_config_is_bounded_and_detail_truncation_preserves_utf8() {
        let config = RefusalProtectionConfig {
            cooldown_seconds: 0,
            raw_detail_max_bytes: usize::MAX,
            ..Default::default()
        }
        .normalized();
        assert_eq!(config.cooldown_seconds, 1);
        assert_eq!(config.raw_detail_max_bytes, 8_192);
        assert_eq!(bounded_detail("中文正文", 7), "中文");
    }
}
