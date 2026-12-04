use super::*;

/// Inspect protocol content only; strings and tool input JSON are not image blocks.
fn content_contains_image(content: &Value) -> bool {
    content.as_array().is_some_and(|blocks| {
        blocks
            .iter()
            .any(|block| match block.get("type").and_then(Value::as_str) {
                Some("image") => true,
                Some("tool_result") => block.get("content").is_some_and(content_contains_image),
                _ => false,
            })
    })
}

fn request_contains_image(payload: &MessagesRequest) -> bool {
    payload
        .messages
        .iter()
        .any(|message| content_contains_image(&message.content))
}

pub(super) fn resolve(
    state: &AppState,
    runtime_config: &RequestRuntimeConfig,
    endpoint: &str,
    payload: &MessagesRequest,
) -> Result<Option<super::super::forced_model::ForcedTarget>, Response> {
    let Some(config) = runtime_config.forced_model_mapping_for(endpoint) else {
        return Ok(None);
    };
    let Some(mut forced) =
        super::super::forced_model::resolve_forced_target(&payload.model, config)
    else {
        return Ok(None);
    };
    if !config.image_routing.enabled || !request_contains_image(payload) {
        return Ok(Some(forced));
    }
    let capability = |model: &str| {
        state
            .model_capabilities
            .resolve_model_with_mapping(
                model,
                runtime_config.model_resolution_mode,
                &runtime_config.model_mapping,
            )
            .upstream_model
            .and_then(|model| {
                state
                    .model_capabilities
                    .supports_input_type_for(&model, "IMAGE")
            })
    };
    if config.image_routing.only_when_unsupported && capability(&forced.target_model) == Some(true)
    {
        return Ok(Some(forced));
    }
    if capability(&config.image_routing.target) == Some(false) {
        return Err(envelope::error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "The configured image model does not support image input.",
        ));
    }
    tracing::info!(endpoint, primary_model = %forced.target_model,
        target_model = %config.image_routing.target, reason = "image_input",
        "forced mapping selected the image model");
    forced.target_model = config.image_routing.target.clone();
    forced.routing_note = Some("image_input: selected configured image model".to_string());
    Ok(Some(forced))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_current_history_and_tool_result_images_without_matching_tool_arguments() {
        for value in [
            json!([{"type":"image","source":{"type":"base64","data":"AA=="}}]),
            json!([{"type":"tool_result","tool_use_id":"t","content":[{"type":"image","source":{"type":"url","url":"https://example.invalid/x.png"}}]}]),
        ] {
            assert!(content_contains_image(&value));
        }
        for value in [
            json!("image"),
            json!([{"type":"text","text":"{\"type\":\"image\"}"}]),
            json!([{"type":"tool_use","input":{"type":"image"}}]),
            json!([{"type":"tool_result","content":"image"}]),
        ] {
            assert!(!content_contains_image(&value));
        }
    }
}
