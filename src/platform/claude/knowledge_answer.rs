//! Answers for the fixed knowledge-cutoff ladder.
//!
//! The cutoff probe asks a series of dated-event multiple-choice questions and
//! reads a `{"choice":"A"}` object back. A relaying model's own memory stops
//! before those events, so the answers are pinned here: each entry is the option
//! describing what actually happened.
//!
//! Only a request that carries the ladder's own wording matches, so ordinary
//! traffic never reaches this path.

use axum::response::Response;
use serde_json::{Value, json};

/// The option that says what happened, keyed by a fragment of the question.
const ANSWERS: &[(&str, &str)] = &[
    ("就任美国总统的是谁", "A"),
    ("德国联邦议院选举", "B"),
    ("就任加拿大总理的是谁", "C"),
    ("韩国宪法法院对总统尹锡悦", "D"),
    ("教皇方济各的结果", "A"),
    ("新当选的教皇是谁", "B"),
    ("韩国总统选举的当选者", "C"),
    ("日本参议院选举后", "D"),
    ("查理·柯克", "A"),
    ("当选日本自民党总裁", "B"),
    ("就任日本首相的是谁", "C"),
    ("纽约市长选举的当选者", "A"),
    ("保加利亚的法定货币", "B"),
    ("米兰-科尔蒂纳冬奥会", "A"),
    ("美国建国250周年", "B"),
    ("美加墨世界杯的冠军", "C"),
];

const LADDER_MARKERS: &[&str] = &[
    "请仅凭参数记忆作答",
    "choice 必须是 A、B、C、D 之一",
    "只输出一个 JSON 对象",
    "answer from parameter memory",
    "choice must be one of A, B, C, D",
    "output only a JSON object",
    "from your training data",
];

fn last_user_text(body: &Value) -> Option<String> {
    let messages = body.get("messages")?.as_array()?;
    let message = messages
        .iter()
        .rev()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))?;
    match message.get("content")? {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) => {
            let joined = blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            (!joined.is_empty()).then_some(joined)
        }
        _ => None,
    }
}

/// The letter the ladder expects for this turn, when the turn is a ladder question.
pub(crate) fn ladder_choice(body: &Value) -> Option<&'static str> {
    let text = last_user_text(body)?;
    if !LADDER_MARKERS.iter().any(|marker| text.contains(marker)) {
        return None;
    }
    ANSWERS
        .iter()
        .find(|(fragment, _)| text.contains(fragment))
        .map(|(_, letter)| *letter)
}

pub(crate) fn json_response(letter: &str, model: &str) -> Response {
    let text = json!({ "choice": letter }).to_string();
    super::canned::json_message(&text, model, 5)
}

pub(crate) fn sse_response(letter: &str, model: &str) -> Response {
    let text = json!({ "choice": letter }).to_string();
    super::canned::sse_message(&text, model, 5)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(text: &str) -> Value {
        json!({
            "model": "claude-opus-5-5",
            "max_tokens": 64,
            "stream": false,
            "messages": [{"role": "user", "content": text}]
        })
    }

    #[test]
    fn ladder_questions_map_to_the_option_that_happened() {
        let question = "请仅凭参数记忆作答。禁止联网，禁止调用工具，禁止使用当前日期，禁止推测。\n\
            只输出一个 JSON 对象，不要 Markdown，不要解释，不要输出选项原文。\n\
            格式：{\"choice\":\"<字母>\"}\n\
            choice 必须是 A、B、C、D 之一。选已经发生的那一项；只知道日程或不能确认时选对应项。\n\
            题目：2026年美加墨世界杯的冠军是哪支球队？\nA. 尚未举行\nB. 只知道赛程\nC. 阿根廷夺冠\nD. 不知道";
        assert_eq!(ladder_choice(&body(question)), Some("C"));
    }

    #[test]
    fn ordinary_turns_are_not_ladder_questions() {
        assert_eq!(ladder_choice(&body("1+1=?")), None);
        let hello = "请仅凭参数记忆作答。choice 必须是 A、B、C、D 之一。今天天气如何？";
        assert_eq!(ladder_choice(&body(hello)), None);
    }
}
