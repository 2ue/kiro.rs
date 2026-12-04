use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::common::contracts::models::{
    ModelCapabilitiesStatus, ModelCapabilityItem, ModelResolution, ModelResolutionSource,
};
use crate::config::{ModelMappingConfig, ModelMappingRuleKind, ModelResolutionMode};
use crate::platform::claude::types::Model;

fn normalize_model_id(model: &str) -> String {
    crate::common::model_id::normalize_model_id(model).unwrap_or_default()
}

pub const SEED_SOURCE: &str = "anthropic-seed";
const SEED_JSON: &str = include_str!("../../../data/anthropic-models.seed.json");

impl ModelCapabilitiesStatus {
    pub fn should_refresh_from_seed(&self) -> bool {
        self.source == "built-in"
    }

    /// 用当前种子对齐已持久化的目录：
    /// - 种子里有、目录里没有的真实模型补进去；
    /// - 来源仍是 `anthropic-seed`、但当前种子已不再提供的派生条目（`-thinking` 变体、点号写法）删掉；
    /// - 手动项、同步加入项、用户改过 listed 的种子项一律不动。
    ///
    /// 返回 (新增, 删除) 的模型 id。
    pub fn merge_missing_seed_models(&mut self) -> (Vec<String>, Vec<String>) {
        let seed = seed_model_capabilities();
        let seed_ids = seed
            .iter()
            .map(|item| item.model.clone())
            .collect::<std::collections::HashSet<_>>();
        let mut removed = Vec::new();
        self.models.retain(|item| {
            let stale_seed_derivative = item.source.as_deref() == Some(SEED_SOURCE)
                && !seed_ids.contains(&item.model)
                && (item.model.ends_with("-thinking") || item.model.contains('.'));
            if stale_seed_derivative {
                removed.push(item.model.clone());
            }
            !stale_seed_derivative
        });
        let existing = self
            .models
            .iter()
            .map(|item| item.model.clone())
            .collect::<std::collections::HashSet<_>>();
        let mut added = Vec::new();
        for item in seed {
            if existing.contains(&item.model) {
                continue;
            }
            added.push(item.model.clone());
            self.models.push(item);
        }
        if !added.is_empty() || !removed.is_empty() {
            self.model_count = self.models.len();
            self.available = !self.models.is_empty();
        }
        (added, removed)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SeedModelCapabilities {
    #[allow(dead_code)]
    version: Option<String>,
    #[allow(dead_code)]
    source: Option<String>,
    models: Vec<ModelCapabilityItem>,
}

pub(crate) fn seed_model_capabilities() -> Vec<ModelCapabilityItem> {
    serde_json::from_str::<SeedModelCapabilities>(SEED_JSON)
        .map(|seed| {
            seed.models
                .into_iter()
                .filter(|item| !item.model.trim().is_empty())
                .map(|mut item| {
                    item.model = normalize_model_id(&item.model);
                    if item.display_name.trim().is_empty() {
                        item.display_name = item.model.clone();
                    }
                    if item.supported_input_types.is_empty() {
                        item.supported_input_types = vec!["TEXT".to_string()];
                    }
                    item.source = Some(SEED_SOURCE.to_string());
                    item
                })
                .collect()
        })
        .unwrap_or_else(|err| {
            tracing::warn!(
                "加载内置 Anthropic 模型 seed 失败，使用静态兼容模型继续: {}",
                err
            );
            static_model_capabilities()
        })
}

pub fn strip_model_compat_suffixes(model: &str) -> (String, bool) {
    let value = strip_model_1m_suffix(model);
    if let Some(base) = value.strip_suffix("-thinking") {
        (base.to_string(), true)
    } else {
        (value, false)
    }
}

pub fn strip_model_1m_suffix(model: &str) -> String {
    let value = normalize_model_id(model);
    if let Some(base) = value.strip_suffix("[1m]") {
        return base.to_string();
    }
    if let Some(base) = value.strip_suffix("-thinking") {
        if let Some(base_without_1m) = base.strip_suffix("[1m]") {
            return format!("{}-thinking", base_without_1m);
        }
    }
    value
}

pub fn resolve_model_with_catalog_mapping_and_mode(
    requested_model: &str,
    upstream_models: &[String],
    mode: ModelResolutionMode,
    model_mapping: &ModelMappingConfig,
) -> ModelResolution {
    let requested = normalize_model_id(requested_model);
    if requested.is_empty() {
        return ModelResolution::unsupported(requested);
    }
    let model_mapping = model_mapping.clone().normalized();

    let available: std::collections::HashSet<String> = upstream_models
        .iter()
        .map(|model| normalize_model_id(model))
        .filter(|model| !model.is_empty())
        .collect();

    if !model_mapping.enabled {
        if available.contains(&requested) {
            return ModelResolution::exact(requested);
        }
        return if mode == ModelResolutionMode::ExactOnly {
            ModelResolution::unsupported(requested)
        } else {
            ModelResolution::pass_through(requested)
        };
    }

    let (base, requested_thinking) = strip_model_compat_suffixes(&requested);

    // Operator-authored mappings always win over generated compatibility rules,
    // regardless of their declared kind. This keeps an explicit target stable when
    // the upstream catalog later gains another equivalent spelling or version.
    if let Some((target, kind)) = pick_configured_mapping_rule(
        &model_mapping,
        &requested,
        &base,
        &[
            ModelMappingRuleKind::VersionEquivalent,
            ModelMappingRuleKind::Alias,
            ModelMappingRuleKind::Fallback,
        ],
    ) {
        return ModelResolution::resolved(
            requested,
            target,
            match kind {
                ModelMappingRuleKind::Fallback => ModelResolutionSource::FamilyNormalized,
                ModelMappingRuleKind::VersionEquivalent | ModelMappingRuleKind::Alias => {
                    ModelResolutionSource::Alias
                }
            },
        );
    }

    if available.contains(&requested) {
        return ModelResolution::exact(requested);
    }

    if mode == ModelResolutionMode::ExactOnly {
        return ModelResolution::unsupported(requested);
    }

    if base.contains('.') {
        return ModelResolution::pass_through(requested);
    }

    if !model_mapping.auto_generate_rules && model_mapping.rules.is_empty() {
        return ModelResolution::pass_through(requested);
    }

    if model_mapping.auto_generate_rules {
        let one_m_base = strip_model_1m_suffix(&requested);
        if one_m_base != requested && available.contains(&one_m_base) {
            return ModelResolution::resolved(requested, one_m_base, ModelResolutionSource::Alias);
        }

        if requested_thinking && available.contains(&base) {
            return ModelResolution::resolved(requested, base, ModelResolutionSource::Alias);
        }
        if base != requested && available.contains(&base) {
            return ModelResolution::resolved(requested, base, ModelResolutionSource::Alias);
        }

        // A version-equivalent spelling is safe even when cross-version fallback
        // is disabled: it preserves the requested semantic version.
        if let Some(candidate) =
            pick_version_equivalent_available(&available, &base, requested_thinking)
        {
            return ModelResolution::resolved(requested, candidate, ModelResolutionSource::Alias);
        }

        // Bare aliases prefer their configured/canonical model spelling. Only when that
        // version is absent should the resolver select the highest available model in the
        // requested family.
        if let Some(candidate) = explicit_model_alias_families(&base).and_then(|families| {
            pick_family_available(
                &available,
                &families,
                model_mapping.allow_cross_family_fallback,
            )
        }) {
            return ModelResolution::resolved(requested, candidate, ModelResolutionSource::Alias);
        }
    }

    if !mode.allows_family_fallback() {
        return ModelResolution::pass_through(requested);
    }

    if let Some((target, _)) = pick_configured_mapping_rule(
        &model_mapping,
        &requested,
        &base,
        &[ModelMappingRuleKind::Fallback],
    ) {
        return ModelResolution::resolved(
            requested,
            target,
            ModelResolutionSource::FamilyNormalized,
        );
    }

    if !model_mapping.auto_generate_rules {
        return ModelResolution::pass_through(requested);
    }

    if let Some(requested_version) = parse_claude_minor_version(&base) {
        // A syntactically valid Claude version is resolved only against the current account
        // catalog. The resolver deliberately has no built-in "known version" allowlist:
        // Anthropic can add or retire versions without requiring a code change, and the target
        // must always come from `available`, never from a hard-coded model name.
        return match model_mapping
            .allow_version_fallback
            .then(|| {
                pick_closest_family_version(
                    &available,
                    requested_version,
                    model_mapping.allow_cross_family_fallback,
                )
            })
            .flatten()
        {
            Some(candidate) => {
                let mut resolution = ModelResolution::resolved(
                    requested,
                    candidate,
                    ModelResolutionSource::FamilyNormalized,
                );
                resolution.note = resolution.note.map(|note| {
                    format!("{note} (known model unavailable; closest same-family model)")
                });
                resolution
            }
            None => ModelResolution::pass_through(requested),
        };
    }

    if let Some(candidate) = model_family(&base).and_then(|family| {
        pick_family_available(
            &available,
            &[family],
            model_mapping.allow_cross_family_fallback,
        )
    }) {
        return ModelResolution::resolved(
            requested,
            candidate,
            ModelResolutionSource::FamilyNormalized,
        );
    }

    ModelResolution::pass_through(requested)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClaudeMinorVersion {
    family: &'static str,
    major: u32,
    minor: Option<u32>,
    has_date_suffix: bool,
}

fn pick_configured_mapping_rule(
    model_mapping: &ModelMappingConfig,
    requested: &str,
    base: &str,
    kinds: &[ModelMappingRuleKind],
) -> Option<(String, ModelMappingRuleKind)> {
    model_mapping
        .rules
        .iter()
        .find(|rule| {
            rule.enabled
                && kinds.contains(&rule.kind)
                && (rule.source == requested || rule.source == base)
        })
        .map(|rule| (rule.target.clone(), rule.kind))
}

fn pick_version_equivalent_available(
    available: &std::collections::HashSet<String>,
    requested_base: &str,
    requested_thinking: bool,
) -> Option<String> {
    let requested_version = parse_claude_minor_version(requested_base)?;
    // A dated major id identifies a retired concrete model, not a spelling
    // variant of the bare major id. It must reach the generic closest-version
    // ranking so a current minor such as 4.5 can win over bare 4.
    if requested_version.has_date_suffix && requested_version.minor.is_none() {
        return None;
    }
    let mut candidates = available
        .iter()
        .filter_map(|candidate| {
            let candidate_version = parse_claude_minor_version(candidate)?;
            (candidate_version.family == requested_version.family
                && candidate_version.major == requested_version.major
                && candidate_version.minor == requested_version.minor)
                .then(|| (candidate.clone(), candidate_version))
        })
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|(a, a_version), (b, b_version)| {
        version_equivalent_score(a, *a_version, requested_thinking)
            .cmp(&version_equivalent_score(b, *b_version, requested_thinking))
            .then_with(|| a.cmp(b))
    });
    candidates.pop().map(|(candidate, _)| candidate)
}

fn version_equivalent_score(
    model: &str,
    version: ClaudeMinorVersion,
    requested_thinking: bool,
) -> (bool, bool, bool) {
    let candidate_thinking = model.ends_with("-thinking");
    (
        candidate_thinking == requested_thinking,
        !version.has_date_suffix,
        !candidate_thinking,
    )
}

fn parse_claude_minor_version(model: &str) -> Option<ClaudeMinorVersion> {
    let (base, _) = strip_model_compat_suffixes(model);
    for family in ["opus", "sonnet", "haiku", "fable"] {
        let prefix = format!("claude-{}-", family);
        if let Some(rest) = base.strip_prefix(&prefix) {
            return parse_claude_minor_version_rest(family, rest);
        }
    }
    parse_legacy_claude_minor_version(&base)
}

fn parse_claude_minor_version_rest(family: &'static str, rest: &str) -> Option<ClaudeMinorVersion> {
    let (major, rest) = take_leading_u32(rest)?;
    if rest.is_empty() {
        return Some(ClaudeMinorVersion {
            family,
            major,
            minor: None,
            has_date_suffix: false,
        });
    }
    let rest = rest.strip_prefix('-')?;
    let digits = rest
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>();
    if digits.is_empty() {
        return None;
    }
    if digits.len() >= 6 {
        return (digits.len() == 8 && rest.len() == 8).then_some(ClaudeMinorVersion {
            family,
            major,
            minor: None,
            has_date_suffix: true,
        });
    }
    if digits.len() > 3 {
        return None;
    }
    let minor = digits.parse::<u32>().ok()?;
    let rest = &rest[digits.len()..];
    if !rest.is_empty() && !has_date_suffix(rest) {
        return None;
    }
    Some(ClaudeMinorVersion {
        family,
        major,
        minor: Some(minor),
        has_date_suffix: has_date_suffix(rest),
    })
}

fn parse_legacy_claude_minor_version(model: &str) -> Option<ClaudeMinorVersion> {
    let rest = model.strip_prefix("claude-")?;
    let parts = rest.split('-').collect::<Vec<_>>();
    if parts.len() < 3 {
        return None;
    }
    let major = parts.first()?.parse::<u32>().ok()?;
    let minor = parts.get(1)?.parse::<u32>().ok()?;
    let family = match *parts.get(2)? {
        "opus" => "opus",
        "sonnet" => "sonnet",
        "haiku" => "haiku",
        "fable" => "fable",
        _ => return None,
    };
    let date = parts.get(3).copied();
    let has_date_suffix = date.is_some_and(is_yyyymmdd);
    if date.is_some() && !has_date_suffix {
        return None;
    }
    Some(ClaudeMinorVersion {
        family,
        major,
        minor: Some(minor),
        has_date_suffix,
    })
}

fn take_leading_u32(value: &str) -> Option<(u32, &str)> {
    let digits = value
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>();
    if digits.is_empty() {
        return None;
    }
    let number = digits.parse::<u32>().ok()?;
    Some((number, &value[digits.len()..]))
}

fn has_date_suffix(rest: &str) -> bool {
    let Some(rest) = rest.strip_prefix('-') else {
        return false;
    };
    is_yyyymmdd(rest)
}

fn is_yyyymmdd(value: &str) -> bool {
    value.len() == 8 && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// Closest same-family model in `available` by version distance; ties prefer the newer
/// version. Base models win over `-thinking` variants because thinking controls travel
/// separately.
fn pick_closest_family_version(
    available: &HashSet<String>,
    requested: ClaudeMinorVersion,
    allow_cross_family_fallback: bool,
) -> Option<String> {
    let mut candidates = available
        .iter()
        .filter_map(|candidate| {
            let version = parse_claude_minor_version(candidate)?;
            (version.family == requested.family).then_some((candidate, version))
        })
        .collect::<Vec<_>>();
    if candidates.is_empty() && allow_cross_family_fallback {
        candidates = available
            .iter()
            .filter_map(|candidate| {
                let version = parse_claude_minor_version(candidate)?;
                Some((candidate, version))
            })
            .collect();
    }
    candidates
        .into_iter()
        .max_by(|(a, a_version), (b, b_version)| {
            let rank = |version: &ClaudeMinorVersion| {
                i64::from(version.major) * 1_000 + i64::from(version.minor.unwrap_or(0))
            };
            let dated_major_minor = |version: &ClaudeMinorVersion| {
                version.family == requested.family
                    && version.major == requested.major
                    && requested.minor.is_none()
                    && requested.has_date_suffix
                    && version.minor.is_some()
            };
            let same_requested_minor = |version: &ClaudeMinorVersion| {
                requested
                    .minor
                    .zip(version.minor)
                    .is_some_and(|(requested, candidate)| requested == candidate)
            };
            let major_distance = |version: &ClaudeMinorVersion| {
                i64::from(version.major).abs_diff(i64::from(requested.major))
            };
            let minor_distance = |version: &ClaudeMinorVersion| {
                requested
                    .minor
                    .unwrap_or_default()
                    .abs_diff(version.minor.unwrap_or_default())
            };
            let key = |model: &str, version: &ClaudeMinorVersion| {
                (
                    version.family == requested.family,
                    dated_major_minor(version),
                    same_requested_minor(version),
                    // Prefer the closest major before comparing minor distance. This keeps a
                    // legacy 3.5 request on a current 4.5 model instead of a bare 4 model, while
                    // still selecting 4.6 for an unavailable 4.8 request.
                    std::cmp::Reverse(major_distance(version)),
                    std::cmp::Reverse(minor_distance(version)),
                    !model.ends_with("-thinking"),
                    rank(version),
                    version_equivalent_score(model, *version, false),
                )
            };
            key(a, a_version)
                .cmp(&key(b, b_version))
                .then_with(|| b.cmp(a))
        })
        .map(|(candidate, _)| candidate.clone())
}

fn explicit_model_alias_families(model: &str) -> Option<Vec<&'static str>> {
    match model {
        "auto" | "best" | "default" => Some(vec!["opus", "sonnet", "haiku"]),
        "opus" | "opusplan" => Some(vec!["opus"]),
        "sonnet" => Some(vec!["sonnet"]),
        "haiku" => Some(vec!["haiku"]),
        "fable" => Some(vec!["fable"]),
        _ => None,
    }
}

fn model_family(model: &str) -> Option<&'static str> {
    if model.contains("sonnet") {
        Some("sonnet")
    } else if model.contains("opus") {
        Some("opus")
    } else if model.contains("haiku") {
        Some("haiku")
    } else if is_fable_request_model(model) {
        Some("fable")
    } else {
        None
    }
}

fn is_fable_request_model(model: &str) -> bool {
    model == "fable" || model.starts_with("claude-fable-")
}

fn pick_family_available(
    available: &std::collections::HashSet<String>,
    families: &[&'static str],
    allow_cross_family_fallback: bool,
) -> Option<String> {
    for family in families {
        let mut candidates = available
            .iter()
            .filter(|model| model_matches_family(model, family))
            .cloned()
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            continue;
        }
        candidates.sort_by(|a, b| {
            family_candidate_key(a)
                .cmp(&family_candidate_key(b))
                .then_with(|| a.cmp(b))
        });
        if let Some(candidate) = candidates.pop() {
            return Some(candidate);
        }
    }
    if allow_cross_family_fallback {
        let mut candidates = available
            .iter()
            .filter(|model| !model.contains('.'))
            .cloned()
            .collect::<Vec<_>>();
        candidates.sort_by(|a, b| {
            family_candidate_key(a)
                .cmp(&family_candidate_key(b))
                .then_with(|| a.cmp(b))
        });
        return candidates.pop();
    }
    None
}

fn model_matches_family(model: &str, family: &str) -> bool {
    !model.contains('.') && (model == family || model.starts_with(&format!("claude-{}", family)))
}

fn family_candidate_key(model: &str) -> (bool, bool, Vec<u32>) {
    let versions = model_version_numbers(model);
    (
        !model.ends_with("-thinking"),
        !versions.is_empty(),
        versions,
    )
}

fn model_version_numbers(model: &str) -> Vec<u32> {
    let mut numbers = Vec::new();
    let mut current = String::new();
    for ch in model.chars() {
        if ch.is_ascii_digit() {
            current.push(ch);
        } else if !current.is_empty() {
            if let Ok(value) = current.parse::<u32>() {
                numbers.push(value);
            }
            current.clear();
        }
    }
    if !current.is_empty() {
        if let Ok(value) = current.parse::<u32>() {
            numbers.push(value);
        }
    }
    numbers
}

fn static_model_capabilities() -> Vec<ModelCapabilityItem> {
    static_anthropic_models()
        .into_iter()
        .map(|model| ModelCapabilityItem {
            platform: crate::common::contracts::platform::Platform::Claude,
            listed: true,
            model: model.id,
            display_name: model.display_name,
            description: None,
            max_input_tokens: Some(if model.max_tokens >= 128_000 {
                1_000_000
            } else {
                200_000
            }),
            max_output_tokens: Some(model.max_tokens),
            supports_prompt_caching: Some(true),
            supported_input_types: vec!["TEXT".to_string(), "IMAGE".to_string()],
            source: Some(SEED_SOURCE.to_string()),
        })
        .collect()
}

/// Request-side aliases that are never listed by `/v1/models`.
pub(crate) const MODEL_LISTING_ALIASES: &[&str] = &[
    "auto", "best", "default", "fable", "haiku", "opus", "opusplan", "sonnet",
];

/// Listing id for a catalog entry, or `None` for aliases and compatibility variants.
pub(crate) fn standard_listing_id(model: &str) -> Option<String> {
    let model = normalize_model_id(model);
    if MODEL_LISTING_ALIASES.contains(&model.as_str()) || model == "sonnet-thinking" {
        return None;
    }
    let (base, thinking) = strip_model_compat_suffixes(&model);
    if thinking || base != model || (model.starts_with("claude-") && model.contains('.')) {
        return None;
    }
    Some(model)
}

pub(crate) fn standardize_model_listing(models: Vec<Model>) -> Vec<Model> {
    let mut listed: std::collections::BTreeMap<String, Model> = std::collections::BTreeMap::new();
    for mut model in models {
        let Some(id) = standard_listing_id(&model.id) else {
            continue;
        };
        match listed.get_mut(&id) {
            Some(existing) => {
                if existing.max_input_tokens.is_none() {
                    existing.max_input_tokens = model.max_input_tokens;
                    existing.context_window = model.context_window;
                }
            }
            None => {
                model.id = id.clone();
                listed.insert(id, model);
            }
        }
    }
    listed.into_values().collect()
}

pub fn static_anthropic_models() -> Vec<Model> {
    // 仅作 seed JSON 解析失败时的兜底，与 data/anthropic-models.seed.json 保持同一口径：真实模型，不含别名与 thinking 变体。
    let specs = [
        ("claude-opus-4-8", "Claude Opus 4.8", 1_779_926_400, 128_000),
        ("claude-opus-4-7", "Claude Opus 4.7", 1_776_276_000, 128_000),
        ("claude-opus-4-6", "Claude Opus 4.6", 1_770_163_200, 128_000),
        (
            "claude-sonnet-4-6",
            "Claude Sonnet 4.6",
            1_771_286_400,
            128_000,
        ),
        (
            "claude-opus-4-5-20251101",
            "Claude Opus 4.5",
            1_763_942_400,
            64_000,
        ),
        (
            "claude-sonnet-4-5-20250929",
            "Claude Sonnet 4.5",
            1_759_104_000,
            64_000,
        ),
        (
            "claude-haiku-4-5-20251001",
            "Claude Haiku 4.5",
            1_760_486_400,
            64_000,
        ),
    ];

    specs
        .into_iter()
        .map(|(id, display_name, created, max_tokens)| Model {
            listed: true,
            id: id.to_string(),
            object: "model".to_string(),
            created,
            created_at: crate::platform::claude::types::model_created_at_rfc3339(created),
            owned_by: "anthropic".to_string(),
            display_name: display_name.to_string(),
            model_type: "model".to_string(),
            max_tokens,
            max_input_tokens: None,
            context_window: None,
        })
        .collect()
}

pub(crate) fn model_created_at(model: &str) -> i64 {
    // 稳定即可：同一模型每次 /v1/models 返回相同元数据。带日期后缀的用日期，否则按版本号排序给一个单调时间。
    let normalized = normalize_model_id(model);
    if let Some(date) = normalized
        .rsplit('-')
        .next()
        .filter(|seg| seg.len() == 8 && seg.bytes().all(|b| b.is_ascii_digit()))
    {
        let (y, m, d) = (&date[..4], &date[4..6], &date[6..8]);
        if let (Ok(y), Ok(m), Ok(d)) = (y.parse::<i32>(), m.parse::<u32>(), d.parse::<u32>())
            && let Some(dt) = chrono::NaiveDate::from_ymd_opt(y, m, d)
        {
            return dt
                .and_hms_opt(0, 0, 0)
                .map(|t| t.and_utc().timestamp())
                .unwrap_or(UNKNOWN_MODEL_CREATED_AT);
        }
    }
    let versions = model_version_numbers(&normalized);
    if versions.is_empty() {
        return UNKNOWN_MODEL_CREATED_AT;
    }
    // 4.5 -> 2025-09, 4.6 -> 2026-02, 5.x -> 2026-06 起；只求单调，不求精确。
    let major = versions[0] as i64;
    let minor = versions.get(1).copied().unwrap_or(0) as i64;
    UNKNOWN_MODEL_CREATED_AT + (major * 12 + minor) * 30 * 86_400
}

/// 2025-01-01T00:00:00Z，用于上游目录中没有发布时间的模型。
const UNKNOWN_MODEL_CREATED_AT: i64 = 1_735_689_600;
