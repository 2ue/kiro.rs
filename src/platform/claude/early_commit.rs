//! Claude 提前提交模式的无状态协议处理。

use serde_json::json;

use crate::platform::response::EarlyCommitProtocol;

#[cfg(test)]
use super::stream::external_sse_event_name;

impl EarlyCommitProtocol for super::ClaudeAdapter {
    fn is_start_value(
        &self,
        explicit_event_name: Option<&str>,
        first_data_value: Option<&serde_json::Value>,
    ) -> bool {
        value_is_message_start(explicit_event_name, first_data_value)
    }

    fn start_usage_value<'a>(
        &self,
        first_data_value: &'a serde_json::Value,
    ) -> Option<&'a serde_json::Value> {
        value_message_start_usage(first_data_value)
    }

    fn zero_start_usage_value(&self, value: &mut serde_json::Value) -> bool {
        zero_message_start_usage_value(value)
    }

    fn backfill_final_usage_value(
        &self,
        value: &mut serde_json::Value,
        start_usage: &serde_json::Value,
    ) -> bool {
        backfill_message_delta_usage_value(value, start_usage)
    }

    #[cfg(test)]
    fn is_start_event(&self, event: &[u8]) -> bool {
        sse_event_is_message_start(event)
    }

    #[cfg(test)]
    fn start_usage(&self, event: &[u8]) -> Option<serde_json::Value> {
        sse_event_message_start_usage(event)
    }

    #[cfg(test)]
    fn zero_start_usage(&self, event: &[u8]) -> Vec<u8> {
        zero_message_start_usage(event)
    }

    #[cfg(test)]
    fn backfill_final_usage(
        &self,
        event: &[u8],
        start_usage: &serde_json::Value,
    ) -> Option<Vec<u8>> {
        backfill_message_delta_usage(event, start_usage)
    }

    fn is_keepalive_event_name(&self, explicit_event_name: Option<&str>) -> bool {
        explicit_event_name == Some("ping")
    }

    fn keepalive_event(&self) -> &'static [u8] {
        EARLY_COMMIT_PING_EVENT
    }

    fn supported(&self) -> bool {
        true
    }
}

const EARLY_COMMIT_PING_EVENT: &[u8] = b"event: ping\ndata: {\"type\": \"ping\"}\n\n";

pub(crate) fn value_is_message_start(
    explicit_event_name: Option<&str>,
    first_data_value: Option<&serde_json::Value>,
) -> bool {
    if explicit_event_name.is_some_and(|name| name.eq_ignore_ascii_case("message_start")) {
        return true;
    }
    first_data_value.is_some_and(|value| {
        value.get("type").and_then(|value| value.as_str()) == Some("message_start")
    })
}

pub(crate) fn value_message_start_usage(
    first_data_value: &serde_json::Value,
) -> Option<&serde_json::Value> {
    first_data_value
        .get("message")?
        .get("usage")
        .filter(|usage| usage.is_object())
}

pub(crate) fn zero_message_start_usage_value(value: &mut serde_json::Value) -> bool {
    let Some(usage) = value
        .get_mut("message")
        .and_then(|message| message.get_mut("usage"))
    else {
        return false;
    };
    zero_usage_numbers(usage);
    true
}

pub(crate) fn backfill_message_delta_usage_value(
    value: &mut serde_json::Value,
    start_usage: &serde_json::Value,
) -> bool {
    const INPUT_SIDE_FIELDS: [&str; 4] = [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "cache_creation",
    ];
    let Some(start) = start_usage.as_object() else {
        return false;
    };
    if value.get("type").and_then(|value| value.as_str()) != Some("message_delta") {
        return false;
    }
    let usage = value
        .as_object_mut()
        .map(|object| object.entry("usage").or_insert_with(|| json!({})));
    let Some(usage) = usage.and_then(|usage| usage.as_object_mut()) else {
        return false;
    };
    let mut changed = false;
    for field in INPUT_SIDE_FIELDS {
        if usage.contains_key(field) {
            continue;
        }
        if let Some(start_value) = start.get(field) {
            usage.insert(field.to_string(), start_value.clone());
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
pub(crate) fn sse_event_is_message_start(event: &[u8]) -> bool {
    if external_sse_event_name(event).as_deref() == Some("message_start") {
        return true;
    }
    sse_event_data_json(event)
        .is_some_and(|value| value.get("type").and_then(|v| v.as_str()) == Some("message_start"))
}

#[cfg(test)]
fn sse_event_data_json(event: &[u8]) -> Option<serde_json::Value> {
    let text = std::str::from_utf8(event).ok()?;
    text.lines().find_map(|line| {
        let data = line.trim_end_matches('\r').strip_prefix("data:")?.trim();
        (!data.is_empty() && data != "[DONE]")
            .then(|| serde_json::from_str::<serde_json::Value>(data).ok())
            .flatten()
    })
}

#[cfg(test)]
fn sse_event_message_start_usage(event: &[u8]) -> Option<serde_json::Value> {
    sse_event_data_json(event)?
        .get("message")?
        .get("usage")
        .filter(|usage| usage.is_object())
        .cloned()
}

/// 把 message_start 中所有数值型 usage 字段（含 cache_creation 明细）清零，保留其他字段原样。
/// 无法解析时原样返回：上游 message_start 没有 usage 时也就没有需要清零的计费数据。
#[cfg(test)]
pub(crate) fn zero_message_start_usage(event: &[u8]) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(event) else {
        return event.to_vec();
    };
    let mut changed = false;
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let ending = &line[body.len()..];
        let Some(data) = body.strip_prefix("data:") else {
            out.push_str(line);
            continue;
        };
        let Ok(mut value) = serde_json::from_str::<serde_json::Value>(data.trim()) else {
            out.push_str(line);
            continue;
        };
        let Some(usage) = value
            .get_mut("message")
            .and_then(|message| message.get_mut("usage"))
        else {
            out.push_str(line);
            continue;
        };
        zero_usage_numbers(usage);
        changed = true;
        out.push_str("data: ");
        out.push_str(&serde_json::to_string(&value).unwrap_or_else(|_| data.trim().to_string()));
        out.push_str(ending);
    }
    if changed {
        out.into_bytes()
    } else {
        event.to_vec()
    }
}

fn zero_usage_numbers(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Number(_) => *value = json!(0),
        serde_json::Value::Object(map) => map.values_mut().for_each(zero_usage_numbers),
        _ => {}
    }
}
/// message_delta 的 usage 中缺失的输入侧字段用上游真实 message_start 的值补全。
///
/// 下游（如 sub2api）只用 message_delta 里大于 0 的字段覆盖 message_start 的值；
/// message_start 已被清零，若 message_delta 不带输入侧字段，下游会把输入按 0 计费。
/// 只补“缺失”的字段，上游 message_delta 自己给出的值（包括 0）原样保留。
#[cfg(test)]
pub(crate) fn backfill_message_delta_usage(
    event: &[u8],
    start_usage: &serde_json::Value,
) -> Option<Vec<u8>> {
    const INPUT_SIDE_FIELDS: [&str; 4] = [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "cache_creation",
    ];
    let start = start_usage.as_object()?;
    let text = std::str::from_utf8(event).ok()?;
    let mut changed = false;
    let mut out = String::with_capacity(text.len() + 128);
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        let ending = &line[body.len()..];
        let parsed = body
            .strip_prefix("data:")
            .and_then(|data| serde_json::from_str::<serde_json::Value>(data.trim()).ok())
            .filter(|value| value.get("type").and_then(|v| v.as_str()) == Some("message_delta"));
        let Some(mut value) = parsed else {
            out.push_str(line);
            continue;
        };
        let usage = value
            .as_object_mut()
            .map(|object| object.entry("usage").or_insert_with(|| json!({})));
        let Some(usage) = usage.and_then(|usage| usage.as_object_mut()) else {
            out.push_str(line);
            continue;
        };
        let mut line_changed = false;
        for field in INPUT_SIDE_FIELDS {
            if usage.contains_key(field) {
                continue;
            }
            if let Some(start_value) = start.get(field) {
                usage.insert(field.to_string(), start_value.clone());
                line_changed = true;
            }
        }
        if !line_changed {
            out.push_str(line);
            continue;
        }
        changed = true;
        out.push_str("data: ");
        out.push_str(&serde_json::to_string(&value).ok()?);
        out.push_str(ending);
    }
    changed.then(|| out.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed_first_value(event: &[u8]) -> Option<serde_json::Value> {
        let text = std::str::from_utf8(event).ok()?;
        text.lines().find_map(|line| {
            let data = line.trim_end_matches('\r').strip_prefix("data:")?.trim();
            if data.is_empty() || data == "[DONE]" {
                return None;
            }
            serde_json::from_str(data).ok()
        })
    }

    fn parsed_value_rewrite(
        event: &[u8],
        rewrite: impl Fn(&mut serde_json::Value) -> bool,
    ) -> Option<Vec<u8>> {
        let text = std::str::from_utf8(event).ok()?;
        let mut changed = false;
        let mut out = String::new();
        for line in text.split_inclusive('\n') {
            let body = line.trim_end_matches(['\r', '\n']);
            let ending = &line[body.len()..];
            let rewritten = body.strip_prefix("data:").and_then(|data| {
                let mut value = serde_json::from_str(data.trim()).ok()?;
                rewrite(&mut value).then(|| serde_json::to_string(&value).unwrap())
            });
            if let Some(data) = rewritten {
                changed = true;
                out.push_str("data: ");
                out.push_str(&data);
                out.push_str(ending);
            } else {
                out.push_str(line);
            }
        }
        changed.then(|| out.into_bytes())
    }

    #[test]
    fn parsed_start_uses_first_successful_json_even_without_usage() {
        let events: &[&[u8]] = &[
            b"event: MeSsAgE_StArT\n\n",
            b"data: broken\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":7}}}\n\n",
            b"data: null\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":7}}}\n\n",
            b"data: {\"type\":\"ping\",\"message\":{\"usage\":{\"input_tokens\":3}}}\ndata: {\"type\":\"message_start\"}\n\n",
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":null}}\ndata: {\"message\":{\"usage\":{\"input_tokens\":8}}}\n\n",
            b"data: [DONE]\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{}}}\r\n\r\n",
        ];
        let adapter = super::super::ClaudeAdapter;
        for event in events {
            let first = parsed_first_value(event);
            let name = external_sse_event_name(event);
            assert_eq!(
                adapter.is_start_value(name.as_deref(), first.as_ref()),
                adapter.is_start_event(event),
                "event={event:?}",
            );
            assert_eq!(
                first
                    .as_ref()
                    .and_then(|value| adapter.start_usage_value(value))
                    .cloned(),
                adapter.start_usage(event),
                "event={event:?}",
            );
        }
        assert!(parsed_first_value(events[1]).is_some());
        assert_eq!(adapter.start_usage(events[2]), None);
        assert_eq!(
            adapter.start_usage(events[3]),
            Some(json!({"input_tokens": 3}))
        );
    }

    #[test]
    fn parsed_zero_matches_bytes_even_when_usage_has_no_numbers_or_is_an_array() {
        let events: &[&[u8]] = &[
            b"data:\t{\"message\":{\"usage\":{\"input_tokens\":4,\"nested\":{\"tokens\":5},\"items\":[6,{\"tokens\":7}],\"text\":\"kept\"}}}\r\n\r\n",
            b"data:\t{\"message\":{\"usage\":null}}\r\n\r\n",
            b"data: {\"message\":{\"usage\":[]}}\n\n",
            b"data: {\"message\":{\"usage\":{\"input_tokens\":0}}}\n\n",
            b"data: {\"message\":{}}\n\n",
            b"data: broken\ndata: {\"message\":{\"usage\":2}}\n\n",
            b"data: {\"message\":{\"usage\":2}}\xff\n\n",
        ];
        let adapter = super::super::ClaudeAdapter;
        for event in events {
            let parsed = parsed_value_rewrite(event, |value| adapter.zero_start_usage_value(value))
                .unwrap_or_else(|| event.to_vec());
            assert_eq!(parsed, adapter.zero_start_usage(event), "event={event:?}");
        }
        let mut value =
            json!({"message": {"usage": {"nested": {"tokens": 5}, "items": [6, {"tokens": 7}]}}});
        assert!(adapter.zero_start_usage_value(&mut value));
        assert_eq!(value["message"]["usage"]["nested"]["tokens"], 0);
        assert_eq!(
            value["message"]["usage"]["items"],
            json!([6, {"tokens": 7}])
        );
    }

    #[test]
    fn parsed_backfill_matches_bytes_for_missing_zero_and_non_object_usage() {
        let start = json!({
            "input_tokens": 9,
            "cache_creation_input_tokens": 4,
            "cache_read_input_tokens": 3,
            "cache_creation": {"ephemeral_5m_input_tokens": 4},
            "output_tokens": 1,
        });
        let values = [
            json!({"type": "message_delta", "usage": {"input_tokens": 0, "output_tokens": 2}}),
            json!({"type": "message_delta"}),
            json!({"type": "message_delta", "usage": null}),
            json!({"type": "message_delta", "usage": []}),
            json!({"type": "ping", "usage": {}}),
            json!({"type": "message_delta", "usage": start}),
        ];
        let adapter = super::super::ClaudeAdapter;
        for value in values {
            let event = format!("event: unrelated\r\ndata:\t{value}\r\n\r\n").into_bytes();
            for start_usage in [&start, &json!({}), &json!(null)] {
                assert_eq!(
                    parsed_value_rewrite(&event, |value| {
                        adapter.backfill_final_usage_value(value, start_usage)
                    }),
                    adapter.backfill_final_usage(&event, start_usage),
                    "value={value}, start={start_usage}",
                );
            }
        }
        let multiline: &[&[u8]] = &[
            b"event: message_delta\ndata: {\"type\":\"message_delta\",\ndata: \"usage\":{\"output_tokens\":2}}\n\n",
            b"data: broken\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":2}}\r\n\r\n",
            b"data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":2}}\xff\n\n",
        ];
        for event in multiline {
            assert_eq!(
                parsed_value_rewrite(event, |value| {
                    adapter.backfill_final_usage_value(value, &start)
                }),
                adapter.backfill_final_usage(event, &start),
                "event={event:?}",
            );
        }
        let mut explicit_zero = json!({"type": "message_delta", "usage": {"input_tokens": 0}});
        assert!(adapter.backfill_final_usage_value(&mut explicit_zero, &start));
        assert_eq!(explicit_zero["usage"]["input_tokens"], 0);
        assert!(explicit_zero["usage"].get("output_tokens").is_none());
    }

    fn sse(event: &str, data: serde_json::Value) -> Vec<u8> {
        format!("event: {event}\ndata: {}\n\n", data).into_bytes()
    }

    #[test]
    fn zero_message_start_usage_zeroes_every_number_and_keeps_the_rest() {
        let event = sse(
            "message_start",
            json!({
                "type": "message_start",
                "message": {
                    "id": "msg_1",
                    "model": "claude-sonnet-4-6",
                    "usage": {
                        "input_tokens": 1234,
                        "output_tokens": 1,
                        "cache_read_input_tokens": 50000,
                        "cache_creation_input_tokens": 700,
                        "cache_creation": {
                            "ephemeral_5m_input_tokens": 700,
                            "ephemeral_1h_input_tokens": 0
                        },
                        "service_tier": "standard"
                    }
                }
            }),
        );
        let zeroed = zero_message_start_usage(&event);
        let text = String::from_utf8(zeroed).unwrap();
        assert!(text.starts_with("event: message_start\n"));
        let data = text
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(data).unwrap();
        let usage = &value["message"]["usage"];
        assert_eq!(usage["input_tokens"], 0);
        assert_eq!(usage["output_tokens"], 0);
        assert_eq!(usage["cache_read_input_tokens"], 0);
        assert_eq!(usage["cache_creation_input_tokens"], 0);
        assert_eq!(usage["cache_creation"]["ephemeral_5m_input_tokens"], 0);
        assert_eq!(usage["service_tier"], "standard");
        assert_eq!(value["message"]["id"], "msg_1");
        assert!(text.ends_with("\n\n"));
    }

    #[test]
    fn message_delta_backfill_only_fills_missing_input_side_fields() {
        let start = json!({
            "input_tokens": 1234,
            "cache_read_input_tokens": 50000,
            "cache_creation_input_tokens": 700,
            "output_tokens": 1
        });
        let delta = sse(
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn"},
                "usage": {"output_tokens": 42, "cache_read_input_tokens": 0}
            }),
        );
        let filled = backfill_message_delta_usage(&delta, &start).expect("backfilled");
        let text = String::from_utf8(filled).unwrap();
        let data = text
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(data).unwrap();
        let usage = &value["usage"];
        assert_eq!(usage["input_tokens"], 1234);
        assert_eq!(usage["cache_creation_input_tokens"], 700);
        // 上游 message_delta 自己给出的值保持不变，即使是 0。
        assert_eq!(usage["cache_read_input_tokens"], 0);
        assert_eq!(usage["output_tokens"], 42);
    }

    #[test]
    fn message_delta_backfill_leaves_complete_usage_untouched() {
        let start = json!({"input_tokens": 9, "cache_read_input_tokens": 3});
        let delta = sse(
            "message_delta",
            json!({
                "type": "message_delta",
                "usage": {"input_tokens": 9, "cache_read_input_tokens": 3, "output_tokens": 2}
            }),
        );
        assert!(backfill_message_delta_usage(&delta, &start).is_none());
        let other = sse("content_block_stop", json!({"type": "content_block_stop"}));
        assert!(backfill_message_delta_usage(&other, &start).is_none());
    }

    #[test]
    fn message_start_detection_accepts_named_and_unnamed_events() {
        assert!(sse_event_is_message_start(&sse(
            "message_start",
            json!({"type": "message_start"})
        )));
        assert!(sse_event_is_message_start(
            b"data: {\"type\":\"message_start\",\"message\":{}}\n\n"
        ));
        assert!(!sse_event_is_message_start(&sse(
            "ping",
            json!({"type": "ping"})
        )));
    }
}
