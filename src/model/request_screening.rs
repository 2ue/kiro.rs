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

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScreeningMatch {
    #[default]
    Keywords,
    Regex,
    RepeatedRequest,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScreeningScope {
    System,
    CurrentUser,
    UserHistory,
    ToolResults,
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
    pub action: ScreeningAction,
    pub match_type: ScreeningMatch,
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
impl Default for ScreeningRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            category: "custom".into(),
            action: ScreeningAction::Off,
            match_type: ScreeningMatch::Keywords,
            scopes: vec![ScreeningScope::System, ScreeningScope::CurrentUser],
            keyword_groups: vec![],
            patterns: vec![],
            required_user_patterns: vec![],
            required_user_raw_full_match: false,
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
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct RequestScreeningConfig {
    pub rules: Vec<ScreeningRule>,
    pub session_protection: SessionProtectionConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct SessionProtectionConfig {
    pub enabled: bool,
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

impl UpstreamHandlingFeeMode {
    fn is_usd(&self) -> bool {
        *self == Self::Usd
    }
}

fn is_zero_output_tokens(value: &u64) -> bool {
    *value == 0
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
}

impl Default for UpstreamHandlingFeeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            amount_usd: "0".into(),
            mode: UpstreamHandlingFeeMode::Usd,
            output_tokens: 0,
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
        Ok(())
    }

    /// This does not inspect request text or choose a model price.
    pub fn configured_positive(&self) -> bool {
        self.enabled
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
            session_protection: SessionProtectionConfig::default(),
        }
    }
}
impl RequestScreeningConfig {
    pub fn enabled(&self) -> bool {
        self.rules.iter().any(|r| r.action != ScreeningAction::Off)
    }
    pub fn validate(&self) -> Result<(), String> {
        self.session_protection.handling_fee.validate()?;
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
        if self.rules.len() > 64 {
            return Err("请求筛查最多64条规则".into());
        }
        let mut ids = std::collections::HashSet::new();
        if self
            .rules
            .iter()
            .map(|rule| rule.patterns.len())
            .sum::<usize>()
            > 64
        {
            return Err("最多64条正则表达式".into());
        }
        if self
            .rules
            .iter()
            .map(|r| {
                r.patterns.len()
                    + r.required_user_patterns.len()
                    + r.required_sequence.as_ref().map_or(0, |sequence| {
                        sequence
                            .steps
                            .iter()
                            .map(|step| {
                                step.patterns.len()
                                    + step.forbidden_patterns.len()
                                    + step.tool_input_patterns.len()
                            })
                            .sum::<usize>()
                    })
            })
            .sum::<usize>()
            > 96
        {
            return Err("匹配及用户前置条件合计最多96条正则表达式".into());
        }
        let mut bytes = 0;
        if self
            .rules
            .iter()
            .map(|r| r.keyword_groups.iter().map(Vec::len).sum::<usize>())
            .sum::<usize>()
            > 2048
        {
            return Err("关键词总数最多2048个".into());
        }
        for r in &self.rules {
            if let Some(sequence) = &r.required_sequence {
                if r.scopes != vec![ScreeningScope::CurrentUser]
                    || r.match_type == ScreeningMatch::RepeatedRequest
                    || !(2..=8).contains(&sequence.steps.len())
                    || sequence
                        .steps
                        .first()
                        .is_none_or(|step| step.source != ScreeningSequenceSource::User)
                    || sequence.max_messages == 0
                    || sequence.max_messages > 512
                    || sequence.max_gap_messages == 0
                    || sequence.max_gap_messages > 512
                    || sequence.final_gap_messages == 0
                    || sequence.final_gap_messages > 16
                {
                    return Err(format!(
                        "规则 {} 有序证据仅支持当前用户，须2~8步、首步真实用户，最多512条历史及16条末步间隔",
                        r.id
                    ));
                }
                for step in &sequence.steps {
                    if step.patterns.is_empty()
                        || step.patterns.len() > 4
                        || step.forbidden_patterns.len() > 4
                        || (step.source == ScreeningSequenceSource::User
                            && !step.forbidden_patterns.is_empty())
                        || step.tool_input_patterns.len() > 4
                        || step
                            .tool_name
                            .as_ref()
                            .is_some_and(|name| name.is_empty() || name.len() > 80)
                        || (step.source != ScreeningSequenceSource::ToolResult
                            && (step.tool_name.is_some() || !step.tool_input_patterns.is_empty()))
                    {
                        return Err(format!("规则 {} 有序证据步骤格式或条目数量无效", r.id));
                    }
                }
            }
            if r.match_type == ScreeningMatch::RepeatedRequest
                && r.scopes != vec![ScreeningScope::CurrentUser]
            {
                return Err(format!("规则 {} 重复检测仅支持当前用户范围", r.id));
            }
            if r.id.is_empty()
                || r.id.len() > 64
                || !r
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                || !ids.insert(&r.id)
            {
                return Err("规则ID必须唯一且为1~64位字母数字、横线或下划线".into());
            }
            if r.name.trim().is_empty()
                || r.name.len() > 240
                || r.category.len() > 80
                || r.scopes.is_empty()
                || r.scopes.len() > 4
            {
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
            if r.keyword_groups.len() > 16
                || r.patterns.len() > 8
                || r.required_user_patterns.len() > 4
                || r.exclusions.len() > 64
                || r.routes.len() > 32
                || r.exempt_key_ids.len() > 128
            {
                return Err(format!("规则 {} 条目过多", r.id));
            }
            if r.required_user_raw_full_match && r.required_user_patterns.is_empty() {
                return Err(format!(
                    "规则 {} 原始用户全文条件必须配置用户前置正则",
                    r.id
                ));
            }
            for group in &r.keyword_groups {
                if group.is_empty() || group.len() > 1024 {
                    return Err(format!("规则 {} 关键词组必须包含1~1024个词", r.id));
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
                if s.trim().is_empty() || s.len() > 4096 {
                    return Err(format!("规则 {} 存在空项或过长内容", r.id));
                }
                bytes += s.len();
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
        if bytes > 128 * 1024 {
            return Err("请求筛查规则文本总量超过128KiB".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
