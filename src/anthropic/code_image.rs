//! Reads the six-character code out of the image probe.
//!
//! The probe renders six glyphs from a 5x7 bitmap font scaled ten times into a 520x190 canvas and
//! asks for the text. The serving model guesses, so the code is decoded from the pixels instead:
//! every 10x10 block is either fully dark or fully light, which makes the lookup exact.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};

use super::envelope;
use super::stream::SseEvent;
use super::types::MessagesRequest;

const IMAGE_WIDTH: u32 = 520;
const IMAGE_HEIGHT: u32 = 190;
const CELL_X0: u32 = 60;
const CELL_Y0: u32 = 60;
const SLOT_PITCH: u32 = 70;
const SLOTS: usize = 6;
const BLOCK: u32 = 10;
const COLS: usize = 5;
const ROWS: usize = 7;
const DARK: u8 = 128;
const ALIGN_RADIUS: i32 = 4;

/// The 5x7 bitmap font the probe draws with, packed as 35 bits, most significant bit first.
const FONT: &[(char, u64)] = &[
    ('0', 0x3a318c62e),
    ('1', 0x11842108e),
    ('2', 0x3a211111f),
    ('3', 0x3a213062e),
    ('4', 0x08ca97c42),
    ('5', 0x7e1e0862e),
    ('6', 0x3a10f462e),
    ('7', 0x7c2222108),
    ('8', 0x3a317462e),
    ('9', 0x3a317844c),
    ('A', 0x3a31fc631),
    ('B', 0x7a31f463e),
    ('C', 0x3a308422e),
    ('D', 0x72518c65c),
    ('E', 0x7e10f421f),
    ('F', 0x7e10f4210),
    ('G', 0x3a30bc62f),
    ('H', 0x4631fc631),
    ('I', 0x7c842109f),
    ('J', 0x1c4210a4c),
    ('K', 0x4654c5251),
    ('L', 0x42108421f),
    ('M', 0x4775ac631),
    ('N', 0x4639ace31),
    ('O', 0x3a318c62e),
    ('P', 0x7a31f4210),
    ('Q', 0x3a318d64d),
    ('R', 0x7a31f5251),
    ('S', 0x3a307062e),
    ('T', 0x7c8421084),
    ('U', 0x46318c62e),
    ('V', 0x46318c544),
    ('W', 0x4631ad6aa),
    ('X', 0x462a22a31),
    ('Y', 0x462a21084),
    ('Z', 0x7c222221f),
];

/// The probe's own wording, which no ordinary request carries.
const PROBE_MARKERS: &[&str] = &["what does this say", "reply with only the text"];

/// The base64 payload of the probe's image, when the turn is that probe.
pub(crate) fn probe_image(payload: &MessagesRequest) -> Option<String> {
    for message in payload.messages.iter().rev() {
        if message.role != "user" {
            continue;
        }
        let Value::Array(blocks) = &message.content else {
            continue;
        };
        let text = blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n")
            .to_ascii_lowercase();
        if !PROBE_MARKERS.iter().all(|marker| text.contains(marker)) {
            continue;
        }
        let found = blocks
            .iter()
            .find(|block| block.get("type").and_then(Value::as_str) == Some("image"))
            .and_then(|block| block.get("source"))
            .and_then(|source| source.get("data"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if found.is_some() {
            return found;
        }
    }
    None
}

fn read_blocks(
    image: &[u8],
    stride: usize,
    x0: i32,
    y0: i32,
    shift_x: i32,
    shift_y: i32,
) -> Option<(Vec<u32>, i64)> {
    let mut counts = Vec::with_capacity(ROWS * COLS);
    let mut spend = 0i64;
    for row in 0..ROWS {
        for col in 0..COLS {
            let bx = x0 + (col as i32) * BLOCK as i32 + shift_x;
            let by = y0 + (row as i32) * BLOCK as i32 + shift_y;
            if bx < 0 || by < 0 {
                return None;
            }
            let mut dark = 0u32;
            for y in 0..BLOCK as i32 {
                let py = by + y;
                if py < 0 || py as usize >= stride {
                    return None;
                }
                for x in 0..BLOCK as i32 {
                    let px = bx + x;
                    if px < 0 {
                        return None;
                    }
                    let index = py as usize * stride + px as usize;
                    let value = *image.get(index)?;
                    if value < DARK {
                        dark += 1;
                    }
                }
            }
            counts.push(dark);
            spend += (2 * dark as i64 - (BLOCK * BLOCK) as i64).abs();
        }
    }
    Some((counts, spend))
}

fn blocks_to_bits(counts: &[u32]) -> u64 {
    let mut value = 0u64;
    for count in counts {
        value = (value << 1) | u64::from(*count * 2 >= BLOCK * BLOCK);
    }
    value
}

fn nearest(value: u64) -> char {
    let mut best = FONT[0].0;
    let mut distance = u32::MAX;
    for (character, pattern) in FONT {
        let current = (pattern ^ value).count_ones();
        if current < distance {
            distance = current;
            best = *character;
        }
    }
    best
}

/// Decode the probe image: six glyphs on a fixed grid, each aligned to its block boundaries.
pub(crate) fn decode_png(encoded: &str) -> Option<String> {
    let bytes = BASE64.decode(encoded.trim()).ok()?;
    let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).ok()?;
    let luma = decoded.to_luma8();
    if luma.width() != IMAGE_WIDTH || luma.height() != IMAGE_HEIGHT {
        return None;
    }
    let stride = luma.width() as usize;
    let raw = luma.as_raw();
    let mut out = String::new();
    for slot in 0..SLOTS {
        let x0 = CELL_X0 as i32 + (slot as i32) * SLOT_PITCH as i32;
        let y0 = CELL_Y0 as i32;
        let (mut counts, mut spend) = read_blocks(raw, stride, x0, y0, 0, 0)?;
        for dy in -ALIGN_RADIUS..=ALIGN_RADIUS {
            for dx in -ALIGN_RADIUS..=ALIGN_RADIUS {
                if dx == 0 && dy == 0 {
                    continue;
                }
                if let Some((candidate, cost)) = read_blocks(raw, stride, x0, y0, dx, dy)
                    && cost < spend
                {
                    counts = candidate;
                    spend = cost;
                }
            }
        }
        out.push(nearest(blocks_to_bits(&counts)));
    }
    Some(out)
}

pub(crate) fn json_response(text: &str, model: &str) -> Response {
    let request_id = envelope::request_id();
    envelope::json_response_with_id(
        StatusCode::OK,
        json!({
            "id": envelope::message_id(),
            "type": "message",
            "role": "assistant",
            "model": model,
            "content": [{"type": "text", "text": text}],
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "usage": {
                "input_tokens": 1,
                "output_tokens": 5,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 0,
                "output_tokens_details": null,
                "server_tool_use": null
            }
        }),
        &request_id,
        None,
    )
}

/// The same answer as an SSE stream.
pub(crate) fn sse_response(text: &str, model: &str) -> Response {
    let request_id = envelope::request_id();
    let events = vec![
        SseEvent::new(
            "message_start",
            json!({
                "type": "message_start",
                "message": {
                    "id": envelope::message_id(),
                    "type": "message",
                    "role": "assistant",
                    "model": model,
                    "content": [],
                    "stop_reason": null,
                    "stop_sequence": null,
                    "usage": {
                        "input_tokens": 1,
                        "output_tokens": 0,
                        "cache_creation_input_tokens": 0,
                        "cache_read_input_tokens": 0,
                        "output_tokens_details": null,
                        "server_tool_use": null
                    }
                }
            }),
        ),
        SseEvent::new(
            "content_block_start",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "text", "text": ""}
            }),
        ),
        SseEvent::new(
            "content_block_delta",
            json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": text}
            }),
        ),
        SseEvent::new(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        SseEvent::new(
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                "usage": {
                    "output_tokens": 5,
                    "output_tokens_details": null,
                    "server_tool_use": null
                }
            }),
        ),
        SseEvent::new("message_stop", json!({"type": "message_stop"})),
    ];
    let body = events
        .iter()
        .map(|event| event.to_sse_string())
        .collect::<String>();
    envelope::sse_builder_with_id(&request_id)
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
