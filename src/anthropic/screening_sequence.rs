//! Optional ordered evidence. Tool data is supporting context, never a user instruction.
use crate::model::request_screening::{ScreeningSequence, ScreeningSequenceSource};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{borrow::Cow, collections::HashMap};

pub(super) struct SequenceMessage<'a> {
    pub role: &'a str,
    pub content: &'a RawValue,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SequenceEvidenceHit {
    source: ScreeningSequenceSource,
    message_index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    block_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_message_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_block_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_name: Option<String>,
    /// Checked against the exact indexed message/block, never global history.
    #[serde(skip_serializing_if = "Option::is_none")]
    forbidden_patterns_checked: Option<usize>,
    pub context: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SequenceHit {
    pub steps: Vec<SequenceEvidenceHit>,
}

struct CompiledStep {
    source: ScreeningSequenceSource,
    patterns: Vec<Regex>,
    forbidden_patterns: Vec<Regex>,
    tool_name: Option<String>,
    tool_inputs: Vec<Regex>,
}

pub(super) struct CompiledSequence {
    config: ScreeningSequence,
    steps: Vec<CompiledStep>,
}

#[derive(Deserialize)]
struct EvidenceBlock<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(default, borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    name: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    input: Option<&'a RawValue>,
    #[serde(default, borrow)]
    tool_use_id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    content: Option<&'a RawValue>,
    #[serde(default)]
    is_error: bool,
}

struct ToolCall {
    message_index: usize,
    block_index: usize,
    name: String,
    input: String,
}

struct Fragment {
    source: ScreeningSequenceSource,
    message_index: usize,
    block_index: Option<usize>,
    content: String,
    tool_call: Option<ToolCall>,
}

impl CompiledSequence {
    pub fn new(config: &ScreeningSequence) -> Result<Self, String> {
        let compile = |patterns: &[String]| {
            patterns
                .iter()
                .map(|pattern| {
                    RegexBuilder::new(pattern)
                        .case_insensitive(true)
                        .size_limit(512 * 1024)
                        .dfa_size_limit(512 * 1024)
                        .build()
                        .map_err(|_| "有序证据正则无效".to_string())
                })
                .collect::<Result<Vec<_>, _>>()
        };
        let steps = config
            .steps
            .iter()
            .map(|step| {
                Ok(CompiledStep {
                    source: step.source,
                    patterns: compile(&step.patterns)?,
                    forbidden_patterns: compile(&step.forbidden_patterns)?,
                    tool_name: step.tool_name.clone(),
                    tool_inputs: compile(&step.tool_input_patterns)?,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self {
            config: config.clone(),
            steps,
        })
    }

    pub fn inspect(
        &self,
        messages: &[SequenceMessage<'_>],
        current: usize,
        text: fn(Option<&RawValue>, bool) -> String,
        active_user_match: impl Fn(&str, &[Regex]) -> Option<String>,
    ) -> Option<SequenceHit> {
        if current >= messages.len() || messages.len() > self.config.max_messages {
            return None;
        }
        // An ID reused anywhere in the request cannot establish a trusted
        // call/result relationship, even if an earlier result looked unique.
        let mut call_counts = HashMap::<String, usize>::new();
        for message in messages
            .iter()
            .take(current)
            .filter(|message| message.role == "assistant")
        {
            let Ok(blocks) = serde_json::from_str::<Vec<EvidenceBlock<'_>>>(message.content.get())
            else {
                continue;
            };
            if blocks.len() > 128 {
                return None;
            }
            for block in blocks.iter().filter(|block| block.kind == "tool_use") {
                if let Some(id) = &block.id {
                    *call_counts.entry(id.to_string()).or_default() += 1;
                    if call_counts.len() > 4096 {
                        return None;
                    }
                }
            }
        }
        let mut calls = HashMap::<String, Option<ToolCall>>::new();
        let mut fragments = Vec::new();
        let mut content_bytes = 0usize;
        for (message_index, message) in messages.iter().enumerate().take(current) {
            let blocks = serde_json::from_str::<Vec<EvidenceBlock<'_>>>(message.content.get()).ok();
            if blocks.as_ref().is_some_and(|blocks| blocks.len() > 128) {
                return None;
            }
            match message.role {
                "assistant" => {
                    let prose = text(Some(message.content), false);
                    content_bytes = content_bytes.checked_add(prose.len())?;
                    if content_bytes > 16 * 1024 * 1024 {
                        return None;
                    }
                    if !prose.trim().is_empty() {
                        fragments.push(Fragment {
                            source: ScreeningSequenceSource::Assistant,
                            message_index,
                            block_index: None,
                            content: prose,
                            tool_call: None,
                        });
                    }
                    for (block_index, block) in
                        blocks.as_deref().unwrap_or_default().iter().enumerate()
                    {
                        if block.kind != "tool_use" {
                            continue;
                        }
                        let (Some(id), Some(name), Some(input)) =
                            (&block.id, &block.name, block.input)
                        else {
                            continue;
                        };
                        if call_counts.get(id.as_ref()) != Some(&1) {
                            continue;
                        }
                        if id.len() > 256 || name.len() > 80 || input.get().len() > 64 * 1024 {
                            continue;
                        }
                        let call = ToolCall {
                            message_index,
                            block_index,
                            name: name.to_string(),
                            input: input.get().to_string(),
                        };
                        // Reused IDs are ambiguous; do not bind either call to later data.
                        if calls.contains_key(id.as_ref()) {
                            calls.insert(id.to_string(), None);
                        } else {
                            calls.insert(id.to_string(), Some(call));
                        }
                    }
                }
                "user" => {
                    let prose = text(Some(message.content), false);
                    content_bytes = content_bytes.checked_add(prose.len())?;
                    if content_bytes > 16 * 1024 * 1024 {
                        return None;
                    }
                    if !prose.trim().is_empty() {
                        fragments.push(Fragment {
                            source: ScreeningSequenceSource::User,
                            message_index,
                            block_index: None,
                            content: prose,
                            tool_call: None,
                        });
                    }
                    for (block_index, block) in
                        blocks.as_deref().unwrap_or_default().iter().enumerate()
                    {
                        if block.kind != "tool_result" || block.is_error {
                            continue;
                        }
                        let Some(id) = &block.tool_use_id else {
                            continue;
                        };
                        let Some(Some(call)) = calls.get(id.as_ref()) else {
                            continue;
                        };
                        let content = text(block.content, false);
                        content_bytes = content_bytes.checked_add(content.len())?;
                        if content_bytes > 16 * 1024 * 1024 {
                            return None;
                        }
                        if content.is_empty() {
                            continue;
                        }
                        fragments.push(Fragment {
                            source: ScreeningSequenceSource::ToolResult,
                            message_index,
                            block_index: Some(block_index),
                            content,
                            tool_call: Some(ToolCall {
                                message_index: call.message_index,
                                block_index: call.block_index,
                                name: call.name.clone(),
                                input: call.input.clone(),
                            }),
                        });
                    }
                }
                _ => {}
            }
            if fragments.len() > 8192 || calls.len() > 4096 {
                return None;
            }
        }
        let mut frontier = Vec::<(usize, Vec<SequenceEvidenceHit>)>::new();
        for (step_index, step) in self.steps.iter().enumerate() {
            let mut next = Vec::new();
            for fragment in fragments
                .iter()
                .filter(|fragment| fragment.source == step.source)
            {
                if step
                    .forbidden_patterns
                    .iter()
                    .any(|pattern| pattern.is_match(&fragment.content))
                {
                    continue;
                }
                let mut chain = if step_index == 0 {
                    Vec::new()
                } else {
                    let predecessor_end = fragment
                        .tool_call
                        .as_ref()
                        .map_or(fragment.message_index, |call| call.message_index);
                    let end = frontier.partition_point(|(index, _)| *index < predecessor_end);
                    let Some((previous, chain)) =
                        end.checked_sub(1).and_then(|index| frontier.get(index))
                    else {
                        continue;
                    };
                    if fragment.message_index - previous > self.config.max_gap_messages {
                        continue;
                    }
                    chain.clone()
                };
                let context = if step.source == ScreeningSequenceSource::User {
                    let Some(context) = active_user_match(&fragment.content, &step.patterns) else {
                        continue;
                    };
                    context
                } else {
                    if step.source == ScreeningSequenceSource::ToolResult {
                        let call = fragment.tool_call.as_ref()?;
                        if step
                            .tool_name
                            .as_ref()
                            .is_some_and(|name| name != &call.name)
                            || step
                                .tool_inputs
                                .iter()
                                .any(|pattern| !pattern.is_match(&call.input))
                        {
                            continue;
                        }
                        if chain
                            .last()
                            .is_some_and(|previous| call.message_index <= previous.message_index)
                        {
                            continue;
                        }
                    }
                    let Some(context) = match_all(&fragment.content, &step.patterns) else {
                        continue;
                    };
                    context
                };
                chain.push(SequenceEvidenceHit {
                    source: step.source,
                    message_index: fragment.message_index,
                    block_index: fragment.block_index,
                    tool_call_message_index: fragment
                        .tool_call
                        .as_ref()
                        .map(|call| call.message_index),
                    tool_call_block_index: fragment.tool_call.as_ref().map(|call| call.block_index),
                    tool_name: fragment.tool_call.as_ref().map(|call| call.name.clone()),
                    forbidden_patterns_checked: (!step.forbidden_patterns.is_empty())
                        .then_some(step.forbidden_patterns.len()),
                    context,
                });
                next.push((fragment.message_index, chain));
            }
            if next.is_empty() {
                return None;
            }
            frontier = next;
        }
        frontier
            .into_iter()
            .rev()
            .find(|(index, _)| current - index <= self.config.final_gap_messages)
            .map(|(_, steps)| SequenceHit { steps })
    }
}

fn match_all(input: &str, patterns: &[Regex]) -> Option<String> {
    patterns
        .iter()
        .map(|pattern| {
            pattern
                .find(input)
                .map(|matched| matched.as_str().chars().take(80).collect::<String>())
        })
        .collect::<Option<Vec<_>>>()
        .map(|matches| matches.join(" | "))
}
