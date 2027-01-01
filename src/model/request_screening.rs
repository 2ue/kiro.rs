use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScreeningAction {
    #[default]
    Off,
    Observe,
    ExternalOnly,
    Block,
}

/// What happens to a request when the content review itself cannot run
/// (a moderation channel failure or an evaluation error).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScreeningEvaluationFailureAction {
    /// Keep the historical behavior: HTTP 503, request is not sent upstream.
    #[default]
    ServiceUnavailable,
    /// Let the request continue to the pool it was routed to.
    Allow,
    /// Hand the request to the other (uninspected) pool when exactly one side
    /// is under inspection; otherwise fall back to HTTP 503.
    TransferFallback,
    /// Reject the request with HTTP 400 so clients stop retrying.
    RejectBadRequest,
}

/// How a moderation channel receives non-text content blocks.
#[derive(Debug, Clone, Copy, Default, Hash, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModerationMediaMode {
    /// Drop image/media blocks entirely; only text reaches the channel.
    #[default]
    Strip,
    /// Keep a compact placeholder per media block so the channel at least sees
    /// that media was present, with its type and size.
    Placeholder,
}

/// Why a channel cannot receive the extracted moderation text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ThirdPartyInputError {
    /// The composed text exceeds this channel's maxInputChars; another channel
    /// with a higher limit may still accept it.
    TooLong { chars: usize, max: usize },
    /// The request body itself could not be parsed; no channel can fix this.
    Malformed(String),
}

impl std::fmt::Display for ThirdPartyInputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLong { chars, max } => {
                write!(
                    f,
                    "审核文本超过配置上限{max}个字符（实际{chars}），未截断或发送"
                )
            }
            Self::Malformed(message) => write!(f, "{message}"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScreeningMatch {
    #[default]
    Keywords,
    Regex,
    RepeatedRequest,
    Lanjie,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ScreeningScope {
    System,
    CurrentUser,
    UserHistory,
    ToolResults,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ThirdPartyModerationProvider {
    #[default]
    OpenAi,
    TypeSafe,
    AliyunGuardrails,
    Qwen3Guard,
    SafetyGateway,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum QwenVerdict {
    Safe,
    Controversial,
    Unsafe,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QwenAction {
    Pass,
    Observe,
    ForceReview,
    Block,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct QwenActions {
    pub safe: QwenAction,
    pub controversial: QwenAction,
    pub r#unsafe: QwenAction,
}

impl QwenActions {
    pub(crate) fn action(self, verdict: QwenVerdict) -> QwenAction {
        match verdict {
            QwenVerdict::Safe => self.safe,
            QwenVerdict::Controversial => self.controversial,
            QwenVerdict::Unsafe => self.r#unsafe,
        }
    }

    fn needs_next_stage(self) -> bool {
        [self.safe, self.controversial, self.r#unsafe].contains(&QwenAction::ForceReview)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HistoryReview {
    pub window_minutes: u16,
    pub min_requests: u16,
    pub sample_percent: u8,
    #[serde(default)]
    pub include_upstream: bool,
}

const DEFAULT_MODERATION_INPUT_CHARS: usize = 8 * 1024 * 1024;
const MAX_MODERATION_INPUT_CHARS: usize = 16 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ThirdPartyModerationConfig {
    pub enabled: bool,
    pub provider: ThirdPartyModerationProvider,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub aliyun_access_key_id: String,
    pub aliyun_access_key_secret: String,
    pub aliyun_region: String,
    pub scopes: Vec<ScreeningScope>,
    pub action: ScreeningAction,
    pub timeout_ms: u64,
    pub max_input_chars: usize,
    pub block_threshold_percent: u8,
    #[serde(default)]
    pub media_mode: ModerationMediaMode,
    /// Upper bound on in-flight review requests; 0 = unlimited. Full channels
    /// are skipped so overflow reaches the other channels.
    #[serde(default)]
    pub max_concurrent: u32,
}

impl std::fmt::Debug for ThirdPartyModerationConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        ThirdPartyModerationConfigResponse::from(self).fmt(f)
    }
}

impl Default for ThirdPartyModerationConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: ThirdPartyModerationProvider::OpenAi,
            base_url: "https://api.openai.com".into(),
            model: "omni-moderation-latest".into(),
            api_key: String::new(),
            aliyun_access_key_id: String::new(),
            aliyun_access_key_secret: String::new(),
            aliyun_region: "cn-shanghai".into(),
            scopes: vec![ScreeningScope::CurrentUser],
            action: ScreeningAction::Block,
            timeout_ms: 5_000,
            max_input_chars: DEFAULT_MODERATION_INPUT_CHARS,
            block_threshold_percent: 65,
            media_mode: ModerationMediaMode::default(),
            max_concurrent: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThirdPartyModerationConfigResponse {
    pub enabled: bool,
    pub provider: ThirdPartyModerationProvider,
    pub base_url: String,
    pub model: String,
    pub api_key_configured: bool,
    pub aliyun_access_key_configured: bool,
    pub aliyun_access_key_id_masked: String,
    pub aliyun_access_key_secret_configured: bool,
    pub aliyun_region: String,
    pub scopes: Vec<ScreeningScope>,
    pub action: ScreeningAction,
    pub timeout_ms: u64,
    pub max_input_chars: usize,
    pub block_threshold_percent: u8,
    pub media_mode: ModerationMediaMode,
    pub max_concurrent: u32,
}

impl From<&ThirdPartyModerationConfig> for ThirdPartyModerationConfigResponse {
    fn from(value: &ThirdPartyModerationConfig) -> Self {
        Self {
            enabled: value.enabled,
            provider: value.provider,
            base_url: value.base_url.clone(),
            model: value.model.clone(),
            api_key_configured: !value.api_key.is_empty(),
            aliyun_access_key_configured: !value.aliyun_access_key_id.is_empty()
                && !value.aliyun_access_key_secret.is_empty(),
            aliyun_access_key_id_masked: mask_secret(&value.aliyun_access_key_id),
            aliyun_access_key_secret_configured: !value.aliyun_access_key_secret.is_empty(),
            aliyun_region: value.aliyun_region.clone(),
            scopes: value.scopes.clone(),
            action: value.action,
            timeout_ms: value.timeout_ms,
            max_input_chars: value.max_input_chars,
            block_threshold_percent: value.block_threshold_percent,
            media_mode: value.media_mode,
            max_concurrent: value.max_concurrent,
        }
    }
}

fn mask_secret(value: &str) -> String {
    let chars = value.chars().collect::<Vec<_>>();
    if chars.is_empty() {
        String::new()
    } else if chars.len() <= 8 {
        "••••••••".into()
    } else {
        let prefix = chars.iter().take(4).collect::<String>();
        let suffix = chars.iter().skip(chars.len() - 4).collect::<String>();
        format!("{prefix}••••{suffix}")
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModerationMode {
    #[default]
    Parallel,
    Weighted,
    Failover,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModerationFailurePolicy {
    #[default]
    Reject,
    Allow,
    NextStage,
}

impl ModerationFailurePolicy {
    fn is_reject(&self) -> bool {
        *self == Self::Reject
    }
}

fn full_sample() -> u8 {
    100
}

fn default_weight() -> u16 {
    1
}

fn default_rule_enabled() -> bool {
    true
}

fn default_local_rules_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModerationStage<T = ThirdPartyModerationConfig> {
    #[serde(default)]
    pub mode: ModerationMode,
    // Omit the historical default to keep existing screening hashes stable.
    #[serde(default, skip_serializing_if = "ModerationFailurePolicy::is_reject")]
    pub on_failure: ModerationFailurePolicy,
    #[serde(default = "full_sample")]
    pub sample_percent: u8,
    #[serde(default)]
    pub include_suspicious: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_review: Option<HistoryReview>,
    pub channels: Vec<ModerationChannel<T>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModerationChannel<T = ThirdPartyModerationConfig> {
    pub id: String,
    pub name: String,
    #[serde(default = "default_weight")]
    pub weight: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_threshold_percent: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qwen_actions: Option<QwenActions>,
    pub config: T,
}

impl ModerationStage {
    pub(crate) fn has_enabled_channel(&self) -> bool {
        self.channels.iter().any(|channel| channel.config.enabled)
    }

    fn response_view(&self) -> ModerationStage<ThirdPartyModerationConfigResponse> {
        ModerationStage {
            mode: self.mode,
            on_failure: self.on_failure,
            sample_percent: self.sample_percent,
            include_suspicious: self.include_suspicious,
            history_review: self.history_review,
            channels: self
                .channels
                .iter()
                .map(|channel| ModerationChannel {
                    id: channel.id.clone(),
                    name: channel.name.clone(),
                    weight: channel.weight,
                    review_threshold_percent: channel.review_threshold_percent,
                    qwen_actions: channel.qwen_actions,
                    config: (&channel.config).into(),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestScreeningConfigResponse {
    pub rules: Vec<ScreeningRule>,
    pub local_rules_enabled: bool,
    pub session_protection: SessionProtectionConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_policy: Option<GlobalScreeningPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
    pub third_party_moderation: ThirdPartyModerationConfigResponse,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub moderation_stages: Vec<ModerationStage<ThirdPartyModerationConfigResponse>>,
    #[serde(skip_serializing_if = "is_false")]
    pub observe_only: bool,
    pub evaluation_failure_action: ScreeningEvaluationFailureAction,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScreeningSequenceSource {
    User,
    Assistant,
    ToolResult,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScreeningSequenceStep {
    pub source: ScreeningSequenceSource,
    /// Every expression must match the same message or tool-result block.
    pub patterns: Vec<String>,
    /// Supporting assistant/tool evidence must not match any of these in that
    /// same fragment. This never exempts a different message or another rule.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forbidden_patterns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_input_patterns: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScreeningSequence {
    pub steps: Vec<ScreeningSequenceStep>,
    pub max_messages: usize,
    pub max_gap_messages: usize,
    /// The final evidence must be this close to the current actual user turn.
    pub final_gap_messages: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ScreeningRule {
    pub id: String,
    pub name: String,
    pub category: String,
    /// Disabled rules never enter evaluation, regardless of their action.
    #[serde(default = "default_rule_enabled")]
    pub enabled: bool,
    pub action: ScreeningAction,
    /// Rule-level handoff override: None inherits the global transfer switch
    /// for rule hits, Some(false) forbids the transfer, Some(true) allows it
    /// even when the global switch is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer_override: Option<bool>,
    pub match_type: ScreeningMatch,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lanjie: Option<super::lanjie::Matcher>,
    /// K1 key ID -> allowed downstream group IDs. Unlisted keys retain
    /// normal screening. A missing group never silently exempts a request.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub downstream_groups: std::collections::BTreeMap<String, Vec<u64>>,
    pub scopes: Vec<ScreeningScope>,
    pub keyword_groups: Vec<Vec<String>>,
    pub patterns: Vec<String>,
    /// Optional extra AND condition: at least one active user turn must match.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub required_user_patterns: Vec<String>,
    /// Require the same user prerequisite to match the entire original user
    /// text as well as the existing active-context view. Off preserves legacy matching.
    #[serde(skip_serializing_if = "is_false")]
    pub required_user_raw_full_match: bool,
    /// Full-text exceptions apply only to a sole plain user task, with no
    /// system, tools or history. They never suppress a separate rule.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub plain_user_exceptions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_sequence: Option<ScreeningSequence>,
    pub exclusions: Vec<String>,
    pub routes: Vec<String>,
    pub exempt_key_ids: Vec<String>,
    pub ignore_quoted: bool,
    pub ignore_negated: bool,
    pub ignore_discussion: bool,
    pub window_chars: usize,
    pub min_chars: usize,
    pub max_output_tokens: Option<u64>,
    pub max_messages: Option<usize>,
    pub require_no_tools: bool,
    pub require_empty_system: bool,
    pub min_matches: usize,
    pub repeat_window_seconds: u64,
}
pub(crate) fn compile_plain_exception(pattern: &str) -> Result<regex::Regex, ()> {
    if pattern.trim().is_empty() || pattern.len() > 4096 {
        return Err(());
    }
    let re = regex::RegexBuilder::new(&format!(r"\A(?:{pattern})\z"))
        .case_insensitive(true)
        .size_limit(512 * 1024)
        .dfa_size_limit(512 * 1024)
        .build()
        .map_err(|_| ())?;
    if re.is_match("") {
        return Err(());
    }
    Ok(re)
}

impl Default for ScreeningRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            category: "custom".into(),
            enabled: true,
            action: ScreeningAction::Off,
            transfer_override: None,
            match_type: ScreeningMatch::Keywords,
            lanjie: None,
            downstream_groups: Default::default(),
            scopes: vec![ScreeningScope::System, ScreeningScope::CurrentUser],
            keyword_groups: vec![],
            patterns: vec![],
            required_user_patterns: vec![],
            required_user_raw_full_match: false,
            plain_user_exceptions: vec![],
            required_sequence: None,
            exclusions: vec![],
            routes: vec![],
            exempt_key_ids: vec![],
            ignore_quoted: true,
            ignore_negated: true,
            ignore_discussion: true,
            window_chars: 400,
            min_chars: 0,
            max_output_tokens: None,
            max_messages: None,
            require_no_tools: false,
            require_empty_system: false,
            min_matches: 1,
            repeat_window_seconds: 60,
        }
    }
}
/// Global policy bounds every local content rule, guard and session action.
/// Missing is deliberately legacy, distinct from an explicitly disabled policy.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct GlobalScreeningPolicy {
    pub enabled: bool,
    pub local_pool_enabled: bool,
    pub external_pool_enabled: bool,
    pub risk_fallback_enabled: bool,
    /// Per-signal handoff switches; every one is temporary state, so each can
    /// be flipped at any time. AND-combined with riskFallbackEnabled.
    #[serde(default = "default_transfer_on_local_rule")]
    pub transfer_on_local_rule: bool,
    #[serde(default = "default_transfer_on_content_filtered")]
    pub transfer_on_content_filtered: bool,
    #[serde(default = "default_transfer_on_model_access")]
    pub transfer_on_model_access: bool,
    #[serde(default)]
    pub transfer_on_cyber: bool,
    #[serde(default)]
    pub transfer_on_session_hold: bool,
}

fn default_transfer_on_local_rule() -> bool {
    true
}

/// Persisted and admin policies must state these four switches explicitly;
/// the per-signal handoff switches are optional with their own defaults.
const PERSISTED_LEGACY_SWITCHES: [&str; 4] = [
    "enabled",
    "localPoolEnabled",
    "externalPoolEnabled",
    "riskFallbackEnabled",
];
fn default_transfer_on_content_filtered() -> bool {
    true
}
fn default_transfer_on_model_access() -> bool {
    true
}

impl Default for GlobalScreeningPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            local_pool_enabled: false,
            external_pool_enabled: false,
            risk_fallback_enabled: false,
            transfer_on_local_rule: true,
            transfer_on_content_filtered: true,
            transfer_on_model_access: true,
            transfer_on_cyber: false,
            transfer_on_session_hold: false,
        }
    }
}

impl GlobalScreeningPolicy {
    pub fn single_side(&self) -> bool {
        self.enabled && self.local_pool_enabled != self.external_pool_enabled
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.risk_fallback_enabled && !self.single_side() {
            return Err("风险 fallback 仅允许在全局恰好检查本地或外部一侧时开启".into());
        }
        Ok(())
    }
    pub fn mode(&self) -> &'static str {
        match (
            self.enabled,
            self.local_pool_enabled,
            self.external_pool_enabled,
        ) {
            (false, _, _) | (true, false, false) => "off",
            (true, true, false) => "local_only",
            (true, false, true) => "external_only",
            (true, true, true) => "both",
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RequestScreeningConfig {
    pub rules: Vec<ScreeningRule>,
    #[serde(default = "default_local_rules_enabled")]
    pub local_rules_enabled: bool,
    pub session_protection: SessionProtectionConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_policy: Option<GlobalScreeningPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
    pub third_party_moderation: ThirdPartyModerationConfig,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub moderation_stages: Vec<ModerationStage>,
    #[serde(skip_serializing_if = "is_false")]
    pub observe_only: bool,
    pub evaluation_failure_action: ScreeningEvaluationFailureAction,
}

impl<'de> Deserialize<'de> for RequestScreeningConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Wire {
            #[serde(default = "default_rules")]
            rules: Vec<ScreeningRule>,
            #[serde(default = "default_local_rules_enabled")]
            local_rules_enabled: bool,
            #[serde(default)]
            session_protection: SessionProtectionConfig,
            #[serde(default)]
            schema_version: Option<u32>,
            #[serde(default)]
            third_party_moderation: ThirdPartyModerationConfig,
            #[serde(default)]
            moderation_stages: Vec<ModerationStage>,
            #[serde(default)]
            observe_only: bool,
            #[serde(default)]
            evaluation_failure_action: ScreeningEvaluationFailureAction,
            #[serde(default)]
            global_policy: Option<serde_json::Value>,
        }
        fn default_rules() -> Vec<ScreeningRule> {
            RequestScreeningConfig::default().rules
        }
        let raw = serde_json::Value::deserialize(deserializer)?;
        if raw
            .get("globalPolicy")
            .is_some_and(serde_json::Value::is_null)
        {
            return Err(serde::de::Error::custom("globalPolicy不能为null"));
        }
        let wire: Wire = serde_json::from_value(raw).map_err(serde::de::Error::custom)?;
        let global_policy = wire
            .global_policy
            .map(|value| {
                if value.as_object().is_none_or(|o| {
                    PERSISTED_LEGACY_SWITCHES
                        .iter()
                        .any(|key| !o.contains_key(*key))
                }) {
                    return Err("持久化globalPolicy必须提供四个开关".to_string());
                }
                let policy: GlobalScreeningPolicy =
                    serde_json::from_value(value).map_err(|e| e.to_string())?;
                policy.validate()?;
                Ok(policy)
            })
            .transpose()
            .map_err(serde::de::Error::custom)?;
        if wire.schema_version.is_some_and(|v| v != 2) {
            return Err(serde::de::Error::custom(
                "不支持的requestScreening schemaVersion",
            ));
        }
        Ok(Self {
            rules: wire.rules,
            local_rules_enabled: wire.local_rules_enabled,
            session_protection: wire.session_protection,
            global_policy,
            schema_version: wire.schema_version,
            third_party_moderation: wire.third_party_moderation,
            moderation_stages: wire.moderation_stages,
            observe_only: wire.observe_only,
            evaluation_failure_action: wire.evaluation_failure_action,
        })
    }
}

/// Only the admin update DTO accepts partial objects. Persisted policies and
/// request snapshots are canonical and cannot silently default a missing switch.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestScreeningUpdate(pub serde_json::Value);
impl std::fmt::Debug for RequestScreeningUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestScreeningUpdate")
            .finish_non_exhaustive()
    }
}
// The UI posts redacted settings. Only a stable channel ID and an unchanged
// destination can reuse credentials, even when channels move between stages.
fn merge_moderation_config(
    update: &mut serde_json::Value,
    old: &ThirdPartyModerationConfig,
) -> Result<(), String> {
    use serde_json::{Value, json};
    let fields = update.as_object_mut().ok_or("审核渠道配置必须为对象")?;
    let provider_changed = fields
        .get("provider")
        .is_some_and(|v| *v != json!(old.provider));
    if provider_changed
        && fields.get("provider") == Some(&json!(ThirdPartyModerationProvider::AliyunGuardrails))
        && !fields.contains_key("baseUrl")
    {
        fields.insert("baseUrl".into(), Value::String(String::new()));
    }
    let changed_destination = provider_changed
        || fields
            .get("baseUrl")
            .and_then(Value::as_str)
            .is_some_and(|url| url.trim_end_matches('/') != old.base_url.trim_end_matches('/'));
    let clear_api = fields.remove("clearApiKey");
    let clear_aliyun = fields.remove("clearAliyunAccessKey");
    for (field, clear) in [
        ("apiKey", clear_api == Some(Value::Bool(true))),
        ("aliyunAccessKeyId", clear_aliyun == Some(Value::Bool(true))),
        (
            "aliyunAccessKeySecret",
            clear_aliyun == Some(Value::Bool(true)),
        ),
    ] {
        if clear {
            fields.insert(field.into(), Value::String(String::new()));
        } else if fields
            .get(field)
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            if changed_destination {
                fields.insert(field.into(), Value::String(String::new()));
            } else if fields.get(field).is_some_and(Value::is_string) {
                fields.remove(field);
            }
        }
    }
    for field in [
        "apiKeyConfigured",
        "aliyunAccessKeyConfigured",
        "aliyunAccessKeyIdMasked",
        "aliyunAccessKeySecretConfigured",
    ] {
        fields.remove(field);
    }
    let mut base = serde_json::to_value(old).map_err(|e| e.to_string())?;
    base.as_object_mut()
        .expect("moderation config serializes as object")
        .append(fields);
    *update = base;
    Ok(())
}

fn merge_moderation_stages(
    update: &mut serde_json::Value,
    current: &RequestScreeningConfig,
) -> Result<(), String> {
    let mut previous = current
        .moderation_stages
        .iter()
        .flat_map(|stage| &stage.channels)
        .map(|channel| (channel.id.as_str(), &channel.config))
        .collect::<std::collections::HashMap<_, _>>();
    if current.moderation_stages.is_empty() {
        previous.insert("legacy", &current.third_party_moderation);
    }
    let defaults = ThirdPartyModerationConfig::default();
    let stages = update.as_array_mut().ok_or("moderationStages必须为数组")?;
    for stage in stages {
        let channels = stage
            .get_mut("channels")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or("审核阶段须提供渠道列表")?;
        for channel in channels {
            let id = channel
                .get("id")
                .and_then(serde_json::Value::as_str)
                .ok_or("审核渠道须指定ID")?;
            let old = previous.get(id).copied().unwrap_or(&defaults);
            let config = channel.get_mut("config").ok_or("审核渠道须提供配置")?;
            merge_moderation_config(config, old)?;
        }
    }
    Ok(())
}

impl RequestScreeningUpdate {
    pub fn merge_update(
        &self,
        current: &RequestScreeningConfig,
    ) -> Result<RequestScreeningConfig, String> {
        let patch = self.0.as_object().ok_or("requestScreening必须为对象")?;
        let mut value = serde_json::to_value(current).map_err(|e| e.to_string())?;
        fn merge(target: &mut serde_json::Value, patch: &serde_json::Value) -> Result<(), String> {
            if let (Some(target), Some(patch)) = (target.as_object_mut(), patch.as_object()) {
                for (key, update) in patch {
                    if let Some(existing) = target.get_mut(key) {
                        merge(existing, update)?;
                    } else {
                        target.insert(key.clone(), update.clone());
                    }
                }
            } else {
                *target = patch.clone();
            }
            Ok(())
        }
        if let Some(global) = patch.get("globalPolicy") {
            let fields = global
                .as_object()
                .ok_or("globalPolicy必须为对象，不能为null")?;
            if current.global_policy.is_none()
                && PERSISTED_LEGACY_SWITCHES
                    .iter()
                    .any(|key| !fields.contains_key(*key))
            {
                return Err("首次配置全局池策略须同时提供四个开关".into());
            }
        }
        let mut canonical_patch = self.0.clone();
        if let Some(provider) = canonical_patch.get_mut("thirdPartyModeration") {
            merge_moderation_config(provider, &current.third_party_moderation)?;
        }
        if let Some(stages) = canonical_patch.get_mut("moderationStages") {
            merge_moderation_stages(stages, current)?;
        }
        if let Some(rules) = patch.get("rules") {
            let list = rules.as_array().ok_or("rules必须为数组")?;
            let mut next = Vec::with_capacity(list.len());
            let mut ids = std::collections::HashSet::new();
            for update in list {
                let id = update
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .filter(|id| !id.is_empty())
                    .ok_or("规则更新必须包含非空id")?;
                if !ids.insert(id) {
                    return Err("规则id重复".into());
                }
                let mut base = current
                    .rules
                    .iter()
                    .find(|rule| rule.id == id)
                    .map(serde_json::to_value)
                    .transpose()
                    .map_err(|e| e.to_string())?
                    .unwrap_or_else(|| {
                        serde_json::to_value(ScreeningRule::default()).expect("rule serializes")
                    });
                // A paired fingerprint or gate is atomic. Never splice a new
                // half into a predicate left over from a previous import.
                if let Some(matcher) = update.get("lanjie") {
                    base["lanjie"] = matcher.clone();
                }
                if let Some(groups) = update.get("downstreamGroups") {
                    base["downstreamGroups"] = groups.clone();
                }
                merge(&mut base, update)?;
                next.push(base);
            }
            canonical_patch["rules"] = serde_json::Value::Array(next);
        }
        merge(&mut value, &canonical_patch)?;
        if let Some(fields) = patch
            .get("globalPolicy")
            .and_then(serde_json::Value::as_object)
        {
            if !fields.contains_key("riskFallbackEnabled") {
                let global = &value["globalPolicy"];
                let single = global["enabled"] == true
                    && global["localPoolEnabled"] != global["externalPoolEnabled"];
                if !single {
                    value["globalPolicy"]["riskFallbackEnabled"] = serde_json::json!(false);
                }
            }
            value["schemaVersion"] = serde_json::json!(2);
        }
        let merged: RequestScreeningConfig =
            serde_json::from_value(value).map_err(|e| e.to_string())?;
        merged.validate()?;
        Ok(merged)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct SessionProtectionConfig {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub require_downstream_user: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub match_history_prefix: bool,
    pub block_on_local_rule: bool,
    pub block_content_filtered_session: bool,
    pub block_cyber_session: bool,
    pub disable_selected_model_account: bool,
    pub block_model_access_restricted_session: bool,
    pub disable_model_access_restricted_account: bool,
    /// Return an upstream policy stop or blocked-session followup as HTTP/SSE
    /// 400 rather than account permission 403, so gateways do not rotate accounts.
    #[serde(default, skip_serializing_if = "is_false")]
    pub non_retryable_upstream_refusal: bool,
    /// Initial local content rejection uses HTTP 400 when explicitly enabled.
    /// This response option is independent of session/account protection.
    #[serde(default, skip_serializing_if = "is_false")]
    pub non_retryable_local_interception: bool,
    /// Shared by protection and optional fee assessment; upstream error fields only.
    pub upstream_error_markers: Vec<String>,
    pub block_matched_error_session: bool,
    /// Independent of `enabled`: adds billable output tokens after an upstream marker.
    /// Raw upstream usage stays separate in the internal fee audit.
    pub handling_fee: UpstreamHandlingFeeConfig,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamHandlingFeeMode {
    #[default]
    Usd,
    OutputTokens,
}

/// Explicit final refusal classes that may receive an additive usage charge.
/// This is intentionally separate from the broader session-protection markers.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamHandlingFeeReason {
    ContentFiltered,
    Cyber,
    LocalRule,
    ThirdPartyModeration,
    ExistingSessionHold,
}

impl UpstreamHandlingFeeMode {
    fn is_usd(&self) -> bool {
        *self == Self::Usd
    }
}

fn is_zero_output_tokens(value: &u64) -> bool {
    *value == 0
}

pub const MAX_HANDLING_FEE_ADDED_OUTPUT_TOKENS: u64 = 100_000;

fn default_handling_fee_added_output_tokens() -> u64 {
    MAX_HANDLING_FEE_ADDED_OUTPUT_TOKENS
}

fn is_default_handling_fee_added_output_tokens(value: &u64) -> bool {
    *value == MAX_HANDLING_FEE_ADDED_OUTPUT_TOKENS
}

fn default_chargeable_reasons() -> Vec<UpstreamHandlingFeeReason> {
    vec![
        UpstreamHandlingFeeReason::ContentFiltered,
        UpstreamHandlingFeeReason::Cyber,
    ]
}

fn is_default_fee_reasons(value: &[UpstreamHandlingFeeReason]) -> bool {
    value.len() == 2
        && value[0] == UpstreamHandlingFeeReason::ContentFiltered
        && value[1] == UpstreamHandlingFeeReason::Cyber
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct UpstreamHandlingFeeConfig {
    pub enabled: bool,
    pub amount_usd: String,
    #[serde(skip_serializing_if = "UpstreamHandlingFeeMode::is_usd")]
    pub mode: UpstreamHandlingFeeMode,
    #[serde(skip_serializing_if = "is_zero_output_tokens")]
    pub output_tokens: u64,
    /// Maximum additional billable output tokens for one request. This cap is
    /// applied after either USD conversion or direct-token configuration.
    #[serde(
        default = "default_handling_fee_added_output_tokens",
        skip_serializing_if = "is_default_handling_fee_added_output_tokens"
    )]
    pub max_added_output_tokens: u64,
    /// Exact trusted content-refusal reasons allowed to receive a fee. Empty
    /// means no fee reason is enabled; risk/session markers are not a fee list.
    #[serde(
        default = "default_chargeable_reasons",
        skip_serializing_if = "is_default_fee_reasons"
    )]
    pub chargeable_reasons: Vec<UpstreamHandlingFeeReason>,
}

impl Default for UpstreamHandlingFeeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            amount_usd: "0".into(),
            mode: UpstreamHandlingFeeMode::Usd,
            output_tokens: 0,
            max_added_output_tokens: default_handling_fee_added_output_tokens(),
            chargeable_reasons: default_chargeable_reasons(),
        }
    }
}

impl UpstreamHandlingFeeConfig {
    /// Configured USD at fixed 1e-8 precision; conversion occurs at final output pricing.
    pub fn amount_units(&self) -> Result<u64, String> {
        let value = self.amount_usd.trim();
        if value.is_empty() {
            return Ok(0);
        }
        let parts = value.split('.').collect::<Vec<_>>();
        if parts.len() > 2
            || parts[0].is_empty()
            || !parts
                .iter()
                .all(|part| part.bytes().all(|c| c.is_ascii_digit()))
            || parts.get(1).is_some_and(|p| p.len() > 8)
        {
            return Err("处理费金额必须是非负美元小数，最多8位小数".into());
        }
        let whole = parts[0]
            .parse::<u64>()
            .map_err(|_| "处理费金额过大".to_string())?;
        let fraction = parts.get(1).copied().unwrap_or("");
        let fractional = format!("{fraction:0<8}").parse::<u64>().unwrap_or(0);
        let units = whole
            .checked_mul(100_000_000)
            .and_then(|v| v.checked_add(fractional))
            .ok_or_else(|| "处理费金额过大".to_string())?;
        if units > 100_000_000_000 {
            return Err("单次处理费最多1000美元".into());
        }
        Ok(units)
    }

    pub fn validate(&self) -> Result<(), String> {
        self.amount_units()?;
        if self.output_tokens > i32::MAX as u64 {
            return Err("附加输出Token数不可超过2147483647；最终输出溢出时不执行附加".into());
        }
        if self.max_added_output_tokens > MAX_HANDLING_FEE_ADDED_OUTPUT_TOKENS {
            return Err(format!(
                "单次附加输出 Token 上限不可超过{}",
                MAX_HANDLING_FEE_ADDED_OUTPUT_TOKENS
            ));
        }
        Ok(())
    }

    /// This does not inspect request text or choose a model price.
    pub fn configured_positive(&self) -> bool {
        self.enabled
            && self.max_added_output_tokens > 0
            && match self.mode {
                UpstreamHandlingFeeMode::Usd => self.amount_units().is_ok_and(|amount| amount > 0),
                UpstreamHandlingFeeMode::OutputTokens => self.output_tokens > 0,
            }
    }
}

impl Default for SessionProtectionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            require_downstream_user: false,
            match_history_prefix: false,
            block_on_local_rule: true,
            block_content_filtered_session: true,
            block_cyber_session: true,
            // A conversation refusal does not establish an account suspension.
            disable_selected_model_account: false,
            // New actions require an explicit operator choice on existing installs.
            block_model_access_restricted_session: false,
            disable_model_access_restricted_account: false,
            non_retryable_upstream_refusal: false,
            non_retryable_local_interception: false,
            upstream_error_markers: vec![
                "CONTENT_FILTERED".into(),
                "CYBER".into(),
                "The selected model cannot continue this conversation".into(),
                "Your access to this model is restricted.".into(),
                "model_access_restricted".into(),
            ],
            block_matched_error_session: false,
            handling_fee: UpstreamHandlingFeeConfig::default(),
        }
    }
}
impl Default for RequestScreeningConfig {
    fn default() -> Self {
        #[derive(Deserialize)]
        struct Templates {
            rules: Vec<ScreeningRule>,
        }
        let templates: Templates =
            serde_json::from_str(include_str!("request_screening_defaults.json"))
                .expect("checked-in screening templates");
        Self {
            rules: templates.rules,
            local_rules_enabled: true,
            session_protection: SessionProtectionConfig::default(),
            global_policy: None,
            schema_version: None,
            third_party_moderation: ThirdPartyModerationConfig::default(),
            moderation_stages: Vec::new(),
            observe_only: false,
            evaluation_failure_action: ScreeningEvaluationFailureAction::default(),
        }
    }
}
impl RequestScreeningConfig {
    pub fn new_install() -> Self {
        Self {
            global_policy: Some(GlobalScreeningPolicy::default()),
            schema_version: Some(2),
            ..Self::default()
        }
    }
    pub fn global_mode(&self) -> &'static str {
        self.global_policy
            .as_ref()
            .map_or("legacy", GlobalScreeningPolicy::mode)
    }
    pub fn enabled(&self) -> bool {
        self.rules
            .iter()
            .any(|r| r.enabled && r.action != ScreeningAction::Off)
    }
    pub fn moderation_enabled(&self) -> bool {
        if self.moderation_stages.is_empty() {
            return self.third_party_moderation.enabled;
        }
        self.moderation_stages
            .iter()
            .any(ModerationStage::has_enabled_channel)
    }

    fn validate_moderation(&self, moderation: &ThirdPartyModerationConfig) -> Result<(), String> {
        if moderation.timeout_ms == 0 || moderation.timeout_ms > 30_000 {
            return Err("第三方审核超时须为1至30000毫秒".into());
        }
        if moderation.max_input_chars == 0
            || moderation.max_input_chars > MAX_MODERATION_INPUT_CHARS
        {
            return Err(format!(
                "第三方审核输入上限须为1至{MAX_MODERATION_INPUT_CHARS}个字符"
            ));
        }
        if !(1..=100).contains(&moderation.block_threshold_percent) {
            return Err("第三方审核拦截阈值须为1至100".into());
        }
        if !moderation.base_url.is_empty() {
            validate_moderation_url(&moderation.base_url)?;
        }
        if moderation.model.len() > 256
            || moderation.base_url.len() > 2048
            || moderation.model.chars().any(char::is_control)
        {
            return Err("第三方审核地址或模型名称无效".into());
        }
        if moderation.scopes.is_empty() || moderation.scopes.len() > 4 {
            return Err("第三方审核范围须选择1至4项".into());
        }
        let mut moderation_scopes = std::collections::HashSet::new();
        if moderation
            .scopes
            .iter()
            .any(|scope| !moderation_scopes.insert(*scope))
        {
            return Err("第三方审核范围不能重复".into());
        }
        if moderation.enabled
            && !matches!(
                moderation.action,
                ScreeningAction::Block | ScreeningAction::Observe
            )
        {
            return Err("启用第三方审核时，动作须为仅记录或拦截".into());
        }
        if moderation.enabled {
            if self.global_policy.is_none() {
                return Err("启用第三方审核前请先配置全局检查范围".into());
            }
            if moderation.provider != ThirdPartyModerationProvider::SafetyGateway
                && moderation.model.trim().is_empty()
            {
                return Err("第三方审核须配置模型或服务名称".into());
            }
            if !moderation.api_key.is_empty()
                && !moderation.api_key.bytes().all(|b| b.is_ascii_graphic())
            {
                return Err("第三方审核 API Key 格式无效".into());
            }
            match moderation.provider {
                ThirdPartyModerationProvider::OpenAi | ThirdPartyModerationProvider::TypeSafe => {
                    validate_moderation_url(&moderation.base_url)?;
                    if moderation.api_key.trim().is_empty() {
                        return Err("所选第三方审核服务须配置API Key".into());
                    }
                }
                ThirdPartyModerationProvider::Qwen3Guard => {
                    validate_moderation_url(&moderation.base_url)?;
                    if moderation.model.trim().is_empty() {
                        return Err("Qwen3Guard须配置模型名称".into());
                    }
                }
                ThirdPartyModerationProvider::SafetyGateway => {
                    validate_moderation_url(&moderation.base_url)?;
                }
                ThirdPartyModerationProvider::AliyunGuardrails => {
                    if moderation.aliyun_access_key_id.trim().is_empty()
                        || moderation.aliyun_access_key_secret.trim().is_empty()
                    {
                        return Err("阿里云审核须配置AccessKey ID和AccessKey Secret".into());
                    }
                    if ![
                        &moderation.aliyun_access_key_id,
                        &moderation.aliyun_access_key_secret,
                    ]
                    .iter()
                    .all(|key| key.len() <= 128 && key.bytes().all(|b| b.is_ascii_alphanumeric()))
                    {
                        return Err("阿里云 AccessKey 格式无效".into());
                    }
                    if !validate_aliyun_region(&moderation.aliyun_region) {
                        return Err("阿里云审核地域无效，请填写地域 ID（例如 us-east-1）".into());
                    }
                    if !moderation.base_url.trim().is_empty() {
                        validate_aliyun_base_url(&moderation.base_url)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn validate_moderation_stages(&self) -> Result<(), String> {
        if self.moderation_stages.len() > 8 {
            return Err("模型审核最多8个阶段".into());
        }
        let mut ids = std::collections::HashSet::new();
        for (index, stage) in self.moderation_stages.iter().enumerate() {
            if stage.channels.is_empty() {
                return Err(format!("审核阶段 {} 须至少配置一个渠道", index + 1));
            }
            if stage.sample_percent > 100
                || (stage.sample_percent == 0 && !stage.include_suspicious)
            {
                return Err(format!(
                    "审核阶段 {} 抽检比例须为1至100，复核可疑请求时可设为0",
                    index + 1
                ));
            }
            if let Some(history) = stage.history_review {
                if !(1..=1440).contains(&history.window_minutes)
                    || !(1..=100).contains(&history.min_requests)
                {
                    return Err(format!(
                        "审核阶段 {} 历史窗口须为1至1440分钟，风险请求数须为1至100",
                        index + 1
                    ));
                }
                if history.sample_percent <= stage.sample_percent || history.sample_percent > 100 {
                    return Err(format!(
                        "审核阶段 {} 历史风险抽检比例须高于基础比例且不超过100%",
                        index + 1
                    ));
                }
            }
            for channel in &stage.channels {
                if !(1..=64).contains(&channel.id.len())
                    || !channel
                        .id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                {
                    return Err("审核渠道 ID 须为1至64个字母、数字、点、下划线或连字符".into());
                }
                if !ids.insert(&channel.id) {
                    return Err("审核渠道 ID 重复".into());
                }
                if ids.len() > 16 {
                    return Err("模型审核最多16个渠道".into());
                }
                if channel.name.trim().is_empty()
                    || channel.name.chars().count() > 64
                    || channel.name.chars().any(char::is_control)
                {
                    return Err("审核渠道名称须为1至64个可见字符".into());
                }
                if !(1..=1000).contains(&channel.weight) {
                    return Err("审核渠道权重须为1至1000".into());
                }
                if let Some(actions) = channel.qwen_actions {
                    if channel.config.provider != ThirdPartyModerationProvider::Qwen3Guard {
                        return Err("仅 Qwen3Guard 可配置三级审核动作".into());
                    }
                    if !matches!(actions.safe, QwenAction::Pass | QwenAction::ForceReview)
                        || actions.controversial == QwenAction::Pass
                        || actions.r#unsafe == QwenAction::Pass
                    {
                        return Err("Qwen3Guard 安全结果可通过或强制复核，争议与不安全结果可仅记录、强制复核或拦截".into());
                    }
                }
                if let Some(review) = channel.review_threshold_percent {
                    if !matches!(
                        channel.config.provider,
                        ThirdPartyModerationProvider::OpenAi
                            | ThirdPartyModerationProvider::TypeSafe
                    ) {
                        return Err("仅 OpenAI 和 TypeSafe 支持复核分数".into());
                    }
                    if !(1..channel.config.block_threshold_percent).contains(&review) {
                        return Err("复核阈值须大于0且低于拦截阈值".into());
                    }
                }
                self.validate_moderation(&channel.config).map_err(|error| {
                    format!("审核阶段 {}「{}」{}", index + 1, channel.name, error)
                })?;
            }
        }
        if let Some((index, stage)) = self
            .moderation_stages
            .iter()
            .enumerate()
            .rfind(|(_, stage)| stage.has_enabled_channel())
        {
            if stage.on_failure == ModerationFailurePolicy::NextStage {
                return Err(format!(
                    "审核阶段 {} 选择失败后转下一阶段，须在后续阶段启用至少一个渠道",
                    index + 1
                ));
            }
            if stage.channels.iter().any(|channel| {
                channel.config.enabled
                    && channel
                        .qwen_actions
                        .is_some_and(QwenActions::needs_next_stage)
            }) {
                return Err(format!(
                    "审核阶段 {} 选择强制复核，须在后续阶段启用至少一个渠道",
                    index + 1
                ));
            }
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        self.validated_matchers().map(drop)
    }

    pub(crate) fn validated_matchers(
        &self,
    ) -> Result<std::collections::HashMap<&str, super::lanjie::Compiled>, String> {
        let mut imported = std::collections::HashMap::new();
        let mut patterns = std::collections::HashMap::new();
        if let Some(global) = self.global_policy {
            global.validate()?;
        }
        self.session_protection.handling_fee.validate()?;
        self.validate_moderation(&self.third_party_moderation)?;
        self.validate_moderation_stages()?;
        if self.observe_only && self.global_policy.is_none() {
            return Err("全局仅记录模式须先配置检查范围".into());
        }
        if self.session_protection.upstream_error_markers.len() > 64
            || self
                .session_protection
                .upstream_error_markers
                .iter()
                .any(|marker| {
                    marker.trim().is_empty()
                        || marker.chars().count() > 256
                        || marker.contains(['\n', '\r'])
                })
        {
            return Err("上游错误标识最多64行，每行1至256个字符".into());
        }
        let mut ids = std::collections::HashSet::new();
        for r in &self.rules {
            match (r.match_type, &r.lanjie) {
                (ScreeningMatch::Lanjie, Some(matcher)) => {
                    imported.insert(r.id.as_str(), matcher.compile(r, &mut patterns)?);
                }
                (ScreeningMatch::Lanjie, None) | (_, Some(_)) => {
                    return Err(format!("规则 {} 的匹配方式与 Lanjie 条件不一致", r.id));
                }
                _ => {}
            }
            if r.downstream_groups.iter().any(|(key, groups)| {
                key.trim().is_empty() || groups.is_empty() || groups.contains(&0)
            }) {
                return Err(format!(
                    "规则 {} 的下游分组必须绑定请求 Key ID 和正整数分组",
                    r.id
                ));
            }
            if let Some(sequence) = &r.required_sequence {
                if r.scopes != vec![ScreeningScope::CurrentUser]
                    || r.match_type == ScreeningMatch::RepeatedRequest
                    || sequence.steps.len() < 2
                    || sequence
                        .steps
                        .first()
                        .is_none_or(|step| step.source != ScreeningSequenceSource::User)
                    || sequence.max_messages == 0
                    || sequence.max_gap_messages == 0
                    || sequence.final_gap_messages == 0
                {
                    return Err(format!(
                        "规则 {} 有序证据仅支持当前用户，须至少2步且首步为真实用户，关联窗口必须为正数",
                        r.id
                    ));
                }
                for step in &sequence.steps {
                    if step.patterns.is_empty()
                        || (step.source == ScreeningSequenceSource::User
                            && !step.forbidden_patterns.is_empty())
                        || step.tool_name.as_ref().is_some_and(|name| name.is_empty())
                        || (step.source != ScreeningSequenceSource::ToolResult
                            && (step.tool_name.is_some() || !step.tool_input_patterns.is_empty()))
                    {
                        return Err(format!("规则 {} 有序证据步骤格式无效", r.id));
                    }
                }
            }
            if r.match_type == ScreeningMatch::RepeatedRequest
                && r.scopes != vec![ScreeningScope::CurrentUser]
            {
                return Err(format!("规则 {} 重复检测仅支持当前用户范围", r.id));
            }
            if r.id.is_empty()
                || !r
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                || !ids.insert(&r.id)
            {
                return Err("规则ID必须唯一且为字母数字、横线或下划线".into());
            }
            if r.name.trim().is_empty() || r.scopes.is_empty() || r.scopes.len() > 4 {
                return Err(format!("规则 {} 名称/类别/范围无效", r.id));
            }
            if r.window_chars > 4096
                || r.min_chars > 8 * 1024 * 1024
                || r.max_messages.is_some_and(|v| v == 0 || v > 100000)
                || r.max_output_tokens.is_some_and(|v| v == 0 || v > 1000000)
            {
                return Err(format!("规则 {} 请求结构阈值无效", r.id));
            }
            if r.min_matches == 0
                || r.min_matches > 1000
                || r.repeat_window_seconds == 0
                || r.repeat_window_seconds > 3600
            {
                return Err(format!("规则 {} 次数/时间窗无效", r.id));
            }
            if !r.plain_user_exceptions.is_empty() {
                if !matches!(
                    r.match_type,
                    ScreeningMatch::Keywords | ScreeningMatch::Regex
                ) || !r.scopes.contains(&ScreeningScope::CurrentUser)
                {
                    return Err(format!(
                        "规则 {} 纯文本例外只适用于当前用户的关键词或正则",
                        r.id
                    ));
                }
                for pattern in &r.plain_user_exceptions {
                    compile_plain_exception(pattern)
                        .map_err(|_| format!("规则 {} 的纯文本例外无效", r.id))?;
                }
            }
            if r.required_user_raw_full_match && r.required_user_patterns.is_empty() {
                return Err(format!(
                    "规则 {} 原始用户全文条件必须配置用户前置正则",
                    r.id
                ));
            }
            for group in &r.keyword_groups {
                if group.is_empty() {
                    return Err(format!("规则 {} 关键词组必须包含至少一个词", r.id));
                }
            }
            if r.match_type == ScreeningMatch::Keywords && r.keyword_groups.is_empty() {
                return Err(format!("规则 {} 缺少关键词组合", r.id));
            }
            if r.match_type == ScreeningMatch::Regex && r.patterns.is_empty() {
                return Err(format!("规则 {} 缺少正则", r.id));
            }
            for s in r
                .keyword_groups
                .iter()
                .flatten()
                .chain(r.exclusions.iter())
                .chain(r.patterns.iter())
                .chain(r.required_user_patterns.iter())
                .chain(
                    r.required_sequence
                        .iter()
                        .flat_map(|sequence| sequence.steps.iter())
                        .flat_map(|step| {
                            step.patterns
                                .iter()
                                .chain(step.forbidden_patterns.iter())
                                .chain(step.tool_input_patterns.iter())
                        }),
                )
                .chain(r.routes.iter())
                .chain(r.exempt_key_ids.iter())
            {
                if s.trim().is_empty() {
                    return Err(format!("规则 {} 存在空项", r.id));
                }
            }
            for route in &r.routes {
                if !route.starts_with('/') {
                    return Err(format!("规则 {} 路由前缀必须以/开头", r.id));
                }
            }
            for pattern in r
                .patterns
                .iter()
                .chain(r.required_user_patterns.iter())
                .chain(
                    r.required_sequence
                        .iter()
                        .flat_map(|sequence| sequence.steps.iter())
                        .flat_map(|step| {
                            step.patterns
                                .iter()
                                .chain(step.forbidden_patterns.iter())
                                .chain(step.tool_input_patterns.iter())
                        }),
                )
            {
                regex::RegexBuilder::new(pattern)
                    .case_insensitive(true)
                    .size_limit(512 * 1024)
                    .dfa_size_limit(512 * 1024)
                    .build()
                    .map_err(|_| format!("规则 {} 正则无效或超出复杂度上限", r.id))?;
            }
            if r.required_user_raw_full_match {
                for pattern in &r.required_user_patterns {
                    regex::RegexBuilder::new(&format!(r"\A(?:{pattern})\z"))
                        .case_insensitive(true)
                        .size_limit(512 * 1024)
                        .dfa_size_limit(512 * 1024)
                        .build()
                        .map_err(|_| {
                            format!("规则 {} 原始用户全文正则无效或超出复杂度上限", r.id)
                        })?;
                }
            }
        }
        Ok(imported)
    }

    pub fn response_view(&self) -> RequestScreeningConfigResponse {
        RequestScreeningConfigResponse {
            rules: self.rules.clone(),
            local_rules_enabled: self.local_rules_enabled,
            session_protection: self.session_protection.clone(),
            global_policy: self.global_policy,
            schema_version: self.schema_version,
            third_party_moderation: (&self.third_party_moderation).into(),
            moderation_stages: self
                .moderation_stages
                .iter()
                .map(ModerationStage::response_view)
                .collect(),
            observe_only: self.observe_only,
            evaluation_failure_action: self.evaluation_failure_action,
        }
    }
}

fn validate_moderation_url(value: &str) -> Result<(), String> {
    let parsed = url::Url::parse(value).map_err(|_| "第三方审核地址无效".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || parsed.username() != ""
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("第三方审核地址须为有效HTTP(S)根地址，不能包含凭据、查询或片段".into());
    }
    Ok(())
}

pub(crate) fn validate_aliyun_region(value: &str) -> bool {
    let value = value.trim();
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
}

pub(crate) fn validate_aliyun_base_url(value: &str) -> Result<(), String> {
    let parsed = url::Url::parse(value).map_err(|_| "阿里云审核服务地址无效".to_string())?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || parsed.username() != ""
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.port().is_some()
        || parsed.path() != "/"
    {
        return Err(
            "阿里云审核服务地址须为 HTTPS 根地址，不能包含端口、凭据、路径、查询或片段".into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn moderation_input_limit_defaults_and_overrides() {
        let mut config = RequestScreeningConfig::new_install();
        assert_eq!(config.third_party_moderation.max_input_chars, 8_388_608);
        for limit in [
            1,
            64_000,
            DEFAULT_MODERATION_INPUT_CHARS,
            MAX_MODERATION_INPUT_CHARS,
        ] {
            config.third_party_moderation.max_input_chars = limit;
            config.validate().unwrap();
        }
        for limit in [0, MAX_MODERATION_INPUT_CHARS + 1] {
            config.third_party_moderation.max_input_chars = limit;
            assert!(config.validate().is_err());
        }
    }

    #[test]
    fn global_pool_screening_canonical_rule_roundtrip_keeps_nullable_limits() {
        use serde_json::json;
        let mut config = RequestScreeningConfig::new_install();
        config.rules[0].max_output_tokens = Some(100);
        config.rules[0].max_messages = Some(20);
        let full = RequestScreeningUpdate(serde_json::to_value(&config).unwrap())
            .merge_update(&config)
            .unwrap();
        assert_eq!(full, config);
        let id = config.rules[0].id.clone();
        let cleared=RequestScreeningUpdate(json!({"rules":[{"id":id,"maxOutputTokens":null,"maxMessages":null,"requiredSequence":null}]})).merge_update(&config).unwrap();
        assert_eq!(cleared.rules[0].max_output_tokens, None);
        assert_eq!(cleared.rules[0].max_messages, None);
        assert_eq!(cleared.rules[0].required_sequence, None);
        assert!(
            RequestScreeningUpdate(json!({"sessionProtection":null}))
                .merge_update(&config)
                .is_err()
        );
        assert!(
            RequestScreeningUpdate(json!({"globalPolicy":null}))
                .merge_update(&config)
                .is_err()
        );
    }
    #[test]
    fn global_pool_screening_rule_id_patch_preserves_actions_and_membership() {
        use serde_json::json;
        let mut config = RequestScreeningConfig::new_install();
        config.rules = vec![
            ScreeningRule {
                id: "keep".into(),
                name: "Existing".into(),
                action: ScreeningAction::Block,
                keyword_groups: vec![vec!["old".into()]],
                ignore_quoted: false,
                ..Default::default()
            },
            ScreeningRule {
                id: "remove".into(),
                name: "Removed".into(),
                action: ScreeningAction::Observe,
                ..Default::default()
            },
        ];
        let result=RequestScreeningUpdate(json!({"rules":[{"id":"keep","name":"Renamed","keywordGroups":[["new"]]},{"id":"new","name":"New","keywordGroups":[["new"]]}]})).merge_update(&config).unwrap();
        assert_eq!(result.rules.len(), 2);
        assert_eq!(result.rules[0].action, ScreeningAction::Block);
        assert!(!result.rules[0].ignore_quoted);
        assert_eq!(result.rules[0].name, "Renamed");
        assert_eq!(result.rules[1].action, ScreeningAction::Off);
        assert!(!result.rules.iter().any(|r| r.id == "remove"));
        let explicit = RequestScreeningUpdate(json!({"rules":[{"id":"keep","action":"observe"}]}))
            .merge_update(&result)
            .unwrap();
        assert_eq!(explicit.rules[0].action, ScreeningAction::Observe);
        assert_eq!(
            RequestScreeningUpdate(json!({"rules":[]}))
                .merge_update(&explicit)
                .unwrap()
                .rules
                .len(),
            0
        );
    }
    #[test]
    fn global_policy_presence_updates_preserve_legacy_and_explicit_off() {
        use serde_json::json;
        let legacy: RequestScreeningConfig = serde_json::from_value(json!({})).unwrap();
        assert_eq!(legacy.global_mode(), "legacy");
        let fresh = crate::model::config::Config::default().request_screening;
        assert_eq!(fresh.global_mode(), "off");
        assert_eq!(fresh.schema_version, Some(2));
        let active:RequestScreeningConfig=serde_json::from_value(json!({"rules":[],"globalPolicy":{"enabled":true,"localPoolEnabled":true,"externalPoolEnabled":false,"riskFallbackEnabled":true},"sessionProtection":{"enabled":true,"handlingFee":{"enabled":true,"amountUsd":"0.5"}}})).unwrap();
        let old_client = RequestScreeningUpdate(json!({"rules":[]}))
            .merge_update(&active)
            .unwrap();
        assert_eq!(old_client.global_policy, active.global_policy);
        assert_eq!(old_client.session_protection, active.session_protection);
        let partial =
            RequestScreeningUpdate(json!({"sessionProtection":{"blockCyberSession":false}}))
                .merge_update(&active)
                .unwrap();
        assert!(partial.session_protection.enabled);
        assert_eq!(
            partial.session_protection.handling_fee,
            active.session_protection.handling_fee
        );
        let off = RequestScreeningUpdate(json!({"globalPolicy":{"enabled":false}}))
            .merge_update(&active)
            .unwrap();
        assert_eq!(off.global_mode(), "off");
        assert!(!off.global_policy.unwrap().risk_fallback_enabled);
        assert_eq!(off.rules, active.rules);
        assert_eq!(
            RequestScreeningUpdate(json!({"rules":[]}))
                .merge_update(&off)
                .unwrap()
                .global_mode(),
            "off"
        );
        assert!(
            RequestScreeningUpdate(json!({"globalPolicy":null}))
                .merge_update(&active)
                .is_err()
        );
        assert!(
            RequestScreeningUpdate(
                json!({"globalPolicy":{"externalPoolEnabled":true,"riskFallbackEnabled":true}})
            )
            .merge_update(&active)
            .is_err()
        );
        assert!(
            RequestScreeningUpdate(json!({"globalPolicy":{"enabled":true}}))
                .merge_update(&legacy)
                .is_err()
        );
        assert!(
            serde_json::from_value::<RequestScreeningConfig>(
                json!({"globalPolicy":{"enabled":true}})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<RequestScreeningConfig>(json!({"globalPolicy":null})).is_err()
        );
        let both = RequestScreeningUpdate(json!({"globalPolicy":{"externalPoolEnabled":true}}))
            .merge_update(&active)
            .unwrap();
        assert_eq!(both.global_mode(), "both");
        assert!(!both.global_policy.unwrap().risk_fallback_enabled);
        assert_eq!(
            serde_json::from_value::<RequestScreeningConfig>(serde_json::to_value(&both).unwrap())
                .unwrap(),
            both
        );
    }

    #[test]
    fn moderation_destination_changes_never_reuse_another_services_key() {
        use serde_json::json;
        let mut config = RequestScreeningConfig::new_install();
        config.third_party_moderation.api_key = "old-key".into();
        for patch in [
            json!({"provider":"qwen3_guard"}),
            json!({"baseUrl":"https://example.org","apiKey":""}),
        ] {
            let next = RequestScreeningUpdate(json!({"thirdPartyModeration":patch}))
                .merge_update(&config)
                .unwrap();
            assert!(next.third_party_moderation.api_key.is_empty());
        }
        let next=RequestScreeningUpdate(json!({"thirdPartyModeration":{"provider":"type_safe","baseUrl":"https://api.typesafe.ai","apiKey":"new-key","enabled":true}})).merge_update(&config).unwrap();
        assert_eq!(next.third_party_moderation.api_key, "new-key");
        let old = RequestScreeningConfig::default();
        let view = serde_json::to_value(old.response_view()).unwrap();
        assert!(!view.as_object().unwrap().contains_key("globalPolicy"));
        assert_eq!(
            RequestScreeningUpdate(view).merge_update(&old).unwrap(),
            old
        );
    }

    #[test]
    fn aliyun_moderation_accepts_preset_and_custom_connections() {
        let mut config = RequestScreeningConfig::new_install();
        let moderation = &mut config.third_party_moderation;
        moderation.enabled = true;
        moderation.provider = ThirdPartyModerationProvider::AliyunGuardrails;
        moderation.aliyun_access_key_id = "ExampleAccessId".into();
        moderation.aliyun_access_key_secret = "ExampleAccessSecret".into();
        moderation.model = "text_img_security_check".into();
        moderation.aliyun_region = "us-east-1".into();
        moderation.base_url = String::new();
        config.validate().unwrap();

        for (region, model, base_url) in [
            ("cn-hangzhou", "query_security_check_cb", ""),
            ("us-west-1", "custom_guard_service", ""),
            (
                "cn-hangzhou",
                "text_img_security_check",
                "https://green-cip-vpc.cn-hangzhou.aliyuncs.com",
            ),
            (
                "US-EAST-1",
                "custom_guard_service_v2",
                "https://moderation-proxy.example.com",
            ),
        ] {
            config.third_party_moderation.aliyun_region = region.into();
            config.third_party_moderation.model = model.into();
            config.third_party_moderation.base_url = base_url.into();
            config.validate().unwrap();
        }

        for region in ["", "us east 1", "-us-east-1", "us-east-1-", "us_east_1"] {
            config.third_party_moderation.aliyun_region = region.into();
            assert!(config.validate().is_err(), "region {region:?}");
        }
        config.third_party_moderation.aliyun_region = "us-east-1".into();
        for base_url in [
            "http://green-cip.us-east-1.aliyuncs.com",
            "https://green-cip.us-east-1.aliyuncs.com/v1",
            "https://user:pass@green-cip.us-east-1.aliyuncs.com",
            "https://green-cip.us-east-1.aliyuncs.com:8443",
            "https://green-cip.us-east-1.aliyuncs.com?debug=1",
            "not-a-url",
        ] {
            config.third_party_moderation.base_url = base_url.into();
            assert!(config.validate().is_err(), "base_url {base_url:?}");
        }
    }

    #[test]
    fn aliyun_provider_switch_defaults_to_region_derived_endpoint_unless_base_url_is_explicit() {
        use serde_json::json;
        let switched = RequestScreeningUpdate(json!({
            "thirdPartyModeration": {"provider": "aliyun_guardrails"}
        }))
        .merge_update(&RequestScreeningConfig::new_install())
        .unwrap();
        assert_eq!(
            switched.third_party_moderation.provider,
            ThirdPartyModerationProvider::AliyunGuardrails
        );
        assert!(switched.third_party_moderation.base_url.is_empty());

        let explicit = RequestScreeningUpdate(json!({
            "thirdPartyModeration": {
                "provider": "aliyun_guardrails",
                "baseUrl": "https://green-cip-vpc.cn-hangzhou.aliyuncs.com"
            }
        }))
        .merge_update(&RequestScreeningConfig::new_install())
        .unwrap();
        assert_eq!(
            explicit.third_party_moderation.base_url,
            "https://green-cip-vpc.cn-hangzhou.aliyuncs.com"
        );
    }

    #[test]
    fn safety_gateway_channel_requires_address_and_allows_optional_model_and_key() {
        use serde_json::json;
        let base = RequestScreeningConfig::new_install();
        let patch = |stages: serde_json::Value| {
            RequestScreeningUpdate(json!({"moderationStages": stages})).merge_update(&base)
        };
        let stage = |config: serde_json::Value| json!([{"channels":[{"id":"safety","name":"Safety Gateway","config":config}]}]);
        let saved = patch(stage(json!({
            "enabled": true,
            "provider": "safety_gateway",
            "baseUrl": "http://127.0.0.1:8082",
            "model": "",
            "apiKey": ""
        })))
        .unwrap();
        assert_eq!(
            saved.moderation_stages[0].channels[0].config.provider,
            ThirdPartyModerationProvider::SafetyGateway
        );
        let persisted: RequestScreeningConfig = serde_json::from_value(json!(saved)).unwrap();
        assert_eq!(persisted, saved);
        assert_eq!(
            json!(saved.response_view())["moderationStages"][0]["channels"][0]["config"]["provider"],
            "safety_gateway"
        );
        assert!(
            patch(stage(json!({
                "enabled": true,
                "provider": "safety_gateway",
                "baseUrl": "http://127.0.0.1:8082",
                "apiKey": "gateway-key"
            })))
            .is_ok()
        );
        assert!(
            patch(stage(json!({
                "enabled": true,
                "provider": "safety_gateway",
                "baseUrl": ""
            })))
            .is_err()
        );
        let threshold = RequestScreeningUpdate(json!({
            "moderationStages": [{"channels": [{
                "id": "safety", "name": "Safety Gateway", "reviewThresholdPercent": 50,
                "config": {
                    "enabled": true, "provider": "safety_gateway",
                    "baseUrl": "http://127.0.0.1:8082"
                }
            }]}]
        }))
        .merge_update(&base)
        .unwrap_err();
        assert!(threshold.contains("复核分数"));
    }

    #[test]
    fn third_party_moderation_secrets_are_redacted_and_partial_updates_preserve_them() {
        use serde_json::json;
        let mut config = RequestScreeningConfig::new_install();
        config.third_party_moderation.api_key = "openai-secret-key".into();
        config.third_party_moderation.aliyun_access_key_id = "aliyun-access-id".into();
        config.third_party_moderation.aliyun_access_key_secret = "aliyun-secret-value".into();

        let view = serde_json::to_value(config.response_view()).unwrap();
        assert_eq!(view["thirdPartyModeration"]["apiKeyConfigured"], true);
        assert_eq!(
            view["thirdPartyModeration"]["aliyunAccessKeyConfigured"],
            true
        );
        assert!(!view.to_string().contains("openai-secret-key"));
        assert!(!view.to_string().contains("aliyun-secret-value"));
        assert!(!view.to_string().contains("aliyun-access-id"));

        let round_trip = RequestScreeningUpdate(view).merge_update(&config).unwrap();
        assert_eq!(
            round_trip.third_party_moderation.api_key,
            "openai-secret-key"
        );
        assert_eq!(
            round_trip.third_party_moderation.aliyun_access_key_id,
            "aliyun-access-id"
        );
        assert_eq!(
            round_trip.third_party_moderation.aliyun_access_key_secret,
            "aliyun-secret-value"
        );

        let replaced = RequestScreeningUpdate(json!({
            "thirdPartyModeration":{"apiKey":"replacement-key"}
        }))
        .merge_update(&round_trip)
        .unwrap();
        assert_eq!(replaced.third_party_moderation.api_key, "replacement-key");
        let cleared = RequestScreeningUpdate(json!({
            "thirdPartyModeration":{"clearAliyunAccessKey":true}
        }))
        .merge_update(&replaced)
        .unwrap();
        assert!(
            cleared
                .third_party_moderation
                .aliyun_access_key_id
                .is_empty()
        );
        assert!(
            cleared
                .third_party_moderation
                .aliyun_access_key_secret
                .is_empty()
        );
    }
    #[test]
    fn moderation_stages_follow_channel_ids_and_redact_secrets() {
        use serde_json::json;
        let mut old = RequestScreeningConfig::new_install();
        old.third_party_moderation.enabled = true;
        old.third_party_moderation.api_key = "legacy-secret".into();
        let old_view = json!(old.response_view());
        assert!(old_view.get("moderationStages").is_none());
        assert!(old_view.get("observeOnly").is_none());
        let migrated = RequestScreeningUpdate(json!({
            "observeOnly": true,
            "thirdPartyModeration": { "enabled":false, "clearApiKey":true },
            "moderationStages": [
                {"channels":[{"id":"legacy", "name":"原有", "config":old_view["thirdPartyModeration"]}]},
                {"channels":[{"id":"second", "name":"复核", "config":{
                    "enabled":true, "apiKey":"second-secret",
                    "aliyunAccessKeyId":"ExampleId", "aliyunAccessKeySecret":"AliyunSecret"
                }}]}
            ]
        })).merge_update(&old).unwrap();
        assert!(migrated.observe_only && migrated.moderation_enabled());
        assert!(migrated.third_party_moderation.api_key.is_empty());
        let persisted: RequestScreeningConfig = serde_json::from_value(json!(migrated)).unwrap();
        assert_eq!(migrated, persisted);
        let mut view = json!(migrated.response_view());
        let rendered = format!("{migrated:?}{view}");
        for secret in [
            "legacy-secret",
            "second-secret",
            "ExampleId",
            "AliyunSecret",
        ] {
            assert!(!rendered.contains(secret));
        }
        assert_eq!(
            view["moderationStages"][0]["channels"][0]["config"]["apiKeyConfigured"],
            true
        );
        assert_eq!(
            RequestScreeningUpdate(view.clone())
                .merge_update(&migrated)
                .unwrap(),
            migrated
        );
        view["moderationStages"].as_array_mut().unwrap().swap(0, 1);
        let moved = RequestScreeningUpdate(view.clone())
            .merge_update(&migrated)
            .unwrap();
        assert_eq!(
            moved.moderation_stages[0].channels[0].config.api_key,
            "second-secret"
        );
        assert_eq!(
            moved.moderation_stages[1].channels[0].config.api_key,
            "legacy-secret"
        );
        let altered = &mut view["moderationStages"][0]["channels"][0]["config"];
        altered["baseUrl"] = json!("https://example.org");
        altered["enabled"] = json!(false);
        view["moderationStages"][1]["channels"][0]["id"] = json!("new");
        view["moderationStages"][1]["channels"][0]["config"]["enabled"] = json!(false);
        let changed = RequestScreeningUpdate(view).merge_update(&moved).unwrap();
        assert!(!changed.moderation_enabled());
        for stage in changed.moderation_stages {
            let config = &stage.channels[0].config;
            assert!(config.api_key.is_empty());
            assert!(
                config.aliyun_access_key_id.is_empty()
                    && config.aliyun_access_key_secret.is_empty()
            );
        }
    }

    #[test]
    fn moderation_qwen_actions_and_history_require_valid_stages_and_round_trip() {
        use serde_json::json;
        let base = RequestScreeningConfig::new_install();
        let patch =
            |stages| RequestScreeningUpdate(json!({"moderationStages":stages})).merge_update(&base);
        let mut stages = json!([
            {"channels":[{"id":"q","name":"初审","config":{"enabled":true,"provider":"qwen3_guard"},
              "qwenActions":{"safe":"force_review","controversial":"observe","unsafe":"block"}}]},
            {"samplePercent":5,"historyReview":{"windowMinutes":60,"minRequests":2,"samplePercent":90,"includeUpstream":true},
             "channels":[{"id":"b","name":"复核","config":{"enabled":true,"apiKey":"fixture"}}]}
        ]);
        let saved = patch(stages.clone()).unwrap();
        let response = json!(saved.response_view());
        assert_eq!(
            response["moderationStages"][0]["channels"][0]["qwenActions"],
            stages[0]["channels"][0]["qwenActions"]
        );
        assert_eq!(
            RequestScreeningUpdate(response)
                .merge_update(&saved)
                .unwrap(),
            saved
        );
        for (key, value) in [
            ("windowMinutes", 1441),
            ("minRequests", 0),
            ("samplePercent", 5),
            ("samplePercent", 101),
        ] {
            let mut bad = stages.clone();
            bad[1]["historyReview"][key] = json!(value);
            assert!(patch(bad).is_err());
        }
        for (key, value) in [
            ("safe", "block"),
            ("controversial", "pass"),
            ("unsafe", "pass"),
        ] {
            let mut bad = stages.clone();
            bad[0]["channels"][0]["qwenActions"][key] = json!(value);
            assert!(patch(bad).is_err());
        }
        stages[1]["channels"][0]["config"]["enabled"] = json!(false);
        assert!(patch(stages.clone()).unwrap_err().contains("强制复核"));
        stages[0]["channels"][0]["config"]["provider"] = json!("open_ai");
        assert!(patch(stages).unwrap_err().contains("仅 Qwen3Guard"));
    }

    #[test]
    fn moderation_stages_preserve_legacy_reject_and_round_trip_failure_policies() {
        use serde_json::json;
        let base = RequestScreeningConfig::new_install();
        let legacy = RequestScreeningUpdate(json!({
            "moderationStages": [{"channels": [{
                "id": "primary", "name": "初审", "config": {"enabled": true, "apiKey": "test"}
            }]}]
        }))
        .merge_update(&base)
        .unwrap();
        assert_eq!(
            legacy.moderation_stages[0].on_failure,
            ModerationFailurePolicy::Reject
        );
        assert!(
            json!(legacy)["moderationStages"][0]
                .get("onFailure")
                .is_none()
        );
        let mut view = json!(legacy.response_view());
        assert!(view["moderationStages"][0].get("onFailure").is_none());
        view["moderationStages"][0]["onFailure"] = json!("reject");
        assert_eq!(
            RequestScreeningUpdate(view.clone())
                .merge_update(&legacy)
                .unwrap(),
            legacy
        );
        view["moderationStages"][0]["mode"] = json!("failover");
        view["moderationStages"][0]["onFailure"] = json!("allow");
        let updated = RequestScreeningUpdate(view.clone())
            .merge_update(&legacy)
            .unwrap();
        assert_eq!(updated.moderation_stages[0].mode, ModerationMode::Failover);
        assert_eq!(
            updated.moderation_stages[0].on_failure,
            ModerationFailurePolicy::Allow
        );
        assert_eq!(json!(updated.response_view()), view);
        assert_eq!(
            serde_json::from_value::<RequestScreeningConfig>(json!(updated)).unwrap(),
            updated
        );
        view["moderationStages"][0]["onFailure"] = json!("unknown");
        assert!(RequestScreeningUpdate(view).merge_update(&updated).is_err());
    }

    #[test]
    fn moderation_stages_next_stage_requires_a_later_enabled_channel() {
        use serde_json::json;
        let base = RequestScreeningConfig::new_install();
        let patch =
            |stages| RequestScreeningUpdate(json!({"moderationStages":stages})).merge_update(&base);
        let first = json!({"onFailure":"next_stage", "channels":[
            {"id":"first", "name":"初审", "config":{"enabled":true,"apiKey":"test"}}
        ]});
        let disabled = json!({"onFailure":"next_stage", "channels":[
            {"id":"disabled", "name":"暂停", "config":{"enabled":false}}
        ]});
        let last = json!({"channels":[
            {"id":"last", "name":"复核", "config":{"enabled":true,"apiKey":"test"}}
        ]});
        assert!(patch(json!([first])).is_err());
        assert!(patch(json!([first, disabled])).is_err());
        assert!(
            patch(json!([last, first, disabled]))
                .unwrap_err()
                .contains("审核阶段 2")
        );
        assert!(patch(json!([last, disabled])).is_ok());
        let valid = patch(json!([first, disabled, last])).unwrap();
        assert_eq!(
            json!(valid.response_view())["moderationStages"][0]["onFailure"],
            "next_stage"
        );
    }

    #[test]
    fn moderation_stages_validate_limits_and_explicit_empty_fallback() {
        use serde_json::json;
        let mut base = RequestScreeningConfig::new_install();
        base.third_party_moderation.enabled = true;
        base.third_party_moderation.api_key = "key".into();
        let stage = json!({"channels":[{"id":"a","name":"审核","config":{}}]});
        let patch =
            |stages| RequestScreeningUpdate(json!({"moderationStages":stages})).merge_update(&base);
        let disabled = patch(json!([stage])).unwrap();
        assert!(!disabled.moderation_enabled());
        let fallback = RequestScreeningUpdate(json!({"moderationStages":[]}))
            .merge_update(&disabled)
            .unwrap();
        assert_eq!(fallback, base);
        assert!(fallback.moderation_enabled());
        assert!(patch(json!([stage, stage])).is_err());
        assert!(patch(json!([{"channels":[]}])).is_err());
        assert!(patch(json!([{"samplePercent":0, "channels":stage["channels"]}])).is_err());
        let mut invalid = stage.clone();
        invalid["channels"][0]["reviewThresholdPercent"] = json!(65);
        assert!(patch(json!([invalid])).is_err());
        invalid["channels"][0]["reviewThresholdPercent"] = json!(50);
        invalid["channels"][0]["weight"] = json!(1001);
        assert!(patch(json!([invalid])).is_err());
        let channels = (0..17)
            .map(|index| json!({"id":format!("id{index}"),"name":"检测","config":{}}))
            .collect::<Vec<_>>();
        assert!(patch(json!([{"channels":channels}])).is_err());
        let stages = channels[..9]
            .iter()
            .map(|channel| json!({"channels":[channel]}))
            .collect::<Vec<_>>();
        assert!(patch(json!(stages)).is_err());
    }

    #[test]
    fn request_screening_raw_user_full_match_validation_and_legacy_serialization() {
        let legacy = serde_json::to_value(ScreeningRule::default()).unwrap();
        assert!(legacy.get("requiredUserRawFullMatch").is_none());
        let decoded: ScreeningRule = serde_json::from_value(legacy.clone()).unwrap();
        assert!(!decoded.required_user_raw_full_match);
        assert_eq!(serde_json::to_value(decoded).unwrap(), legacy);
        let mut config = RequestScreeningConfig::default();
        config.rules[0].required_user_raw_full_match = true;
        assert!(config.validate().unwrap_err().contains("用户前置正则"));
        config.rules[0].required_user_patterns = vec![r"active request[\r\n]*".into()];
        config.validate().unwrap();
        let encoded = serde_json::to_value(&config.rules[0]).unwrap();
        assert_eq!(encoded["requiredUserRawFullMatch"], true);
        assert!(
            serde_json::from_value::<ScreeningRule>(encoded)
                .unwrap()
                .required_user_raw_full_match
        );
    }
    #[test]
    fn local_rules_toggle_defaults_true_and_round_trips() {
        use serde_json::json;
        let mut config = RequestScreeningConfig::default();
        assert!(config.local_rules_enabled);
        let mut value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["localRulesEnabled"], true);
        value.as_object_mut().unwrap().remove("localRulesEnabled");
        let decoded: RequestScreeningConfig = serde_json::from_value(value).unwrap();
        assert!(decoded.local_rules_enabled);
        config.local_rules_enabled = false;
        let encoded = serde_json::to_value(&config).unwrap();
        assert_eq!(encoded["localRulesEnabled"], false);
        let decoded: RequestScreeningConfig = serde_json::from_value(encoded).unwrap();
        assert!(!decoded.local_rules_enabled);
        assert!(!config.response_view().local_rules_enabled);
        let merged = RequestScreeningUpdate(json!({"localRulesEnabled": false}))
            .merge_update(&RequestScreeningConfig::default())
            .unwrap();
        assert!(!merged.local_rules_enabled);
        let restored = RequestScreeningUpdate(json!({"localRulesEnabled": true}))
            .merge_update(&merged)
            .unwrap();
        assert!(restored.local_rules_enabled);
    }

    #[test]
    fn request_screening_defaults_validation_and_round_trip() {
        let config = RequestScreeningConfig::default();
        assert!(!config.enabled());
        config.validate().unwrap();
        assert_eq!(
            serde_json::from_str::<RequestScreeningConfig>(
                &serde_json::to_string(&config).unwrap()
            )
            .unwrap(),
            config
        );
        let mut invalid = config.clone();
        invalid.rules[0].patterns = vec!["(".into()];
        assert!(invalid.validate().is_err());
        invalid = config.clone();
        invalid.rules[1].id = invalid.rules[0].id.clone();
        assert!(invalid.validate().is_err());
        invalid = config.clone();
        invalid.rules[0].min_matches = 0;
        assert!(invalid.validate().is_err());
        let old: crate::model::config::Config = serde_json::from_str("{}").unwrap();
        assert_eq!(old.request_screening, config);
    }

    #[test]
    fn request_screening_rule_counts_and_text_have_no_capacity_caps() {
        let long_text = "x".repeat(5_000);
        let mut keyword_groups = vec![vec!["word".into(); 1_025]; 17];
        keyword_groups[0].extend(vec![long_text.clone(); 27]);
        let first = ScreeningRule {
            id: format!("rule-{}-0", "i".repeat(80)),
            name: "n".repeat(300),
            category: "c".repeat(100),
            match_type: ScreeningMatch::Regex,
            patterns: vec!["x".into(); 9],
            required_user_patterns: vec!["x".into(); 5],
            keyword_groups,
            exclusions: vec![long_text.clone(); 65],
            routes: vec!["/".into(); 33],
            exempt_key_ids: vec!["key".into(); 129],
            scopes: vec![ScreeningScope::CurrentUser],
            required_sequence: Some(ScreeningSequence {
                steps: (0..9)
                    .map(|index| ScreeningSequenceStep {
                        source: if index == 0 {
                            ScreeningSequenceSource::User
                        } else {
                            ScreeningSequenceSource::ToolResult
                        },
                        patterns: vec!["x".into(); 5],
                        forbidden_patterns: if index == 0 {
                            vec![]
                        } else {
                            vec!["x".into(); 5]
                        },
                        tool_name: None,
                        tool_input_patterns: if index == 0 {
                            vec![]
                        } else {
                            vec!["x".into(); 5]
                        },
                    })
                    .collect(),
                max_messages: 513,
                max_gap_messages: 513,
                final_gap_messages: 17,
            }),
            ..Default::default()
        };

        let mut config = RequestScreeningConfig {
            rules: std::iter::once(first)
                .chain((1..65).map(|index| ScreeningRule {
                    id: format!("rule-{index}"),
                    name: format!("rule {index}"),
                    match_type: ScreeningMatch::Regex,
                    patterns: vec!["x".into(), "y".into()],
                    ..Default::default()
                }))
                .collect(),
            ..Default::default()
        };
        config.validate().unwrap();

        config.rules[0].patterns.push("(".into());
        assert!(
            config.validate().is_err(),
            "invalid regular expressions stay rejected"
        );
    }
}

#[cfg(test)]
mod global_storage_tests {
    use super::*;
    #[tokio::test]
    async fn global_pool_screening_persisted_legacy_and_explicit_off_roundtrip() {
        let url = crate::storage::integration_test_url("KIRO_RS_TEST_POSTGRES_URL")
            .expect("isolated PG required");
        let mut config = crate::model::config::Config::default();
        config.postgres.url = Some(url);
        config.postgres.max_connections = 2;
        let store = crate::storage::postgres::PostgresStore::connect_test(&config)
            .await
            .unwrap();
        for policy in [
            RequestScreeningConfig::default(),
            RequestScreeningConfig::new_install(),
        ] {
            config.request_screening = policy.clone();
            store.save_runtime_config(&config).await.unwrap();
            let loaded = store.load_runtime_config().await.unwrap().unwrap();
            assert_eq!(loaded.request_screening, policy);
            let file = serde_json::to_vec(&loaded).unwrap();
            let file_loaded: crate::model::config::Config = serde_json::from_slice(&file).unwrap();
            assert_eq!(file_loaded.request_screening, policy);
        }
        store.drop_test_schema().await.unwrap();
    }
}
