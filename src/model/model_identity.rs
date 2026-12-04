//! Model identity is distinct from compatibility aliases and upstream wire spelling.

pub fn canonical_model_id(value: &str) -> String {
    let value = value.trim().to_ascii_lowercase();
    if !value.starts_with("claude-") {
        return value;
    }
    let bytes = value.as_bytes();
    value
        .char_indices()
        .map(|(index, ch)| {
            if ch == '.'
                && index > 0
                && bytes[index - 1].is_ascii_digit()
                && bytes.get(index + 1).is_some_and(u8::is_ascii_digit)
            {
                '-'
            } else {
                ch
            }
        })
        .collect()
}

pub fn exact_model_identity_matches(left: &str, right: &str) -> bool {
    canonical_model_id(left) == canonical_model_id(right)
}

/// Exact historical query spellings; dates and request modifiers stay intact.
pub fn model_query_spellings(value: &str) -> Vec<String> {
    let canonical = canonical_model_id(value);
    let mut values = vec![canonical.clone()];
    if let Some(dotted) = dotted_claude_version(&canonical) {
        if dotted != canonical {
            values.push(dotted);
        }
    }
    let original = value.trim().to_string();
    if !values.contains(&original) {
        values.push(original);
    }
    values
}

/// Used only when no exact Kiro catalog spelling is available (manual/legacy config).
pub fn legacy_kiro_wire_model_id(value: &str) -> String {
    let canonical = canonical_model_id(value);
    dotted_claude_version(&canonical).unwrap_or_else(|| value.trim().to_string())
}

fn dotted_claude_version(value: &str) -> Option<String> {
    let rest = value.strip_prefix("claude-")?;
    let parts = rest.split('-').collect::<Vec<_>>();
    let numeric = |s: &str| !s.is_empty() && s.bytes().all(|ch| ch.is_ascii_digit());
    let version_index = if parts.first().is_some_and(|part| numeric(part)) {
        0
    } else {
        1
    };
    if version_index == 1
        && !matches!(
            parts.first().copied(),
            Some("opus" | "sonnet" | "haiku" | "fable")
        )
    {
        return None;
    }
    let major = *parts.get(version_index)?;
    let minor = *parts.get(version_index + 1)?;
    // A date, suffix or custom tail is never a minor version.
    let minor_end = minor.find('[').unwrap_or(minor.len());
    let minor_number = &minor[..minor_end];
    if !numeric(major) || !numeric(minor_number) || minor_number.len() > 2 {
        return None;
    }
    let prefix_len = "claude-".len()
        + parts[..version_index]
            .iter()
            .map(|part| part.len() + 1)
            .sum::<usize>()
        + major.len();
    let mut dotted = value.to_string();
    dotted.replace_range(prefix_len..prefix_len + 1, ".");
    Some(dotted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identities_preserve_provider_dates_and_modifiers() {
        for (input, expected) in [
            (" CLAUDE-OPUS-4.5 ", "claude-opus-4-5"),
            ("claude-3.5-sonnet-20241022", "claude-3-5-sonnet-20241022"),
            (
                "claude-opus-4.5[1m]-thinking",
                "claude-opus-4-5[1m]-thinking",
            ),
            ("deepseek-3.2", "deepseek-3.2"),
            ("minimax-m2.5", "minimax-m2.5"),
            ("vendor/claude-opus-4.5", "vendor/claude-opus-4.5"),
        ] {
            assert_eq!(canonical_model_id(input), expected);
            assert_eq!(canonical_model_id(expected), expected);
        }
        assert!(!exact_model_identity_matches(
            "claude-opus-4-5",
            "claude-opus-4-6"
        ));
        assert!(!exact_model_identity_matches(
            "deepseek-3.2",
            "deepseek-3-2"
        ));
        assert!(!exact_model_identity_matches(
            "claude-3.5-sonnet-20241022",
            "claude-3-5-sonnet"
        ));
    }

    #[test]
    fn wire_fallback_and_history_aliases_only_change_version_separator() {
        for (input, wire) in [
            (
                "claude-opus-4-5-thinking[1m]",
                "claude-opus-4.5-thinking[1m]",
            ),
            ("claude-3-5-sonnet-20241022", "claude-3.5-sonnet-20241022"),
            ("claude-sonnet-4-20250514", "claude-sonnet-4-20250514"),
            ("minimax-m2.5", "minimax-m2.5"),
        ] {
            assert_eq!(legacy_kiro_wire_model_id(input), wire);
            assert!(model_query_spellings(input).contains(&wire.to_string()));
        }
    }
}
