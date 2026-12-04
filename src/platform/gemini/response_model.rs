use bytes::Bytes;
use serde_json::Value;

#[cfg(test)]
use crate::common::contracts::response::SseModelRewrite;
use crate::platform::response::ResponseModelRewriter;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct GeminiResponseModelRewriter;

pub(crate) static GEMINI_RESPONSE_MODEL_REWRITER: GeminiResponseModelRewriter =
    GeminiResponseModelRewriter;

impl ResponseModelRewriter for GeminiResponseModelRewriter {
    fn event_may_declare_model(&self, event: &[u8]) -> bool {
        // Missing modelVersion still needs a field when returnRequestModel is enabled.
        event.windows(5).any(|window| window == b"data:")
    }

    fn rewrite_value(
        &self,
        value: &mut Value,
        client_model: Option<&str>,
    ) -> Option<(Option<String>, bool)> {
        let object = value.as_object_mut()?;
        if object.get("error").is_some_and(Value::is_object) {
            return None;
        }
        let declared = object.get("modelVersion").and_then(Value::as_str);
        let upstream = declared
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_string);
        let Some(client_model) = client_model else {
            return Some((upstream, false));
        };
        if declared == Some(client_model) {
            return Some((upstream, false));
        }
        object.insert("modelVersion".into(), client_model.into());
        Some((upstream, true))
    }

    #[cfg(test)]
    fn rewrite_event(&self, event: &[u8], client_model: Option<&str>) -> SseModelRewrite {
        let Ok(text) = std::str::from_utf8(event) else {
            return SseModelRewrite::default();
        };
        let mut result = SseModelRewrite::default();
        let mut changed = false;
        let mut output = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            let body = line.trim_end_matches(['\r', '\n']);
            let ending = &line[body.len()..];
            let rewritten = body.strip_prefix("data:").and_then(|data| {
                let mut value = serde_json::from_str::<Value>(data.trim()).ok()?;
                let (upstream, rewrite) = self.rewrite_value(&mut value, client_model)?;
                if result.upstream_model.is_none() {
                    result.upstream_model = upstream;
                }
                rewrite
                    .then(|| serde_json::to_string(&value).ok())
                    .flatten()
            });
            if let Some(data) = rewritten {
                changed = true;
                output.push_str("data: ");
                output.push_str(&data);
                output.push_str(ending);
            } else {
                output.push_str(line);
            }
        }
        result.rewritten = changed.then(|| output.into_bytes());
        result
    }

    fn rewrite_body(&self, body: Bytes, client_model: &str) -> Bytes {
        let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
            return body;
        };
        if !self
            .rewrite_value(&mut value, Some(client_model))
            .is_some_and(|(_, changed)| changed)
        {
            return body;
        }
        serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
    }

    fn declared_model(&self, value: &Value) -> Option<String> {
        value
            .get("modelVersion")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_string)
    }
}

#[cfg(test)]
#[path = "tests/response_model.rs"]
mod tests;
