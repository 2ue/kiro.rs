use super::*;

#[allow(clippy::result_large_err)]
pub(super) fn outbound_model_for_raw(
    route: &ExternalRouteRequest,
    pool: &ExternalPool,
    raw_model: Option<&str>,
) -> Result<Option<String>, ExternalPoolError> {
    process_external_pool_model(route, pool, raw_model)
        .map(Some)
        .map_err(|err| model_processing_error(pool, err))
}

pub(super) fn required_mapping_misses(route: &ExternalRouteRequest, pool: &ExternalPool) -> bool {
    if !pool.requires_mapping() {
        return false;
    }

    // Match the model source used by body_pipeline without parsing or rewriting the body.
    // Incomplete probes and missing models still go through normal request preparation.
    let original = match (pool.request_body_mode, route.payload.as_ref()) {
        (ExternalPoolRequestBodyMode::Normalized, Some(payload)) => Some(payload.model.as_str()),
        _ => route
            .effective_raw_probe
            .as_deref()
            .filter(|probe| {
                probe.matches_body(&route.effective_raw_body)
                    && probe.complete_top_level_object
                    && probe.scan_error().is_none()
            })
            .and_then(|probe| probe.model.as_deref()),
    };
    let Some(model) = original.filter(|model| !model.trim().is_empty()) else {
        return false;
    };
    matches!(
        process_external_pool_model(route, pool, Some(model)),
        Err(ModelProcessingError::MappingMiss { .. })
    )
}

fn process_external_pool_model(
    route: &ExternalRouteRequest,
    pool: &ExternalPool,
    raw_model: Option<&str>,
) -> Result<String, ModelProcessingError> {
    let original_model = raw_model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .or(route.model_hint.as_deref());
    let processed_model = route
        .upstream_model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .or(original_model);
    let fallback_transform = (pool.normalize_model_version_dots
        && matches!(
            pool.model_mapping_mode,
            ExternalPoolModelMappingMode::PassthroughMapping
                | ExternalPoolModelMappingMode::DirectMapping
                | ExternalPoolModelMappingMode::ProcessedMapping
        ))
    .then_some(normalize_outbound_model as fn(&str) -> String);
    process_model(
        ModelProcessingInput {
            original_model,
            processed_model,
        },
        ModelProcessingConfig {
            mode: pool.model_mapping_mode.processing_mode(),
            rules: &pool.model_mapping_rules,
            require_mapping_match: pool.model_mapping_require_match,
            fallback_transform,
        },
    )
    .map(|result| result.model)
}

pub(crate) fn normalize_mapping_rules(rules: Vec<ModelMappingRule>) -> Vec<ModelMappingRule> {
    rules
        .into_iter()
        .filter_map(|mut rule| {
            rule.source = rule.source.trim().to_ascii_lowercase();
            rule.target = rule.target.trim().to_string();
            rule.note = rule.note.and_then(|value| {
                let value = value.trim().to_string();
                (!value.is_empty()).then_some(value)
            });
            (!rule.source.is_empty() && !rule.target.is_empty()).then_some(rule)
        })
        .collect()
}

pub(super) fn normalize_outbound_model(model: &str) -> String {
    let trimmed = model.trim();
    if !trimmed.starts_with("claude-") || !trimmed.contains('.') {
        return trimmed.to_string();
    }

    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len());
    for (idx, ch) in chars.iter().enumerate() {
        if *ch == '.'
            && idx > 0
            && idx + 1 < chars.len()
            && chars[idx - 1].is_ascii_digit()
            && chars[idx + 1].is_ascii_digit()
        {
            out.push('-');
        } else {
            out.push(*ch);
        }
    }
    out
}

fn model_processing_error(pool: &ExternalPool, err: ModelProcessingError) -> ExternalPoolError {
    match err {
        ModelProcessingError::MissingModel => ExternalPoolError {
            status: Some(StatusCode::BAD_REQUEST),
            message: format!("external pool #{} model is missing", pool.id),
            retryable: false,
            auto_disable_reason: None,
            cooldown: None,
            protocol_error: None,
            raw_upstream_error: None,
        },
        ModelProcessingError::MappingMiss { model } => ExternalPoolError {
            status: Some(StatusCode::BAD_GATEWAY),
            message: format!(
                "external pool #{} requires model mapping match, but no rule matched model {}",
                pool.id, model
            ),
            retryable: true,
            auto_disable_reason: None,
            cooldown: Some((Duration::ZERO, "model_mapping_miss".to_string())),
            protocol_error: None,
            raw_upstream_error: None,
        },
    }
}
