//! Lanjie message predicates run inside the existing K1 screening gate.
//! They never choose a pool, issue a response, or mutate repetition state.
use super::{Request, ScreeningHit, ScreeningRule, ScreeningScope, UserConditionHit};
use crate::model::lanjie::{Compiled, Matcher};
use base64::{Engine, engine::general_purpose as b64};
use regex::Regex;
use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::{borrow::Cow, ops::Range};

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_NODES: usize = 32768;
const LIMIT: &str = "Lanjie 消息检查超过处理上限";

#[derive(Default)]
struct Content {
    text: String,
    tools: String,
    media: bool,
    opaque: bool,
    tool_only: bool,
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(default, rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(default, borrow)]
    text: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    content: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictText<'a> {
    #[serde(default, rename = "type", borrow)]
    _kind: Cow<'a, str>,
    #[serde(borrow, rename = "text")]
    _text: Cow<'a, str>,
    #[serde(default, borrow, rename = "cache_control")]
    _cache: Option<&'a RawValue>,
}

fn append(out: &mut String, text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Ok(());
    }
    if out.len() + usize::from(!out.is_empty()) + text.len() > MAX_BYTES {
        return Err(LIMIT.into());
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(text);
    Ok(())
}

impl Content {
    fn read(raw: &RawValue, nodes: &mut usize) -> Result<Self, String> {
        let mut out = Self {
            tool_only: raw.get().starts_with('['),
            ..Self::default()
        };
        out.walk(raw, 0, nodes)?;
        Ok(out)
    }

    fn walk(&mut self, raw: &RawValue, depth: usize, nodes: &mut usize) -> Result<(), String> {
        *nodes += 1;
        if depth > 32 || *nodes > MAX_NODES {
            return Err(LIMIT.into());
        }
        let json = raw.get();
        if json.starts_with('[') {
            let values = serde_json::from_str::<Vec<&RawValue>>(json).map_err(|_| LIMIT)?;
            self.tool_only &= depth == 0 && !values.is_empty();
            for value in values {
                self.walk(value, depth + 1, nodes)?;
            }
            return Ok(());
        }
        if json.starts_with('"') {
            self.tool_only = false;
            return append(
                &mut self.text,
                &serde_json::from_str::<String>(json).map_err(|_| LIMIT)?,
            );
        }
        let Ok(block) = serde_json::from_str::<Block>(json) else {
            self.opaque = true;
            self.tool_only = false;
            return Ok(());
        };
        if block.kind == "tool_result" && depth == 1 {
            if let Some(value) = block.content {
                let mut tool = Self::default();
                tool.walk(value, depth + 1, nodes)?;
                append(&mut self.tools, &tool.text)?;
            }
            self.opaque = true;
            return Ok(());
        }
        self.tool_only = false;
        match block.kind.as_ref() {
            "" | "text" | "input_text" | "output_text" | "message" => {
                self.opaque |=
                    block.kind == "message" || serde_json::from_str::<StrictText>(json).is_err();
                if let Some(text) = block.text {
                    append(&mut self.text, &text)?;
                }
                if let Some(value) = block.content {
                    self.walk(value, depth + 1, nodes)?;
                }
            }
            "image"
            | "image_url"
            | "input_image"
            | "computer_screenshot"
            | "document"
            | "file"
            | "input_file"
            | "audio"
            | "input_audio"
            | "audio_url"
            | "video"
            | "input_video"
            | "video_url" => self.media = true,
            _ => self.opaque = true,
        }
        Ok(())
    }
}

struct Source {
    scope: ScreeningScope,
    index: Option<usize>,
    text: String,
    decoded: Vec<Range<usize>>,
    raw_len: usize,
}

impl Source {
    fn raw(&self) -> &str {
        &self.text[..self.raw_len]
    }
    fn decode(&mut self) -> Result<(), String> {
        let mut start = 0;
        for _ in 0..3 {
            let mut next = Vec::new();
            let text = &self.text[start..];
            for run in text.split(|c: char| !(c.is_ascii_alphanumeric() || "+/=_-".contains(c))) {
                if run.len() < 8 {
                    continue;
                }
                if run.len() < 32 {
                    let at = run.as_ptr() as usize - text.as_ptr() as usize;
                    let prefix =
                        text[text.ceil_char_boundary(at.saturating_sub(384))..at].to_lowercase();
                    if !["base64", "解码", "decode", "decoding"]
                        .iter()
                        .any(|s| prefix.contains(s))
                    {
                        continue;
                    }
                }
                if run.len() > 262144 {
                    return Err(LIMIT.into());
                }
                let (padded, plain) = if run.contains(['-', '_']) {
                    (b64::URL_SAFE, b64::URL_SAFE_NO_PAD)
                } else {
                    (b64::STANDARD, b64::STANDARD_NO_PAD)
                };
                let Ok(bytes) = padded.decode(run).or_else(|_| plain.decode(run)) else {
                    continue;
                };
                let Ok(value) = String::from_utf8(bytes) else {
                    continue;
                };
                if !value.chars().any(char::is_alphabetic)
                    || value
                        .chars()
                        .filter(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
                        .count()
                        * 10
                        > value.chars().count()
                {
                    continue;
                }
                if self.decoded.len() + next.len() >= 24 {
                    return Err(LIMIT.into());
                }
                next.push(value);
            }
            if next.is_empty() {
                break;
            }
            self.text
                .push_str("\n[decoded text for safety inspection]\n");
            start = self.text.len();
            for fragment in next {
                if self.text.len() > start {
                    self.text.push('\n');
                }
                let offset = self.text.len();
                self.text.push_str(&fragment);
                if self.text.len() - self.raw_len > 2 * 1024 * 1024 {
                    return Err(LIMIT.into());
                }
                self.decoded.push(offset..self.text.len());
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Sources {
    entries: Vec<Source>,
    current: Option<usize>,
    previous: Option<usize>,
    system_digest: Option<String>,
    current_digest: Option<String>,
    ambiguous_system: bool,
    ambiguous_current: bool,
    limited: [bool; 4],
    decode_failed: [bool; 4],
}

fn digest(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

impl Sources {
    pub(super) fn extract(req: &Request, decode: bool) -> Result<Self, String> {
        use ScreeningScope::*;
        let mut result = Self::default();
        let mut nodes = 0;
        let mut add = |scope: ScreeningScope, index, text: String| {
            if !text.is_empty() {
                result.entries.push(Source {
                    scope,
                    index,
                    raw_len: text.len(),
                    text,
                    decoded: vec![],
                });
            }
        };
        let mut system_media = false;
        let mut current_media = false;
        if let Some(value) = req.system {
            let system = Content::read(value, &mut nodes)?;
            result.ambiguous_system = system.opaque;
            system_media = system.media;
            add(System, None, system.text);
        }
        for (i, msg) in req.messages.iter().enumerate() {
            let role = msg.role.to_ascii_lowercase();
            if !matches!(
                role.as_str(),
                "user" | "system" | "developer" | "tool" | "function"
            ) {
                continue;
            }
            let content = Content::read(msg.content, &mut nodes)?;
            match role.as_str() {
                "system" | "developer" => {
                    result.ambiguous_system |= content.opaque;
                    system_media |= content.media;
                    add(System, Some(i), content.text);
                }
                "user" => {
                    if !content.text.is_empty() || content.media {
                        result.previous = result.current.replace(i);
                        result.ambiguous_current = content.opaque;
                        current_media = content.media;
                        add(UserHistory, Some(i), content.text);
                    } else if !content.tool_only {
                        result.ambiguous_current = true;
                    }
                    add(ToolResults, Some(i), content.tools);
                }
                _ => add(ToolResults, Some(i), content.text),
            }
        }
        let mut systems = result.entries.iter().filter(|s| s.scope == System);
        if let Some(source) = systems.next()
            && systems.next().is_none()
            && !system_media
            && !result.ambiguous_system
        {
            result.system_digest = Some(digest(source.raw()));
        }
        if let Some(source) = result
            .entries
            .iter_mut()
            .find(|s| s.scope == UserHistory && s.index == result.current)
        {
            source.scope = CurrentUser;
            if !current_media && !result.ambiguous_current {
                result.current_digest = Some(digest(source.raw()));
            }
        }
        // Apply per-scope limits after finding the current turn. A large tool
        // result must not mask an independently complete system/user pair.
        let mut totals = [(0usize, 0usize); 4];
        for entry in &mut result.entries {
            let scope = entry.scope as usize;
            let (size, count) = &mut totals[scope];
            *size += entry.raw_len;
            *count += 1;
            if *size > MAX_BYTES || *count > 4096 {
                result.limited[scope] = true;
            } else if decode && entry.decode().is_err() {
                result.decode_failed[scope] = true;
            }
        }
        Ok(result)
    }

    pub(super) fn inspect(
        &self,
        rule: &ScreeningRule,
        matcher: &Matcher,
        compiled: &Compiled,
    ) -> Result<Option<ScreeningHit>, String> {
        use ScreeningScope::*;
        let paired = !matcher.source_sha256.is_empty();
        if rule.scopes.iter().any(|scope| {
            self.limited[*scope as usize]
                || (matcher.decode_base64 && self.decode_failed[*scope as usize])
        }) {
            return Err(LIMIT.into());
        }
        if paired {
            if self.ambiguous_system {
                return Err("系统消息无法用于完整指纹检查".into());
            }
            if self.system_digest.as_ref() != Some(&matcher.source_sha256) {
                return Ok(None);
            }
            if self.ambiguous_current {
                return Err("当前用户消息无法用于完整指纹检查".into());
            }
            if self.current_digest.as_ref() != Some(&matcher.require_current_user_sha256) {
                return Ok(None);
            }
        }
        if !compiled.current.is_empty()
            && !self.entries.iter().any(|s| {
                s.scope == CurrentUser && compiled.current.iter().any(|re| re.is_match(s.raw()))
            })
        {
            return Ok(None);
        }
        for src in &self.entries {
            if !rule.scopes.contains(&src.scope)
                || (matcher.latest_user_history_only && src.index != self.previous)
            {
                continue;
            }
            if !paired && !matches_source(compiled, matcher, src, rule.window_chars)? {
                continue;
            }
            return Ok(Some(ScreeningHit {
                rule: rule.id.clone(),
                name: rule.name.clone(),
                category: rule.category.clone(),
                action: rule.action,
                source: match src.scope {
                    System => "system",
                    CurrentUser => "current_user",
                    UserHistory => "user_history",
                    ToolResults => "tool_result",
                },
                match_kind: rule.match_type,
                count: 1,
                matched_keywords: vec![],
                context: if paired {
                    "系统与当前用户双指纹匹配".into()
                } else {
                    "消息条件匹配".into()
                },
                user_condition: self
                    .current
                    .filter(|_| paired || !compiled.current.is_empty())
                    .map(|message_index| UserConditionHit {
                        source: "current_user",
                        message_index,
                        context: "当前用户条件匹配".into(),
                    }),
                required_sequence: None,
            }));
        }
        Ok(None)
    }
}

// Preserve overlapping candidates, including a shorter, later proof within
// the configured window. Never treat a partially scanned exception as absent.
fn spans(re: &Regex, text: &str, offset: usize) -> Result<Vec<Range<usize>>, String> {
    let mut spans = Vec::new();
    let mut pos = 0;
    let mut budget = 256 * 1024 * 1024usize;
    while pos < text.len() {
        let Some(m) = re.find_at(text, pos) else {
            break;
        };
        budget = budget.checked_sub(m.end() - pos).ok_or(LIMIT)?;
        if spans.len() >= 4096 || m.is_empty() {
            return Err(LIMIT.into());
        }
        spans.push(m.start() + offset..m.end() + offset);
        pos = text.ceil_char_boundary(m.start() + 1);
    }
    Ok(spans)
}
fn matches_source(c: &Compiled, m: &Matcher, src: &Source, window: usize) -> Result<bool, String> {
    let all = m.mode == "all";
    let mut views = std::iter::once(0..src.raw_len).collect::<Vec<_>>();
    if m.decode_base64 {
        views.extend(src.decoded.iter().cloned());
    }
    let mut merged_exceptions = vec![];
    let mut merged_negative = vec![];
    let merged = views.len() > 1;
    if merged {
        for re in &c.exceptions {
            merged_exceptions.extend(spans(re, &src.text, 0)?);
        }
        for re in &c.negative {
            merged_negative.extend(spans(re, &src.text, 0)?);
        }
    }
    for view in views {
        let text = &src.text[view.clone()];
        let mut present = c.positive.iter().map(|r| r.is_match(text));
        if !(if all {
            present.all(|p| p)
        } else {
            present.any(|p| p)
        }) {
            continue;
        }
        if window == 0 && c.exceptions.is_empty() && c.negative.is_empty() {
            return Ok(true);
        }
        let mut exceptions = merged_exceptions.clone();
        let mut negatives = merged_negative.clone();
        for re in &c.exceptions {
            exceptions.extend(spans(re, text, view.start)?);
        }
        if view.start == 0 {
            for re in &c.negative {
                negatives.extend(spans(re, text, 0)?);
            }
        }
        if window == 0 && !negatives.is_empty() {
            continue;
        }
        let mut events = vec![];
        for (i, re) in c.positive.iter().enumerate() {
            for span in spans(re, text, view.start)? {
                if !exceptions
                    .iter()
                    .any(|e| e.start <= span.start && e.end >= span.end)
                {
                    events.push((span.end, span.start, i));
                    if events.len() > 4096 {
                        return Err(LIMIT.into());
                    }
                }
            }
        }
        events.sort_unstable();
        let mut latest = vec![None; c.positive.len()];
        for (end, start, i) in events {
            latest[i] = Some(start.max(latest[i].unwrap_or(0)));
            let first = if all {
                if latest.contains(&None) {
                    continue;
                }
                latest.iter().flatten().copied().min().unwrap_or(start)
            } else {
                start
            };
            if window != 0 {
                let window_fits = |whole: &str| {
                    let left = whole[..end]
                        .char_indices()
                        .rev()
                        .nth(window - 1)
                        .map_or(0, |(n, _)| n);
                    let right = whole[left..]
                        .char_indices()
                        .nth(window)
                        .map_or(whole.len(), |(n, _)| left + n);
                    first >= left && !negatives.iter().any(|s| s.start >= left && s.end <= right)
                };
                if !window_fits(&src.text) || (view.start == 0 && !window_fits(src.raw())) {
                    continue;
                }
            }
            return Ok(true);
        }
    }
    Ok(false)
}

/// This checks imported digest pairs independently of the raw-body corpus.
/// Each combination is tested against every rule, including shared systems.
#[cfg(test)]
#[test]
#[ignore = "requires the private Lanjie and K1 rule exports"]
fn lanjie_exported_digest_matrix() {
    use crate::model::request_screening::ScreeningAction;
    use std::{collections::BTreeMap, fs::File, path::PathBuf};
    let dir = PathBuf::from(std::env::var_os("KIRO_ALIGNMENT_DIR").unwrap());
    let read = |name: &str| {
        serde_json::from_reader::<_, Vec<ScreeningRule>>(File::open(dir.join(name)).unwrap())
            .unwrap()
    };
    let pairs = |name: &str| {
        read(name)
            .into_iter()
            .filter_map(|rule| {
                let m = rule.lanjie.as_ref()?;
                if m.source_sha256.is_empty() {
                    return None;
                }
                assert_eq!(rule.action, ScreeningAction::Block);
                assert!(rule.enabled);
                Some((
                    rule.id,
                    (
                        m.source_sha256.clone(),
                        m.require_current_user_sha256.clone(),
                    ),
                ))
            })
            .collect::<BTreeMap<_, _>>()
    };
    let reference = pairs("reference.json");
    assert_eq!(reference, pairs("candidate.json"));
    assert!(!reference.is_empty());
    let rules = read("candidate.json");
    let mut cache = std::collections::HashMap::new();
    let mut inputs = Sources {
        entries: vec![Source {
            scope: ScreeningScope::System,
            index: None,
            text: String::new(),
            raw_len: 0,
            decoded: vec![],
        }],
        current: Some(0),
        ..Default::default()
    };
    for rule in &rules {
        let Some((sys, user)) = reference.get(&rule.id) else {
            continue;
        };
        let m = rule.lanjie.as_ref().unwrap();
        let compiled = m.compile(rule, &mut cache).unwrap();
        for system in reference.values().map(|p| Some(p.0.clone())).chain([None]) {
            inputs.system_digest = system;
            for current in reference.values().map(|p| Some(p.1.clone())).chain([None]) {
                inputs.current_digest = current;
                let expected = inputs.system_digest.as_ref() == Some(sys)
                    && inputs.current_digest.as_ref() == Some(user);
                assert_eq!(
                    inputs.inspect(rule, m, &compiled).unwrap().is_some(),
                    expected
                );
            }
        }
    }
    println!(
        "checked {} rules, {} digest combinations",
        reference.len(),
        reference.len() * (reference.len() + 1).pow(2)
    );
}
