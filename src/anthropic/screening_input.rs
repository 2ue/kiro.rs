use std::borrow::Cow;

use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

#[derive(Default)]
pub(super) struct ScreeningContent {
    pub(super) normal: String,
    pub(super) tool_results: String,
    pub(super) tool_result_only: bool,
}

#[derive(Deserialize)]
struct ContentBlock<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
}

#[derive(Default)]
struct ExtractedText {
    normal: String,
    tool_results: String,
    has_normal: bool,
    has_tool_results: bool,
}

#[derive(Clone, Copy)]
enum WalkMode {
    Full,
    Normal,
    ToolResult,
}

struct TextSeed<'a> {
    output: &'a mut ExtractedText,
    mode: WalkMode,
}

impl<'de> DeserializeSeed<'de> for TextSeed<'_> {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(TextVisitor {
            output: self.output,
            mode: self.mode,
        })
    }
}

struct TextVisitor<'a> {
    output: &'a mut ExtractedText,
    mode: WalkMode,
}

impl TextVisitor<'_> {
    fn append_fragment(&mut self, fragment: &str) {
        match self.mode {
            WalkMode::ToolResult => append_fragment(
                &mut self.output.tool_results,
                &mut self.output.has_tool_results,
                fragment,
            ),
            WalkMode::Full | WalkMode::Normal => append_fragment(
                &mut self.output.normal,
                &mut self.output.has_normal,
                fragment,
            ),
        }
    }
}

impl<'de> Visitor<'de> for TextVisitor<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON content value")
    }

    fn visit_bool<E>(mut self, value: bool) -> Result<Self::Value, E> {
        self.append_fragment(if value { "true" } else { "false" });
        Ok(())
    }

    fn visit_i64<E>(mut self, value: i64) -> Result<Self::Value, E> {
        self.append_fragment(&value.to_string());
        Ok(())
    }

    fn visit_u64<E>(mut self, value: u64) -> Result<Self::Value, E> {
        self.append_fragment(&value.to_string());
        Ok(())
    }

    fn visit_f64<E>(mut self, value: f64) -> Result<Self::Value, E> {
        self.append_fragment(&value.to_string());
        Ok(())
    }

    fn visit_str<E>(mut self, value: &str) -> Result<Self::Value, E> {
        self.append_fragment(value);
        Ok(())
    }

    fn visit_borrowed_str<E>(mut self, value: &'de str) -> Result<Self::Value, E> {
        self.append_fragment(value);
        Ok(())
    }

    fn visit_string<E>(mut self, value: String) -> Result<Self::Value, E> {
        self.append_fragment(&value);
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(())
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(())
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        while sequence
            .next_element_seed(TextSeed {
                output: &mut *self.output,
                mode: self.mode,
            })?
            .is_some()
        {}
        Ok(())
    }

    fn visit_map<A>(mut self, mut object: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut kind = None;
        let mut text = None;
        let mut content = None;
        let mut kind_seen = false;
        let mut text_seen = false;
        let mut content_seen = false;
        let mut valid = true;

        while let Some(key) = object.next_key::<String>()? {
            let raw = object.next_value::<&RawValue>()?;
            match key.as_str() {
                "type" => {
                    if kind_seen {
                        valid = false;
                    } else {
                        kind_seen = true;
                        kind = serde_json::from_str::<Cow<'de, str>>(raw.get()).ok();
                        valid &= kind.is_some();
                    }
                }
                "text" => {
                    if text_seen {
                        valid = false;
                    } else {
                        text_seen = true;
                        text = serde_json::from_str::<Option<Cow<'de, str>>>(raw.get()).ok();
                        valid &= text.is_some();
                    }
                }
                "content" => {
                    if content_seen {
                        valid = false;
                    } else {
                        content_seen = true;
                        content = serde_json::from_str::<Option<&RawValue>>(raw.get()).ok();
                    }
                }
                _ => {}
            }
        }

        if !valid {
            return Ok(());
        }
        match kind.as_deref() {
            Some("text") => {
                if let Some(Some(text)) = text.as_ref() {
                    self.append_fragment(text);
                }
            }
            Some("tool_result") if matches!(self.mode, WalkMode::Full) => {
                if let Some(Some(content)) = content {
                    let mut deserializer = serde_json::Deserializer::from_str(content.get());
                    TextSeed {
                        output: &mut *self.output,
                        mode: WalkMode::ToolResult,
                    }
                    .deserialize(&mut deserializer)
                    .map_err(serde::de::Error::custom)?;
                    deserializer.end().map_err(serde::de::Error::custom)?;
                }
            }
            Some("tool_result") if matches!(self.mode, WalkMode::ToolResult) => {
                if let Some(Some(content)) = content {
                    let mut deserializer = serde_json::Deserializer::from_str(content.get());
                    TextSeed {
                        output: &mut *self.output,
                        mode: WalkMode::ToolResult,
                    }
                    .deserialize(&mut deserializer)
                    .map_err(serde::de::Error::custom)?;
                    deserializer.end().map_err(serde::de::Error::custom)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn append_fragment(output: &mut String, has_fragment: &mut bool, fragment: &str) {
    if fragment.is_empty() {
        return;
    }
    if *has_fragment {
        output.push('\n');
    }
    output.push_str(fragment);
    *has_fragment = true;
}

fn collect(raw: &RawValue, mode: WalkMode) -> Result<ExtractedText, serde_json::Error> {
    let mut output = ExtractedText::default();
    let mut deserializer = serde_json::Deserializer::from_str(raw.get());
    TextSeed {
        output: &mut output,
        mode,
    }
    .deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(output)
}

pub(super) fn extract_content(content: &RawValue) -> Result<ScreeningContent, String> {
    let output = collect(content, WalkMode::Full)
        .map_err(|_| "筛查消息内容嵌套过深或无法解析".to_string())?;
    Ok(ScreeningContent {
        normal: output.normal,
        tool_results: output.tool_results,
        tool_result_only: is_tool_result_only(content),
    })
}

pub(super) fn content_text(content: &RawValue, tool_results: bool) -> Result<String, String> {
    let mode = if tool_results {
        WalkMode::Full
    } else {
        WalkMode::Normal
    };
    let output =
        collect(content, mode).map_err(|_| "筛查消息内容嵌套过深或无法解析".to_string())?;
    Ok(if tool_results {
        output.tool_results
    } else {
        output.normal
    })
}

/// A tool response continues the preceding user instruction. It does not
/// replace that instruction for current-user content screening. A mixed
/// message, empty user message, or media-only user message remains a new turn.
pub(super) fn is_tool_result_only(content: &RawValue) -> bool {
    fn is_tool_result(raw: &RawValue) -> bool {
        serde_json::from_str::<ContentBlock<'_>>(raw.get())
            .is_ok_and(|block| block.kind == "tool_result")
    }

    struct ToolResultOnlyVisitor;

    impl<'de> Visitor<'de> for ToolResultOnlyVisitor {
        type Value = bool;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an array of tool result blocks")
        }

        fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            let mut has_tool_result = false;
            let mut only_tool_results = true;
            while let Some(raw) = sequence.next_element::<Option<&RawValue>>()? {
                if let Some(raw) = raw {
                    if is_tool_result(raw) {
                        has_tool_result = true;
                    } else {
                        only_tool_results = false;
                    }
                } else {
                    only_tool_results = false;
                }
            }
            Ok(has_tool_result && only_tool_results)
        }
    }

    let raw = content.get().trim_start();
    if raw.starts_with('{') {
        return is_tool_result(content);
    }
    if !raw.starts_with('[') {
        return false;
    }
    serde_json::Deserializer::from_str(raw)
        .deserialize_seq(ToolResultOnlyVisitor)
        .is_ok_and(|result| result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compatibility_content_preserves_text_and_tool_scope() {
        let mixed: Box<RawValue> =
            serde_json::from_str(r#"[{"type":"text","text":"visible"},null,"tail",42]"#).unwrap();
        assert_eq!(content_text(&mixed, false).unwrap(), "visible\ntail\n42");
        assert_eq!(content_text(&mixed, true).unwrap(), "");

        let result: Box<RawValue> = serde_json::from_str(
            r#"[{"type":"tool_result","content":[{"type":"text","text":"output"}]},null]"#,
        )
        .unwrap();
        assert!(!is_tool_result_only(&result));
        assert_eq!(content_text(&result, false).unwrap(), "");
        assert_eq!(content_text(&result, true).unwrap(), "output");

        let mixed_result: Box<RawValue> =
            serde_json::from_str(r#"[{"type":"tool_result","content":"output"},"summary"]"#)
                .unwrap();
        assert!(!is_tool_result_only(&mixed_result));
        assert_eq!(content_text(&mixed_result, false).unwrap(), "summary");
        assert_eq!(content_text(&mixed_result, true).unwrap(), "output");
    }

    #[test]
    fn unrecognized_or_invalid_content_blocks_are_not_screened_as_text() {
        let image: Box<RawValue> =
            serde_json::from_str(r#"{"type":"image","source":{"data":"not ordinary text"}}"#)
                .unwrap();
        assert_eq!(content_text(&image, false).unwrap(), "");

        let malformed: Box<RawValue> =
            serde_json::from_str(r#"{"type":"text","text":42}"#).unwrap();
        assert_eq!(content_text(&malformed, false).unwrap(), "");
    }

    #[test]
    fn single_tool_result_object_matches_normalized_array() {
        let result: Box<RawValue> =
            serde_json::from_str(r#"{"type":"tool_result","content":"output"}"#).unwrap();
        assert!(is_tool_result_only(&result));
        assert_eq!(content_text(&result, true).unwrap(), "output");
    }

    #[test]
    fn null_only_arrays_are_new_empty_user_turns() {
        for content in ["[]", "[null]", "[null,null]"] {
            let content: Box<RawValue> = serde_json::from_str(content).unwrap();
            assert!(!is_tool_result_only(&content));
        }
    }

    #[test]
    fn nested_arrays_are_flattened_without_recursive_content_parsing() {
        let mut content = r#"[{"type":"text","text":"first"},"second"]"#.to_string();
        for _ in 0..96 {
            content = format!("[{content}]");
        }
        let content: Box<RawValue> = serde_json::from_str(&content).unwrap();
        assert_eq!(content_text(&content, false).unwrap(), "first\nsecond");
    }
}
