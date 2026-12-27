//! Kiro `POST /v1/responses` wire request.
//!
//! The legacy IDE/CLI endpoints accept `conversationState` under
//! `generateAssistantResponse`. Kiro's current clients send an OpenAI
//! Responses-shaped body to `runtime.{region}.kiro.dev/v1/responses` instead.
//! This module converts the already-built [`KiroRequest`](crate::kiro::model::requests::kiro::KiroRequest)
//! JSON into that shape so the converter, cache points and shaping upstream of
//! it stay untouched.

use serde_json::{Map, Value, json};

/// Kiro clients report `default-v2` in `metadata.kiro:agent_mode`.
const DEFAULT_AGENT_MODE: &str = "default-v2";

/// Convert one serialized legacy Kiro request into a `/v1/responses` body.
///
/// Returns the input unchanged when it is not a recognisable conversation
/// request; a malformed body is still forwarded so the upstream error stays
/// visible instead of being masked locally.
pub(crate) fn kiro_request_to_responses_body(
    body: &str,
    profile_arn: Option<&str>,
    origin: &str,
) -> String {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return body.to_string();
    };
    let Some(root) = value.as_object() else {
        return body.to_string();
    };
    let Some(state) = root.get("conversationState").and_then(Value::as_object) else {
        return body.to_string();
    };

    let current = state
        .get("currentMessage")
        .and_then(|current| current.get("userInputMessage"));
    let model = current
        .and_then(|current| current.get("modelId"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let tools = current
        .and_then(|current| current.get("userInputMessageContext"))
        .and_then(|context| context.get("tools"))
        .and_then(Value::as_array)
        .map(|tools| responses_tools(tools))
        .unwrap_or_default();
    // The upstream rejects tool calls/results unless a tool configuration is
    // present (`kiro:tool_config_missing`). When the client sent no tools, keep
    // the history as text instead of structured tool items.
    let tools_available = !tools.is_empty();

    let mut input: Vec<Value> = Vec::new();
    if let Some(history) = state.get("history").and_then(Value::as_array) {
        for message in history {
            if let Some(user) = message.get("userInputMessage") {
                push_tool_results(&mut input, user, tools_available);
                push_user_message(&mut input, user, false);
            } else if let Some(assistant) = message.get("assistantResponseMessage") {
                push_assistant_message(&mut input, assistant, tools_available);
            }
        }
    }

    if let Some(current) = current {
        push_tool_results(&mut input, current, tools_available);
        push_user_message(&mut input, current, true);
    }

    let conversation_id = state
        .get("conversationId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let continuation_id = state
        .get("agentContinuationId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    if input.is_empty() {
        // 上游拒绝空 `input` 数组；客户端没给出任何可映射消息时补一个空 user 轮。
        input.push(json!({"role": "user", "content": ""}));
    }

    let mut out = Map::new();
    out.insert("model".to_string(), Value::String(model));
    out.insert("input".to_string(), Value::Array(input));
    if !tools.is_empty() {
        out.insert("tools".to_string(), Value::Array(tools));
    }
    out.insert("stream".to_string(), Value::Bool(true));
    out.insert("origin".to_string(), Value::String(origin.to_string()));
    let arn = profile_arn.map(str::to_string).or_else(|| {
        root.get("profileArn")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    if let Some(arn) = arn {
        out.insert("profileArn".to_string(), Value::String(arn));
    }
    out.insert(
        "metadata".to_string(),
        json!({
            "kiro:agent_mode": DEFAULT_AGENT_MODE,
            "kiro:mode_identifier": DEFAULT_AGENT_MODE,
            "kiro:conversation_id": conversation_id,
            "kiro:root_conversation_id": conversation_id,
            "kiro:agent_continuation_id": continuation_id,
        }),
    );
    if let Some(reasoning) = reasoning_field(root) {
        out.insert("reasoning".to_string(), reasoning);
    }
    serde_json::to_string(&Value::Object(out)).unwrap_or_else(|_| body.to_string())
}

fn push_tool_results(input: &mut Vec<Value>, user: &Value, structured: bool) {
    let Some(results) = user
        .get("userInputMessageContext")
        .and_then(|context| context.get("toolResults"))
        .and_then(Value::as_array)
    else {
        return;
    };
    for result in results {
        let Some(call_id) = result.get("toolUseId").and_then(Value::as_str) else {
            continue;
        };
        let output = tool_result_output(result);
        if structured {
            input.push(json!({
                "type": "function_call_output",
                "call_id": call_id,
                "output": output,
            }));
        } else {
            input.push(json!({
                "role": "user",
                "content": format!("Tool result for {call_id}:
            {output}"),
            }));
        }
    }
}

fn tool_result_output(result: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(content) = result.get("content").and_then(Value::as_array) {
        for part in content {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                parts.push(text.to_string());
            } else if let Some(image) = part.get("image") {
                parts.push(image.to_string());
            } else {
                parts.push(part.to_string());
            }
        }
    }
    if parts.is_empty() {
        result
            .get("content")
            .map(Value::to_string)
            .unwrap_or_default()
    } else {
        parts.join("\n")
    }
}

fn push_user_message(input: &mut Vec<Value>, user: &Value, allow_empty: bool) {
    let content = user.get("content").and_then(Value::as_str).unwrap_or("");
    let images = user.get("images").and_then(Value::as_array);
    let has_images = images.is_some_and(|images| !images.is_empty());
    let documents = user.get("documents").and_then(Value::as_array);
    let has_documents = documents.is_some_and(|documents| !documents.is_empty());
    if content.is_empty() && !has_images && !has_documents {
        // The upstream accepts an empty user turn but rejects an empty `input`
        // array, so keep the current turn even when the client sent nothing.
        if allow_empty {
            input.push(json!({"role": "user", "content": ""}));
        }
        return;
    }
    let value = if has_images || has_documents {
        let mut parts = Vec::new();
        if !content.is_empty() {
            parts.push(json!({"type": "input_text", "text": content}));
        }
        for image in images.into_iter().flatten() {
            let format = image.get("format").and_then(Value::as_str).unwrap_or("png");
            let Some(bytes) = image
                .get("source")
                .and_then(|source| source.get("bytes"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            if bytes.is_empty() {
                continue;
            }
            parts.push(json!({
                "type": "input_image",
                "image_url": format!("data:image/{format};base64,{bytes}"),
            }));
        }
        for document in documents.into_iter().flatten() {
            let format = document
                .get("format")
                .and_then(Value::as_str)
                .unwrap_or("txt");
            let name = document
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("document");
            let Some(bytes) = document
                .get("source")
                .and_then(|source| source.get("bytes"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            if bytes.is_empty() {
                continue;
            }
            parts.push(json!({
                "type": "input_file",
                "filename": format!("{name}.{format}"),
                "file_data": format!("data:{};base64,{bytes}", document_mime_type(format)),
            }));
        }
        if parts.is_empty() {
            Value::String(String::new())
        } else {
            Value::Array(parts)
        }
    } else {
        Value::String(content.to_string())
    };
    input.push(json!({"role": "user", "content": value}));
}

/// Kiro document format → MIME type, mirroring the official client's extension table.
fn document_mime_type(format: &str) -> &'static str {
    match format.trim().to_ascii_lowercase().as_str() {
        "pdf" => "application/pdf",
        "txt" | "text" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}

fn push_assistant_message(input: &mut Vec<Value>, assistant: &Value, structured: bool) {
    let tool_uses = assistant.get("toolUses").and_then(Value::as_array);
    if !structured {
        let mut content = assistant
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        for tool_use in tool_uses.into_iter().flatten() {
            let name = tool_use.get("name").and_then(Value::as_str).unwrap_or("");
            let arguments = tool_use
                .get("input")
                .map(Value::to_string)
                .unwrap_or_else(|| "{}".to_string());
            if !content.is_empty() {
                content.push('\n');
            }
            content.push_str(&format!("[called tool {name} with input {arguments}]"));
        }
        if !content.is_empty() {
            input.push(json!({"role": "assistant", "content": content}));
        }
        return;
    }
    if let Some(reasoning) = assistant.get("reasoningContent") {
        input.push(json!({
            "type": "reasoning",
            "summary": [],
            "encrypted_content": Value::Object(
                reasoning.as_object().cloned().unwrap_or_default()
            ).to_string(),
        }));
    }
    let content = assistant
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !content.is_empty() {
        input.push(json!({"role": "assistant", "content": content}));
    }
    let Some(tool_uses) = tool_uses else {
        return;
    };
    for tool_use in tool_uses {
        let Some(call_id) = tool_use.get("toolUseId").and_then(Value::as_str) else {
            continue;
        };
        let name = tool_use.get("name").and_then(Value::as_str).unwrap_or("");
        let arguments = tool_use
            .get("input")
            .map(Value::to_string)
            .unwrap_or_else(|| "{}".to_string());
        input.push(json!({
            "type": "function_call",
            "call_id": call_id,
            "name": name,
            "arguments": arguments,
        }));
    }
}

fn responses_tools(tools: &[Value]) -> Vec<Value> {
    let mut seen: Vec<String> = Vec::new();
    tools
        .iter()
        .filter_map(|tool| {
            let spec = tool.get("toolSpecification")?;
            let name = spec.get("name").and_then(Value::as_str)?;
            // The upstream rejects duplicate names (`kiro:tool_duplicate`).
            if seen.iter().any(|existing| existing == name) {
                return None;
            }
            seen.push(name.to_string());
            let description = spec
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let parameters = spec
                .get("inputSchema")
                .and_then(|schema| schema.get("json"))
                .cloned()
                .map(normalize_tool_parameters)
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            Some(json!({
                "type": "function",
                "name": name,
                "description": description,
                "parameters": parameters,
            }))
        })
        .collect()
}

/// 上游要求 `parameters.type` 必须是 `object`，否则整个请求 400
/// `invalid_function_parameters`。客户端偶尔会给出非对象 schema 或省略 `type`，
/// 这里就地补正，避免把客户端的 schema 小毛病直接暴露成通道故障。
fn normalize_tool_parameters(parameters: Value) -> Value {
    let Value::Object(mut map) = parameters else {
        return json!({"type": "object", "properties": {}});
    };
    if map.get("type").and_then(Value::as_str) != Some("object") {
        map.insert("type".to_string(), Value::String("object".to_string()));
    }
    if !map.get("properties").is_some_and(Value::is_object) {
        map.insert("properties".to_string(), json!({}));
    }
    Value::Object(map)
}

fn reasoning_field(root: &Map<String, Value>) -> Option<Value> {
    let additional = root.get("additionalModelRequestFields")?;
    if let Some(effort) = additional
        .get("reasoning")
        .and_then(|reasoning| reasoning.get("effort"))
        .and_then(Value::as_str)
    {
        return Some(json!({"effort": effort}));
    }
    let effort = additional
        .get("output_config")
        .and_then(|config| config.get("effort"))
        .and_then(Value::as_str)?;
    let adaptive = additional
        .get("thinking")
        .and_then(|thinking| thinking.get("type"))
        .and_then(Value::as_str)
        == Some("adaptive");
    Some(if adaptive {
        json!({"type": "adaptive", "effort": effort})
    } else {
        json!({"effort": effort})
    })
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn base_body() -> String {
        serde_json::json!({
            "conversationState": {
                "conversationId": "sess_1",
                "agentContinuationId": "cont_1",
                "currentMessage": {
                    "userInputMessage": {
                        "content": "current question",
                        "modelId": "claude-sonnet-5",
                        "userInputMessageContext": {
                            "tools": [{
                                "toolSpecification": {
                                    "name": "Bash",
                                    "description": "run",
                                    "inputSchema": {"json": {"type": "object", "properties": {"command": {"type": "string"}}}}
                                }
                            }],
                            "toolResults": []
                        }
                    }
                },
                "history": [
                    {"userInputMessage": {"content": "first", "modelId": "claude-sonnet-5"}},
                    {"assistantResponseMessage": {
                        "content": "answer",
                        "toolUses": [{"toolUseId": "toolu_1", "name": "Bash", "input": {"command": "pwd"}}],
                        "reasoningContent": {"reasoningText": {"text": "think", "signature": ".KTR~sig"}}
                    }},
                    {"userInputMessage": {"content": "", "modelId": "claude-sonnet-5",
                        "userInputMessageContext": {"toolResults": [{"toolUseId": "toolu_1", "content": [{"text": "out"}], "status": "success"}]}}}
                ]
            },
            "profileArn": "arn:test",
            "additionalModelRequestFields": {"reasoning": {"effort": "high"}}
        })
        .to_string()
    }

    #[test]
    fn converts_history_tools_and_reasoning() {
        let body = kiro_request_to_responses_body(&base_body(), None, "AI_EDITOR");
        let value: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["model"], "claude-sonnet-5");
        assert_eq!(value["origin"], "AI_EDITOR");
        assert_eq!(value["stream"], true);
        assert_eq!(value["profileArn"], "arn:test");
        assert_eq!(value["reasoning"]["effort"], "high");
        assert_eq!(value["metadata"]["kiro:conversation_id"], "sess_1");
        assert_eq!(value["metadata"]["kiro:agent_continuation_id"], "cont_1");
        assert_eq!(value["tools"][0]["name"], "Bash");
        assert_eq!(value["tools"][0]["parameters"]["type"], "object");
        let input = value["input"].as_array().unwrap();
        assert_eq!(input[0]["role"], "user");
        assert_eq!(input[0]["content"], "first");
        assert_eq!(input[1]["type"], "reasoning");
        assert_eq!(input[1]["summary"].as_array().unwrap().len(), 0);
        let encrypted: Value =
            serde_json::from_str(input[1]["encrypted_content"].as_str().unwrap()).unwrap();
        assert_eq!(encrypted["reasoningText"]["signature"], ".KTR~sig");
        assert_eq!(input[2]["role"], "assistant");
        assert_eq!(input[2]["content"], "answer");
        assert_eq!(input[3]["type"], "function_call");
        assert_eq!(input[3]["call_id"], "toolu_1");
        assert_eq!(input[3]["arguments"], "{\"command\":\"pwd\"}");
        assert_eq!(input[4]["type"], "function_call_output");
        assert_eq!(input[4]["output"], "out");
        assert_eq!(input[5]["role"], "user");
        assert_eq!(input[5]["content"], "current question");
    }

    #[test]
    fn images_become_input_image_parts() {
        let body = serde_json::json!({
            "conversationState": {
                "conversationId": "sess_2",
                "currentMessage": {"userInputMessage": {
                    "content": "see",
                    "modelId": "m",
                    "images": [{"format": "png", "source": {"bytes": "AAAA"}}],
                    "userInputMessageContext": {"tools": [], "toolResults": []}
                }},
                "history": []
            }
        })
        .to_string();
        let value: Value =
            serde_json::from_str(&kiro_request_to_responses_body(&body, None, "KIRO_CLI")).unwrap();
        let parts = value["input"][0]["content"].as_array().unwrap();
        assert_eq!(parts[0]["type"], "input_text");
        assert_eq!(parts[1]["type"], "input_image");
        assert_eq!(parts[1]["image_url"], "data:image/png;base64,AAAA");
    }

    #[test]
    fn tool_history_flattens_when_no_tools_are_defined() {
        let body = serde_json::json!({
            "conversationState": {
                "conversationId": "sess_3",
                "currentMessage": {"userInputMessage": {
                    "content": "What did it return?",
                    "modelId": "m",
                    "userInputMessageContext": {
                        "tools": [],
                        "toolResults": [{"toolUseId": "toolu_9", "content": [{"text": "12:00"}], "status": "success"}]
                    }
                }},
                "history": [{"assistantResponseMessage": {
                    "content": "",
                    "toolUses": [{"toolUseId": "toolu_9", "name": "Bash", "input": {"command": "date"}}]
                }}]
            }
        })
        .to_string();
        let value: Value =
            serde_json::from_str(&kiro_request_to_responses_body(&body, None, "AI_EDITOR"))
                .unwrap();
        let input = value["input"].as_array().unwrap();
        assert!(
            input
                .iter()
                .all(|item| item.get("type").and_then(Value::as_str).is_none()),
            "no structured tool items without a tool config: {input:?}"
        );
        assert_eq!(input[0]["role"], "assistant");
        assert!(
            input[0]["content"]
                .as_str()
                .unwrap()
                .contains("[called tool Bash with input {\"command\":\"date\"}]")
        );
        assert_eq!(input[1]["role"], "user");
        assert!(
            input[1]["content"]
                .as_str()
                .unwrap()
                .contains("Tool result for toolu_9")
        );
        assert_eq!(input[2]["content"], "What did it return?");
    }

    #[test]
    fn empty_current_turn_is_kept_but_empty_history_is_dropped() {
        let body = serde_json::json!({
            "conversationState": {
                "conversationId": "sess_4",
                "currentMessage": {"userInputMessage": {
                    "content": "",
                    "modelId": "m",
                    "userInputMessageContext": {"tools": [], "toolResults": []}
                }},
                "history": [
                    {"userInputMessage": {"content": "", "modelId": "m"}},
                    {"assistantResponseMessage": {"content": "hi"}}
                ]
            }
        })
        .to_string();
        let value: Value =
            serde_json::from_str(&kiro_request_to_responses_body(&body, None, "AI_EDITOR"))
                .unwrap();
        let input = value["input"].as_array().unwrap();
        assert_eq!(input.len(), 2, "empty history user dropped: {input:?}");
        assert_eq!(input[0]["role"], "assistant");
        assert_eq!(input[1]["role"], "user");
        assert_eq!(input[1]["content"], "");
    }

    #[test]
    fn duplicate_tool_names_are_deduped() {
        let body = serde_json::json!({
            "conversationState": {
                "conversationId": "sess_5",
                "currentMessage": {"userInputMessage": {
                    "content": "go",
                    "modelId": "m",
                    "userInputMessageContext": {
                        "tools": [
                            {"toolSpecification": {"name": "dup", "description": "a", "inputSchema": {"json": {"type": "object", "properties": {}}}}},
                            {"toolSpecification": {"name": "dup", "description": "b", "inputSchema": {"json": {"type": "object", "properties": {}}}}},
                            {"toolSpecification": {"name": "other", "description": "c", "inputSchema": {"json": {"type": "object", "properties": {}}}}}
                        ],
                        "toolResults": []
                    }
                }},
                "history": []
            }
        })
        .to_string();
        let value: Value =
            serde_json::from_str(&kiro_request_to_responses_body(&body, None, "AI_EDITOR"))
                .unwrap();
        let tools = value["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2, "duplicate tool dropped: {tools:?}");
        assert_eq!(tools[0]["name"], "dup");
        assert_eq!(tools[0]["description"], "a");
        assert_eq!(tools[1]["name"], "other");
    }

    #[test]
    fn non_object_tool_schema_is_coerced_to_an_object() {
        let body = serde_json::json!({
            "conversationState": {
                "conversationId": "sess_6",
                "currentMessage": {"userInputMessage": {
                    "content": "go",
                    "modelId": "m",
                    "userInputMessageContext": {
                        "tools": [
                            {"toolSpecification": {"name": "raw", "inputSchema": {"json": {"type": "string"}}}},
                            {"toolSpecification": {"name": "typeless", "inputSchema": {"json": {"properties": {"path": {"type": "string"}}}}}}
                        ],
                        "toolResults": []
                    }
                }},
                "history": []
            }
        })
        .to_string();
        let value: Value =
            serde_json::from_str(&kiro_request_to_responses_body(&body, None, "AI_EDITOR"))
                .unwrap();
        let tools = value["tools"].as_array().unwrap();
        assert_eq!(tools[0]["parameters"]["type"], "object");
        assert!(tools[0]["parameters"]["properties"].is_object());
        assert_eq!(tools[1]["parameters"]["type"], "object");
        assert_eq!(
            tools[1]["parameters"]["properties"]["path"]["type"],
            "string"
        );
    }

    #[test]
    fn missing_current_message_still_sends_one_user_turn() {
        let body = serde_json::json!({
            "conversationState": {"conversationId": "sess_7", "history": []}
        })
        .to_string();
        let value: Value =
            serde_json::from_str(&kiro_request_to_responses_body(&body, None, "AI_EDITOR"))
                .unwrap();
        let input = value["input"].as_array().unwrap();
        assert_eq!(input.len(), 1);
        assert_eq!(input[0]["role"], "user");
        assert_eq!(input[0]["content"], "");
    }

    #[test]
    fn invalid_body_is_forwarded_unchanged() {
        assert_eq!(
            kiro_request_to_responses_body("not json", None, "AI_EDITOR"),
            "not json"
        );
    }
}
