//! Import format for Lanjie's message rules. Actions, routes and transfers
//! belong to the enclosing K1 rule. Reject unsupported predicates on import.
use super::request_screening::{ScreeningRule, ScreeningScope};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    #[serde(rename = "type")]
    pub kind: String,
    pub value: String,
    pub case_sensitive: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Matcher {
    pub unit: String,
    #[serde(rename = "match")]
    pub mode: String,
    pub conditions: Vec<Condition>,
    #[serde(default)]
    pub not: Vec<Condition>,
    #[serde(default)]
    pub exceptions: Vec<Condition>,
    #[serde(default)]
    pub require_current_user: Vec<Condition>,
    #[serde(default)]
    pub latest_user_history_only: bool,
    #[serde(default)]
    pub source_sha256: String,
    #[serde(default)]
    pub require_current_user_sha256: String,
    #[serde(default)]
    pub fingerprint_protocol: String,
    #[serde(default)]
    pub decode_base64: bool,
}

pub(crate) struct Compiled {
    pub positive: Vec<Regex>,
    pub negative: Vec<Regex>,
    pub exceptions: Vec<Regex>,
    pub current: Vec<Regex>,
}

// Go's Perl character classes and word boundaries are ASCII, even when
// matching Unicode text. Do not disable Unicode for dots or literals.
fn go_pattern(pattern: &str) -> String {
    let mut result = String::new();
    let mut chars = pattern.chars();
    let mut class = false;
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let Some(code) = chars.next() else {
                result.push(ch);
                break;
            };
            match code {
                's' => result.push_str(r"[\t\n\x0c\r ]"),
                'S' => result.push_str(r"[^\t\n\x0c\r ]"),
                'w' => result.push_str(r"[0-9A-Za-z_]"),
                'W' => result.push_str(r"[^0-9A-Za-z_]"),
                'd' => result.push_str("[0-9]"),
                'D' => result.push_str("[^0-9]"),
                'b' if !class => result.push_str(r"(?-u:\b)"),
                'B' if !class => result.push_str(r"(?-u:\B)"),
                _ => {
                    result.push(ch);
                    result.push(code);
                }
            }
        } else {
            if ch == '[' {
                class = true;
            }
            if ch == ']' {
                class = false;
            }
            result.push(ch);
        }
    }
    result
}

impl Matcher {
    pub(crate) fn compile<'a>(
        &'a self,
        rule: &ScreeningRule,
        cache: &mut HashMap<&'a Condition, Regex>,
    ) -> Result<Compiled, String> {
        let invalid = || format!("规则 {} 的 Lanjie 条件、范围或窗口无效", rule.id);
        let paired = !self.source_sha256.is_empty()
            || !self.require_current_user_sha256.is_empty()
            || !self.fingerprint_protocol.is_empty();
        let valid_hash = |v: &str| {
            v.len() == 64
                && v.bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        };
        if self.unit != "message"
            || !matches!(self.mode.as_str(), "any" | "all")
            || !rule.keyword_groups.is_empty()
            || !rule.patterns.is_empty()
            || !rule.exclusions.is_empty()
            || !rule.required_user_patterns.is_empty()
            || rule.required_sequence.is_some()
            || rule.min_matches != 1
            || rule.min_chars != 0
            || rule.ignore_quoted
            || rule.ignore_discussion
            || rule.ignore_negated
            || rule
                .scopes
                .iter()
                .enumerate()
                .any(|(i, s)| rule.scopes[..i].contains(s))
            || (self.latest_user_history_only
                && (rule.scopes != [ScreeningScope::UserHistory]
                    || self.require_current_user.is_empty()))
            || (!paired && self.conditions.is_empty())
            || (paired
                && (!valid_hash(&self.source_sha256)
                    || !valid_hash(&self.require_current_user_sha256)
                    || self.fingerprint_protocol != "anthropic_messages"
                    || self.mode != "all"
                    || rule.window_chars != 0
                    || rule.scopes != [ScreeningScope::System]
                    || self.decode_base64
                    || rule.require_empty_system
                    || !self.conditions.is_empty()
                    || !self.not.is_empty()
                    || !self.exceptions.is_empty()
                    || !self.require_current_user.is_empty()))
        {
            return Err(invalid());
        }
        let mut compile = |items: &'a [Condition]| -> Result<Vec<Regex>, String> {
            items
                .iter()
                .map(|c| {
                    if let Some(re) = cache.get(c) {
                        return Ok(re.clone());
                    }
                    if c.value.trim().is_empty() || c.value.len() > 4096 {
                        return Err(invalid());
                    }
                    let pattern = match c.kind.as_str() {
                        "exact" => format!(r"\A{}\z", regex::escape(&c.value)),
                        "regex" => go_pattern(&c.value),
                        _ => return Err(invalid()),
                    };
                    let re = RegexBuilder::new(&pattern)
                        .case_insensitive(!c.case_sensitive)
                        .size_limit(12 * 1024 * 1024)
                        .dfa_size_limit(512 * 1024)
                        .build()
                        .map_err(|e| {
                            format!(
                                "规则 {} 的 Lanjie 正则无效或超出复杂度上限 ({})",
                                rule.id,
                                match e {
                                    regex::Error::CompiledTooBig(_) => "size",
                                    _ => "syntax",
                                }
                            )
                        })?;
                    if re.is_match("") {
                        return Err(invalid());
                    }
                    cache.insert(c, re.clone());
                    Ok(re)
                })
                .collect()
        };
        Ok(Compiled {
            positive: compile(&self.conditions)?,
            negative: compile(&self.not)?,
            exceptions: compile(&self.exceptions)?,
            current: compile(&self.require_current_user)?,
        })
    }
}
