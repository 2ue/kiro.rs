#[cfg(test)]
use bytes::Bytes;
use serde_json::Value;

use crate::common::contracts::sse::{ParsedSseEvent, SseRewriteStyle};
use crate::platform::{PlatformAdapter, stream::StreamTransform};

use super::sse;

pub(crate) fn inspect_parsed(
    event: &ParsedSseEvent,
    adapter: &dyn PlatformAdapter,
) -> crate::common::contracts::stream::StreamEventSemantics {
    use crate::common::contracts::stream::{ParsedStreamEvent, StreamEventSemantics};

    if !event.valid_utf8 {
        return StreamEventSemantics::default();
    }
    let semantics = adapter.stream_semantics();
    let explicit_error_event = event.lines.iter().filter(|line| !line.dropped).any(|line| {
        std::str::from_utf8(&event.original[line.body_range.clone()])
            .ok()
            .and_then(|line| line.strip_prefix("event:"))
            .is_some_and(|name| {
                semantics
                    .inspect(ParsedStreamEvent {
                        explicit_event_name: Some(name.trim()),
                        explicit_error_event: false,
                        value: None,
                        done: false,
                    })
                    .is_error
            })
    });
    let mut output = semantics.inspect(ParsedStreamEvent {
        explicit_event_name: event.event_name(),
        explicit_error_event,
        value: None,
        done: false,
    });
    if semantics.uses_joined_data() {
        debug_assert!(!matches!(
            &event.joined,
            crate::common::contracts::sse::SseJoinedValue::Pending
        ));
        let done = event.lines.iter().filter(|line| !line.dropped).any(|line| {
            line.data.as_ref().is_some_and(|data| {
                data.rewrite_style.is_none()
                    && std::str::from_utf8(&event.original[data.data_range.clone()])
                        .is_ok_and(|text| semantics.is_done_data(text.trim()))
            })
        });
        merge_semantics(
            &mut output,
            semantics.inspect(ParsedStreamEvent {
                explicit_event_name: None,
                explicit_error_event: false,
                value: event.joined_value(),
                done,
            }),
        );
        return output;
    }
    for line in event.lines.iter().filter(|line| !line.dropped) {
        let Some(data) = line.data.as_ref() else {
            continue;
        };
        let done = data.rewrite_style.is_none()
            && std::str::from_utf8(&event.original[data.data_range.clone()])
                .is_ok_and(|text| semantics.is_done_data(text.trim()));
        let next = semantics.inspect(ParsedStreamEvent {
            explicit_event_name: None,
            explicit_error_event: false,
            value: data.value.as_ref(),
            done,
        });
        merge_semantics(&mut output, next);
    }
    output
}

pub(crate) fn prepare_joined(event: &mut ParsedSseEvent, adapter: &dyn PlatformAdapter) {
    if adapter.stream_semantics().uses_joined_data() {
        sse::ensure_joined(event);
    }
}

fn merge_semantics(
    target: &mut crate::common::contracts::stream::StreamEventSemantics,
    incoming: crate::common::contracts::stream::StreamEventSemantics,
) {
    target.has_first_output |= incoming.has_first_output;
    target.is_terminal |= incoming.is_terminal;
    target.is_error |= incoming.is_error;
    target.commits_pre_output |= incoming.commits_pre_output;
    target.estimated_output_tokens = target
        .estimated_output_tokens
        .saturating_add(incoming.estimated_output_tokens);
}

pub(crate) fn summarize_yielded_chunk(
    parts: &[ParsedSseEvent],
    final_bytes: &[u8],
    adapter: &dyn PlatformAdapter,
) -> crate::dispatch::chunk_facts::DownstreamChunkFacts {
    use crate::common::contracts::stream::{ParsedStreamEvent, StreamEventSemantics};
    use crate::dispatch::chunk_facts::DownstreamChunkFacts;

    fn bytes(event: &ParsedSseEvent) -> &[u8] {
        debug_assert!(!event.dirty || event.rendered.is_some());
        event.rendered.as_deref().unwrap_or(&event.original)
    }

    fn record(facts: &mut DownstreamChunkFacts, event: StreamEventSemantics) {
        if facts.first_output_event.is_none() && event.has_first_output {
            facts.first_output_event = Some(facts.complete_events);
        }
        facts.complete_events = facts.complete_events.saturating_add(1);
        facts.has_terminal_event |= event.is_terminal;
        facts.estimated_output_tokens = facts
            .estimated_output_tokens
            .saturating_add(event.estimated_output_tokens);
    }

    let mut facts = DownstreamChunkFacts {
        byte_len: final_bytes.len() as u64,
        ..DownstreamChunkFacts::default()
    };
    let mut offset = 0;
    let mut complete_parts = true;
    for part in parts {
        let part_bytes = bytes(part);
        let end = offset + part_bytes.len();
        let matches = final_bytes.get(offset..end) == Some(part_bytes);
        debug_assert!(matches, "yielded bytes must match parsed pieces");
        complete_parts &= matches
            && sse::find_sse_event_delimiter(part_bytes)
                .is_some_and(|(index, delimiter_len)| index + delimiter_len == part_bytes.len());
        offset = end;
    }
    debug_assert_eq!(offset, final_bytes.len(), "yielded pieces cover the chunk");
    if complete_parts && offset == final_bytes.len() {
        for part in parts {
            record(&mut facts, inspect_parsed(part, adapter));
        }
        return facts;
    }
    if adapter.stream_semantics().uses_joined_data() {
        let mut start = 0;
        while let Some((index, length)) = sse::find_sse_event_delimiter(&final_bytes[start..]) {
            let end = start + index + length;
            let event = sse::parse(bytes::Bytes::copy_from_slice(&final_bytes[start..end]));
            record(&mut facts, inspect_parsed(&event, adapter));
            start = end;
        }
        return facts;
    }

    // EOF can join an unfinished physical line with a generated event header.
    // A cached JSON value remains valid only when its complete line span survives.
    let mut cached_lines = Vec::new();
    let mut part_offset = 0;
    for part in parts {
        let part_bytes = bytes(part);
        let mut local_offset = 0;
        for line in part.lines.iter().filter(|line| !line.dropped) {
            let end = part_bytes[local_offset..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(part_bytes.len(), |length| local_offset + length + 1);
            if let Some(value) = line.data.as_ref().and_then(|data| data.value.as_ref()) {
                cached_lines.push((part_offset + local_offset, part_offset + end, value));
            }
            local_offset = end;
        }
        debug_assert_eq!(local_offset, part_bytes.len(), "rendered line alignment");
        part_offset += part_bytes.len();
    }

    let semantics = adapter.stream_semantics();
    let mut frame_start = 0;
    let mut cached_index = 0;
    while let Some((index, delimiter_len)) =
        sse::find_sse_event_delimiter(&final_bytes[frame_start..])
    {
        let frame_end = frame_start + index + delimiter_len;
        let mut summary = StreamEventSemantics::default();
        if let Ok(text) = std::str::from_utf8(&final_bytes[frame_start..frame_end]) {
            let mut event_name = None;
            let mut explicit_error_event = false;
            for line in text.split_inclusive('\n') {
                let body = line.trim_end_matches(['\r', '\n']);
                let Some(name) = body.strip_prefix("event:").map(str::trim) else {
                    continue;
                };
                if event_name.is_none() && !name.is_empty() {
                    event_name = Some(name);
                }
                explicit_error_event |= semantics
                    .inspect(ParsedStreamEvent {
                        explicit_event_name: Some(name),
                        explicit_error_event: false,
                        value: None,
                        done: false,
                    })
                    .is_error;
            }
            summary = semantics.inspect(ParsedStreamEvent {
                explicit_event_name: event_name,
                explicit_error_event,
                value: None,
                done: false,
            });
            let mut line_start = frame_start;
            for line in text.split_inclusive('\n') {
                let line_end = line_start + line.len();
                let body = line.trim_end_matches(['\r', '\n']);
                if let Some(data) = body.strip_prefix("data:") {
                    while cached_lines
                        .get(cached_index)
                        .is_some_and(|(start, _, _)| *start < line_start)
                    {
                        cached_index += 1;
                    }
                    let value = cached_lines
                        .get(cached_index)
                        .filter(|(start, end, _)| *start == line_start && *end == line_end)
                        .map(|(_, _, value)| *value);
                    merge_semantics(
                        &mut summary,
                        semantics.inspect(ParsedStreamEvent {
                            explicit_event_name: None,
                            explicit_error_event: false,
                            value,
                            done: semantics.is_done_data(data.trim()),
                        }),
                    );
                }
                line_start = line_end;
            }
        }
        record(&mut facts, summary);
        frame_start = frame_end;
    }
    facts
}

pub(crate) trait StreamObserver {
    fn observe_raw(&mut self, event: &ParsedSseEvent);
    fn repair_zero_usage(&mut self, event: &mut ParsedSseEvent);
    fn mask_error(&mut self, event: &mut ParsedSseEvent) -> Option<ParsedSseEvent>;
    fn process_usage(&mut self, value: &Value) -> Option<Value>;
    fn observe_model(&mut self, model: String);
    fn observe_fatal_error(&mut self, detail: String);
    fn observe_output(&mut self, events: &[ParsedSseEvent], bytes: &[u8]);
    fn observe_output_estimate(&mut self, tokens: i32);
}

pub(crate) struct StreamBatch {
    pub(crate) events: Vec<ParsedSseEvent>,
    pub(crate) bytes: Vec<u8>,
    pub(crate) terminate_after_error: bool,
}

pub(crate) fn process(
    mut event: ParsedSseEvent,
    adapter: &'static dyn PlatformAdapter,
    observer: &mut dyn StreamObserver,
    transform: Option<&mut dyn StreamTransform>,
    client_model: Option<&str>,
) -> StreamBatch {
    let joined = adapter.stream_semantics().uses_joined_data();
    prepare_joined(&mut event, adapter);
    observer.observe_raw(&event);
    observer.repair_zero_usage(&mut event);
    prepare_joined(&mut event, adapter);
    let terminate_after_error = if let Some(masked) = observer.mask_error(&mut event) {
        event = masked;
        true
    } else {
        if joined {
            if let Some(value) = event
                .joined_value()
                .and_then(|value| observer.process_usage(value))
            {
                sse::write_joined_json_deferred(&mut event, value);
            }
        } else {
            for index in 0..event.lines.len() {
                let Some(value) = event.line_value(index) else {
                    continue;
                };
                if let Some(value) = observer.process_usage(value) {
                    sse::write_line_json_deferred(
                        &mut event,
                        index,
                        value,
                        SseRewriteStyle::PreserveWhitespace,
                    );
                }
            }
        }
        false
    };
    // History's buffer limit counts bytes after usage projection.
    sse::render(&mut event);
    let mut events = if let Some(transform) = transform {
        sse::ensure_joined(&mut event);
        let events = transform.process_parsed(event);
        if let Some(detail) = transform.take_pending_fatal_error() {
            observer.observe_fatal_error(detail);
        }
        events
    } else {
        vec![event]
    };
    let model_rewriter = adapter.response_model_rewriter();
    // The legacy rewriter applies this byte guard to the complete visible batch.
    let rewrite_models = events.iter().all(|event| event.valid_utf8)
        && events
            .iter_mut()
            .any(|event| model_rewriter.event_may_declare_model(&sse::render(event)));
    let mut upstream_model = None;
    let mut estimate = 0i32;
    let mut output = Vec::new();
    for event in &mut events {
        if joined {
            prepare_joined(event, adapter);
            if rewrite_models
                && let Some(mut value) = event.joined_value().cloned()
                && let Some((model, changed)) =
                    model_rewriter.rewrite_value(&mut value, client_model)
            {
                if upstream_model.is_none() {
                    upstream_model = model;
                }
                if changed {
                    sse::write_joined_json_deferred(event, value);
                }
            }
            prepare_joined(event, adapter);
            let rendered = sse::render(event);
            if sse::find_sse_event_delimiter(&rendered)
                .is_some_and(|(index, length)| index + length == rendered.len())
                && let Some(value) = event.joined_value()
            {
                estimate = estimate
                    .saturating_add(adapter.stream_semantics().estimate_output_tokens(value));
            }
            output.extend_from_slice(&rendered);
            continue;
        }
        if rewrite_models {
            for index in 0..event.lines.len() {
                if event.lines[index].dropped {
                    continue;
                }
                let Some(mut value) = event.lines[index]
                    .data
                    .as_mut()
                    .and_then(|data| data.value.take())
                else {
                    continue;
                };
                let mut changed = false;
                if let Some((model, rewritten)) =
                    model_rewriter.rewrite_value(&mut value, client_model)
                {
                    if upstream_model.is_none() {
                        upstream_model = model;
                    }
                    changed = rewritten;
                }
                if changed {
                    sse::write_line_json_deferred(event, index, value, SseRewriteStyle::FixedSpace);
                } else {
                    event.lines[index]
                        .data
                        .as_mut()
                        .expect("parsed data line")
                        .value = Some(value);
                }
            }
        }
        for (_, value) in sse::complete_data_values(event) {
            estimate =
                estimate.saturating_add(adapter.stream_semantics().estimate_output_tokens(value));
        }
        output.extend_from_slice(&sse::render(event));
    }
    if let Some(model) = upstream_model {
        observer.observe_model(model);
    }
    observer.observe_output(&events, &output);
    observer.observe_output_estimate(estimate);
    StreamBatch {
        events,
        bytes: output,
        terminate_after_error,
    }
}

#[cfg(test)]
mod parsed_semantic_tests {
    use super::*;
    use crate::common::contracts::stream::StreamEventSemantics;
    use crate::platform::{Platform, adapter};
    use serde_json::json;

    fn inspect(bytes: &[u8]) -> StreamEventSemantics {
        inspect_parsed(
            &sse::parse(Bytes::copy_from_slice(bytes)),
            adapter(Platform::Claude),
        )
    }

    #[test]
    fn parsed_semantics_keeps_first_event_name_and_detects_any_error_name() {
        let later = inspect(b"event: ping\nevent: message_stop\nevent: ERROR\ndata: {}\n\n");
        assert!(later.is_error);
        assert!(!later.is_terminal);
        assert!(!later.commits_pre_output);
        let first = inspect(b"event: MESSAGE_STOP\nevent: ping\ndata: {}\n\n");
        assert!(first.is_terminal);
        assert!(first.commits_pre_output);
        let empty = inspect(b"event: \nevent: message_stop\ndata: {}\n\n");
        assert!(empty.is_terminal);
    }

    #[test]
    fn parsed_semantics_invalid_utf8_returns_no_semantics_even_with_cached_data() {
        let mut event = sse::parse(Bytes::from_static(b"event: error\ndata: [DONE]\n\n\xff"));
        event.lines[1].data = Some(crate::common::contracts::sse::SseDataLine {
            data_range: 18..24,
            leading_whitespace_range: 18..18,
            value: Some(json!({"type":"message_stop"})),
            rewrite_style: None,
        });
        assert_eq!(
            inspect_parsed(&event, adapter(Platform::Claude)),
            StreamEventSemantics::default()
        );
    }

    #[test]
    fn parsed_semantics_uses_each_data_value_and_sums_output_estimates() {
        let first = json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"first output"}});
        let second = json!({"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"second output"}});
        let terminal = json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}});
        let bytes = Bytes::from(format!(
            "data: {first}\ndata: {second}\ndata: {terminal}\n\n"
        ));
        let event = sse::parse(bytes);
        assert!(event.joined_value().is_none());
        let semantics = adapter(Platform::Claude).stream_semantics();
        let actual = inspect_parsed(&event, adapter(Platform::Claude));
        assert!(actual.has_first_output);
        assert!(actual.is_terminal);
        assert!(actual.commits_pre_output);
        assert_eq!(
            actual.estimated_output_tokens,
            semantics
                .estimate_output_tokens(&first)
                .saturating_add(semantics.estimate_output_tokens(&second))
                .saturating_add(semantics.estimate_output_tokens(&terminal))
        );
        assert_eq!(event.json_parse_count, 4);
    }

    #[test]
    fn parsed_semantics_does_not_use_a_joined_json_fragment_as_one_data_line() {
        let event = sse::parse(Bytes::from_static(
            b"data: {\"type\":\"message_stop\",\ndata: \"stop_reason\":\"end_turn\"}\n\n",
        ));
        assert!(event.joined_value().is_some());
        assert_eq!(event.data_values().count(), 0);
        assert_eq!(
            inspect_parsed(&event, adapter(Platform::Claude)),
            StreamEventSemantics::default()
        );
        assert_eq!(event.json_parse_count, 3);
    }

    #[test]
    fn parsed_semantics_done_uses_adapter_and_never_old_rewritten_data() {
        let mut event = sse::parse(Bytes::from_static(b"data: \t[DONE] \r\n\r\n"));
        let actual = inspect_parsed(&event, adapter(Platform::Claude));
        assert!(actual.is_terminal);
        assert!(actual.commits_pre_output);
        assert!(!actual.has_first_output);
        assert!(sse::write_line_json(
            &mut event,
            0,
            json!({"type":"ping"}),
            SseRewriteStyle::FixedSpace
        ));
        let rewritten = inspect_parsed(&event, adapter(Platform::Claude));
        assert!(!rewritten.is_terminal);
        assert!(!rewritten.commits_pre_output);
    }

    #[test]
    fn parsed_semantics_ignores_dropped_done_but_commits_non_null_finish_reason() {
        let mut event = sse::parse(Bytes::from_static(
            b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\" \"}]}\ndata: [DONE]\n\n",
        ));
        event.lines[1].dropped = true;
        let actual = inspect_parsed(&event, adapter(Platform::Claude));
        assert!(!actual.is_terminal);
        assert!(actual.commits_pre_output);
    }

    #[test]
    fn parsed_semantics_matches_existing_bytes_helpers_without_reparsing() {
        let adapter = adapter(Platform::Claude);
        let semantics = adapter.stream_semantics();
        for bytes in [
            b": comment\n\n".as_slice(),
            b"event: content_block_start\ndata: {}\n\n",
            b"event: ping\nevent: error\ndata: {}\n\n",
            b"event: message_stop\ndata: {}\r\n\r\n",
            b"data: {\"choices\":[{\"delta\":{\"content\":\"reply\"},\"finish_reason\":\"\"}]}\n\n",
            b"data: {\"error\":{\"type\":\"api_error\",\"message\":\"failed\"}}\n\n",
            b"data: [DONE]\n\n",
        ] {
            let parsed = sse::parse(Bytes::copy_from_slice(bytes));
            let count = parsed.json_parse_count;
            let actual = inspect_parsed(&parsed, adapter);
            let chunk = Bytes::copy_from_slice(bytes);
            assert_eq!(
                actual.has_first_output,
                semantics.has_first_output_chunk(&chunk)
            );
            assert_eq!(actual.is_terminal, semantics.is_terminal_event(bytes));
            assert_eq!(actual.is_error, semantics.is_error_event(bytes));
            assert_eq!(
                actual.commits_pre_output,
                semantics.commits_pre_output_event(bytes)
            );
            assert_eq!(
                actual.estimated_output_tokens,
                semantics.estimate_output_chunk(&chunk)
            );
            assert_eq!(parsed.json_parse_count, count);
        }
    }

    #[test]
    fn parsed_semantic_merge_saturates_estimate_and_ors_flags() {
        let mut target = StreamEventSemantics {
            has_first_output: true,
            estimated_output_tokens: i32::MAX - 1,
            ..StreamEventSemantics::default()
        };
        merge_semantics(
            &mut target,
            StreamEventSemantics {
                is_terminal: true,
                is_error: true,
                commits_pre_output: true,
                estimated_output_tokens: 9,
                ..StreamEventSemantics::default()
            },
        );
        assert_eq!(target.estimated_output_tokens, i32::MAX);
        assert!(target.has_first_output);
        assert!(target.is_terminal);
        assert!(target.is_error);
        assert!(target.commits_pre_output);
    }
}

#[cfg(test)]
mod yielded_chunk_summary_tests {
    use super::*;
    use crate::dispatch::chunk_facts::DownstreamChunkFacts;
    use crate::platform::{Platform, adapter};
    use serde_json::json;

    fn assert_matches_legacy(parts: &mut [ParsedSseEvent]) -> DownstreamChunkFacts {
        let mut output = Vec::new();
        for part in &mut *parts {
            output.extend_from_slice(&sse::render(part));
        }
        let parse_counts = parts
            .iter()
            .map(|part| part.json_parse_count)
            .collect::<Vec<_>>();
        let adapter = adapter(Platform::Claude);
        let actual = summarize_yielded_chunk(parts, &output, adapter);
        let chunk = Bytes::from(output);
        let semantics = adapter.stream_semantics();
        let expected = DownstreamChunkFacts {
            byte_len: chunk.len() as u64,
            complete_events: semantics.count_events(&chunk),
            first_output_event: semantics
                .has_first_output_chunk(&chunk)
                .then(|| semantics.count_events_before_first_output(&chunk)),
            has_terminal_event: semantics.has_terminal_event_chunk(&chunk),
            estimated_output_tokens: semantics.estimate_output_chunk(&chunk),
        };
        assert_eq!(actual, expected);
        assert_eq!(
            parts
                .iter()
                .map(|part| part.json_parse_count)
                .collect::<Vec<_>>(),
            parse_counts
        );
        actual
    }

    fn parse_parts(parts: &[&[u8]]) -> Vec<ParsedSseEvent> {
        parts
            .iter()
            .map(|part| sse::parse(Bytes::copy_from_slice(part)))
            .collect()
    }

    #[test]
    fn complete_parts_keep_comment_empty_invalid_and_first_output_indices() {
        let mut parts = parse_parts(&[
            b": comment\n\n",
            b"\n\n",
            b"event: message_stop\ndata: \xff\n\n",
            b"data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"reply\"}}\n\n",
            b"event: message_stop\n\n",
        ]);
        let facts = assert_matches_legacy(&mut parts);
        assert_eq!(facts.complete_events, 5);
        assert_eq!(facts.first_output_event, Some(3));
        assert!(facts.has_terminal_event);
        assert!(facts.estimated_output_tokens > 0);
    }

    #[test]
    fn eof_data_line_concatenated_with_synthetic_header_discards_old_value() {
        let mut parts = parse_parts(&[
            b"data: {\"type\":\"message_stop\"}",
            b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"tail reply\"}}\n\n",
        ]);
        let facts = assert_matches_legacy(&mut parts);
        assert_eq!(facts.complete_events, 1);
        assert!(!facts.has_terminal_event);
        assert_eq!(facts.first_output_event, Some(0));
    }

    #[test]
    fn eof_event_name_and_data_lines_use_final_frame_layout() {
        let cases: &[&[&[u8]]] = &[
            &[
                b"event: message_stop\n",
                b"event: content_block_delta\ndata: {}\n\n",
            ],
            &[b"event: mes", b"sage_stop\ndata: {}\n\n"],
            &[
                b"event: ping\n",
                b"event: message_stop\nevent: ERROR\ndata: {}\n\n",
            ],
            &[b"event: \n", b"event: MESSAGE_STOP\r\ndata: {}\r\n\r\n"],
            &[b"data: [DONE]\n", b"event: other\ndata: {}\n\n"],
        ];
        for parts in cases {
            assert_matches_legacy(&mut parse_parts(parts));
        }
    }

    #[test]
    fn eof_cross_piece_data_row_cannot_reuse_a_later_json_slot() {
        let mut parts = parse_parts(&[
            b"data: ",
            b"event: hidden\ndata: {\"type\":\"message_stop\"}",
            b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"visible\"}}\n\n",
        ]);
        let facts = assert_matches_legacy(&mut parts);
        assert!(!facts.has_terminal_event);
        assert_eq!(facts.first_output_event, Some(0));
    }

    #[test]
    fn eof_without_delimiter_has_no_semantics_and_invalid_frames_do_not_hide_valid_frames() {
        let mut incomplete = parse_parts(&[b"data: {\"type\":\"message_stop\"}\n"]);
        let facts = assert_matches_legacy(&mut incomplete);
        assert_eq!(facts.complete_events, 0);
        assert!(!facts.has_terminal_event);
        let mut mixed = parse_parts(&[
            b"event: message_stop\n\xff",
            b"event: synthetic\ndata: {}\n\n",
            b"data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"visible\"}}\n\n",
            b"event: message_stop\n\n",
        ]);
        let facts = assert_matches_legacy(&mut mixed);
        assert_eq!(facts.complete_events, 3);
        assert_eq!(facts.first_output_event, Some(1));
        assert!(facts.has_terminal_event);
    }

    #[test]
    fn rendered_dirty_dropped_and_multiple_frames_use_current_line_spans() {
        let mut parts = parse_parts(&[
            b"event: message_start\ndata:\t{\"type\":\"message_start\",\"message\":{\"model\":\"old\"}}\r\n\r\n",
            b"data: {\"type\":\"message_stop\"}\ndata: {}\n\n",
            b": comment\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"multiple frames reply\"},\"finish_reason\":\"stop\"}]}\n\n",
        ]);
        assert!(sse::write_line_json(
            &mut parts[0],
            1,
            json!({"type":"message_start","message":{"model":"a much longer model name"}}),
            SseRewriteStyle::FixedSpace
        ));
        assert!(sse::write_joined_json(
            &mut parts[1],
            0,
            json!({"type":"ping"})
        ));
        let facts = assert_matches_legacy(&mut parts);
        assert_eq!(facts.complete_events, 4);
        assert_eq!(facts.first_output_event, None);
        assert!(facts.estimated_output_tokens > 0);
        assert!(facts.has_terminal_event);
    }
}

#[cfg(test)]
mod gemini_joined_tests {
    use super::*;
    use crate::platform::{Platform, adapter};
    #[test]
    fn joined_rewrite_keeps_one_cached_value_without_json_reparse() {
        let mut event = sse::parse(bytes::Bytes::from_static(
            b"data: {\r\ndata: \"candidates\":[{\"finishReason\":\"STOP\"}]\r\ndata: }\r\n\r\n",
        ));
        let count = event.json_parse_count;
        assert!(inspect_parsed(&event, adapter(Platform::Gemini)).is_terminal);
        assert!(sse::write_joined_json_deferred(
            &mut event,
            serde_json::json!({"candidates":[{"finishReason":"MAX_TOKENS"}]})
        ));
        prepare_joined(&mut event, adapter(Platform::Gemini));
        assert_eq!(event.json_parse_count, count);
        assert_eq!(event.data_values().count(), 1);
        assert!(inspect_parsed(&event, adapter(Platform::Gemini)).is_terminal);
        let output = sse::render(&mut event);
        let facts = summarize_yielded_chunk(&[event], &output, adapter(Platform::Gemini));
        assert_eq!(facts.complete_events, 1);
        assert!(facts.has_terminal_event);
    }
}
