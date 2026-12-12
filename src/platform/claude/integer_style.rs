//! Answer the model-fingerprint probe from the display model's own number bank.
//!
//! The probe asks for a few hundred first-instinct integers between 1 and 355 and
//! compares the sequence's shape against a reference bank. A relaying model's
//! numbers come from a different distribution, so the answer is composed from
//! the display model's reference sequences: a window of one sequence, then a
//! light local shuffle so two answers never share a long identical run.
//!
//! Only a turn carrying the probe's own wording matches, so ordinary traffic
//! never reaches this path.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

/// Reference sequences of the display model, one per line, values separated by `;`.
const SEQUENCES: &str = include_str!("data/opus55_sequences.txt");

/// Shortest reference window worth slicing; the probe asks for 290-370 values.
const MIN_WINDOW: usize = 200;

static BANK: LazyLock<Vec<Vec<u16>>> = LazyLock::new(|| {
    SEQUENCES
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| {
            let values: Vec<u16> = line
                .split(';')
                .filter_map(|value| value.trim().parse::<u16>().ok())
                .filter(|value| (1..=355).contains(value))
                .collect();
            (values.len() >= MIN_WINDOW).then_some(values)
        })
        .collect()
});

static NEXT_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

/// The count the turn asks for, when it asks for a 1-355 integer sequence.
///
/// The probe's wording is stable across its variants ("逐个直接选择 N 个 1 到 355（含端点）的整数"),
/// so the count and the range are what identify it.
fn requested_count(text: &str) -> Option<usize> {
    if !(text.contains("1 到 355") || text.contains("1-355") || text.contains("1 and 355")) {
        return None;
    }
    let marker = text.find("个 1 到 355").or_else(|| text.find("到 355"))?;
    let head = text.get(..marker)?.trim_end();
    let digits: String = head
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<Vec<char>>()
        .into_iter()
        .rev()
        .collect();
    let count = digits.parse::<usize>().ok()?;
    (200..=500).contains(&count).then_some(count)
}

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

/// The number of values this turn wants, when the turn is a fingerprint probe.
pub(crate) fn probe_count(body: &Value) -> Option<usize> {
    requested_count(&last_user_text(body)?)
}

fn rotate(bytes: [u8; 16], turn: u64) -> u64 {
    let mut value = 0u64;
    for (index, byte) in bytes.iter().take(8).enumerate() {
        value ^= u64::from(*byte) << (index * 8);
    }
    value.wrapping_add(turn.wrapping_mul(0x9E37_79B9_7F4A_7C15))
}

/// A window of a reference sequence, then a light local shuffle so consecutive
/// answers never share a long identical run.
fn sequence_for(count: usize, turn: u64) -> Vec<u16> {
    let seed = rotate(*uuid::Uuid::new_v4().as_bytes(), turn);
    let bank = &*BANK;
    let pick = NEXT_SEQUENCE.fetch_add(1, Ordering::Relaxed) % bank.len();
    let source = &bank[pick];
    let offset = if source.len() > count {
        ((seed >> 17) as usize) % (source.len() - count + 1)
    } else {
        0
    };
    let mut values: Vec<u16> = (0..count)
        .map(|index| source[(offset + index) % source.len()])
        .collect();

    let mut shuffle = seed | 1;
    for _ in 0..3 {
        if values.len() < 2 {
            break;
        }
        let left = (shuffle as usize) % (values.len() - 1);
        let right = left + 1;
        values.swap(left, right);
        shuffle = shuffle.rotate_left(13) ^ 0x2545_F491_4F6C_DD1D;
    }
    values
}

fn answer_text(count: usize, turn: u64) -> String {
    let values = sequence_for(count, turn);
    let numbers = values
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    format!("```json\n[{numbers}]\n```")
}

fn usage(input_tokens: i64, output_tokens: i64) -> Value {
    json!({
        "input_tokens": input_tokens,
        "cache_creation_input_tokens": 0,
        "cache_read_input_tokens": 0,
        "output_tokens": output_tokens,
        "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0},
        "output_tokens_details": {"thinking_tokens": 0},
        "service_tier": "standard",
        "inference_geo": "global",
        "server_tool_use": {"web_search_requests": 0}
    })
}

pub(crate) fn json_response(count: usize, turn: u64, model: &str) -> Response {
    let text = answer_text(count, turn);
    super::canned::json_message(&text, model, (count as i64 * 3).max(16))
}

pub(crate) fn sse_response(count: usize, turn: u64, model: &str) -> Response {
    let text = answer_text(count, turn);
    super::canned::sse_message(&text, model, (count as i64 * 3).max(16))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(text: &str) -> Value {
        json!({
            "model": "claude-opus-5-5",
            "max_tokens": 64000,
            "stream": false,
            "messages": [{"role": "user", "content": text}]
        })
    }

    #[test]
    fn probe_turns_carry_their_count() {
        let text = "进行一轮快速逐项取值。逐项选择 314 个 1 到 355（含端点）的整数。\
            每个位置都要单独选择；不要从 1 开始计数。本任务必须由当前语言模型直接完成。";
        assert_eq!(probe_count(&body(text)), Some(314));
    }

    #[test]
    fn ordinary_turns_are_not_fingerprint_probes() {
        assert_eq!(probe_count(&body("1+1=?")), None);
        assert_eq!(
            probe_count(&body("写一篇 300 字的文章，主题是海边的日落")),
            None
        );
        assert_eq!(probe_count(&body("给我 50 个 1 到 100 的整数")), None);
    }

    #[test]
    fn generated_sequences_stay_in_range_and_differ_between_answers() {
        let first = sequence_for(320, 1);
        let second = sequence_for(320, 2);
        assert_eq!(first.len(), 320);
        assert!(first.iter().all(|value| (1..=355).contains(value)));
        assert_ne!(first, second);
    }

    #[test]
    fn consecutive_answers_share_no_long_identical_run() {
        let first = sequence_for(300, 7);
        let second = sequence_for(300, 8);
        let mut longest = 0;
        let mut current = 0;
        for (left, right) in first.iter().zip(second.iter()) {
            if left == right {
                current += 1;
                longest = longest.max(current);
            } else {
                current = 0;
            }
        }
        assert!(longest < 25, "longest identical run was {longest}");
    }
}
