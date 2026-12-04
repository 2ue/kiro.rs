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
}

impl Default for SessionProtectionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            block_on_local_rule: true,
            block_content_filtered_session: true,
            block_cyber_session: true,
            disable_selected_model_account: true,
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
        if self.rules.len() > 64 {
            return Err("请求筛查最多64条规则".into());
        }
        let mut ids = std::collections::HashSet::new();
        if self.rules.iter().map(|r| r.patterns.len()).sum::<usize>() > 64 {
            return Err("最多64条正则表达式".into());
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
                || r.exclusions.len() > 64
                || r.routes.len() > 32
                || r.exempt_key_ids.len() > 128
            {
                return Err(format!("规则 {} 条目过多", r.id));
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
            for pattern in &r.patterns {
                regex::RegexBuilder::new(pattern)
                    .case_insensitive(true)
                    .size_limit(512 * 1024)
                    .dfa_size_limit(512 * 1024)
                    .build()
                    .map_err(|_| format!("规则 {} 正则无效或超出复杂度上限", r.id))?;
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
