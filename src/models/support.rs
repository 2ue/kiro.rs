use crate::common::contracts::models::ModelMappingMode;
use crate::config::ModelMappingRule;
use crate::models::id::normalize_model_id;
use crate::models::mapping::{ModelProcessingConfig, ModelProcessingInput, process_model};
use crate::platform::{Platform, adapter};
use std::collections::{HashMap, HashSet};

pub use crate::common::contracts::models::ModelFilterMode;

impl ModelFilterMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowlist => "allowlist",
            Self::Denylist => "denylist",
        }
    }

    pub fn parse(value: &str) -> anyhow::Result<Self> {
        match value {
            "allowlist" => Ok(Self::Allowlist),
            "denylist" => Ok(Self::Denylist),
            _ => anyhow::bail!("model_filter_mode 值无效: {value}"),
        }
    }
}

pub fn normalize_supported_models(models: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for model in models {
        let Some(normalized) = normalize_model_id(&model) else {
            continue;
        };
        if out.iter().any(|existing| existing == &normalized) {
            continue;
        }
        out.push(normalized);
    }
    out
}

pub fn normalize_supported_models_for_platform(
    platform: crate::common::contracts::platform::Platform,
    models: Vec<String>,
) -> Vec<String> {
    if platform == crate::common::contracts::platform::Platform::Claude {
        return normalize_supported_models(models);
    }
    let mut normalized = Vec::new();
    for value in models {
        let model = crate::models::catalog::normalize_model_id_for_platform(platform, &value);
        if !model.is_empty() && !normalized.contains(&model) {
            normalized.push(model);
        }
    }
    normalized
}

pub(crate) fn normalize_account_support_candidates_for_platform<'a>(
    platform: Platform,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    if platform == Platform::Claude {
        normalize_account_support_candidates(candidates)
    } else {
        normalize_supported_models_for_platform(
            platform,
            candidates.into_iter().map(str::to_string).collect(),
        )
    }
}

pub(crate) fn route_model_rule_allows_for_platform(
    platform: Platform,
    rule: &crate::config::routes::RouteRule,
    model: &str,
) -> bool {
    if platform == Platform::Claude {
        return route_model_rule_allows(rule, model);
    }
    let model = crate::models::catalog::normalize_model_id_for_platform(platform, model);
    let matched = !model.is_empty()
        && rule.rules.iter().any(|value| {
            let value = value.trim();
            if value == "*" {
                return true;
            }
            if let Some(prefix) = value.strip_suffix('*') {
                let prefix =
                    crate::models::catalog::normalize_model_id_for_platform(platform, prefix);
                return !prefix.is_empty() && model.starts_with(&prefix);
            }
            model == crate::models::catalog::normalize_model_id_for_platform(platform, value)
        });
    rule.allows_match(matched)
}

pub(crate) fn account_model_filter_allows_for_platform(
    platform: Platform,
    mode: ModelFilterMode,
    models: &[String],
    candidates: Option<&[String]>,
    mapping_mode: ModelMappingMode,
    mapping_rules: &[ModelMappingRule],
) -> bool {
    if platform == Platform::Claude {
        return account_model_filter_allows(mode, models, candidates, mapping_mode, mapping_rules);
    }
    if models.is_empty() {
        return true;
    }
    let Some(candidates) = candidates else {
        return mode == ModelFilterMode::Denylist;
    };
    let listed: HashSet<String> =
        normalize_supported_models_for_platform(platform, models.to_vec())
            .into_iter()
            .collect();
    let candidates = normalize_account_support_candidates_for_platform(
        platform,
        candidates.iter().map(String::as_str),
    );
    let matches = |model: &str| {
        listed.contains(&crate::models::catalog::normalize_model_id_for_platform(
            platform, model,
        ))
    };
    let matched = candidates.iter().any(|candidate| matches(candidate));
    if mode == ModelFilterMode::Allowlist {
        return matched;
    }
    if matched {
        return false;
    }
    !candidates.iter().any(|candidate| {
        process_model(
            ModelProcessingInput {
                original_model: Some(candidate),
                processed_model: Some(candidate),
            },
            ModelProcessingConfig {
                mode: mapping_mode.processing_mode(),
                rules: mapping_rules,
                require_mapping_match: false,
            },
        )
        .is_ok_and(|result| matches(&result.model))
    })
}

pub fn model_is_supported_by_list(models: &[String], candidates: &[Option<&str>]) -> bool {
    if models.is_empty() {
        return true;
    }
    // 不带模型的请求（WebSearch MCP 等辅助调用）不受模型列表限制；否则账号一旦有
    // 自身或订阅等级模型列表，就再也选不中它，表现为 websearch_mcp_scheduler_unavailable。
    if candidates
        .iter()
        .flatten()
        .all(|candidate| normalize_model_id(candidate).is_none())
    {
        return true;
    }

    let supported_models = normalize_supported_models(models.iter().cloned())
        .into_iter()
        .flat_map(|model| {
            adapter(Platform::Claude)
                .model_rules()
                .support_list_variants(&model)
        })
        .collect::<Vec<_>>();
    if supported_models.is_empty() {
        return false;
    }

    for candidate in candidates.iter().flatten() {
        let Some(model) = normalize_model_id(candidate) else {
            continue;
        };
        let candidate_variants = adapter(Platform::Claude)
            .model_rules()
            .support_list_variants(&model);
        if supported_models.iter().any(|supported| {
            candidate_variants
                .iter()
                .any(|candidate| candidate == supported)
        }) {
            return true;
        }
    }
    false
}

pub(crate) fn normalize_account_support_candidates<'a>(
    candidates: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    normalize_account_models(candidates, false)
}

pub(crate) fn normalize_account_allowlist_models<'a>(
    models: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    normalize_account_models(models, true)
}

fn normalize_account_models<'a>(
    models: impl IntoIterator<Item = &'a str>,
    add_family_alias: bool,
) -> Vec<String> {
    let mut normalized = Vec::new();
    for model in models {
        let Some(model) = normalize_routing_model_id(model) else {
            continue;
        };
        let variants = if add_family_alias {
            adapter(Platform::Claude)
                .model_rules()
                .allowlist_variants(&model)
        } else {
            adapter(Platform::Claude)
                .model_rules()
                .support_variants(&model)
        };
        for variant in variants {
            if !normalized.iter().any(|existing| existing == &variant) {
                normalized.push(variant);
            }
        }
    }
    normalized
}

/// 调度每次扫描都要问每个账号"是否支持本次请求的模型"，而账号的 `supportedModels` 列表通常
/// 几百个账号共用同一份；每次都把列表展开成匹配变体会在调度锁下产生成百上千次字符串分配
/// （main 分支现网 850 账号时占到进程 CPU 的 54%）。展开结果只取决于列表内容，这里按内容
/// 缓存在线程局部：命中时比较存储的列表与传入列表，列表变化永远不会用到过期展开。
pub(crate) fn supported_models_match(
    supported_models: &[String],
    model_candidates: Option<&[String]>,
) -> bool {
    if supported_models.is_empty() {
        return true;
    }
    let Some(model_candidates) = model_candidates else {
        return false;
    };
    SUPPORTED_MODELS_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let expanded = cache.expanded(supported_models);
        model_candidates
            .iter()
            .any(|candidate| expanded.variants.contains(candidate))
    })
}

thread_local! {
    static SUPPORTED_MODELS_CACHE: std::cell::RefCell<SupportedModelsCache> =
        std::cell::RefCell::new(SupportedModelsCache::default());
}

/// 每线程最多缓存多少份不同的 `supportedModels` 列表；超过就整体重建（列表种类通常个位数）。
pub(crate) const SUPPORTED_MODELS_CACHE_MAX_LISTS: usize = 128;

#[derive(Default)]
pub(crate) struct SupportedModelsCache {
    /// 上一次命中的列表：连续扫描的账号大多共用同一份，先比它省去哈希。
    last: Option<std::rc::Rc<ExpandedSupportedModels>>,
    pub(crate) lists: HashMap<u64, Vec<std::rc::Rc<ExpandedSupportedModels>>>,
}

pub(crate) struct ExpandedSupportedModels {
    models: Vec<String>,
    pub(crate) variants: HashSet<String>,
}

impl SupportedModelsCache {
    pub(crate) fn expanded(&mut self, models: &[String]) -> std::rc::Rc<ExpandedSupportedModels> {
        if let Some(last) = self.last.as_ref().filter(|last| last.models == models) {
            return last.clone();
        }
        let key = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            models.hash(&mut hasher);
            hasher.finish()
        };
        let cached = self
            .lists
            .get(&key)
            .and_then(|bucket| bucket.iter().find(|list| list.models == models))
            .cloned();
        let list = cached.unwrap_or_else(|| {
            if self.lists.len() >= SUPPORTED_MODELS_CACHE_MAX_LISTS {
                self.lists.clear();
            }
            let list = std::rc::Rc::new(ExpandedSupportedModels {
                models: models.to_vec(),
                variants: normalize_account_allowlist_models(models.iter().map(String::as_str))
                    .into_iter()
                    .collect(),
            });
            self.lists.entry(key).or_default().push(list.clone());
            list
        });
        self.last = Some(list.clone());
        list
    }
}

pub(crate) fn route_model_rule_allows(
    rule: &crate::config::routes::RouteRule,
    model: &str,
) -> bool {
    let candidates = normalize_account_support_candidates([model]);
    let matched = rule.rules.iter().any(|value| {
        let value = value.trim();
        if value == "*" {
            return true;
        }
        if let Some(prefix) = value.strip_suffix('*').and_then(normalize_routing_model_id) {
            return candidates.iter().any(|candidate| {
                adapter(Platform::Claude)
                    .model_rules()
                    .base_model(candidate)
                    .starts_with(&prefix)
            });
        }
        let values = normalize_account_allowlist_models([value]);
        candidates
            .iter()
            .any(|candidate| values.contains(candidate))
    });
    rule.allows_match(matched)
}

impl crate::config::routes::RouteRule {
    pub fn allows_model(&self, model: &str) -> bool {
        route_model_rule_allows(self, model)
    }
}

pub(crate) fn normalize_routing_model_id(model: &str) -> Option<String> {
    adapter(Platform::Claude)
        .model_rules()
        .normalize_routing_model_id(model)
}

pub(crate) fn account_model_filter_allows(
    mode: ModelFilterMode,
    models: &[String],
    candidates: Option<&[String]>,
    mapping_mode: ModelMappingMode,
    mapping_rules: &[ModelMappingRule],
) -> bool {
    let listed = models;
    if listed.is_empty() {
        return true;
    }
    let Some(candidates) = candidates else {
        return mode == ModelFilterMode::Denylist;
    };
    let matches = |values: &[String]| supported_models_match(listed, Some(values));
    let matched = matches(candidates);
    if mode == ModelFilterMode::Allowlist {
        return matched;
    }
    if matched {
        return false;
    }
    // 仅黑名单检查映射目标，保留旧白名单对请求模型的解释。
    !candidates.iter().any(|candidate| {
        process_model(
            ModelProcessingInput {
                original_model: Some(candidate),
                processed_model: Some(candidate),
            },
            ModelProcessingConfig {
                mode: mapping_mode.processing_mode(),
                rules: mapping_rules,
                require_mapping_match: false,
            },
        )
        .is_ok_and(|result| {
            matches(&normalize_account_support_candidates([result
                .model
                .as_str()]))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::claude::model_support::expand_claude_supported_model_variants;

    #[test]
    fn thinking_and_1m_suffixes_schedule_on_the_base_model_catalog() {
        let catalog = vec![
            "claude-sonnet-4-6".to_string(),
            "claude-sonnet-5".to_string(),
            "claude-sonnet-5-5".to_string(),
            "claude-opus-4-8".to_string(),
            "claude-opus-5-5".to_string(),
            "claude-fable-5".to_string(),
            "claude-fable-5-1".to_string(),
            "claude-haiku-5-5".to_string(),
            "claude-haiku-4-5-20251001".to_string(),
        ];
        for candidate in [
            "claude-sonnet-4-6-thinking",
            "claude-sonnet-4-6[1m]",
            "claude-sonnet-4-6-thinking[1m]",
            "claude-sonnet-4-6[1m]-thinking",
            "claude-sonnet-5-thinking",
            "claude-sonnet-5[1m]",
            "claude-sonnet-5-5-thinking",
            "claude-sonnet-5-5[1m]-thinking",
            "claude-opus-4-8-thinking",
            "claude-opus-4-8[1m]",
            "claude-opus-5-5-thinking",
            "claude-opus-5-5-thinking[1m]",
            "claude-fable-5-thinking",
            "claude-fable-5[1m]-thinking",
            "claude-fable-5-1-thinking",
            "claude-fable-5-1[1m]-thinking",
            "claude-haiku-5-5-thinking",
            "claude-haiku-5-5[1m]-thinking",
            "claude-haiku-4-5-thinking",
            "claude-haiku-4-5-20251001-thinking",
            "claude-haiku-4-5[1m]",
        ] {
            assert!(
                model_is_supported_by_list(&catalog, &[Some(candidate)]),
                "{candidate} should match the base model catalog"
            );
        }
        for candidate in ["claude-opus-4-7-thinking", "claude-sonnet-4-5[1m]"] {
            assert!(!model_is_supported_by_list(&catalog, &[Some(candidate)]));
        }
    }

    #[test]
    fn normalizes_supported_models() {
        assert_eq!(
            normalize_supported_models(vec![
                " Claude-Sonnet-4 ".to_string(),
                "".to_string(),
                "claude-sonnet-4".to_string(),
                "claude-haiku-4".to_string(),
            ]),
            vec!["claude-sonnet-4", "claude-haiku-4"]
        );
    }

    #[test]
    fn empty_supported_models_allows_any_model() {
        assert!(model_is_supported_by_list(&[], &[Some("anything")]));
        let listed = vec!["claude-haiku-4-5".to_string()];
        assert!(model_is_supported_by_list(&listed, &[None]));
        assert!(model_is_supported_by_list(&listed, &[Some("  ")]));
        assert!(!model_is_supported_by_list(
            &listed,
            &[Some("claude-opus-4-8")]
        ));
    }

    #[test]
    fn supported_models_exact_match_any_candidate() {
        let models = vec![" Claude-Sonnet-4 ".to_string()];
        assert!(model_is_supported_by_list(
            &models,
            &[Some("client-alias"), Some("Claude-Sonnet-4")]
        ));
        assert!(!model_is_supported_by_list(
            &models,
            &[Some("claude-haiku-4"), None]
        ));
    }

    #[test]
    fn supported_models_match_version_equivalent_claude_aliases() {
        assert!(model_is_supported_by_list(
            &["claude-opus-4-8".to_string()],
            &[Some("claude-opus-4-8")]
        ));
        assert!(model_is_supported_by_list(
            &["claude-opus-4-8".to_string()],
            &[Some("claude-opus-4-8")]
        ));
    }

    #[test]
    fn supported_models_match_explicit_anthropic_date_aliases() {
        assert!(model_is_supported_by_list(
            &["claude-sonnet-4-20250514".to_string()],
            &[Some("claude-sonnet-4")]
        ));
        assert!(model_is_supported_by_list(
            &["claude-sonnet-4".to_string()],
            &[Some("claude-sonnet-4-20250514")]
        ));
    }

    #[test]
    fn supported_models_match_thinking_and_dated_sonnet_haiku_aliases() {
        assert!(model_is_supported_by_list(
            &["claude-sonnet-4-5-20250929".to_string()],
            &[Some("claude-sonnet-4-5-thinking")]
        ));
        assert!(model_is_supported_by_list(
            &["claude-haiku-4-5-thinking".to_string()],
            &[Some("claude-haiku-4-5-20251001")]
        ));
    }

    #[test]
    fn supported_models_do_not_use_family_fallback() {
        assert!(!model_is_supported_by_list(
            &["claude-sonnet-4-6".to_string()],
            &[Some("claude-sonnet-4-5")]
        ));
        assert!(!model_is_supported_by_list(
            &["claude-opus-4-8".to_string()],
            &[Some("claude-sonnet-4-6")]
        ));
    }

    #[test]
    fn dotted_models_are_exact_only_and_never_generate_dash_variants() {
        for (dotted, dashed) in [
            ("claude-sonnet-4.5", "claude-sonnet-4-5"),
            ("claude-opus-5.5", "claude-opus-5-5"),
            ("claude-3.5-haiku", "claude-3-5-haiku"),
        ] {
            assert!(!model_is_supported_by_list(
                &[dotted.to_string()],
                &[Some(dashed)]
            ));
            assert!(!model_is_supported_by_list(
                &[dashed.to_string()],
                &[Some(dotted)]
            ));
            assert!(model_is_supported_by_list(
                &[dotted.to_string()],
                &[Some(dotted)]
            ));
            assert_eq!(
                expand_claude_supported_model_variants([dotted.to_string()]),
                vec![dotted]
            );
            assert!(
                expand_claude_supported_model_variants([dashed.to_string()])
                    .iter()
                    .all(|m| !m.contains('.'))
            );
        }
    }
}

#[cfg(test)]
#[path = "support_g2_tests.rs"]
mod g2_tests;
