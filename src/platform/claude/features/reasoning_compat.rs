//! Claude reasoning 控制的验证、兼容归一化与定点改写。

use bytes::Bytes;
use std::collections::HashSet;

use crate::platform::claude::probe::{
    JsonScanBudget, RawMessagesBodyProbe, parse_json_string_at, skip_json_value, skip_json_ws,
};
#[cfg(test)]
use crate::platform::claude::probe::{
    deserialize_messages_request_with_probe, probe_raw_messages_body,
};

const MAX_REASONING_PROTOCOL_FIELD_BYTES: usize = 16 * 1024;
const MAX_REASONING_PROTOCOL_SCAN_WORK_UNITS: usize = MAX_REASONING_PROTOCOL_FIELD_BYTES * 2;

#[derive(Debug, Clone)]
pub(crate) struct RawReasoningProtocolNormalization {
    pub(crate) body: Bytes,
    pub(crate) thinking_type: String,
    pub(crate) original_max_tokens: Option<i64>,
    pub(crate) normalized_max_tokens: Option<i32>,
    pub(crate) original_budget_tokens: Option<i64>,
    pub(crate) normalized_budget_tokens: Option<i32>,
    pub(crate) normalization_reason: String,
}

/// Validate the two small top-level reasoning controls before raw external
/// passthrough. The request bytes are never rewritten or fully materialized as
/// a JSON DOM, so a valid raw route remains byte-identical.
#[cfg(test)]
pub(crate) fn validate_raw_reasoning_protocol(raw_body: &Bytes) -> Result<(), String> {
    let probe = probe_raw_messages_body(raw_body);
    validate_raw_reasoning_protocol_with_probe(raw_body, &probe)
}

pub(crate) fn validate_raw_reasoning_protocol_with_probe(
    raw_body: &Bytes,
    probe: &RawMessagesBodyProbe,
) -> Result<(), String> {
    if !probe.matches_body(raw_body) {
        return Err("raw request probe does not match the request body snapshot".to_string());
    }
    if let Some(error) = probe.scan_error() {
        return Err(error.to_string());
    }
    if probe.duplicate_model_field
        || probe.duplicate_stream_field
        || probe.duplicate_max_tokens_field
        || probe.duplicate_thinking_field
        || probe.duplicate_output_config_field
    {
        return Err(
            "model, stream, max_tokens, thinking, and output_config must not be repeated"
                .to_string(),
        );
    }

    if probe.max_tokens_present {
        let max_tokens = probe
            .max_tokens
            .ok_or_else(|| "max_tokens must be an integer".to_string())?;
        if !(1..=i32::MAX as i64).contains(&max_tokens) {
            return Err("max_tokens must be between 1 and 2147483647".to_string());
        }
    }

    let thinking = parse_bounded_protocol_value(raw_body, probe.thinking_value_span.as_ref())?;
    let output_config =
        parse_bounded_protocol_value(raw_body, probe.output_config_value_span.as_ref())?;
    for (name, span) in [
        ("thinking", probe.thinking_value_span.as_ref()),
        ("output_config", probe.output_config_value_span.as_ref()),
    ] {
        if let Some(span) = span {
            if json_object_has_duplicate_keys(&raw_body[span.clone()])? {
                return Err(format!("{name} must not contain repeated fields"));
            }
        }
    }

    match output_config.as_ref() {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::Object(object)) => {
            let effort = object
                .get("effort")
                .map(|value| {
                    value
                        .as_str()
                        .ok_or_else(|| "output_config.effort must be a string".to_string())
                })
                .transpose()?;
            if effort.is_some_and(|effort| {
                crate::platform::claude::types::parse_thinking_effort(effort).is_none()
            }) {
                return Err(format!(
                    "output_config.effort must be one of: {}",
                    crate::platform::claude::types::THINKING_EFFORT_VALUES.join(", ")
                ));
            }
        }
        Some(_) => return Err("output_config must be an object".to_string()),
    }

    match thinking.as_ref() {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::Object(object)) => {
            let thinking_type = object
                .get("type")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "thinking.type is required and must be a string".to_string())?;
            if !matches!(thinking_type, "enabled" | "adaptive" | "disabled") {
                return Err("thinking.type must be one of: enabled, adaptive, disabled".to_string());
            }
            match thinking_type {
                "enabled" => {
                    let budget = object
                        .get("budget_tokens")
                        .map(|value| {
                            value.as_i64().ok_or_else(|| {
                                "thinking.budget_tokens must be an integer".to_string()
                            })
                        })
                        .transpose()?
                        .ok_or_else(|| {
                            "thinking.budget_tokens is required when thinking.type is enabled"
                                .to_string()
                        })?;
                    if !(1_024..=i32::MAX as i64).contains(&budget) {
                        return Err("thinking.budget_tokens must be between 1024 and 2147483647"
                            .to_string());
                    }
                    if probe
                        .max_tokens
                        .is_some_and(|max_tokens| budget >= max_tokens)
                    {
                        return Err(
                            "thinking.budget_tokens must be less than max_tokens".to_string()
                        );
                    }
                }
                "adaptive" | "disabled" if object.contains_key("budget_tokens") => {
                    return Err(format!(
                        "thinking.budget_tokens is not valid when thinking.type is {thinking_type}"
                    ));
                }
                _ => {}
            }
        }
        Some(_) => return Err("thinking must be an object".to_string()),
    };

    Ok(())
}

const MIN_ENABLED_THINKING_BUDGET_TOKENS: i32 = 1_024;
const DEFAULT_ENABLED_THINKING_BUDGET_TOKENS: i32 = 20_000;
const DEFAULT_BOUNDED_EXPANSION_MAX_TOKENS: i32 = 128_000;
const MAX_BOUNDED_EXPANSION_DELTA_TOKENS: i64 = 64_000;

/// Normalize recoverable Anthropic thinking controls before every route is chosen.
///
/// An enabled-thinking request needs `1024 <= budget_tokens < max_tokens`. Some
/// Claude-compatible clients send an equality boundary while adapting their own
/// output limit. Rejecting that request locally makes account selection and
/// upstream routing irrelevant. We preserve the user's enabled-thinking intent
/// with a bounded expansion policy:
///
/// * equality (`budget == max`) is repaired by subtracting one from the budget;
/// * a larger budget is preserved only when `max` can be raised to `budget + 1`
///   within the known model limit, a 2x expansion bound, and a 64K delta bound;
/// * otherwise the original max is preserved and the budget is clipped to `max - 1`.
///
/// A missing budget uses a conservative value that leaves at least 1024 output
/// tokens available whenever the requested max is large enough.
///
/// This is deliberately a surgical rewrite: only the small top-level
/// `thinking` and `max_tokens` values are materialized. Messages, tools,
/// images, and historical thinking signatures retain their original bytes.
#[cfg(test)]
pub(crate) fn normalize_raw_reasoning_protocol_with_probe(
    raw_body: &Bytes,
    probe: &RawMessagesBodyProbe,
) -> Result<Option<RawReasoningProtocolNormalization>, String> {
    normalize_raw_reasoning_protocol_with_probe_and_limit(raw_body, probe, None)
}

/// Variant of [`normalize_raw_reasoning_protocol_with_probe`] that accepts an
/// authoritative model output limit when the request entry point has one.
pub(crate) fn normalize_raw_reasoning_protocol_with_probe_and_limit(
    raw_body: &Bytes,
    probe: &RawMessagesBodyProbe,
    model_max_output_tokens: Option<i32>,
) -> Result<Option<RawReasoningProtocolNormalization>, String> {
    if !probe.matches_body(raw_body) {
        return Err("raw request probe does not match the request body snapshot".to_string());
    }
    if probe.duplicate_max_tokens_field || probe.duplicate_thinking_field {
        // Leave ambiguous JSON untouched. The ordinary protocol validator will
        // return its precise duplicate-field error.
        return Ok(None);
    }
    if let Some(error) = probe.scan_error() {
        return Err(error.to_string());
    }

    let Some(thinking_span) = probe.thinking_value_span.as_ref() else {
        return Ok(None);
    };
    if json_object_has_duplicate_keys(&raw_body[thinking_span.clone()])? {
        return Ok(None);
    }
    let Some(serde_json::Value::Object(mut thinking)) =
        parse_bounded_protocol_value(raw_body, Some(thinking_span))?
    else {
        return Ok(None);
    };
    let Some(thinking_type) = thinking
        .get("type")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
    else {
        return Ok(None);
    };

    let original_max_tokens = probe.max_tokens;
    let mut normalized_max_tokens = match probe.max_tokens {
        Some(max_tokens) => match i32::try_from(max_tokens) {
            Ok(max_tokens) => max_tokens,
            Err(_) => return Ok(None),
        },
        None => return Ok(None),
    };
    let mut original_budget_tokens = None;
    let mut rewrite_thinking = false;
    let mut rewrite_max_tokens = false;
    let mut normalization_reason = String::new();

    let normalized_budget_tokens = match thinking_type.as_str() {
        "enabled" => {
            original_budget_tokens = thinking
                .get("budget_tokens")
                .and_then(serde_json::Value::as_i64);
            if thinking.contains_key("budget_tokens") && original_budget_tokens.is_none() {
                // Preserve malformed user input for the strict validator. It
                // remains a public 400 with the established error semantics.
                return Ok(None);
            }
            let requested_budget = original_budget_tokens.unwrap_or_else(|| {
                let conservative_max =
                    normalized_max_tokens.saturating_sub(MIN_ENABLED_THINKING_BUDGET_TOKENS);
                i64::from(
                    DEFAULT_ENABLED_THINKING_BUDGET_TOKENS
                        .min(conservative_max.max(MIN_ENABLED_THINKING_BUDGET_TOKENS)),
                )
            });
            let mut budget = match i32::try_from(requested_budget) {
                Ok(budget) => budget.max(MIN_ENABLED_THINKING_BUDGET_TOKENS),
                Err(_) => return Ok(None),
            };
            if original_budget_tokens.is_some()
                && requested_budget < i64::from(MIN_ENABLED_THINKING_BUDGET_TOKENS)
            {
                normalization_reason = "raise_budget_to_minimum".to_string();
            }

            if normalized_max_tokens <= MIN_ENABLED_THINKING_BUDGET_TOKENS {
                // There is no valid enabled-thinking pair below this threshold.
                // Keep the repair bounded to the smallest compatible values
                // instead of expanding max_tokens to a large requested budget.
                normalized_max_tokens = MIN_ENABLED_THINKING_BUDGET_TOKENS + 1;
                budget = MIN_ENABLED_THINKING_BUDGET_TOKENS;
                rewrite_max_tokens = true;
                normalization_reason = "raise_small_max_to_minimum_pair".to_string();
            } else if budget == normalized_max_tokens {
                budget = normalized_max_tokens - 1;
                normalization_reason = "clamp_equal_budget_to_max_minus_one".to_string();
            } else if budget > normalized_max_tokens {
                let candidate_max = i64::from(budget).saturating_add(1);
                let current_max = i64::from(normalized_max_tokens);
                let model_limit = i64::from(
                    model_max_output_tokens
                        .filter(|tokens| *tokens > 0)
                        .unwrap_or(DEFAULT_BOUNDED_EXPANSION_MAX_TOKENS),
                );
                let ratio_limit = current_max.saturating_mul(2).saturating_add(1);
                let expansion_delta = candidate_max.saturating_sub(current_max);
                let can_expand = candidate_max <= model_limit
                    && candidate_max <= i64::from(DEFAULT_BOUNDED_EXPANSION_MAX_TOKENS)
                    && candidate_max <= ratio_limit
                    && expansion_delta <= MAX_BOUNDED_EXPANSION_DELTA_TOKENS
                    && candidate_max <= i64::from(i32::MAX);
                if can_expand {
                    normalized_max_tokens = candidate_max as i32;
                    rewrite_max_tokens = true;
                    normalization_reason = "bounded_expand_max_to_preserve_budget".to_string();
                } else {
                    budget = normalized_max_tokens - 1;
                    normalization_reason = "clamp_budget_to_max_minus_one".to_string();
                }
            }

            if original_budget_tokens != Some(i64::from(budget)) {
                thinking.insert("budget_tokens".to_string(), serde_json::Value::from(budget));
                rewrite_thinking = true;
            }
            if original_budget_tokens.is_none() && normalization_reason.is_empty() {
                normalization_reason = "default_missing_budget".to_string();
            }
            Some(budget)
        }
        "adaptive" | "disabled" => {
            if thinking.remove("budget_tokens").is_some() {
                rewrite_thinking = true;
                normalization_reason = "remove_budget_for_non_enabled_thinking".to_string();
            }
            None
        }
        _ => return Ok(None),
    };

    if !rewrite_thinking && !rewrite_max_tokens {
        return Ok(None);
    }

    let mut replacements = Vec::with_capacity(2);
    if rewrite_max_tokens {
        let Some(max_tokens_span) = probe.max_tokens_value_span.as_ref() else {
            return Ok(None);
        };
        replacements.push((
            max_tokens_span.clone(),
            normalized_max_tokens.to_string().into_bytes(),
        ));
    }
    if rewrite_thinking {
        let encoded_thinking =
            serde_json::to_vec(&serde_json::Value::Object(thinking)).map_err(|error| {
                format!("failed to serialize normalized thinking configuration: {error}")
            })?;
        replacements.push((thinking_span.clone(), encoded_thinking));
    }
    replacements.sort_unstable_by_key(|(span, _)| span.start);

    let replacement_len_delta = replacements.iter().fold(0isize, |delta, (span, bytes)| {
        delta + bytes.len() as isize - (span.end - span.start) as isize
    });
    let mut out = Vec::with_capacity(raw_body.len().saturating_add_signed(replacement_len_delta));
    let mut cursor = 0;
    for (span, bytes) in replacements {
        out.extend_from_slice(&raw_body[cursor..span.start]);
        out.extend_from_slice(&bytes);
        cursor = span.end;
    }
    out.extend_from_slice(&raw_body[cursor..]);

    Ok(Some(RawReasoningProtocolNormalization {
        body: Bytes::from(out),
        thinking_type,
        original_max_tokens,
        normalized_max_tokens: Some(normalized_max_tokens),
        original_budget_tokens,
        normalized_budget_tokens,
        normalization_reason,
    }))
}

/// Thinking types newer Claude Code clients send that are not part of the Messages API contract
/// this proxy enforces. Each maps to the closest supported type; unknown values still fail.
const COMPATIBLE_THINKING_TYPE_ALIASES: &[(&str, &str)] = &[
    // claude-cli 2.1.296: reasoning between tool calls, i.e. model-chosen thinking.
    ("between_tools", "adaptive"),
];

/// What [`normalize_raw_client_reasoning_aliases_with_switches`] did to `output_config.effort`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EffortRewrite {
    /// `"none"`: no explicit effort.
    DroppedNone,
    /// Case or whitespace fixed, e.g. `" High "` → `high`.
    Normalized {
        original: String,
        normalized: &'static str,
    },
    /// Empty or unknown value dropped; the request continues without an explicit effort.
    DroppedUnknown { original: String },
}

/// The rewritten body plus what was changed, so the caller can log or record the original value.
#[derive(Debug)]
pub(crate) struct ReasoningAliasRewrite {
    pub(crate) body: Bytes,
    pub(crate) effort: Option<EffortRewrite>,
    pub(crate) thinking_type: Option<(String, &'static str)>,
}

/// Longest original effort value kept in logs and records.
const MAX_RECORDED_EFFORT_CHARS: usize = 64;

/// The client's `output_config.effort`, truncated, for recording why a request was rejected.
/// `None` when there is no string effort or the field cannot be read safely.
pub(crate) fn raw_output_effort_for_record(
    raw_body: &Bytes,
    probe: &RawMessagesBodyProbe,
) -> Option<String> {
    if !probe.matches_body(raw_body) {
        return None;
    }
    match parse_bounded_protocol_value(raw_body, probe.output_config_value_span.as_ref()) {
        Ok(Some(serde_json::Value::Object(output_config))) => output_config
            .get("effort")
            .and_then(serde_json::Value::as_str)
            .map(bounded_effort),
        _ => None,
    }
}

fn bounded_effort(value: &str) -> String {
    value.chars().take(MAX_RECORDED_EFFORT_CHARS).collect()
}

/// Decides what to do with a string `output_config.effort` under the given switches.
/// `None` leaves the value alone (valid, or the switch that would handle it is off).
fn effort_rewrite(
    effort: &str,
    switches: &crate::config::LocalRequestCompatConfig,
) -> Option<EffortRewrite> {
    if crate::platform::claude::types::parse_thinking_effort(effort).is_some() {
        return None;
    }
    let trimmed = effort.trim();
    if trimmed.eq_ignore_ascii_case("none") {
        return switches
            .drop_effort_none
            .then_some(EffortRewrite::DroppedNone);
    }
    let lowered = trimmed.to_ascii_lowercase();
    if let Some(normalized) = crate::platform::claude::types::parse_thinking_effort(&lowered) {
        return switches
            .normalize_effort_case
            .then(|| EffortRewrite::Normalized {
                original: bounded_effort(effort),
                normalized,
            });
    }
    switches
        .drop_unknown_effort
        .then(|| EffortRewrite::DroppedUnknown {
            original: bounded_effort(effort),
        })
}

/// Rewrites client reasoning controls that newer Claude Code versions send but the entry
/// validator does not accept, so the request continues instead of failing with
/// `invalid_reasoning_protocol`. Kept for callers and tests that want every rewrite on.
#[cfg(test)]
pub(crate) fn normalize_raw_client_reasoning_aliases_with_probe(
    raw_body: &Bytes,
    probe: &RawMessagesBodyProbe,
) -> Result<Option<Bytes>, String> {
    normalize_raw_client_reasoning_aliases_with_switches(
        raw_body,
        probe,
        &crate::config::LocalRequestCompatConfig::default(),
    )
    .map(|rewrite| rewrite.map(|rewrite| rewrite.body))
}

/// Rewrites client reasoning controls the entry validator does not accept, each behind its own
/// `localRequestCompat` switch:
/// - `output_config.effort: "none"` is dropped (`dropEffortNone`).
/// - Effort with odd case or whitespace becomes the canonical value (`normalizeEffortCase`).
/// - Empty or unknown effort is dropped (`dropUnknownEffort`).
/// - `thinking.type` aliases in [`COMPATIBLE_THINKING_TYPE_ALIASES`] map to a supported type
///   (`thinkingTypeAliases`).
///
/// A switch that is off leaves its case for the strict validator. Duplicate fields and duplicate
/// keys are always left untouched for the strict validator.
pub(crate) fn normalize_raw_client_reasoning_aliases_with_switches(
    raw_body: &Bytes,
    probe: &RawMessagesBodyProbe,
    switches: &crate::config::LocalRequestCompatConfig,
) -> Result<Option<ReasoningAliasRewrite>, String> {
    if !probe.matches_body(raw_body) {
        return Err("raw request probe does not match the request body snapshot".to_string());
    }
    if !switches.rewrites_reasoning_aliases() {
        return Ok(None);
    }
    let mut replacements = Vec::with_capacity(2);
    let mut effort_change = None;
    let mut thinking_type_change = None;

    if !probe.duplicate_output_config_field
        && let Some(span) = probe.output_config_value_span.as_ref()
        && !json_object_has_duplicate_keys(&raw_body[span.clone()])?
        && let Some(serde_json::Value::Object(mut output_config)) =
            parse_bounded_protocol_value(raw_body, Some(span))?
        && let Some(rewrite) = output_config
            .get("effort")
            .and_then(serde_json::Value::as_str)
            .and_then(|effort| effort_rewrite(effort, switches))
    {
        match &rewrite {
            EffortRewrite::Normalized { normalized, .. } => {
                output_config.insert("effort".to_string(), serde_json::Value::from(*normalized));
            }
            EffortRewrite::DroppedNone | EffortRewrite::DroppedUnknown { .. } => {
                output_config.remove("effort");
            }
        }
        let encoded = serde_json::to_vec(&serde_json::Value::Object(output_config))
            .map_err(|error| format!("failed to serialize normalized output_config: {error}"))?;
        replacements.push((span.clone(), encoded));
        effort_change = Some(rewrite);
    }

    if switches.thinking_type_aliases
        && !probe.duplicate_thinking_field
        && let Some(span) = probe.thinking_value_span.as_ref()
        && !json_object_has_duplicate_keys(&raw_body[span.clone()])?
        && let Some(serde_json::Value::Object(mut thinking)) =
            parse_bounded_protocol_value(raw_body, Some(span))?
        && let Some((original, target)) = thinking
            .get("type")
            .and_then(serde_json::Value::as_str)
            .and_then(|thinking_type| {
                let lowered = thinking_type.trim().to_ascii_lowercase();
                COMPATIBLE_THINKING_TYPE_ALIASES
                    .iter()
                    .find(|(alias, _)| *alias == lowered)
                    .map(|(_, target)| (bounded_effort(thinking_type), *target))
            })
    {
        thinking.insert("type".to_string(), serde_json::Value::from(target));
        let encoded = serde_json::to_vec(&serde_json::Value::Object(thinking))
            .map_err(|error| format!("failed to serialize normalized thinking: {error}"))?;
        replacements.push((span.clone(), encoded));
        thinking_type_change = Some((original, target));
    }

    if replacements.is_empty() {
        return Ok(None);
    }
    replacements.sort_unstable_by_key(|(span, _)| span.start);
    let mut out = Vec::with_capacity(raw_body.len());
    let mut cursor = 0;
    for (span, bytes) in replacements {
        out.extend_from_slice(&raw_body[cursor..span.start]);
        out.extend_from_slice(&bytes);
        cursor = span.end;
    }
    out.extend_from_slice(&raw_body[cursor..]);
    Ok(Some(ReasoningAliasRewrite {
        body: Bytes::from(out),
        effort: effort_change,
        thinking_type: thinking_type_change,
    }))
}

fn parse_bounded_protocol_value(
    raw_body: &Bytes,
    span: Option<&std::ops::Range<usize>>,
) -> Result<Option<serde_json::Value>, String> {
    let Some(span) = span else {
        return Ok(None);
    };
    let len = span.end.saturating_sub(span.start);
    if len > MAX_REASONING_PROTOCOL_FIELD_BYTES {
        return Err(format!(
            "thinking/output_config exceeds the {} byte protocol field limit",
            MAX_REASONING_PROTOCOL_FIELD_BYTES
        ));
    }
    serde_json::from_slice(&raw_body[span.clone()])
        .map(Some)
        .map_err(|error| format!("invalid thinking/output_config JSON: {error}"))
}

fn json_object_has_duplicate_keys(bytes: &[u8]) -> Result<bool, String> {
    let mut budget = JsonScanBudget::new(MAX_REASONING_PROTOCOL_SCAN_WORK_UNITS);
    let mut i = skip_json_ws(bytes, 0, &mut budget)
        .map_err(|_| "reasoning control object scan exceeded its work limit".to_string())?;
    if bytes.get(i) != Some(&b'{') {
        return Ok(false);
    }
    budget
        .consume(1)
        .map_err(|_| "reasoning control object scan exceeded its work limit".to_string())?;
    budget
        .observe_depth(1)
        .map_err(|_| "reasoning control object nesting is too deep".to_string())?;
    i += 1;
    let mut seen = HashSet::new();
    loop {
        i = skip_json_ws(bytes, i, &mut budget)
            .map_err(|_| "reasoning control object scan exceeded its work limit".to_string())?;
        if bytes.get(i) == Some(&b'}') {
            return Ok(false);
        }
        let (key, key_end) = parse_json_string_at(bytes, i, &mut budget)
            .map_err(|_| "invalid reasoning control object key".to_string())?;
        if !seen.insert(key) {
            return Ok(true);
        }
        i = skip_json_ws(bytes, key_end, &mut budget)
            .map_err(|_| "reasoning control object scan exceeded its work limit".to_string())?;
        if bytes.get(i) != Some(&b':') {
            return Err("invalid reasoning control object".to_string());
        }
        budget
            .consume(1)
            .map_err(|_| "reasoning control object scan exceeded its work limit".to_string())?;
        i = skip_json_ws(bytes, i + 1, &mut budget)
            .map_err(|_| "reasoning control object scan exceeded its work limit".to_string())?;
        let value_end = skip_json_value(bytes, i, 1, &mut budget)
            .map_err(|_| "invalid reasoning control object value".to_string())?;
        i = skip_json_ws(bytes, value_end, &mut budget)
            .map_err(|_| "reasoning control object scan exceeded its work limit".to_string())?;
        match bytes.get(i) {
            Some(b',') => {
                budget.consume(1).map_err(|_| {
                    "reasoning control object scan exceeded its work limit".to_string()
                })?;
                i += 1;
            }
            Some(b'}') => return Ok(false),
            _ => return Err("invalid reasoning control object".to_string()),
        }
    }
}

pub(crate) fn normalize_reasoning_value(
    value: &mut serde_json::Value,
    switches: &crate::config::LocalRequestCompatConfig,
    model_max_output_tokens: Option<i32>,
) -> Result<(), String> {
    if let Some(effort) = value
        .pointer("/output_config/effort")
        .and_then(serde_json::Value::as_str)
        .and_then(|effort| effort_rewrite(effort, switches))
    {
        match effort {
            EffortRewrite::Normalized { normalized, .. } => {
                value["output_config"]["effort"] = normalized.into()
            }
            _ => {
                value["output_config"]
                    .as_object_mut()
                    .unwrap()
                    .shift_remove("effort");
            }
        }
    }
    if switches.thinking_type_aliases
        && let Some(kind) = value
            .pointer("/thinking/type")
            .and_then(serde_json::Value::as_str)
    {
        let lowered = kind.trim().to_ascii_lowercase();
        if let Some((_, target)) = COMPATIBLE_THINKING_TYPE_ALIASES
            .iter()
            .find(|(alias, _)| *alias == lowered)
        {
            value["thinking"]["type"] = (*target).into();
        }
    }
    if !switches.repair_thinking_budget {
        return Ok(());
    }
    let Some(mut thinking) = value
        .get("thinking")
        .and_then(serde_json::Value::as_object)
        .cloned()
    else {
        return Ok(());
    };
    let Some(thinking_type) = thinking
        .get("type")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
    else {
        return Ok(());
    };
    let original_max_tokens = value.get("max_tokens").and_then(serde_json::Value::as_i64);
    let Some(mut normalized_max_tokens) = original_max_tokens.and_then(|v| i32::try_from(v).ok())
    else {
        return Ok(());
    };
    let mut original_budget_tokens = None;
    let mut rewrite_thinking = false;
    let mut rewrite_max_tokens = false;
    let mut normalization_reason = String::new();
    let normalized_budget_tokens = match thinking_type.as_str() {
        "enabled" => {
            original_budget_tokens = thinking
                .get("budget_tokens")
                .and_then(serde_json::Value::as_i64);
            if thinking.contains_key("budget_tokens") && original_budget_tokens.is_none() {
                // Preserve malformed user input for the strict validator. It
                // remains a public 400 with the established error semantics.
                return Ok(());
            }
            let requested_budget = original_budget_tokens.unwrap_or_else(|| {
                let conservative_max =
                    normalized_max_tokens.saturating_sub(MIN_ENABLED_THINKING_BUDGET_TOKENS);
                i64::from(
                    DEFAULT_ENABLED_THINKING_BUDGET_TOKENS
                        .min(conservative_max.max(MIN_ENABLED_THINKING_BUDGET_TOKENS)),
                )
            });
            let mut budget = match i32::try_from(requested_budget) {
                Ok(budget) => budget.max(MIN_ENABLED_THINKING_BUDGET_TOKENS),
                Err(_) => return Ok(()),
            };
            if original_budget_tokens.is_some()
                && requested_budget < i64::from(MIN_ENABLED_THINKING_BUDGET_TOKENS)
            {
                normalization_reason = "raise_budget_to_minimum".to_string();
            }

            if normalized_max_tokens <= MIN_ENABLED_THINKING_BUDGET_TOKENS {
                // There is no valid enabled-thinking pair below this threshold.
                // Keep the repair bounded to the smallest compatible values
                // instead of expanding max_tokens to a large requested budget.
                normalized_max_tokens = MIN_ENABLED_THINKING_BUDGET_TOKENS + 1;
                budget = MIN_ENABLED_THINKING_BUDGET_TOKENS;
                rewrite_max_tokens = true;
                normalization_reason = "raise_small_max_to_minimum_pair".to_string();
            } else if budget == normalized_max_tokens {
                budget = normalized_max_tokens - 1;
                normalization_reason = "clamp_equal_budget_to_max_minus_one".to_string();
            } else if budget > normalized_max_tokens {
                let candidate_max = i64::from(budget).saturating_add(1);
                let current_max = i64::from(normalized_max_tokens);
                let model_limit = i64::from(
                    model_max_output_tokens
                        .filter(|tokens| *tokens > 0)
                        .unwrap_or(DEFAULT_BOUNDED_EXPANSION_MAX_TOKENS),
                );
                let ratio_limit = current_max.saturating_mul(2).saturating_add(1);
                let expansion_delta = candidate_max.saturating_sub(current_max);
                let can_expand = candidate_max <= model_limit
                    && candidate_max <= i64::from(DEFAULT_BOUNDED_EXPANSION_MAX_TOKENS)
                    && candidate_max <= ratio_limit
                    && expansion_delta <= MAX_BOUNDED_EXPANSION_DELTA_TOKENS
                    && candidate_max <= i64::from(i32::MAX);
                if can_expand {
                    normalized_max_tokens = candidate_max as i32;
                    rewrite_max_tokens = true;
                    normalization_reason = "bounded_expand_max_to_preserve_budget".to_string();
                } else {
                    budget = normalized_max_tokens - 1;
                    normalization_reason = "clamp_budget_to_max_minus_one".to_string();
                }
            }

            if original_budget_tokens != Some(i64::from(budget)) {
                thinking.insert("budget_tokens".to_string(), serde_json::Value::from(budget));
                rewrite_thinking = true;
            }
            if original_budget_tokens.is_none() && normalization_reason.is_empty() {
                normalization_reason = "default_missing_budget".to_string();
            }
            Some(budget)
        }
        "adaptive" | "disabled" => {
            if thinking.shift_remove("budget_tokens").is_some() {
                rewrite_thinking = true;
                normalization_reason = "remove_budget_for_non_enabled_thinking".to_string();
            }
            None
        }
        _ => return Ok(()),
    };

    let _ = (
        original_budget_tokens,
        normalization_reason,
        normalized_budget_tokens,
    );
    if rewrite_thinking {
        value["thinking"] = serde_json::Value::Object(thinking);
    }
    if rewrite_max_tokens {
        value["max_tokens"] = normalized_max_tokens.into();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_effort_none_is_dropped_so_the_request_validates() {
        // Captured from production: claude-cli 2.1.288 sends effort "none" with enabled thinking.
        let raw = Bytes::from_static(
            br#"{"model":"claude-opus-4-8","max_tokens":128,"thinking":{"type":"enabled","budget_tokens":10240},"output_config":{"effort":"none"},"messages":[]}"#,
        );
        let probe = probe_raw_messages_body(&raw);
        let rewritten = normalize_raw_client_reasoning_aliases_with_probe(&raw, &probe)
            .expect("normalize")
            .expect("effort none rewritten");
        let value: serde_json::Value = serde_json::from_slice(&rewritten).expect("json");
        assert_eq!(value["output_config"], serde_json::json!({}));
        assert_eq!(value["thinking"]["budget_tokens"], 10240);
        assert_eq!(value["messages"], serde_json::json!([]));

        let probe = probe_raw_messages_body(&rewritten);
        let normalized =
            normalize_raw_reasoning_protocol_with_probe_and_limit(&rewritten, &probe, None)
                .expect("reasoning normalization")
                .map(|normalization| normalization.body)
                .unwrap_or(rewritten);
        validate_raw_reasoning_protocol(&normalized).expect("normalized request validates");

        let raw = Bytes::from_static(
            br#"{"model":"m","output_config":{"effort":" None ","format":{"type":"json_schema"}},"messages":[]}"#,
        );
        let probe = probe_raw_messages_body(&raw);
        let rewritten = normalize_raw_client_reasoning_aliases_with_probe(&raw, &probe)
            .expect("normalize")
            .expect("rewritten");
        let value: serde_json::Value = serde_json::from_slice(&rewritten).expect("json");
        assert!(value["output_config"].get("effort").is_none());
        assert_eq!(value["output_config"]["format"]["type"], "json_schema");

        // 未知值（"bogus"）由 dropUnknownEffort 处理，见 effort_case_and_unknown_values_follow_their_switches。
        for untouched in [
            br#"{"model":"m","output_config":{"effort":"high"},"messages":[]}"#.as_slice(),
            br#"{"model":"m","messages":[]}"#.as_slice(),
        ] {
            let raw = Bytes::copy_from_slice(untouched);
            let probe = probe_raw_messages_body(&raw);
            assert!(
                normalize_raw_client_reasoning_aliases_with_probe(&raw, &probe)
                    .expect("normalize")
                    .is_none()
            );
        }
        let bogus = Bytes::from_static(
            br#"{"model":"m","output_config":{"effort":"bogus"},"messages":[]}"#,
        );
        assert!(
            validate_raw_reasoning_protocol(&bogus).is_err(),
            "the strict validator itself still rejects unknown efforts"
        );
    }

    fn rewrite_with(
        raw: &'static [u8],
        switches: crate::config::LocalRequestCompatConfig,
    ) -> Option<ReasoningAliasRewrite> {
        let raw = Bytes::from_static(raw);
        let probe = probe_raw_messages_body(&raw);
        normalize_raw_client_reasoning_aliases_with_switches(&raw, &probe, &switches)
            .expect("normalize")
    }

    /// 线上 11-04～11-06 有 19 次 `output_config.effort must be one of` 拒绝；新开关把大小写不规范
    /// 的改成标准值，空串和不认识的值删掉按未指定处理，不再拒绝。
    #[test]
    fn effort_case_and_unknown_values_follow_their_switches() {
        let defaults = crate::config::LocalRequestCompatConfig::default();
        let rewrite = rewrite_with(
            br#"{"model":"m","output_config":{"effort":" High ","format":{"type":"json_schema"}},"messages":[]}"#,
            defaults,
        )
        .expect("case normalized");
        let value: serde_json::Value = serde_json::from_slice(&rewrite.body).unwrap();
        assert_eq!(value["output_config"]["effort"], "high");
        assert_eq!(value["output_config"]["format"]["type"], "json_schema");
        assert_eq!(
            rewrite.effort,
            Some(EffortRewrite::Normalized {
                original: " High ".to_string(),
                normalized: "high",
            })
        );
        validate_raw_reasoning_protocol(&rewrite.body).expect("validates");

        for (raw, original) in [
            (
                br#"{"model":"m","output_config":{"effort":""},"messages":[]}"#.as_slice(),
                "",
            ),
            (
                br#"{"model":"m","output_config":{"effort":"auto"},"messages":[]}"#.as_slice(),
                "auto",
            ),
            (
                br#"{"model":"m","output_config":{"effort":"minimal"},"messages":[]}"#.as_slice(),
                "minimal",
            ),
        ] {
            let raw = Bytes::copy_from_slice(raw);
            let probe = probe_raw_messages_body(&raw);
            let rewrite =
                normalize_raw_client_reasoning_aliases_with_switches(&raw, &probe, &defaults)
                    .expect("normalize")
                    .expect("unknown effort dropped");
            let value: serde_json::Value = serde_json::from_slice(&rewrite.body).unwrap();
            assert!(
                value["output_config"].get("effort").is_none(),
                "{original:?}"
            );
            assert_eq!(
                rewrite.effort,
                Some(EffortRewrite::DroppedUnknown {
                    original: original.to_string()
                })
            );
            validate_raw_reasoning_protocol(&rewrite.body).expect("validates");
        }

        // 开关关掉：这些写法原样交给严格校验，照旧 400。
        let strict = crate::config::LocalRequestCompatConfig {
            normalize_effort_case: false,
            drop_unknown_effort: false,
            ..defaults
        };
        for raw in [
            br#"{"model":"m","output_config":{"effort":"High"},"messages":[]}"#.as_slice(),
            br#"{"model":"m","output_config":{"effort":"auto"},"messages":[]}"#.as_slice(),
        ] {
            let raw = Bytes::copy_from_slice(raw);
            let probe = probe_raw_messages_body(&raw);
            assert!(
                normalize_raw_client_reasoning_aliases_with_switches(&raw, &probe, &strict)
                    .expect("normalize")
                    .is_none()
            );
            assert!(validate_raw_reasoning_protocol(&raw).is_err());
            assert!(raw_output_effort_for_record(&raw, &probe).is_some());
        }
        // 合法值从不改写。
        assert!(
            rewrite_with(
                br#"{"model":"m","output_config":{"effort":"max"},"messages":[]}"#,
                defaults
            )
            .is_none()
        );
        // 非字符串 effort 不在这里处理，交给严格校验报 must be a string。
        assert!(
            rewrite_with(
                br#"{"model":"m","output_config":{"effort":3},"messages":[]}"#,
                defaults
            )
            .is_none()
        );
    }

    /// 已有的两项兼容各自可关；关掉后行为与严格校验一致，打开（默认）与之前完全相同。
    #[test]
    fn existing_reasoning_aliases_can_be_switched_off() {
        let defaults = crate::config::LocalRequestCompatConfig::default();
        let none_off = crate::config::LocalRequestCompatConfig {
            drop_effort_none: false,
            ..defaults
        };
        // drop_unknown_effort 也开着，但 "none" 只归 drop_effort_none 管。
        assert!(
            rewrite_with(
                br#"{"model":"m","output_config":{"effort":"none"},"messages":[]}"#,
                none_off
            )
            .is_none()
        );
        let aliases_off = crate::config::LocalRequestCompatConfig {
            thinking_type_aliases: false,
            ..defaults
        };
        assert!(
            rewrite_with(
                br#"{"model":"m","max_tokens":4096,"thinking":{"type":"between_tools"},"messages":[]}"#,
                aliases_off
            )
            .is_none()
        );
        let all_off = crate::config::LocalRequestCompatConfig {
            drop_effort_none: false,
            thinking_type_aliases: false,
            normalize_effort_case: false,
            drop_unknown_effort: false,
            ..defaults
        };
        assert!(!all_off.rewrites_reasoning_aliases());
        assert!(
            rewrite_with(
                br#"{"model":"m","output_config":{"effort":"none"},"thinking":{"type":"between_tools"},"messages":[]}"#,
                all_off
            )
            .is_none()
        );
        let rewrite = rewrite_with(
            br#"{"model":"m","max_tokens":4096,"thinking":{"type":"Between_Tools"},"messages":[]}"#,
            defaults,
        )
        .expect("alias rewritten");
        assert_eq!(
            rewrite.thinking_type,
            Some(("Between_Tools".to_string(), "adaptive"))
        );
        assert_eq!(rewrite.effort, None);
    }

    #[test]
    fn thinking_type_between_tools_maps_to_adaptive() {
        // Captured from production: claude-cli 2.1.296 (external, sdk-ts).
        let raw = Bytes::from_static(
            br#"{"model":"claude-sonnet-5-5","max_tokens":4096,"thinking":{"type":"between_tools"},"messages":[]}"#,
        );
        assert!(
            validate_raw_reasoning_protocol(&raw).is_err(),
            "rejected before normalization"
        );
        let probe = probe_raw_messages_body(&raw);
        let rewritten = normalize_raw_client_reasoning_aliases_with_probe(&raw, &probe)
            .expect("normalize")
            .expect("rewritten");
        let value: serde_json::Value = serde_json::from_slice(&rewritten).expect("json");
        assert_eq!(value["thinking"], serde_json::json!({"type": "adaptive"}));
        validate_raw_reasoning_protocol(&rewritten).expect("normalized request validates");

        // Both aliases in one request are rewritten together.
        let both = Bytes::from_static(
            br#"{"model":"m","max_tokens":4096,"output_config":{"effort":"none"},"thinking":{"type":"Between_Tools"},"messages":[]}"#,
        );
        let probe = probe_raw_messages_body(&both);
        let rewritten = normalize_raw_client_reasoning_aliases_with_probe(&both, &probe)
            .expect("normalize")
            .expect("rewritten");
        let value: serde_json::Value = serde_json::from_slice(&rewritten).expect("json");
        assert_eq!(value["thinking"]["type"], "adaptive");
        assert_eq!(value["output_config"], serde_json::json!({}));
        validate_raw_reasoning_protocol(&rewritten).expect("normalized request validates");

        let unknown =
            Bytes::from_static(br#"{"model":"m","thinking":{"type":"auto"},"messages":[]}"#);
        let probe = probe_raw_messages_body(&unknown);
        assert!(
            normalize_raw_client_reasoning_aliases_with_probe(&unknown, &probe)
                .expect("normalize")
                .is_none()
        );
        assert!(
            validate_raw_reasoning_protocol(&unknown).is_err(),
            "unknown types still fail"
        );
    }

    #[test]
    fn raw_reasoning_protocol_accepts_supported_forms_without_changing_bytes_for_five_rounds() {
        let fixtures = [
            br#"{"model":"m","thinking":{"type":"adaptive"},"output_config":{"effort":"max"},"messages":[]}"#.as_slice(),
            br#"{"model":"m","max_tokens":128000,"thinking":{"type":"enabled","budget_tokens":65536},"messages":[]}"#.as_slice(),
            br#"{"model":"m","thinking":{"type":"disabled"},"messages":[]}"#.as_slice(),
            br#"{"model":"m","thinking":{"type":"disabled"},"output_config":{},"messages":[]}"#.as_slice(),
            br#"{"model":"m","thinking":{"type":"disabled"},"output_config":{"effort":"high"},"messages":[]}"#.as_slice(),
            br#"{"model":"m","thinking":{"type":"disabled"},"output_config":{"effort":"max"},"messages":[]}"#.as_slice(),
            br#"{"model":"m","max_tokens":8192,"thinking":{"type":"enabled","budget_tokens":4096},"output_config":{"effort":"high"},"messages":[]}"#.as_slice(),
            br#"{"model":"m","max_tokens":8192,"thinking":{"type":"enabled","budget_tokens":4096},"output_config":{},"messages":[]}"#.as_slice(),
            br#"{"model":"m","output_config":{"effort":"xhigh"},"messages":[]}"#.as_slice(),
            br#" { "model":"m", "output_config":{}, "messages":[] } "#.as_slice(),
        ];

        for round in 0..5 {
            for fixture in fixtures {
                let body = Bytes::copy_from_slice(fixture);
                let before = body.clone();
                validate_raw_reasoning_protocol(&body)
                    .unwrap_or_else(|error| panic!("round {round}: {error}"));
                assert_eq!(body, before, "round {round}: validation must be read-only");
            }
        }
    }

    #[test]
    fn raw_reasoning_protocol_rejects_invalid_top_level_max_tokens_for_all_routes() {
        let fixtures: &[(&[u8], &str)] = &[
            (
                br#"{"model":"m","max_tokens":null,"messages":[]}"#,
                "max_tokens must be an integer",
            ),
            (
                br#"{"model":"m","max_tokens":1.5,"messages":[]}"#,
                "max_tokens must be an integer",
            ),
            (
                br#"{"model":"m","max_tokens":0,"messages":[]}"#,
                "max_tokens must be between 1 and 2147483647",
            ),
            (
                br#"{"model":"m","max_tokens":-1,"messages":[]}"#,
                "max_tokens must be between 1 and 2147483647",
            ),
            (
                br#"{"model":"m","max_tokens":2147483648,"messages":[]}"#,
                "max_tokens must be between 1 and 2147483647",
            ),
        ];

        for round in 0..5 {
            for (fixture, expected_error) in fixtures {
                let body = Bytes::copy_from_slice(fixture);
                let error = validate_raw_reasoning_protocol(&body)
                    .expect_err("invalid max_tokens must be rejected");
                assert_eq!(error, *expected_error, "round {round}");
            }
        }
    }

    #[test]
    fn raw_reasoning_protocol_normalizes_recoverable_thinking_controls_without_touching_messages() {
        struct Fixture {
            raw: &'static [u8],
            expected_max_tokens: i64,
            expected_thinking: serde_json::Value,
        }

        let fixtures = [
            Fixture {
                raw: br#"{"model":"claude-sonnet-4","max_tokens":4096,"messages":[{"role":"assistant","content":[{"type":"thinking","thinking":"private","signature":"opaque"}]}],"thinking":{"type":"enabled","budget_tokens":4096}}"#,
                expected_max_tokens: 4096,
                expected_thinking: serde_json::json!({"type":"enabled","budget_tokens":4095}),
            },
            Fixture {
                raw: br#"{"model":"claude-sonnet-4","max_tokens":4096,"messages":[],"thinking":{"type":"enabled","budget_tokens":100}}"#,
                expected_max_tokens: 4096,
                expected_thinking: serde_json::json!({"type":"enabled","budget_tokens":1024}),
            },
            Fixture {
                raw: br#"{"model":"claude-sonnet-4","max_tokens":4096,"messages":[],"thinking":{"type":"enabled","budget_tokens":8192}}"#,
                expected_max_tokens: 8193,
                expected_thinking: serde_json::json!({"type":"enabled","budget_tokens":8192}),
            },
            Fixture {
                raw: br#"{"model":"claude-sonnet-4","max_tokens":4096,"messages":[],"thinking":{"type":"enabled"}}"#,
                expected_max_tokens: 4096,
                expected_thinking: serde_json::json!({"type":"enabled","budget_tokens":3072}),
            },
            Fixture {
                raw: br#"{"model":"claude-sonnet-4","max_tokens":512,"messages":[],"thinking":{"type":"enabled","budget_tokens":512}}"#,
                expected_max_tokens: 1025,
                expected_thinking: serde_json::json!({"type":"enabled","budget_tokens":1024}),
            },
            Fixture {
                raw: br#"{"model":"claude-sonnet-4","max_tokens":512,"messages":[],"thinking":{"type":"enabled","budget_tokens":20000}}"#,
                expected_max_tokens: 1025,
                expected_thinking: serde_json::json!({"type":"enabled","budget_tokens":1024}),
            },
            Fixture {
                raw: br#"{"model":"claude-sonnet-4","max_tokens":4096,"messages":[],"thinking":{"type":"adaptive","budget_tokens":"ignored"}}"#,
                expected_max_tokens: 4096,
                expected_thinking: serde_json::json!({"type":"adaptive"}),
            },
            Fixture {
                raw: br#"{"model":"claude-sonnet-4","max_tokens":4096,"messages":[],"thinking":{"type":"disabled","budget_tokens":1234}}"#,
                expected_max_tokens: 4096,
                expected_thinking: serde_json::json!({"type":"disabled"}),
            },
        ];

        for round in 0..5 {
            for fixture in &fixtures {
                let body = Bytes::copy_from_slice(fixture.raw);
                let probe = probe_raw_messages_body(&body);
                let normalization = normalize_raw_reasoning_protocol_with_probe(&body, &probe)
                    .unwrap_or_else(|error| panic!("round {round}: {error}"))
                    .unwrap_or_else(|| panic!("round {round}: expected normalization"));
                let normalized: serde_json::Value =
                    serde_json::from_slice(&normalization.body).expect("normalized JSON");

                assert_eq!(
                    normalized["max_tokens"], fixture.expected_max_tokens,
                    "round {round}"
                );
                assert_eq!(
                    normalized["thinking"], fixture.expected_thinking,
                    "round {round}"
                );
                assert_eq!(
                    normalized["messages"],
                    serde_json::from_slice::<serde_json::Value>(fixture.raw).expect("fixture JSON")
                        ["messages"],
                    "round {round}: message history must remain untouched"
                );
                validate_raw_reasoning_protocol(&normalization.body)
                    .unwrap_or_else(|error| panic!("round {round}: {error}"));
            }
        }
    }

    #[test]
    fn raw_reasoning_protocol_uses_bounded_expansion_before_budget_clamping() {
        struct Fixture {
            raw: &'static [u8],
            model_limit: Option<i32>,
            expected_max_tokens: i64,
            expected_budget_tokens: i64,
            expected_reason: &'static str,
        }

        let fixtures = [
            Fixture {
                raw: br#"{"model":"m","max_tokens":3000,"messages":[],"thinking":{"type":"enabled","budget_tokens":4096}}"#,
                model_limit: None,
                expected_max_tokens: 4097,
                expected_budget_tokens: 4096,
                expected_reason: "bounded_expand_max_to_preserve_budget",
            },
            Fixture {
                raw: br#"{"model":"m","max_tokens":2048,"messages":[],"thinking":{"type":"enabled","budget_tokens":4096}}"#,
                model_limit: None,
                expected_max_tokens: 4097,
                expected_budget_tokens: 4096,
                expected_reason: "bounded_expand_max_to_preserve_budget",
            },
            Fixture {
                raw: br#"{"model":"m","max_tokens":2048,"messages":[],"thinking":{"type":"enabled","budget_tokens":20000}}"#,
                model_limit: None,
                expected_max_tokens: 2048,
                expected_budget_tokens: 2047,
                expected_reason: "clamp_budget_to_max_minus_one",
            },
            Fixture {
                raw: br#"{"model":"m","max_tokens":2048,"messages":[],"thinking":{"type":"enabled","budget_tokens":4096}}"#,
                model_limit: Some(4096),
                expected_max_tokens: 2048,
                expected_budget_tokens: 2047,
                expected_reason: "clamp_budget_to_max_minus_one",
            },
            Fixture {
                raw: br#"{"model":"m","max_tokens":4096,"messages":[],"thinking":{"type":"enabled","budget_tokens":4096}}"#,
                model_limit: None,
                expected_max_tokens: 4096,
                expected_budget_tokens: 4095,
                expected_reason: "clamp_equal_budget_to_max_minus_one",
            },
            Fixture {
                raw: br#"{"model":"m","max_tokens":4096,"messages":[],"thinking":{"type":"enabled"}}"#,
                model_limit: None,
                expected_max_tokens: 4096,
                expected_budget_tokens: 3072,
                expected_reason: "default_missing_budget",
            },
        ];

        for round in 0..5 {
            for fixture in &fixtures {
                let body = Bytes::copy_from_slice(fixture.raw);
                let probe = probe_raw_messages_body(&body);
                let normalization = normalize_raw_reasoning_protocol_with_probe_and_limit(
                    &body,
                    &probe,
                    fixture.model_limit,
                )
                .unwrap_or_else(|error| panic!("round {round}: {error}"))
                .unwrap_or_else(|| panic!("round {round}: expected normalization"));
                let normalized: serde_json::Value =
                    serde_json::from_slice(&normalization.body).expect("normalized JSON");
                assert_eq!(
                    normalized["max_tokens"], fixture.expected_max_tokens,
                    "round {round}"
                );
                assert_eq!(
                    normalized["thinking"]["budget_tokens"], fixture.expected_budget_tokens,
                    "round {round}"
                );
                assert_eq!(
                    normalization.normalization_reason, fixture.expected_reason,
                    "round {round}"
                );
                validate_raw_reasoning_protocol(&normalization.body)
                    .unwrap_or_else(|error| panic!("round {round}: {error}"));
            }
        }
    }

    #[test]
    fn raw_reasoning_protocol_repairs_zero_and_negative_thinking_controls() {
        let fixtures = [
            (
                br#"{"model":"m","max_tokens":0,"messages":[],"thinking":{"type":"enabled","budget_tokens":0}}"#
                    .as_slice(),
                1025,
                1024,
            ),
            (
                br#"{"model":"m","max_tokens":-1,"messages":[],"thinking":{"type":"enabled","budget_tokens":-1}}"#
                    .as_slice(),
                1025,
                1024,
            ),
            (
                br#"{"model":"m","max_tokens":4096,"messages":[],"thinking":{"type":"enabled","budget_tokens":0}}"#
                    .as_slice(),
                4096,
                1024,
            ),
            (
                br#"{"model":"m","max_tokens":4096,"messages":[],"thinking":{"type":"enabled","budget_tokens":-1}}"#
                    .as_slice(),
                4096,
                1024,
            ),
        ];

        for (raw, expected_max_tokens, expected_budget_tokens) in fixtures {
            let body = Bytes::copy_from_slice(raw);
            let probe = probe_raw_messages_body(&body);
            let normalization = normalize_raw_reasoning_protocol_with_probe(&body, &probe)
                .expect("normalization")
                .expect("recoverable controls");
            let normalized: serde_json::Value =
                serde_json::from_slice(&normalization.body).expect("normalized JSON");

            assert_eq!(normalized["max_tokens"], expected_max_tokens);
            assert_eq!(
                normalized["thinking"]["budget_tokens"],
                expected_budget_tokens
            );
            validate_raw_reasoning_protocol(&normalization.body).expect("valid normalized pair");
        }
    }

    #[test]
    fn raw_reasoning_protocol_leaves_integer_overflow_for_strict_validation() {
        let oversized_budget = Bytes::from_static(
            br#"{"model":"m","max_tokens":4096,"messages":[],"thinking":{"type":"enabled","budget_tokens":2147483648}}"#,
        );
        let budget_probe = probe_raw_messages_body(&oversized_budget);
        assert!(
            normalize_raw_reasoning_protocol_with_probe(&oversized_budget, &budget_probe)
                .expect("normalization")
                .is_none()
        );
        let budget_error =
            validate_raw_reasoning_protocol(&oversized_budget).expect_err("overflow budget");
        assert!(budget_error.contains("between 1024 and 2147483647"));

        let oversized_max = Bytes::from_static(
            br#"{"model":"m","max_tokens":2147483648,"messages":[],"thinking":{"type":"enabled","budget_tokens":1024}}"#,
        );
        let max_probe = probe_raw_messages_body(&oversized_max);
        assert!(
            normalize_raw_reasoning_protocol_with_probe(&oversized_max, &max_probe)
                .expect("normalization")
                .is_none()
        );
        assert_eq!(max_probe.max_tokens, Some(2_147_483_648));
        assert!(
            deserialize_messages_request_with_probe(&oversized_max, &max_probe).is_err(),
            "typed request must reject max_tokens outside i32"
        );
    }

    #[test]
    fn raw_reasoning_normalization_changes_only_top_level_controls() {
        let raw = Bytes::from_static(
            br#"{"model":"m","max_tokens":4096,"messages":[{"role":"assistant","content":[{"type":"thinking","thinking":"private","signature":"sig"}]}],"tools":[{"name":"tool","input_schema":{"type":"object","properties":{"x":{"type":"string"}}}}],"thinking":{"type":"enabled","budget_tokens":4096},"metadata":{"keep":"exact"}}"#,
        );
        let probe = probe_raw_messages_body(&raw);
        let normalization = normalize_raw_reasoning_protocol_with_probe(&raw, &probe)
            .expect("normalization")
            .expect("equality must be repaired");
        let before: serde_json::Value = serde_json::from_slice(&raw).expect("raw JSON");
        let after: serde_json::Value =
            serde_json::from_slice(&normalization.body).expect("normalized JSON");

        assert_eq!(before["messages"], after["messages"]);
        assert_eq!(before["tools"], after["tools"]);
        assert_eq!(before["metadata"], after["metadata"]);
        assert_eq!(
            after["thinking"],
            serde_json::json!({
                "type": "enabled",
                "budget_tokens": 4095
            })
        );
        assert_eq!(after["max_tokens"], 4096);
    }

    #[test]
    fn raw_reasoning_protocol_leaves_unknown_or_ambiguous_controls_for_validation() {
        let fixtures: &[&[u8]] = &[
            br#"{"model":"m","max_tokens":4096,"messages":[],"thinking":{"type":"mystery"}}"#,
            br#"{"model":"m","max_tokens":4096,"messages":[],"thinking":{"type":"enabled","budget_tokens":"bad"}}"#,
            br#"{"model":"m","max_tokens":4096,"messages":[],"thinking":{"type":"enabled","budget_tokens":4096},"thinking":{"type":"enabled","budget_tokens":2048}}"#,
        ];

        for round in 0..5 {
            for &raw in fixtures {
                let body = Bytes::copy_from_slice(raw);
                let probe = probe_raw_messages_body(&body);
                assert!(
                    normalize_raw_reasoning_protocol_with_probe(&body, &probe)
                        .unwrap_or_else(|error| panic!("round {round}: {error}"))
                        .is_none(),
                    "round {round}"
                );
                assert!(
                    validate_raw_reasoning_protocol(&body).is_err(),
                    "round {round}"
                );
            }
        }
    }

    #[test]
    fn raw_reasoning_protocol_rejects_ambiguous_or_invalid_forms_for_five_rounds() {
        let fixtures = [
            br#"{"thinking":{"type":"mystery"}}"#.as_slice(),
            br#"{"thinking":{"type":"adaptive","budget_tokens":4096}}"#.as_slice(),
            br#"{"thinking":{"type":"enabled","budget_tokens":1023}}"#.as_slice(),
            br#"{"thinking":{"type":"enabled"}}"#.as_slice(),
            br#"{"max_tokens":4096,"thinking":{"type":"enabled","budget_tokens":4096}}"#.as_slice(),
            br#"{"output_config":{"effort":"MAX"}}"#.as_slice(),
            br#"{"output_config":{"effort":" max "}}"#.as_slice(),
            br#"{"output_config":{"effort":"unknown"}}"#.as_slice(),
            br#"{"output_config":{"effort":1}}"#.as_slice(),
            br#"{"thinking":{"type":"adaptive"},"thinking":{"type":"adaptive"}}"#.as_slice(),
            br#"{"output_config":{},"output_config":{}}"#.as_slice(),
            br#"{"model":"first","model":"second"}"#.as_slice(),
            br#"{"model":"first","mo\u0064el":"second"}"#.as_slice(),
            br#"{"stream":false,"stream":true}"#.as_slice(),
            br#"{"max_tokens":4096,"max_tokens":8192}"#.as_slice(),
            br#"{"thinking":{"type":"adaptive","type":"disabled"}}"#.as_slice(),
            br#"{"thinking":{"type":"enabled","budget_tokens":2048,"budget_tokens":4096}}"#
                .as_slice(),
            br#"{"output_config":{"effort":"high","effort":"max"}}"#.as_slice(),
        ];

        for round in 0..5 {
            for fixture in fixtures {
                let error = validate_raw_reasoning_protocol(&Bytes::copy_from_slice(fixture))
                    .expect_err("invalid reasoning protocol must fail closed");
                assert!(!error.is_empty(), "round {round}");
            }
        }
    }

    #[test]
    fn raw_reasoning_protocol_rejects_oversized_extension_without_materializing_it() {
        let padding = "x".repeat(MAX_REASONING_PROTOCOL_FIELD_BYTES + 1);
        let body = Bytes::from(format!(
            r#"{{"output_config":{{"effort":"high","padding":"{padding}"}}}}"#
        ));

        let error = validate_raw_reasoning_protocol(&body).expect_err("oversized field");
        assert!(error.contains("protocol field limit"));
    }
}
