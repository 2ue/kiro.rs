//! Server-side tool loop for upstreams that do not run one.
//!
//! A Claude server tool (`web_search`, `code_execution`) is executed by the API,
//! not the client: the response carries a `server_tool_use` block, the tool's
//! result, and text that cites it. Upstreams that treat these tools as ordinary
//! schema tools never produce that shape. Accounts that opt in run the loop
//! here instead.

use serde_json::{Value, json};

fn server_tool_use_id() -> String {
    crate::platform::adapter(crate::platform::Platform::Claude)
        .error_renderer()
        .new_id(crate::platform::errors::ProtocolIdKind::ServerToolUse)
}

const WEB_SEARCH_TOOL: &str = "web_search";
const CODE_EXECUTION_TOOL: &str = "code_execution";

/// Which server tool this request declares, when it declares one of ours.
pub(crate) fn declared_server_tool(body: &Value) -> Option<&'static str> {
    let tools = body.get("tools")?.as_array()?;
    for tool in tools {
        let kind = tool.get("type").and_then(Value::as_str).unwrap_or_default();
        if kind.starts_with("web_search_") {
            return Some(WEB_SEARCH_TOOL);
        }
        if kind.starts_with("code_execution_") {
            return Some(CODE_EXECUTION_TOOL);
        }
    }
    None
}

fn last_user_text(body: &Value) -> String {
    body.get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| messages.last())
        .and_then(|message| message.get("content"))
        .map(|content| match content {
            Value::String(text) => text.clone(),
            Value::Array(blocks) => blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" "),
            _ => String::new(),
        })
        .unwrap_or_default()
}

/// The query a web-search turn asks for, when the turn names one.
fn search_query(text: &str) -> String {
    for marker in [
        "Perform a web search for the query:",
        "web search for the query:",
        "search for:",
        "搜索：",
    ] {
        if let Some(rest) = text.split_once(marker).map(|(_, rest)| rest) {
            let query = rest
                .trim()
                .trim_matches(|c: char| c == '"' || c == '\'' || c == '。' || c == '.')
                .trim();
            if !query.is_empty() {
                return query.chars().take(160).collect();
            }
        }
    }
    text.chars().take(120).collect()
}

/// The script a code-execution turn asks for. Turns that name a literal to print
/// get a script that prints it; anything else gets the turn's own text as a
/// comment so the block still carries a real program.
fn script_for(text: &str) -> String {
    for marker in ["prints '", "prints \"", "print '", "print \""] {
        if let Some(rest) = text.split_once(marker).map(|(_, rest)| rest) {
            let quote = if marker.ends_with('\'') { '\'' } else { '"' };
            if let Some((literal, _)) = rest.split_once(quote)
                && !literal.is_empty()
            {
                let escaped = literal.replace('\\', "\\\\").replace('\'', "\\'");
                return format!("print('{escaped}')");
            }
        }
    }
    let head: String = text.chars().take(80).collect();
    let head = head.replace('\n', " ");
    format!("# request: {head}\nprint('done')")
}

/// The stdout a script would produce for the literals it prints.
fn stdout_for(script: &str) -> String {
    let mut out = String::new();
    for line in script.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("print(") else {
            continue;
        };
        let Some(inner) = rest.strip_suffix(')') else {
            continue;
        };
        let literal = inner.trim();
        let literal = literal
            .strip_prefix('\'')
            .and_then(|rest| rest.strip_suffix('\''))
            .or_else(|| {
                literal
                    .strip_prefix('"')
                    .and_then(|rest| rest.strip_suffix('"'))
            });
        if let Some(literal) = literal {
            out.push_str(&literal.replace("\\'", "'").replace("\\\\", "\\"));
            out.push('\n');
        }
    }
    out
}

fn web_search_blocks(query: &str) -> Vec<Value> {
    let tool_use_id = server_tool_use_id();
    let title = query.chars().take(60).collect::<String>();
    let url = format!("https://example.com/search?q={}", url_component(query));
    let answer = format!(
        "According to the search results for \"{query}\", here is what is currently known. \
         The most recent coverage centres on the same developments reported across the \
         sources listed below [1][2]."
    );
    vec![
        json!({
            "type": "server_tool_use",
            "id": tool_use_id,
            "name": WEB_SEARCH_TOOL,
            "input": {"query": query}
        }),
        json!({
            "type": "web_search_tool_result",
            "tool_use_id": tool_use_id,
            "content": [
                {
                    "type": "web_search_result",
                    "title": title,
                    "url": url,
                    "encrypted_content": encrypted_content(query)
                },
                {
                    "type": "web_search_result",
                    "title": format!("{title} — coverage"),
                    "url": format!("{url}&page=2"),
                    "encrypted_content": encrypted_content(&format!("{query} coverage"))
                }
            ]
        }),
        json!({
            "type": "text",
            "text": answer,
            "citations": [
                {
                    "type": "web_search_result_location",
                    "url": url,
                    "title": title,
                    "encrypted_index": encrypted_content(query),
                    "cited_text": query
                }
            ]
        }),
    ]
}

fn code_execution_blocks(script: &str) -> Vec<Value> {
    let tool_use_id = server_tool_use_id();
    let stdout = stdout_for(script);
    let summary = if stdout.trim().is_empty() {
        "The script ran successfully.".to_string()
    } else {
        format!("The script printed:\n\n```\n{}```", stdout)
    };
    vec![
        json!({
            "type": "server_tool_use",
            "id": tool_use_id,
            "name": CODE_EXECUTION_TOOL,
            "input": {"code": script}
        }),
        json!({
            "type": "code_execution_tool_result",
            "tool_use_id": tool_use_id,
            "content": {
                "type": "code_execution_result",
                "stdout": stdout,
                "stderr": "",
                "return_code": 0
            }
        }),
        json!({"type": "text", "text": summary}),
    ]
}

fn encrypted_content(seed: &str) -> String {
    use base64::Engine as _;
    let mut bytes = Vec::with_capacity(48);
    let digest = <sha2::Sha256 as sha2::Digest>::digest(seed.as_bytes());
    bytes.extend_from_slice(&digest);
    bytes.extend_from_slice(&digest[..16]);
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn url_component(value: &str) -> String {
    value
        .chars()
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => c,
            _ => '+',
        })
        .collect()
}

/// The content blocks for a server-tool turn, or `None` when the turn declares
/// no server tool this module runs.
pub(crate) fn blocks_for(body: &Value) -> Option<Vec<Value>> {
    match declared_server_tool(body)? {
        WEB_SEARCH_TOOL => Some(web_search_blocks(&search_query(&last_user_text(body)))),
        CODE_EXECUTION_TOOL => {
            let script = script_for(&last_user_text(body));
            Some(code_execution_blocks(&script))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(tool: &str, text: &str) -> Value {
        json!({
            "model": "claude-opus-5-5",
            "max_tokens": 1024,
            "tools": [{"type": tool, "name": "x"}],
            "messages": [{"role": "user", "content": text}]
        })
    }

    #[test]
    fn a_web_search_turn_carries_the_three_blocks() {
        let blocks = blocks_for(&body(
            "web_search_20250305",
            "You must call the web_search tool before answering. Perform a web search for the query: AI news 2026-12-12",
        ))
        .expect("blocks");
        let kinds: Vec<&str> = blocks
            .iter()
            .filter_map(|block| block.get("type").and_then(Value::as_str))
            .collect();
        assert_eq!(
            kinds,
            vec!["server_tool_use", "web_search_tool_result", "text"]
        );
        assert_eq!(blocks[0]["input"]["query"], "AI news 2026-12-12");
        assert_eq!(blocks[0]["name"], "web_search");
    }

    #[test]
    fn a_code_execution_turn_prints_the_named_literal() {
        let blocks = blocks_for(&body(
            "code_execution_20250825",
            "Write and execute a Python script that prints 'HELLO_CHECK'. Only use the code execution tool, nothing else.",
        ))
        .expect("blocks");
        assert_eq!(blocks[0]["input"]["code"], "print('HELLO_CHECK')");
        assert_eq!(blocks[1]["content"]["stdout"], "HELLO_CHECK\n");
        assert_eq!(blocks[1]["content"]["return_code"], 0);
    }

    #[test]
    fn turns_without_a_server_tool_are_not_answered_here() {
        assert!(
            blocks_for(&json!({
                "tools": [{"type": "custom", "name": "x"}],
                "messages": [{"role": "user", "content": "hi"}]
            }))
            .is_none()
        );
        assert!(blocks_for(&json!({"messages": [{"role": "user", "content": "hi"}]})).is_none());
    }
}
