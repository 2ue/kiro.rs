use crate::common::model_id::normalize_model_id;

pub fn expand_claude_supported_model_variants(
    models: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let mut out = Vec::new();
    for model in models {
        let Some(model) = normalize_model_id(&model) else {
            continue;
        };
        if !model.starts_with("claude-") {
            continue;
        }
        for variant in claude_model_variants(&model) {
            push_unique_model(&mut out, variant);
        }
    }
    out
}

fn push_unique_model(out: &mut Vec<String>, model: String) {
    if model.trim().is_empty() {
        return;
    }
    if out.iter().any(|existing| existing == &model) {
        return;
    }
    out.push(model);
}

fn claude_model_variants(model: &str) -> Vec<String> {
    let (base, suffix) = split_supported_model_suffix(model);
    let mut variants = Vec::new();
    push_unique_model(&mut variants, apply_supported_model_suffix(&base, suffix));

    for base_variant in claude_base_model_variants(&base) {
        push_unique_model(
            &mut variants,
            apply_supported_model_suffix(&base_variant, suffix),
        );
    }
    variants
}

fn split_supported_model_suffix(model: &str) -> (String, Option<&'static str>) {
    if let Some(base) = model.strip_suffix("-thinking") {
        return (base.to_string(), Some("-thinking"));
    }
    (model.to_string(), None)
}

fn apply_supported_model_suffix(model: &str, suffix: Option<&str>) -> String {
    match suffix {
        Some(suffix) => format!("{model}{suffix}"),
        None => model.to_string(),
    }
}

fn claude_base_model_variants(model: &str) -> Vec<String> {
    let parts = model.split('-').collect::<Vec<_>>();
    let mut out = Vec::new();

    if let Some((family, major, minor, date)) = parse_modern_claude_model(&parts) {
        let dash = minor.map(|minor| format!("claude-{family}-{major}-{minor}"));
        let base = minor
            .map(|minor| format!("claude-{family}-{major}-{minor}"))
            .unwrap_or_else(|| format!("claude-{family}-{major}"));

        if let Some(dash) = dash.as_deref() {
            push_unique_model(&mut out, dash.to_string());
        }
        push_unique_model(&mut out, base.clone());

        if let Some(date) = date {
            let dated = minor
                .map(|minor| format!("claude-{family}-{major}-{minor}-{date}"))
                .unwrap_or_else(|| format!("claude-{family}-{major}-{date}"));
            push_unique_model(&mut out, dated);
        }
        return out;
    }

    if let Some((family, date)) = parse_legacy_claude_35_model(&parts) {
        push_unique_model(&mut out, format!("claude-3-5-{family}"));
        if let Some(date) = date {
            push_unique_model(&mut out, format!("claude-3-5-{family}-{date}"));
        }
    }

    out
}

fn parse_modern_claude_model<'a>(
    parts: &'a [&str],
) -> Option<(&'a str, &'a str, Option<&'a str>, Option<&'a str>)> {
    if parts.len() < 3 || parts.first().copied() != Some("claude") {
        return None;
    }
    let family = parts.get(1).copied()?;
    if !family.chars().all(|ch| ch.is_ascii_lowercase()) {
        return None;
    }
    let version = parts.get(2).copied()?;
    if !version.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    match parts.len() {
        3 => Some((family, version, None, None)),
        4 => {
            let next = parts[3];
            if is_yyyymmdd(next) {
                Some((family, version, None, Some(next)))
            } else if next.chars().all(|ch| ch.is_ascii_digit()) {
                Some((family, version, Some(next), None))
            } else {
                None
            }
        }
        _ => {
            let minor = parts[3];
            let date = parts[4];
            if minor.chars().all(|ch| ch.is_ascii_digit()) && is_yyyymmdd(date) {
                Some((family, version, Some(minor), Some(date)))
            } else {
                None
            }
        }
    }
}

fn parse_legacy_claude_35_model<'a>(parts: &'a [&str]) -> Option<(&'a str, Option<&'a str>)> {
    if parts.len() < 3 || parts.first().copied() != Some("claude") {
        return None;
    }
    if parts.get(1).copied() == Some("3") && parts.get(2).copied() == Some("5") {
        let family = parts.get(3).copied()?;
        if matches!(family, "sonnet" | "haiku") {
            let date = parts.get(4).copied().filter(|value| is_yyyymmdd(value));
            return Some((family, date));
        }
    }
    None
}

fn is_yyyymmdd(value: &str) -> bool {
    value.len() == 8 && value.chars().all(|ch| ch.is_ascii_digit())
}

/// `[1m]` selects the 1M context window of the same model, so it never changes which
/// credentials can serve it. Handles both `x[1m]` and `x[1m]-thinking`.
fn strip_context_window_suffix(model: String) -> String {
    if let Some(base) = model.strip_suffix("[1m]") {
        return base.to_string();
    }
    if let Some(base) = model
        .strip_suffix("-thinking")
        .and_then(|base| base.strip_suffix("[1m]"))
    {
        return format!("{base}-thinking");
    }
    model
}

pub(crate) fn support_match_variants(model: String) -> Vec<String> {
    let model = strip_context_window_suffix(model);
    let mut variants = expand_claude_supported_model_variants([model.clone()]);
    if let Some(base) = model.strip_suffix("-thinking") {
        variants.extend(expand_claude_supported_model_variants([base.to_string()]));
    } else {
        variants.extend(expand_claude_supported_model_variants([format!(
            "{model}-thinking"
        )]));
    }
    if variants.is_empty() {
        variants.push(model);
    }
    variants.sort();
    variants.dedup();
    variants
}

pub(crate) fn account_model_request_variants(model: &str) -> Vec<String> {
    account_model_variants(model, false)
}

pub(crate) fn account_model_allowlist_variants(model: &str) -> Vec<String> {
    account_model_variants(model, true)
}

fn account_model_variants(model: &str, add_family_alias: bool) -> Vec<String> {
    let (base, thinking, one_m) = split_account_model_suffix(model);
    let mut variants = vec![model.to_string()];

    let mut add_base_variants = |value: &str| {
        let value = value.trim();
        if value.is_empty() {
            return;
        }
        let official_model = official_claude_model_reference(value);
        let seeds = if let Some(official_model) = official_model.as_deref() {
            expand_claude_supported_model_variants(vec![official_model.to_string()])
        } else {
            Vec::new()
        };
        if seeds.is_empty() {
            push_account_model_variant(
                &mut variants,
                apply_account_model_suffix(value, thinking, one_m),
            );
        } else {
            for seed in seeds {
                push_account_model_variant(
                    &mut variants,
                    apply_account_model_suffix(&seed, thinking, one_m),
                );
                if let Some(short) = seed.strip_prefix("claude-") {
                    push_account_model_variant(
                        &mut variants,
                        apply_account_model_suffix(short, thinking, one_m),
                    );
                }
            }
        }

        // These are compatibility identifiers, not concrete version choices.
        // They let an allowlist expressed as a concrete Claude family accept
        // a Claude Code alias without changing the outbound model id.
        if add_family_alias
            && let Some(family) = official_claude_family(value)
            && is_account_official_claude_model(value)
        {
            push_account_model_variant(
                &mut variants,
                apply_account_model_suffix(family, thinking, one_m),
            );
            let without_claude = value.strip_prefix("claude-").unwrap_or(value);
            push_account_model_variant(
                &mut variants,
                apply_account_model_suffix(without_claude, thinking, one_m),
            );
        }
    };

    // Accounts use their own Claude Code mapping rules. This helper only
    // expands dated/base, thinking and [1m] spellings;
    // it must never select a local 上游 model version.
    add_base_variants(&base);

    variants
}

/// Returns true only for the Claude model shapes that are safe to family-map.
///
/// External-pool allowlists may contain arbitrary provider-specific names. A
/// substring such as `tenant-haiku-model` must therefore remain exact-only;
/// accepting every `claude-*` value here would make a custom name match a
/// different model family through `map_model`.
fn is_account_official_claude_model(model: &str) -> bool {
    let Some(rest) = model.strip_prefix("claude-") else {
        return false;
    };
    let parts = rest.split('-').collect::<Vec<_>>();
    let is_family = |value: &str| matches!(value, "opus" | "sonnet" | "haiku");
    let all_digits = |value: &str| !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit());
    let valid_version = all_digits;
    let valid_date = |value: &str| account_is_yyyymmdd(value);

    match parts.as_slice() {
        ["3", "5", family] => is_family(family),
        ["3", "5", family, date] => is_family(family) && valid_date(date),
        [family, version] => is_family(family) && valid_version(version),
        [family, major, third] => {
            is_family(family) && all_digits(major) && (all_digits(third) || valid_date(third))
        }
        [family, major, minor, date] => {
            is_family(family) && all_digits(major) && all_digits(minor) && valid_date(date)
        }
        _ => false,
    }
}

fn official_claude_family(model: &str) -> Option<&'static str> {
    let normalized = model.trim().to_ascii_lowercase();
    if !matches!(
        normalized.as_str(),
        "opus" | "opusplan" | "sonnet" | "haiku"
    ) && !is_account_official_claude_model(&normalized)
    {
        return None;
    }
    match normalized.as_str() {
        "opus" | "opusplan" => Some("opus"),
        "sonnet" => Some("sonnet"),
        "haiku" => Some("haiku"),
        _ if normalized.starts_with("claude-opus-") => Some("opus"),
        _ if normalized.starts_with("claude-sonnet-") => Some("sonnet"),
        _ if normalized.starts_with("claude-haiku-") => Some("haiku"),
        _ => None,
    }
}

/// Return a canonical `claude-*` spelling for an official Claude Code model
/// reference, including the short family forms used by pool allowlists.
fn official_claude_model_reference(model: &str) -> Option<String> {
    let normalized = model.trim().to_ascii_lowercase();
    if matches!(
        normalized.as_str(),
        "opus" | "opusplan" | "sonnet" | "haiku"
    ) {
        return Some(format!("claude-{normalized}"));
    }
    if is_account_official_claude_model(&normalized) {
        return Some(normalized);
    }
    let short = normalized
        .strip_prefix("opus-")
        .or_else(|| normalized.strip_prefix("sonnet-"))
        .or_else(|| normalized.strip_prefix("haiku-"))?;
    let family = normalized.split('-').next()?;
    let candidate = format!("claude-{family}-{short}");
    is_account_official_claude_model(&candidate).then_some(candidate)
}

fn account_is_yyyymmdd(value: &str) -> bool {
    value.len() == 8 && value.chars().all(|ch| ch.is_ascii_digit())
}

pub(crate) fn split_account_model_suffix(model: &str) -> (String, bool, bool) {
    let mut base = model;
    let one_m = base.strip_suffix("[1m]").is_some();
    if one_m {
        base = base.strip_suffix("[1m]").unwrap_or(base);
    }
    let thinking = base.strip_suffix("-thinking").is_some();
    if thinking {
        base = base.strip_suffix("-thinking").unwrap_or(base);
    }
    (base.to_string(), thinking, one_m)
}

fn apply_account_model_suffix(base: &str, thinking: bool, one_m: bool) -> String {
    let mut model = base.to_string();
    if thinking {
        model.push_str("-thinking");
    }
    if one_m {
        model.push_str("[1m]");
    }
    model
}

fn push_account_model_variant(variants: &mut Vec<String>, model: String) {
    if model.is_empty() || variants.iter().any(|existing| existing == &model) {
        return;
    }
    variants.push(model);
}

pub(crate) fn normalize_routing_model_id(model: &str) -> Option<String> {
    let normalized = crate::common::model_id::normalize_model_id(model).unwrap_or_default();
    normalize_model_id(normalized.strip_prefix("anthropic/").unwrap_or(&normalized))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_pool_claude_models_to_common_official_request_forms() {
        assert_eq!(
            expand_claude_supported_model_variants(vec![
                "claude-sonnet-4-5".to_string(),
                "claude-opus-4-8".to_string(),
                "auto".to_string(),
            ]),
            vec!["claude-sonnet-4-5", "claude-opus-4-8",]
        );
    }

    #[test]
    fn expands_dated_claude_models_back_to_short_forms() {
        assert_eq!(
            expand_claude_supported_model_variants(vec![
                "claude-sonnet-4-5-20250929".to_string(),
                "claude-3-5-haiku-20241022".to_string(),
            ]),
            vec![
                "claude-sonnet-4-5-20250929",
                "claude-sonnet-4-5",
                "claude-3-5-haiku-20241022",
                "claude-3-5-haiku",
            ]
        );
    }

    #[test]
    fn expands_thinking_suffix_without_family_fallback() {
        assert_eq!(
            expand_claude_supported_model_variants(vec![
                "claude-opus-4-8-thinking".to_string(),
                "claude-sonnet-5".to_string(),
            ]),
            vec!["claude-opus-4-8-thinking", "claude-sonnet-5",]
        );
    }
}
