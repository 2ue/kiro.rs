use super::{
    CacheCanonicalizationMode, canonicalize_cache_value, canonicalize_cache_value_with_mode,
};
use serde_json::{Value, json};

#[test]
fn legacy_mode_keeps_existing_canonical_bytes() {
    let value = json!({"tool_index":7,"request_id":"req-1","a":[{"toolUseId":"call-1","id":"123e4567-e89b-12d3-a456-426614174000"}]});
    let expected = r#"{"a":[{"id":null,"toolUseId":null}],"request_id":null,"tool_index":null}"#;
    assert_eq!(canonicalize_cache_value(&value, &[]), expected);
    assert_eq!(
        canonicalize_cache_value_with_mode(&value, &[], CacheCanonicalizationMode::default()),
        expected
    );
}

#[test]
fn exact_mode_sorts_nested_keys_and_preserves_all_fields_even_ignored_keys() {
    let value: Value = serde_json::from_str(r#"{"tool_index":7,"request_id":"req-1","a":[{"toolUseId":"call-1","id":"123e4567-e89b-12d3-a456-426614174000"}]}"#).unwrap();
    let sorted: Value = serde_json::from_str(r#"{"a":[{"id":"123e4567-e89b-12d3-a456-426614174000","toolUseId":"call-1"}],"request_id":"req-1","tool_index":7}"#).unwrap();
    let expected = r#"{"a":[{"id":"123e4567-e89b-12d3-a456-426614174000","toolUseId":"call-1"}],"request_id":"req-1","tool_index":7}"#;
    assert_eq!(
        canonicalize_cache_value_with_mode(
            &value,
            &["request_id"],
            CacheCanonicalizationMode::Exact
        ),
        expected
    );
    assert_eq!(
        canonicalize_cache_value_with_mode(&sorted, &[], CacheCanonicalizationMode::Exact),
        expected
    );
    let mut changed = value;
    changed["request_id"] = json!("req-2");
    assert_ne!(
        canonicalize_cache_value_with_mode(&changed, &[], CacheCanonicalizationMode::Exact),
        expected
    );
}

#[test]
fn exact_mode_preserves_array_order_nulls_scalars_and_escaping() {
    let first = json!({"z":[null,true,17,"quote\"\n"],"a":{}});
    let second = json!({"a":{},"z":[true,null,17,"quote\"\n"]});
    let canonical =
        canonicalize_cache_value_with_mode(&first, &[], CacheCanonicalizationMode::Exact);
    assert_eq!(serde_json::from_str::<Value>(&canonical).unwrap(), first);
    assert_ne!(
        canonical,
        canonicalize_cache_value_with_mode(&second, &[], CacheCanonicalizationMode::Exact)
    );
}
