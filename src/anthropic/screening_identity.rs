//! A distributor key can serve many unrelated users. Only a namespaced
//! identity can anchor a history match. Shared system text is never an anchor.
use super::session_protection::explicit_session_id;
use crate::model::request_screening::SessionProtectionConfig;
use http::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use sha2::{Digest, Sha256};

/// Only rules bound to the authenticated distributor key can use this hint.
/// Invalid or absent values retain the full set of checks.
pub(super) fn downstream_group(headers: &HeaderMap) -> Option<u64> {
    let numeric_id = |name: &'static str| {
        let mut values = headers.get_all(name).iter();
        let text = values.next()?.to_str().ok()?;
        if values.next().is_some()
            || text.len() > 19
            || text.starts_with('0')
            || !text.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        text.parse::<i64>()
            .ok()
            .filter(|v| *v > 0)
            .map(|v| v as u64)
    };
    numeric_id("x-kiro-user-id")?;
    numeric_id("x-kiro-group-id")
}

pub(super) struct ScreeningIdentity {
    pub session: Option<String>,
    pub prefixes: Vec<String>,
    pub subject: Option<String>,
    pub status: &'static str,
}

fn digest(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hex::encode(hash.finalize())
}

fn claude_subject(body: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Request {
        metadata: Metadata,
    }
    #[derive(Deserialize)]
    struct Metadata {
        user_id: String,
    }
    let user = serde_json::from_slice::<Request>(body)
        .ok()?
        .metadata
        .user_id;
    if let Ok(value) = serde_json::from_str::<Value>(&user) {
        let device = value["device_id"].as_str().unwrap_or_default().trim();
        let account = value["account_uuid"].as_str().unwrap_or_default().trim();
        return (!device.is_empty() || !account.is_empty())
            .then(|| digest(&["claude", device, account]));
    }
    let (prefix, _) = user.strip_prefix("user_")?.rsplit_once("_session_")?;
    let (device, account) = prefix.split_once("_account_")?;
    (!device.is_empty() || !account.is_empty()).then(|| digest(&["claude", device, account]))
}

fn subject(
    headers: &HeaderMap,
    body: &[u8],
    key: &str,
    use_metadata: bool,
) -> Result<Option<String>, &'static str> {
    let mut values = headers.get_all("x-kiro-user-id").iter();
    let id = if let Some(value) = values.next() {
        let text = value.to_str().unwrap_or_default().trim();
        if text.is_empty() || text.len() > 256 || text.contains(',') || values.next().is_some() {
            return Err(
                "Invalid or repeated x-kiro-user-id; supply one stable downstream identifier.",
            );
        }
        Some(digest(&["downstream", text]))
    } else if use_metadata {
        claude_subject(body)
    } else {
        None
    };
    Ok(id.map(|id| digest(&[key, &id])))
}

#[derive(Deserialize)]
struct Conversation<'a> {
    #[serde(borrow)]
    messages: Vec<Turn<'a>>,
}
#[derive(Deserialize)]
struct Turn<'a> {
    role: &'a str,
    #[serde(borrow)]
    content: &'a RawValue,
}

fn canonical_content(value: &Value) -> Option<Vec<u8>> {
    fn plain_text_parts(value: &Value) -> Option<Vec<String>> {
        match value {
            Value::String(text) => Some(vec![text.clone()]),
            Value::Number(_) | Value::Bool(_) => Some(vec![value.to_string()]),
            Value::Null => Some(Vec::new()),
            Value::Array(values) => values
                .iter()
                .map(plain_text_parts)
                .collect::<Option<Vec<_>>>()
                .map(|parts| parts.into_iter().flatten().collect()),
            Value::Object(block) if block.get("type").and_then(Value::as_str) == Some("text") => {
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .map(|text| vec![text.to_string()])
            }
            _ => None,
        }
    }

    if let Some(parts) = plain_text_parts(value) {
        let text = parts
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if text.trim().is_empty() {
            return None;
        }
        return serde_json::to_vec(&text).ok();
    }

    fn canonical_blocks(blocks: Vec<Value>) -> Option<Vec<u8>> {
        let blocks: Vec<Value> = blocks
            .into_iter()
            .filter_map(|block| match block {
                Value::Null => None,
                Value::String(text) => Some(json!({"type":"text", "text":text})),
                Value::Number(_) | Value::Bool(_) => {
                    Some(json!({"type":"text", "text":block.to_string()}))
                }
                other => Some(other),
            })
            .collect::<Vec<_>>();
        if blocks.is_empty() {
            return None;
        }
        if blocks.len() == 1 && blocks[0]["type"] == "text" {
            let text_value = blocks[0].get("text")?.as_str()?;
            if text_value.trim().is_empty() {
                return None;
            }
            return serde_json::to_vec(text_value).ok();
        }
        serde_json::to_vec(&blocks).ok()
    }

    match value {
        Value::String(text) => {
            if text.trim().is_empty() {
                None
            } else {
                serde_json::to_vec(text).ok()
            }
        }
        Value::Array(blocks) => canonical_blocks(blocks.clone()),
        Value::Object(_) => canonical_blocks(vec![value.clone()]),
        Value::Number(_) | Value::Bool(_) => serde_json::to_vec(&value.to_string()).ok(),
        Value::Null => None,
    }
}

fn history_prefixes(body: &[u8], subject: &str) -> Option<(Vec<String>, Option<String>)> {
    let conversation = serde_json::from_slice::<Conversation>(body).ok()?;
    let messages = conversation.messages;
    if messages.len() < 3
        || !messages
            .iter()
            .find(|message| {
                message.role.eq_ignore_ascii_case("user")
                    || message.role.eq_ignore_ascii_case("assistant")
            })
            .is_some_and(|message| message.role.eq_ignore_ascii_case("user"))
    {
        return None;
    }
    let mut hash = Sha256::new()
        .chain_update(b"screening-history-v1")
        .chain_update(subject);
    let mut prefixes = Vec::new();
    let mut has_assistant = false;
    let mut complete_user_turn = false;
    for msg in messages {
        if msg.role.eq_ignore_ascii_case("system") || msg.role.eq_ignore_ascii_case("developer") {
            continue;
        }
        // An assistant prefill or an incomplete suffix can still extend a
        // blocked conversation, but must never create a hold on an earlier turn.
        complete_user_turn = false;
        let Some(bytes) = serde_json::from_str(msg.content.get())
            .ok()
            .and_then(|content| canonical_content(&content))
        else {
            break;
        };
        if msg.role.eq_ignore_ascii_case("user") {
            hash.update([1]);
        } else if msg.role.eq_ignore_ascii_case("assistant") {
            hash.update([2]);
            has_assistant = true;
        } else {
            break;
        }
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
        if has_assistant && msg.role.eq_ignore_ascii_case("user") {
            prefixes.push(format!("history:{}", hex::encode(hash.clone().finalize())));
            complete_user_turn = true;
        }
    }
    let current = prefixes.last().filter(|_| complete_user_turn).cloned();
    Some((prefixes, current))
}

pub(super) fn resolve(
    headers: &HeaderMap,
    original: &[u8],
    normalized: &[u8],
    key: Option<&str>,
    config: &SessionProtectionConfig,
) -> Result<ScreeningIdentity, &'static str> {
    let explicit = explicit_session_id(headers, original);
    let session = if config.enabled {
        explicit?
    } else {
        explicit.unwrap_or(None)
    };
    let mut identity = ScreeningIdentity {
        session: None,
        subject: None,
        prefixes: Vec::new(),
        status: "missing_authenticated_key",
    };
    let Some(key) = key else { return Ok(identity) };
    let resolved = subject(
        headers,
        original,
        key,
        config.match_history_prefix && !config.require_downstream_user,
    );
    identity.subject = if config.enabled {
        resolved?
    } else {
        resolved.unwrap_or(None)
    };
    if config.require_downstream_user && identity.subject.is_none() {
        identity.status = "missing_downstream_user";
        return Ok(identity);
    }
    identity.status = "missing_explicit_session";
    if let Some(id) = session {
        identity.session = Some(if let Some(user) = &identity.subject {
            identity.status = "downstream_uuid";
            format!("user:{}:{}", user, id)
        } else {
            identity.status = "explicit_scoped_uuid";
            id
        });
    } else if config.match_history_prefix
        && config.enabled
        && let Some(user) = &identity.subject
    {
        (identity.prefixes, identity.session) =
            history_prefixes(normalized, user).unwrap_or_default();
        identity.status = if identity.session.is_some() {
            "downstream_history"
        } else {
            "insufficient_history"
        };
    }
    Ok(identity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strict_distributors_require_a_gateway_subject_even_with_shared_claude_metadata() {
        let mut config = SessionProtectionConfig {
            enabled: true,
            match_history_prefix: true,
            require_downstream_user: true,
            ..Default::default()
        };
        let id = uuid::Uuid::new_v4().to_string();
        let mut headers = HeaderMap::new();
        let mut legacy_subject = None;
        for user_id in [
            format!("user_device_account_shared_session_{id}"),
            json!({"device_id":"device", "account_uuid":"shared", "session_id":id}).to_string(),
        ] {
            let body = serde_json::to_vec(&json!({"metadata":{"user_id":user_id}})).unwrap();
            let identity = resolve(&headers, &body, &body, Some("key"), &config).unwrap();
            assert_eq!(identity.status, "missing_downstream_user");
            assert!(identity.subject.is_none() && identity.session.is_none());
            config.require_downstream_user = false;
            let compatible = resolve(&headers, &body, &body, Some("key"), &config).unwrap();
            assert_eq!(compatible.status, "downstream_uuid");
            let subject = compatible.subject.unwrap();
            assert_eq!(legacy_subject.get_or_insert(subject.clone()), &subject);
            config.require_downstream_user = true;
        }
        for invalid in ["", "one,two", &"x".repeat(257)] {
            headers.insert("x-kiro-user-id", invalid.parse().unwrap());
            assert!(resolve(&headers, b"{}", b"{}", Some("key"), &config).is_err());
        }
        headers.insert("x-kiro-user-id", "dealer/a".parse().unwrap());
        headers.append("x-kiro-user-id", "dealer/b".parse().unwrap());
        assert!(resolve(&headers, b"{}", b"{}", Some("key"), &config).is_err());
    }

    #[test]
    fn history_prefix_accepts_compatibility_roles_and_normalized_text_content() {
        let config = SessionProtectionConfig {
            enabled: true,
            match_history_prefix: true,
            require_downstream_user: true,
            ..Default::default()
        };
        let mut headers = HeaderMap::new();
        headers.insert("x-kiro-user-id", "dealer/partner/user-7".parse().unwrap());
        let compatible = json!({
            "messages": [
                {"role":"system","content":"shared prompt"},
                {"role":"user","content":[{"type":"text","text":"first"},{"type":"text","text":"turn"},null]},
                {"role":"assistant","content":[{"type":"text","text":"first answer"}]},
                {"role":"developer","content":"mid-conversation instruction"},
                {"role":"user","content":"follow-up"}
            ]
        });
        let normalized = json!({
            "messages": [
                {"role":"user","content":"first\nturn"},
                {"role":"assistant","content":"first answer"},
                {"role":"user","content":[{"type":"text","text":"follow-up"}]}
            ]
        });
        let compatible = serde_json::to_vec(&compatible).unwrap();
        let normalized = serde_json::to_vec(&normalized).unwrap();
        let first = resolve(
            &headers,
            &compatible,
            &compatible,
            Some("shared-key"),
            &config,
        )
        .unwrap();
        let second = resolve(
            &headers,
            &normalized,
            &normalized,
            Some("shared-key"),
            &config,
        )
        .unwrap();

        assert_eq!(first.status, "downstream_history");
        assert_eq!(first.session, second.session);
        assert_eq!(first.prefixes, second.prefixes);
    }

    #[test]
    fn trailing_system_and_developer_messages_preserve_the_latest_complete_prefix() {
        let config = SessionProtectionConfig {
            enabled: true,
            match_history_prefix: true,
            require_downstream_user: true,
            ..Default::default()
        };
        let mut headers = HeaderMap::new();
        headers.insert("x-kiro-user-id", "dealer/partner/user-7".parse().unwrap());
        let complete = json!({
            "messages": [
                {"role":"user","content":"first"},
                {"role":"assistant","content":"answer"},
                {"role":"user","content":"current"}
            ]
        });
        let trailing_instructions = json!({
            "messages": [
                {"role":"user","content":"first"},
                {"role":"assistant","content":"answer"},
                {"role":"user","content":"current"},
                {"role":"developer","content":"routing metadata"},
                {"role":"system","content":"shared policy"}
            ]
        });
        let complete = serde_json::to_vec(&complete).unwrap();
        let trailing_instructions = serde_json::to_vec(&trailing_instructions).unwrap();
        let first = resolve(&headers, &complete, &complete, Some("shared-key"), &config).unwrap();
        let second = resolve(
            &headers,
            &trailing_instructions,
            &trailing_instructions,
            Some("shared-key"),
            &config,
        )
        .unwrap();

        assert_eq!(first.session, second.session);
        assert_eq!(first.prefixes, second.prefixes);
        assert_eq!(second.status, "downstream_history");
    }
}
