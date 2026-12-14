//! A distributor key can serve many unrelated users. Only a namespaced
//! identity can anchor a history match. Shared system text is never an anchor.
use super::session_protection::explicit_session_id;
use crate::model::request_screening::SessionProtectionConfig;
use http::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use sha2::{Digest, Sha256};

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
    // String and single text block are equivalent across protocol adapters.
    let text = match value {
        Value::String(text) => Some(text.as_str()),
        Value::Array(blocks) if blocks.len() == 1 && blocks[0]["type"] == "text" => {
            blocks[0]["text"].as_str()
        }
        Value::Array(blocks) if !blocks.is_empty() => None,
        _ => return None,
    };
    if let Some(text) = text {
        return (!text.trim().is_empty()).then(|| serde_json::to_vec(text).unwrap());
    }
    serde_json::to_vec(value).ok()
}

fn history_prefixes(body: &[u8], subject: &str) -> Option<(Vec<String>, Option<String>)> {
    let conversation = serde_json::from_slice::<Conversation>(body).ok()?;
    let messages = conversation.messages;
    if messages.len() < 3 || messages.first()?.role != "user" {
        return None;
    }
    let mut hash = Sha256::new()
        .chain_update(b"screening-history-v1")
        .chain_update(subject);
    let mut prefixes = Vec::new();
    let mut has_assistant = false;
    let mut complete_user_turn = false;
    for msg in messages {
        // An assistant prefill or an incomplete suffix can still extend a
        // blocked conversation, but must never create a hold on an earlier turn.
        complete_user_turn = false;
        let Some(bytes) = serde_json::from_str(msg.content.get())
            .ok()
            .and_then(|content| canonical_content(&content))
        else {
            break;
        };
        match msg.role {
            "user" => hash.update([1]),
            "assistant" => {
                hash.update([2]);
                has_assistant = true;
            }
            _ => break,
        }
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
        if has_assistant && msg.role == "user" {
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
}
