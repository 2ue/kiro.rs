use bytes::Bytes;
use serde_json::Value;

use crate::common::contracts::sse::{
    ParsedSseEvent, SseDataLine, SseJoinedValue, SseLine, SseLossyDiagnostics, SseRewriteStyle,
};

pub(crate) fn parse(original: Bytes) -> ParsedSseEvent {
    let mut event = parse_layout(original);
    if event.valid_utf8 {
        for index in 0..event.lines.len() {
            let Some(data) = event.lines[index].data.as_ref() else {
                continue;
            };
            let range = data.data_range.clone();
            let text = std::str::from_utf8(&event.original[range])
                .expect("event UTF-8 was validated")
                .trim();
            let value = if text.is_empty() {
                None
            } else {
                #[cfg(test)]
                {
                    event.json_parse_count += 1;
                }
                serde_json::from_str(text).ok()
            };
            event.lines[index].data.as_mut().expect("data line").value = value;
        }
        refresh_joined(&mut event);
    }
    event
}

pub(crate) fn ensure_lossy_diagnostics(
    event: &mut ParsedSseEvent,
    is_done_data: impl Fn(&str) -> bool,
) {
    if event.valid_utf8 || event.lossy_diagnostics.is_some() {
        return;
    }
    let text = String::from_utf8_lossy(&event.original);
    let mut line_values = Vec::new();
    let mut json_parse_errors = 0u64;
    for line in text.split_inclusive('\n') {
        let value = line
            .trim_end_matches(['\r', '\n'])
            .strip_prefix("data:")
            .map(str::trim)
            .filter(|data| !data.is_empty() && !is_done_data(data))
            .and_then(|data| {
                #[cfg(test)]
                {
                    event.json_parse_count += 1;
                }
                match serde_json::from_str(data) {
                    Ok(value) => Some(value),
                    Err(_) => {
                        json_parse_errors = json_parse_errors.saturating_add(1);
                        None
                    }
                }
            });
        line_values.push(value);
    }
    event.lossy_diagnostics = Some(std::sync::Arc::new(SseLossyDiagnostics {
        line_values,
        json_parse_errors,
    }));
}

pub(crate) fn from_rendered_json(original: Bytes, value: Value) -> ParsedSseEvent {
    let mut event = parse_layout(original);
    if !event.valid_utf8 {
        return event;
    }
    let mut data_lines = event.lines.iter().enumerate().filter_map(|(index, line)| {
        let data = line.data.as_ref()?;
        let text = std::str::from_utf8(&event.original[data.data_range.clone()]).ok()?;
        (!text.trim().is_empty()).then_some(index)
    });
    let Some(index) = data_lines.next() else {
        return event;
    };
    if data_lines.next().is_some() {
        return event;
    }
    event.lines[index].data.as_mut().expect("data line").value = Some(value);
    event.joined = SseJoinedValue::Line(index);
    event
}

fn parse_layout(original: Bytes) -> ParsedSseEvent {
    let valid_utf8 = std::str::from_utf8(&original).is_ok();
    let mut event = ParsedSseEvent {
        original,
        lines: Vec::new(),
        joined: SseJoinedValue::None,
        event_name_range: None,
        valid_utf8,
        lossy_diagnostics: None,
        dirty: false,
        rendered: None,
        #[cfg(test)]
        json_parse_count: 0,
    };
    let mut start = 0;
    while start < event.original.len() {
        let end = event.original[start..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(event.original.len(), |offset| start + offset + 1);
        let mut body_end = end;
        while body_end > start && matches!(event.original[body_end - 1], b'\r' | b'\n') {
            body_end -= 1;
        }
        let mut data = None;
        if valid_utf8 {
            let body = std::str::from_utf8(&event.original[start..body_end])
                .expect("event UTF-8 was validated");
            if let Some(payload) = body.strip_prefix("data:") {
                let data_start = start + "data:".len();
                let whitespace_len = payload.len() - payload.trim_start().len();
                data = Some(SseDataLine {
                    data_range: data_start..body_end,
                    leading_whitespace_range: data_start..data_start + whitespace_len,
                    value: None,
                    rewrite_style: None,
                });
            }
            if event.event_name_range.is_none()
                && let Some(name) = body.strip_prefix("event:")
            {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    let name_start = start + "event:".len() + name.len() - name.trim_start().len();
                    event.event_name_range = Some(name_start..name_start + trimmed.len());
                }
            }
        }
        event.lines.push(SseLine {
            original_range: start..end,
            body_range: start..body_end,
            ending_range: body_end..end,
            data,
            dropped: false,
        });
        start = end;
    }
    event
}

pub(crate) fn find_sse_event_delimiter(buffer: &[u8]) -> Option<(usize, usize)> {
    let lf = buffer
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|idx| (idx, 2));
    let crlf = buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|idx| (idx, 4));
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// 在只往后追加的缓冲里找事件分隔符：上次没找到之后只扫新追加的部分，不再每来一块数据就把整个缓冲重扫一遍。
/// 一张图片是几 MB 的单个事件，要分几百块才收齐。
///
/// 找到分隔符后，调用方要把这个事件从缓冲头部取走；缓冲换了内容时要换一个新的扫描器。
#[derive(Debug, Default)]
pub(crate) struct SseEventScanner {
    /// 上次扫描时的缓冲长度：这之前没有完整的分隔符。
    scanned: usize,
}

impl SseEventScanner {
    pub(crate) fn next_delimiter(&mut self, buffer: &[u8]) -> Option<(usize, usize)> {
        // 分隔符最长 4 个字节，可能有 3 个字节落在上次扫过的末尾。
        let start = self.scanned.min(buffer.len()).saturating_sub(3);
        match find_sse_event_delimiter(&buffer[start..]) {
            Some((index, delimiter_len)) => {
                self.scanned = 0;
                Some((start + index, delimiter_len))
            }
            None => {
                self.scanned = buffer.len();
                None
            }
        }
    }
}

pub(crate) fn complete_data_values(
    event: &mut ParsedSseEvent,
) -> impl Iterator<Item = (usize, &Value)> {
    let rendered = render(event);
    let all_complete = event.valid_utf8
        && find_sse_event_delimiter(&rendered)
            .is_some_and(|(index, delimiter_len)| index + delimiter_len == rendered.len());
    let indexes = if all_complete {
        None
    } else {
        let mut complete_ranges = Vec::new();
        let mut offset = 0;
        while let Some((index, delimiter_len)) = find_sse_event_delimiter(&rendered[offset..]) {
            let end = offset + index + delimiter_len;
            if std::str::from_utf8(&rendered[offset..end]).is_ok() {
                complete_ranges.push(offset..end);
            }
            offset = end;
        }
        let mut output_offset = 0;
        let mut indexes = Vec::new();
        let mut range_index = 0;
        for (index, line) in event
            .lines
            .iter()
            .enumerate()
            .filter(|(_, line)| !line.dropped)
        {
            let rendered_len = rendered[output_offset..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(rendered.len() - output_offset, |index| index + 1);
            let end = output_offset + rendered_len;
            while complete_ranges
                .get(range_index)
                .is_some_and(|range| range.end <= output_offset)
            {
                range_index += 1;
            }
            if line.data.as_ref().is_some_and(|data| data.value.is_some())
                && complete_ranges
                    .get(range_index)
                    .is_some_and(|range| output_offset >= range.start && end <= range.end)
            {
                indexes.push(index);
            }
            output_offset = end;
        }
        Some(indexes)
    };
    event.data_values().filter(move |(index, _)| {
        indexes
            .as_ref()
            .is_none_or(|indexes| indexes.binary_search(index).is_ok())
    })
}

pub(crate) fn event_name(event: &ParsedSseEvent) -> Option<String> {
    event.event_name().map(str::to_ascii_lowercase)
}

#[cfg(test)]
pub(crate) fn first_data_line_matching(
    event: &ParsedSseEvent,
    predicate: impl Fn(&str) -> bool,
) -> Option<usize> {
    if !event.valid_utf8 {
        return None;
    }
    event.lines.iter().enumerate().find_map(|(index, line)| {
        if line.dropped {
            return None;
        }
        let data = line.data.as_ref()?;
        if data.rewrite_style.is_some() {
            let serialized = serde_json::to_string(data.value.as_ref()?).ok()?;
            predicate(serialized.trim()).then_some(index)
        } else {
            let text = std::str::from_utf8(&event.original[data.data_range.clone()]).ok()?;
            predicate(text.trim()).then_some(index)
        }
    })
}

pub(crate) fn write_line_json_deferred(
    event: &mut ParsedSseEvent,
    index: usize,
    value: Value,
    style: SseRewriteStyle,
) -> bool {
    if !replace_line_value(event, index, value, style) {
        return false;
    }
    event.joined = SseJoinedValue::Pending;
    true
}

pub(crate) fn ensure_joined(event: &mut ParsedSseEvent) {
    if !matches!(&event.joined, SseJoinedValue::Pending) {
        return;
    }
    if event.valid_utf8 {
        refresh_joined(event);
    } else {
        event.joined = SseJoinedValue::None;
    }
}

#[cfg(test)]
pub(crate) fn write_line_json(
    event: &mut ParsedSseEvent,
    index: usize,
    value: Value,
    style: SseRewriteStyle,
) -> bool {
    if !replace_line_value(event, index, value, style) {
        return false;
    }
    refresh_joined(event);
    true
}

#[cfg(test)]
pub(crate) fn write_joined_json(
    event: &mut ParsedSseEvent,
    first_line_index: usize,
    value: Value,
) -> bool {
    if !replace_line_value(
        event,
        first_line_index,
        value,
        SseRewriteStyle::PreserveWhitespace,
    ) {
        return false;
    }
    for line in &mut event.lines[first_line_index + 1..] {
        if line.data.is_some() {
            line.dropped = true;
        }
    }
    refresh_joined(event);
    true
}

pub(crate) fn write_joined_json_deferred(event: &mut ParsedSseEvent, value: Value) -> bool {
    let Some(index) = event
        .lines
        .iter()
        .position(|line| !line.dropped && line.data.is_some())
    else {
        return false;
    };
    if !replace_line_value(event, index, value, SseRewriteStyle::PreserveWhitespace) {
        return false;
    }
    for line in &mut event.lines[index + 1..] {
        if line.data.is_some() {
            line.dropped = true;
        }
    }
    event.joined = SseJoinedValue::Line(index);
    true
}

fn replace_line_value(
    event: &mut ParsedSseEvent,
    index: usize,
    value: Value,
    style: SseRewriteStyle,
) -> bool {
    if !event.valid_utf8 {
        return false;
    }
    let Some(line) = event.lines.get_mut(index).filter(|line| !line.dropped) else {
        return false;
    };
    let Some(data) = line.data.as_mut() else {
        return false;
    };
    data.value = Some(value);
    data.rewrite_style = Some(match (data.rewrite_style, style) {
        (Some(SseRewriteStyle::FixedSpace), SseRewriteStyle::PreserveWhitespace) => {
            SseRewriteStyle::FixedSpace
        }
        (_, style) => style,
    });
    event.dirty = true;
    event.rendered = None;
    true
}

fn refresh_joined(event: &mut ParsedSseEvent) {
    let mut data_lines = event
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| !line.dropped && line.data.is_some());
    let Some((first_index, _)) = data_lines.next() else {
        event.joined = SseJoinedValue::None;
        return;
    };
    if data_lines.next().is_none() {
        event.joined = SseJoinedValue::Line(first_index);
        return;
    }
    let mut joined = String::new();
    let mut saw_data = false;
    for line in event.lines.iter().filter(|line| !line.dropped) {
        let Some(data) = line.data.as_ref() else {
            continue;
        };
        if saw_data {
            joined.push('\n');
        }
        saw_data = true;
        if let Some(style) = data.rewrite_style {
            let Some(value) = data.value.as_ref() else {
                event.joined = SseJoinedValue::Separate(None);
                return;
            };
            let Ok(serialized) = serde_json::to_string(value) else {
                event.joined = SseJoinedValue::Separate(None);
                return;
            };
            match style {
                SseRewriteStyle::FixedSpace => joined.push_str(&serialized),
                SseRewriteStyle::PreserveWhitespace => {
                    let whitespace =
                        std::str::from_utf8(&event.original[data.leading_whitespace_range.clone()])
                            .expect("event UTF-8 was validated");
                    joined.push_str(whitespace.strip_prefix(' ').unwrap_or(whitespace));
                    joined.push_str(&serialized);
                }
            }
        } else {
            let text = std::str::from_utf8(&event.original[data.data_range.clone()])
                .expect("event UTF-8 was validated");
            joined.push_str(text.strip_prefix(' ').unwrap_or(text));
        }
    }
    let text = joined.trim();
    let value = if text.is_empty() {
        None
    } else {
        #[cfg(test)]
        {
            event.json_parse_count += 1;
        }
        serde_json::from_str(text).ok()
    };
    event.joined = SseJoinedValue::Separate(value);
}

pub(crate) fn render(event: &mut ParsedSseEvent) -> Bytes {
    if !event.dirty {
        return event.original.clone();
    }
    if let Some(rendered) = event.rendered.as_ref() {
        return rendered.clone();
    }
    let mut out = Vec::with_capacity(event.original.len());
    for line in event.lines.iter().filter(|line| !line.dropped) {
        let Some((data, style)) = line
            .data
            .as_ref()
            .and_then(|data| data.rewrite_style.map(|style| (data, style)))
        else {
            out.extend_from_slice(&event.original[line.original_range.clone()]);
            continue;
        };
        let Some(value) = data.value.as_ref() else {
            return event.original.clone();
        };
        let Ok(serialized) = serde_json::to_vec(value) else {
            return event.original.clone();
        };
        out.extend_from_slice(b"data:");
        match style {
            SseRewriteStyle::PreserveWhitespace => {
                out.extend_from_slice(&event.original[data.leading_whitespace_range.clone()]);
            }
            SseRewriteStyle::FixedSpace => out.push(b' '),
        }
        out.extend_from_slice(&serialized);
        out.extend_from_slice(&event.original[line.ending_range.clone()]);
    }
    let rendered = Bytes::from(out);
    event.rendered = Some(rendered.clone());
    rendered
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn single_data_line_has_one_shared_parse_and_unchanged_bytes_share_storage() {
        let original = Bytes::from_static(b"event: Update\r\ndata:\t{\"n\":1} \r\n\r\n");
        let mut event = parse(original.clone());
        assert_eq!(event.json_parse_count, 1);
        assert_eq!(event.data_values().count(), 1);
        assert!(std::ptr::eq(
            event.data_values().next().unwrap().1,
            event.joined_value().unwrap()
        ));
        assert_eq!(event.event_name(), Some("Update"));
        assert_eq!(event_name(&event).as_deref(), Some("update"));
        assert_eq!(event.json_parse_count, 1);
        let output = render(&mut event);
        assert_eq!(output, original);
        assert_eq!(output.as_ptr(), original.as_ptr());
    }

    #[test]
    fn rendered_json_reuses_supplied_value_without_parsing_or_changing_bytes() {
        let original = Bytes::from_static(b": generated\r\nevent: error\r\ndata:\t{\"type\":\"error\",\"error\":{\"message\":\"failed\"}}\r\n\r\n");
        let value = json!({"type": "error", "error": {"message": "failed"}});
        let mut event = from_rendered_json(original.clone(), value.clone());
        assert_eq!(event.event_name(), Some("error"));
        assert_eq!(event.json_parse_count, 0);
        assert_eq!(event.data_values().count(), 1);
        assert_eq!(event.joined_value(), Some(&value));
        assert!(std::ptr::eq(
            event.data_values().next().unwrap().1,
            event.joined_value().unwrap(),
        ));
        assert_eq!(complete_data_values(&mut event).count(), 1);
        let output = render(&mut event);
        assert_eq!(output, original);
        assert_eq!(output.as_ptr(), original.as_ptr());
        assert_eq!(event.json_parse_count, 0);
    }

    #[test]
    fn rendered_json_does_not_guess_multiple_values_or_invalid_utf8() {
        for bytes in [
            b"data: {\"n\":1}\ndata: {\"n\":2}\n\n".as_slice(),
            b"data: {\"n\":1}\xff\n\n",
            b": no data\n\n",
        ] {
            let original = Bytes::copy_from_slice(bytes);
            let mut event = from_rendered_json(original.clone(), json!({"n": 1}));
            assert_eq!(event.json_parse_count, 0);
            assert_eq!(event.data_values().count(), 0);
            assert!(event.joined_value().is_none());
            assert_eq!(render(&mut event), original);
        }
    }

    #[test]
    fn complete_data_values_exclude_tail_with_and_without_line_ending() {
        for ending in ["\n", "\r\n"] {
            for tail_ending in ["", ending] {
                let mut event = parse(Bytes::from(format!(
                    "event: one{ending}data: {{\"n\":1}}{ending}{ending}event: tail{ending}data: {{\"n\":2}}{tail_ending}"
                )));
                let values = complete_data_values(&mut event)
                    .map(|(_, value)| value["n"].as_i64().unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(values, vec![1], "ending={ending:?}, tail={tail_ending:?}");
                assert_eq!(event.data_values().count(), 2);
            }
        }
        for bytes in [
            b"data: {\"n\":1}".as_slice(),
            b"data: {\"n\":1}\n",
            b"data: {\"n\":1}\r\n",
        ] {
            let mut event = parse(Bytes::copy_from_slice(bytes));
            assert_eq!(complete_data_values(&mut event).count(), 0);
        }
    }

    #[test]
    fn complete_data_values_follow_rewrites_and_dropped_lines() {
        let mut event = parse(Bytes::from_static(
            b"data: {\"n\":1}\r\n\r\ndata: {\"n\":2}\n\n",
        ));
        assert!(write_line_json(
            &mut event,
            0,
            json!({"n": 123456789, "padding": "longer data"}),
            SseRewriteStyle::FixedSpace,
        ));
        let parses = event.json_parse_count;
        let values = complete_data_values(&mut event)
            .map(|(_, value)| value["n"].as_i64().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(values, vec![123456789, 2]);
        assert_eq!(event.json_parse_count, parses);

        let mut dropped = parse(Bytes::from_static(b"data: {\"n\":\ndata: 1}\n\n"));
        assert!(write_joined_json(&mut dropped, 0, json!({"n": 9})));
        assert_eq!(
            complete_data_values(&mut dropped)
                .map(|(_, value)| value.clone())
                .collect::<Vec<_>>(),
            vec![json!({"n": 9})],
        );
    }

    #[test]
    fn delimiter_selects_earliest_complete_lf_or_crlf_event() {
        assert_eq!(find_sse_event_delimiter(b"x\n\ny\r\n\r\n"), Some((1, 2)));
        assert_eq!(find_sse_event_delimiter(b"x\r\n\r\ny\n\n"), Some((1, 4)));
        assert_eq!(find_sse_event_delimiter(b"x\r\n"), None);
        assert_eq!(find_sse_event_delimiter(b"x\n"), None);
    }

    #[test]
    fn multiline_join_reparses_once_per_line_write_while_single_line_reuses_value() {
        let mut multi = parse(Bytes::from_static(b"data: \ndata: {\"n\":1}\n\n"));
        let initial = multi.json_parse_count;
        for n in [2, 3] {
            assert!(write_line_json(
                &mut multi,
                1,
                json!({"n": n}),
                SseRewriteStyle::PreserveWhitespace,
            ));
        }
        assert_eq!(multi.json_parse_count, initial + 2);
        assert_eq!(multi.joined_value(), Some(&json!({"n": 3})));
        let mut single = parse(Bytes::from_static(b"data: {\"n\":1}\n\n"));
        let initial = single.json_parse_count;
        assert!(write_line_json(
            &mut single,
            0,
            json!({"n": 2}),
            SseRewriteStyle::FixedSpace,
        ));
        assert_eq!(single.json_parse_count, initial);
    }

    #[test]
    fn fragmented_json_keeps_line_failures_and_parses_join_once() {
        let mut event = parse(Bytes::from_static(b"data: {\"n\":\r\ndata: 1}\r\n\r\n"));
        assert_eq!(event.data_values().count(), 0);
        assert_eq!(event.joined_value(), Some(&json!({"n": 1})));
        assert_eq!(event.json_parse_count, 3);
        assert_eq!(event.joined_value(), Some(&json!({"n": 1})));
        assert_eq!(event.json_parse_count, 3);
        assert_eq!(render(&mut event), event.original);
    }

    #[test]
    fn multiple_independent_json_lines_keep_invalid_join_cached() {
        let event = parse(Bytes::from_static(b"data: {\"n\":1}\ndata: {\"n\":2}\n\n"));
        assert_eq!(event.data_values().count(), 2);
        assert!(event.joined_value().is_none());
        assert!(event.joined_value().is_none());
        assert_eq!(event.json_parse_count, 3);
    }

    #[test]
    fn line_rewrite_keeps_whitespace_ending_and_final_line_without_newline() {
        let mut event = parse(Bytes::from_static(
            b": comment\r\nevent: update\r\ndata:\t {\"n\":1}  \r\n\r\ndata:{\"n\":2}",
        ));
        assert!(write_line_json(
            &mut event,
            2,
            json!({"n": 3}),
            SseRewriteStyle::PreserveWhitespace
        ));
        assert_eq!(
            render(&mut event).as_ref(),
            b": comment\r\nevent: update\r\ndata:\t {\"n\":3}\r\n\r\ndata:{\"n\":2}"
        );
    }

    #[test]
    fn last_fixed_space_rewrite_controls_later_preserving_rewrite() {
        let mut event = parse(Bytes::from_static(b"data:\t{\"n\":1}\r\n\r\n"));
        assert!(write_line_json(
            &mut event,
            0,
            json!({"n": 2}),
            SseRewriteStyle::FixedSpace
        ));
        assert!(write_line_json(
            &mut event,
            0,
            json!({"n": 3}),
            SseRewriteStyle::PreserveWhitespace
        ));
        assert_eq!(render(&mut event).as_ref(), b"data: {\"n\":3}\r\n\r\n");
        assert_eq!(event.joined_value(), Some(&json!({"n": 3})));
        assert_eq!(event.json_parse_count, 1);
    }

    #[test]
    fn history_style_rewrites_selected_first_line_and_drops_all_later_data() {
        let mut event = parse(Bytes::from_static(
            b"data: \r\ndata: END\r\n: before\r\ndata:\t {\"n\":\r\ndata: 1}\r\ndata:\r\ndata: END\r\n: after\r\n\r\n",
        ));
        let first =
            first_data_line_matching(&event, |text| !text.is_empty() && text != "END").unwrap();
        assert_eq!(first, 3);
        assert!(write_joined_json(&mut event, first, json!({"n": 8})));
        assert_eq!(
            render(&mut event).as_ref(),
            b"data: \r\ndata: END\r\n: before\r\ndata:\t {\"n\":8}\r\n: after\r\n\r\n"
        );
        assert!(event.joined_value().is_none());
        assert_eq!(event.data_values().count(), 1);
    }

    #[test]
    fn history_rewrite_invalidates_join_and_reuses_single_remaining_value() {
        let mut event = parse(Bytes::from_static(b"data: {\"n\":\ndata: 1}\n\n"));
        assert_eq!(event.joined_value(), Some(&json!({"n": 1})));
        assert!(write_joined_json(&mut event, 0, json!({"n": 9})));
        assert_eq!(event.joined_value(), Some(&json!({"n": 9})));
        assert!(std::ptr::eq(
            event.line_value(0).unwrap(),
            event.joined_value().unwrap()
        ));
        assert_eq!(event.json_parse_count, 3);
        assert_eq!(render(&mut event).as_ref(), b"data: {\"n\":9}\n\n");
    }

    #[test]
    fn per_line_rewrite_refreshes_multiline_join_without_stale_values() {
        let mut event = parse(Bytes::from_static(b"data: \ndata: {\"n\":1}\n\n"));
        assert_eq!(event.joined_value(), Some(&json!({"n": 1})));
        assert!(write_line_json(
            &mut event,
            1,
            json!({"n": 4}),
            SseRewriteStyle::PreserveWhitespace
        ));
        assert_eq!(event.joined_value(), Some(&json!({"n": 4})));
        assert_eq!(event.line_value(1), Some(&json!({"n": 4})));
    }

    #[test]
    fn malformed_utf8_is_opaque_and_unchanged() {
        let original = Bytes::from_static(b"data: {\"n\":1}\n\n\xff");
        let mut event = parse(original.clone());
        assert!(!event.valid_utf8);
        assert_eq!(event.json_parse_count, 0);
        assert!(event.joined_value().is_none());
        assert_eq!(event.data_values().count(), 0);
        assert!(!write_line_json(
            &mut event,
            0,
            json!({"n": 2}),
            SseRewriteStyle::FixedSpace
        ));
        let output = render(&mut event);
        assert_eq!(output, original);
        assert_eq!(output.as_ptr(), original.as_ptr());
    }

    #[test]
    fn comments_empty_events_and_non_json_data_preserve_original_bytes() {
        for bytes in [
            b": comment\r\n\r\n".as_slice(),
            b"\n\n",
            b"data: END\n\n",
            b"",
        ] {
            let original = Bytes::copy_from_slice(bytes);
            let mut event = parse(original.clone());
            assert!(event.joined_value().is_none());
            assert_eq!(render(&mut event), original);
        }
    }

    #[test]
    fn rewrite_preserves_unicode_leading_space_and_key_order() {
        let mut event = parse(Bytes::from("data:\u{2003}{\"b\":1,\"a\":2}\r\n\r\n"));
        assert!(write_line_json(
            &mut event,
            0,
            json!({"b": 3, "a": 2}),
            SseRewriteStyle::PreserveWhitespace
        ));
        assert_eq!(
            render(&mut event),
            Bytes::from("data:\u{2003}{\"b\":3,\"a\":2}\r\n\r\n")
        );
    }

    #[test]
    fn render_cache_is_replaced_after_a_new_write() {
        let mut event = parse(Bytes::from_static(b"data: {\"n\":1}\n\n"));
        assert!(write_line_json(
            &mut event,
            0,
            json!({"n": 2}),
            SseRewriteStyle::FixedSpace
        ));
        let first = render(&mut event);
        let cached = render(&mut event);
        assert_eq!(first.as_ptr(), cached.as_ptr());
        assert!(write_line_json(
            &mut event,
            0,
            json!({"n": 3}),
            SseRewriteStyle::FixedSpace
        ));
        assert_eq!(render(&mut event).as_ref(), b"data: {\"n\":3}\n\n");
    }

    #[test]
    fn preserving_and_history_writes_match_independent_legacy_formatting() {
        fn legacy_rewrite(bytes: &[u8], value: &Value, history: bool) -> Vec<u8> {
            let text = std::str::from_utf8(bytes).unwrap();
            let serialized = serde_json::to_string(value).unwrap();
            let mut replaced = false;
            let mut output = Vec::new();
            for line in text.split_inclusive('\n') {
                let body = line.trim_end_matches(['\r', '\n']);
                let ending = &line[body.len()..];
                let Some(data) = body.strip_prefix("data:") else {
                    output.extend_from_slice(line.as_bytes());
                    continue;
                };
                if history && replaced {
                    continue;
                }
                if data.trim().is_empty() || data.trim() == "END" {
                    output.extend_from_slice(line.as_bytes());
                    continue;
                }
                if !history && serde_json::from_str::<Value>(data.trim()).is_err() {
                    output.extend_from_slice(line.as_bytes());
                    continue;
                }
                let leading = data.len() - data.trim_start().len();
                output.extend_from_slice(b"data:");
                output.extend_from_slice(&data.as_bytes()[..leading]);
                output.extend_from_slice(serialized.as_bytes());
                output.extend_from_slice(ending.as_bytes());
                replaced = true;
            }
            output
        }

        for ending in ["\n", "\r\n", "\r\r\n"] {
            for whitespace in ["", " ", "\t ", "\u{2003}"] {
                for tail in ["", "data: END\n", "data:\n: tail\n\n"] {
                    let bytes = format!(
                        ": before{ending}data: {ending}data:{whitespace}{{\"n\":1}}  {ending}{tail}"
                    )
                    .into_bytes();
                    let value = json!({"n": 8});
                    let mut lines = parse(Bytes::copy_from_slice(&bytes));
                    let indices = lines
                        .data_values()
                        .map(|(index, _)| index)
                        .collect::<Vec<_>>();
                    for index in indices {
                        assert!(write_line_json(
                            &mut lines,
                            index,
                            value.clone(),
                            SseRewriteStyle::PreserveWhitespace
                        ));
                    }
                    assert_eq!(
                        render(&mut lines).as_ref(),
                        legacy_rewrite(&bytes, &value, false)
                    );
                    let mut joined = parse(Bytes::copy_from_slice(&bytes));
                    let first =
                        first_data_line_matching(&joined, |data| !data.is_empty() && data != "END")
                            .unwrap();
                    assert!(write_joined_json(&mut joined, first, value.clone()));
                    assert_eq!(
                        render(&mut joined).as_ref(),
                        legacy_rewrite(&bytes, &value, true)
                    );
                }
            }
        }
    }

    #[test]
    fn invalid_rewrite_targets_leave_event_unchanged() {
        let mut event = parse(Bytes::from_static(b": comment\ndata: {\"n\":1}\n\n"));
        assert!(!write_line_json(
            &mut event,
            0,
            json!({"n": 2}),
            SseRewriteStyle::FixedSpace
        ));
        assert!(!write_joined_json(&mut event, 100, json!({"n": 2})));
        assert!(!event.dirty);
        assert_eq!(render(&mut event), event.original);
    }
}

#[cfg(test)]
mod scanner_tests {
    use super::*;

    /// 把 `wire` 按 `size` 字节一块追加进缓冲，每来一块就把完整事件取走，返回取到的事件。
    /// `verify` 时每一步都和“把整个缓冲重扫一遍”的结果对照。
    fn drain_in_chunks(wire: &[u8], size: usize, verify: bool) -> Vec<Vec<u8>> {
        let mut buffer = Vec::new();
        let mut scanner = SseEventScanner::default();
        let mut events = Vec::new();
        for chunk in wire.chunks(size) {
            buffer.extend_from_slice(chunk);
            loop {
                let found = scanner.next_delimiter(&buffer);
                if verify {
                    assert_eq!(
                        found,
                        find_sse_event_delimiter(&buffer),
                        "chunk size {size}"
                    );
                }
                let Some((index, delimiter_len)) = found else {
                    break;
                };
                events.push(buffer.drain(..index + delimiter_len).collect());
            }
        }
        events
    }

    #[test]
    fn incremental_scan_matches_a_full_rescan_at_every_chunk_boundary() {
        let wire = b"data: {\"a\":1}\n\ndata: {\"b\":2}\r\n\r\n: comment\n\nevent: x\r\ndata: 1\r\ndata: 2\r\n\r\ndata: tail\n\r\n\r\n\n\ndata: last\n\n\r\n\r\r\n\r\n";
        let expected = drain_in_chunks(wire, wire.len(), true);
        assert!(expected.len() >= 7, "sample must contain several events");
        assert_eq!(
            expected.concat().len(),
            wire.len(),
            "every byte ends an event"
        );
        for size in 1..wire.len() {
            assert_eq!(
                drain_in_chunks(wire, size, true),
                expected,
                "chunk size {size}"
            );
        }
    }

    #[test]
    fn a_multi_megabyte_single_line_event_is_found_once_its_delimiter_arrives() {
        let mut wire = b"data: ".to_vec();
        wire.resize(3 * 1024 * 1024, b'A');
        wire.extend_from_slice(b"\r\n\r\ndata: next\n\n");
        let events = drain_in_chunks(&wire, 4096, false);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].len(), 3 * 1024 * 1024 + 4);
        assert_eq!(events[1], b"data: next\n\n");
    }
}

#[cfg(test)]
mod deferred_writer_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn repeated_multiline_writes_invalidate_join_without_reparsing_until_one_ensure() {
        let mut event = parse(Bytes::from_static(b"data: \ndata: {\"n\":1}\n\n"));
        let initial = event.json_parse_count;
        assert_eq!(event.joined_value(), Some(&json!({"n":1})));
        for n in [2, 3, 4] {
            assert!(write_line_json_deferred(
                &mut event,
                1,
                json!({"n":n}),
                SseRewriteStyle::PreserveWhitespace
            ));
            assert!(matches!(&event.joined, SseJoinedValue::Pending));
            assert!(event.joined_value().is_none());
            assert_eq!(event.line_value(1), Some(&json!({"n":n})));
            assert_eq!(event.json_parse_count, initial);
        }
        let rendered = render(&mut event);
        assert_eq!(event.json_parse_count, initial);
        assert!(matches!(&event.joined, SseJoinedValue::Pending));
        ensure_joined(&mut event);
        assert_eq!(event.json_parse_count, initial + 1);
        assert_eq!(event.joined_value(), Some(&json!({"n":4})));
        ensure_joined(&mut event);
        assert_eq!(event.json_parse_count, initial + 1);
        assert_eq!(render(&mut event), rendered);
        assert_eq!(render(&mut event).as_ptr(), rendered.as_ptr());
    }

    #[test]
    fn deferred_and_immediate_writers_keep_identical_bytes_and_final_join() {
        for bytes in [
            b"data: \r\ndata:\t{\"n\":1} \r\n\r\n".as_slice(),
            b"data: {\"n\":1}\ndata: {\"n\":2}\n\n",
            b"data: {\"n\":\r\ndata: 1}\r\n\r\n",
            b"data: {\"n\":1}",
            "data: \ndata:\u{2003}{\"n\":1}\n\n".as_bytes(),
        ] {
            let mut immediate = parse(Bytes::copy_from_slice(bytes));
            let mut deferred = parse(Bytes::copy_from_slice(bytes));
            let indexes = deferred
                .lines
                .iter()
                .enumerate()
                .filter_map(|(index, line)| line.data.as_ref().map(|_| index))
                .collect::<Vec<_>>();
            for (turn, style) in [
                SseRewriteStyle::FixedSpace,
                SseRewriteStyle::PreserveWhitespace,
            ]
            .into_iter()
            .enumerate()
            {
                for &index in &indexes {
                    let value = json!({"line":index,"turn":turn,"padding":"longer contents"});
                    assert_eq!(
                        write_line_json(&mut immediate, index, value.clone(), style),
                        write_line_json_deferred(&mut deferred, index, value, style),
                    );
                    assert_eq!(render(&mut immediate), render(&mut deferred));
                }
            }
            ensure_joined(&mut deferred);
            assert_eq!(immediate.joined_value(), deferred.joined_value());
            assert_eq!(render(&mut immediate), render(&mut deferred));
        }
    }

    #[test]
    fn single_line_ensure_reuses_the_written_value_without_json_parse() {
        let mut event = parse(Bytes::from_static(b"data: {\"n\":1}\n\n"));
        let initial = event.json_parse_count;
        assert!(write_line_json_deferred(
            &mut event,
            0,
            json!({"n":2}),
            SseRewriteStyle::FixedSpace
        ));
        assert!(event.joined_value().is_none());
        ensure_joined(&mut event);
        assert_eq!(event.json_parse_count, initial);
        assert!(matches!(&event.joined, SseJoinedValue::Line(0)));
        assert!(std::ptr::eq(
            event.line_value(0).unwrap(),
            event.joined_value().unwrap()
        ));
    }

    #[test]
    fn final_line_only_output_never_requires_a_joined_parse() {
        let mut event = parse(Bytes::from_static(b"data: \ndata: {\"n\":1}\n\n"));
        let initial = event.json_parse_count;
        assert!(write_line_json_deferred(
            &mut event,
            1,
            json!({"n":9}),
            SseRewriteStyle::FixedSpace
        ));
        assert_eq!(complete_data_values(&mut event).count(), 1);
        assert_eq!(
            render(&mut event),
            Bytes::from_static(b"data: \ndata: {\"n\":9}\n\n")
        );
        assert_eq!(event.json_parse_count, initial);
        assert!(matches!(&event.joined, SseJoinedValue::Pending));
    }

    #[test]
    fn failed_writes_preserve_cache_and_immediate_api_can_finalize_pending_values() {
        for bytes in [b"data: \xff\n\n".as_slice(), b": no data\n\n"] {
            let mut event = parse(Bytes::copy_from_slice(bytes));
            assert!(!write_line_json_deferred(
                &mut event,
                0,
                json!({"n":7}),
                SseRewriteStyle::FixedSpace
            ));
            assert!(!matches!(&event.joined, SseJoinedValue::Pending));
            ensure_joined(&mut event);
            assert_eq!(render(&mut event).as_ref(), bytes);
            assert_eq!(event.json_parse_count, 0);
        }
        let mut event = parse(Bytes::from_static(b"data: \ndata: {\"n\":1}\n\n"));
        let initial = event.json_parse_count;
        assert!(write_line_json_deferred(
            &mut event,
            1,
            json!({"n":2}),
            SseRewriteStyle::FixedSpace
        ));
        assert!(!write_line_json_deferred(
            &mut event,
            100,
            json!({}),
            SseRewriteStyle::FixedSpace
        ));
        assert!(matches!(&event.joined, SseJoinedValue::Pending));
        assert!(write_line_json(
            &mut event,
            1,
            json!({"n":3}),
            SseRewriteStyle::PreserveWhitespace
        ));
        assert_eq!(event.json_parse_count, initial + 1);
        assert_eq!(event.joined_value(), Some(&json!({"n":3})));
        ensure_joined(&mut event);
        assert_eq!(event.json_parse_count, initial + 1);
    }

    #[test]
    fn pending_join_respects_dropped_lines_and_can_cache_an_invalid_join() {
        let mut event = parse(Bytes::from_static(b"data: {\"n\":1}\ndata: {\"n\":2}\n\n"));
        let initial = event.json_parse_count;
        assert!(write_line_json_deferred(
            &mut event,
            0,
            json!({"n":4}),
            SseRewriteStyle::FixedSpace
        ));
        ensure_joined(&mut event);
        assert!(matches!(&event.joined, SseJoinedValue::Separate(None)));
        assert_eq!(event.json_parse_count, initial + 1);
        ensure_joined(&mut event);
        assert_eq!(event.json_parse_count, initial + 1);
        assert!(write_line_json_deferred(
            &mut event,
            0,
            json!({"n":5}),
            SseRewriteStyle::FixedSpace
        ));
        event.lines[1].dropped = true;
        ensure_joined(&mut event);
        assert_eq!(event.json_parse_count, initial + 1);
        assert_eq!(event.joined_value(), Some(&json!({"n":5})));
        assert_eq!(complete_data_values(&mut event).count(), 1);
    }
}

#[cfg(test)]
mod lossy_diagnostic_tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn invalid_utf8_diagnostics_parse_each_data_payload_once_and_stay_separate() {
        let original = Bytes::from_static(
            b"event: update\r\ndata: {\"text\":\"bad \xff\"}\r\ndata: broken\r\ndata: [DONE]\r\ndata:\r\n\r\n",
        );
        let mut event = parse(original.clone());
        assert!(!event.valid_utf8);
        assert!(event.lossy_diagnostics.is_none());
        assert_eq!(event.json_parse_count, 0);
        ensure_lossy_diagnostics(&mut event, |data| data == "[DONE]");
        assert_eq!(event.json_parse_count, 2);
        let diagnostics = event.lossy_diagnostics.as_ref().unwrap().clone();
        assert_eq!(diagnostics.line_values.len(), event.lines.len());
        assert_eq!(
            diagnostics.line_values[1],
            Some(json!({"text": "bad \u{fffd}"}))
        );
        assert_eq!(diagnostics.json_parse_errors, 1);
        assert_eq!(event.data_values().count(), 0);
        assert!(event.joined_value().is_none());
        ensure_lossy_diagnostics(&mut event, |data| data == "[DONE]");
        assert!(Arc::ptr_eq(
            &diagnostics,
            event.lossy_diagnostics.as_ref().unwrap()
        ));
        assert_eq!(event.json_parse_count, 2);
        assert_eq!(render(&mut event), original);
    }

    #[test]
    fn valid_utf8_diagnostics_reuse_the_primary_values_without_a_lossy_cache() {
        let mut event = parse(Bytes::from_static(b"data: {\"n\":1}\n\n"));
        let count = event.json_parse_count;
        ensure_lossy_diagnostics(&mut event, |data| data == "[DONE]");
        assert!(event.lossy_diagnostics.is_none());
        assert_eq!(event.json_parse_count, count);
        assert_eq!(event.data_values().count(), 1);
    }
}
