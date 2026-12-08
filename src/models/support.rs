use crate::common::contracts::models::ModelMappingMode;
use crate::config::ModelMappingRule;
use crate::models::catalog::normalize_model_id_for_platform;
use crate::models::id::normalize_model_id;
use crate::models::mapping::{ModelProcessingConfig, ModelProcessingInput, process_model};
use crate::platform::Platform;
use std::borrow::Cow;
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
        let model = normalize_model_id_for_platform(platform, &value);
        if !model.is_empty() && !normalized.contains(&model) {
            normalized.push(model);
        }
    }
    normalized
}

/// 调度比对用的模型名：按顺序传入 `请求原名`、`全局映射后的名字`，规范化（去空格、转小写，Gemini 去
/// `models/` 前缀）后去重。结果第一项是请求原名，最后一项是全局映射后的名字；两者相同时只有一项。
/// 不展开任何变体：带日期与不带日期、`-thinking`、`[1m]`、短别名都是不同的名字。
pub(crate) fn normalize_account_support_candidates_for_platform<'a>(
    platform: Platform,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let mut normalized: Vec<String> = Vec::new();
    for candidate in candidates {
        let model = normalize_model_id_for_platform(platform, candidate);
        if !model.is_empty() && !normalized.contains(&model) {
            normalized.push(model);
        }
    }
    normalized
}

/// 路由的模型规则按请求原名精确比对；规则以 `*` 结尾时按前缀比对，单独一个 `*` 匹配任何模型。
pub(crate) fn route_model_rule_allows_for_platform(
    platform: Platform,
    rule: &crate::config::routes::RouteRule,
    model: &str,
) -> bool {
    let model = normalize_model_id_for_platform(platform, model);
    let matched = !model.is_empty()
        && rule.rules.iter().any(|value| {
            let value = value.trim();
            if value == "*" {
                return true;
            }
            if let Some(prefix) = value.strip_suffix('*') {
                let prefix = normalize_model_id_for_platform(platform, prefix);
                return !prefix.is_empty() && model.starts_with(&prefix);
            }
            model == normalize_model_id_for_platform(platform, value)
        });
    rule.allows_match(matched)
}

impl crate::config::routes::RouteRule {
    pub fn allows_model(&self, model: &str) -> bool {
        route_model_rule_allows_for_platform(Platform::Claude, self, model)
    }
}

/// 账号的模型映射设置。判断账号能否承接与调度时算外发模型用的是同一份。
#[derive(Debug, Clone, Copy)]
pub(crate) struct AccountModelMapping<'a> {
    pub(crate) mode: ModelMappingMode,
    pub(crate) rules: &'a [ModelMappingRule],
    pub(crate) require_match: bool,
}

/// 这个账号会把请求发成哪个模型名（规范化后的比对形式）。
///
/// `original` 是请求原名，`processed` 是全局映射后的名字，都已规范化。
/// 返回 `None` 表示账号要求必须命中映射规则而这次没有命中，这个账号接不了。
pub(crate) fn account_outbound_model<'a>(
    platform: Platform,
    mapping: AccountModelMapping<'_>,
    original: &'a str,
    processed: &'a str,
) -> Option<Cow<'a, str>> {
    let rules_apply = mapping.mode != ModelMappingMode::Passthrough
        && mapping.rules.iter().any(|rule| rule.enabled);
    if !rules_apply {
        // 没有可用规则时结果只取决于模式，不必走完整的映射处理；调度扫描每个账号都会走到这里。
        return match mapping.mode {
            ModelMappingMode::Passthrough => Some(Cow::Borrowed(original)),
            _ if mapping.require_match => None,
            ModelMappingMode::PassthroughMapping => Some(Cow::Borrowed(original)),
            ModelMappingMode::DirectMapping | ModelMappingMode::ProcessedMapping => {
                Some(Cow::Borrowed(processed))
            }
        };
    }
    let result = process_model(
        ModelProcessingInput {
            original_model: Some(original),
            processed_model: Some(processed),
        },
        ModelProcessingConfig {
            mode: mapping.mode.processing_mode(),
            rules: mapping.rules,
            require_mapping_match: mapping.require_match,
        },
    )
    .ok()?;
    Some(Cow::Owned(if result.mapping_applied {
        normalize_model_id_for_platform(platform, &result.model)
    } else {
        result.model
    }))
}

/// 账号能否承接这次请求的模型。
///
/// 先按账号的映射设置算出它会发给上游的模型名，再拿这个名字精确比对账号名单：
/// - 名单为空：不限制；
/// - 白名单：发给上游的名字必须在名单里；
/// - 黑名单：请求原名、全局映射后的名字、发给上游的名字任一在名单里都拒绝。
///
/// `candidates` 来自 [`normalize_account_support_candidates_for_platform`]。没有模型的请求
/// （`None` 或空）只被非空白名单拦下。
pub(crate) fn account_model_filter_allows_for_platform(
    platform: Platform,
    mode: ModelFilterMode,
    models: &[String],
    candidates: Option<&[String]>,
    mapping: AccountModelMapping<'_>,
) -> bool {
    let Some((original, processed)) = candidates
        .and_then(|candidates| Some((candidates.first()?.as_str(), candidates.last()?.as_str())))
    else {
        return models.is_empty() || mode == ModelFilterMode::Denylist;
    };
    let Some(outbound) = account_outbound_model(platform, mapping, original, processed) else {
        return false;
    };
    if models.is_empty() {
        return true;
    }
    SUPPORTED_MODELS_CACHE.with(|cache| {
        let listed = cache.borrow_mut().normalized(platform, models);
        let listed = &listed.models;
        match mode {
            ModelFilterMode::Allowlist => listed.contains(outbound.as_ref()),
            ModelFilterMode::Denylist => {
                !listed.contains(outbound.as_ref())
                    && !listed.contains(original)
                    && !listed.contains(processed)
            }
        }
    })
}

// 调度每次扫描都要问每个账号"能否承接本次请求的模型"，而账号的 `supportedModels` 列表通常
// 几百个账号共用同一份；每次都把列表规范化成集合会在调度锁下产生成百上千次字符串分配。
// 规范化结果只取决于平台和列表内容，这里按内容缓存在线程局部：命中时比较存储的列表与传入列表，
// 列表变化永远不会用到过期结果。
thread_local! {
    static SUPPORTED_MODELS_CACHE: std::cell::RefCell<SupportedModelsCache> =
        std::cell::RefCell::new(SupportedModelsCache::default());
}

/// 每线程最多缓存多少份不同的 `supportedModels` 列表；超过就整体重建（列表种类通常个位数）。
pub(crate) const SUPPORTED_MODELS_CACHE_MAX_LISTS: usize = 128;

#[derive(Default)]
pub(crate) struct SupportedModelsCache {
    /// 上一次命中的列表：连续扫描的账号大多共用同一份，先比它省去哈希。
    last: Option<std::rc::Rc<NormalizedSupportedModels>>,
    pub(crate) lists: HashMap<u64, Vec<std::rc::Rc<NormalizedSupportedModels>>>,
}

pub(crate) struct NormalizedSupportedModels {
    platform: Platform,
    source: Vec<String>,
    /// 名单里每一项的比对形式；不含任何展开出来的变体。
    pub(crate) models: HashSet<String>,
}

impl SupportedModelsCache {
    pub(crate) fn normalized(
        &mut self,
        platform: Platform,
        models: &[String],
    ) -> std::rc::Rc<NormalizedSupportedModels> {
        if let Some(last) = self
            .last
            .as_ref()
            .filter(|last| last.platform == platform && last.source == models)
        {
            return last.clone();
        }
        let key = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            platform.hash(&mut hasher);
            models.hash(&mut hasher);
            hasher.finish()
        };
        let cached = self
            .lists
            .get(&key)
            .and_then(|bucket| {
                bucket
                    .iter()
                    .find(|list| list.platform == platform && list.source == models)
            })
            .cloned();
        let list = cached.unwrap_or_else(|| {
            if self.lists.len() >= SUPPORTED_MODELS_CACHE_MAX_LISTS {
                self.lists.clear();
            }
            let list = std::rc::Rc::new(NormalizedSupportedModels {
                platform,
                source: models.to_vec(),
                models: models
                    .iter()
                    .map(|model| normalize_model_id_for_platform(platform, model))
                    .filter(|model| !model.is_empty())
                    .collect(),
            });
            self.lists.entry(key).or_default().push(list.clone());
            list
        });
        self.last = Some(list.clone());
        list
    }
}

#[cfg(test)]
#[path = "support_g2_tests.rs"]
mod tests;
