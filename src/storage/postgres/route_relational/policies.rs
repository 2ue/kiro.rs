use super::*;

// Each object maps to one relational row. The same bindings are used on both
// sides so an explicit empty object remains distinguishable from inheritance.
const OBJECTS: &[(&str, &str)] = &[
    ("route_feature_policies", "features"),
    (
        "route_missing_max_tokens_policies",
        "features.missingMaxTokens",
    ),
    (
        "route_reasoning_compat_policies",
        "features.reasoningCompat",
    ),
    ("route_payload_guard_policies", "features.payloadGuard"),
    ("route_payload_shaping_policies", "features.payloadShaping"),
    (
        "route_image_processing_policies",
        "features.imageProcessing",
    ),
    ("route_cache_policies", "cachePolicy"),
    ("route_cache_simulation_policies", "cachePolicy.simulation"),
    ("route_cache_bounds_policies", "cachePolicy.bounds"),
    ("route_cache_prefix_tool_policies", "cachePolicy.prefixTool"),
    (
        "route_cache_stable_segment_policies",
        "cachePolicy.stableSegment",
    ),
    ("route_cache_hit_shaping_policies", "cachePolicy.hitShaping"),
    ("route_cache_ttl_policies", "cachePolicy.cacheTtl"),
];
const FIELDS: &[(&str, &str)] = &[
    ("input", "input"),
    ("output", "output"),
    ("cache_read", "cacheRead"),
    ("cache_creation", "cacheCreation"),
];
const PROFILES: &[(&str, &str)] = &[
    ("default", "shaping"),
    ("non_stream", "nonStream.profile"),
    ("small_request", "smallRequest.profile"),
];

pub(super) fn camel(column: &str) -> String {
    let mut words = column.split('_');
    let mut name = words.next().unwrap().to_owned();
    for word in words {
        let mut chars = word.chars();
        if let Some(initial) = chars.next() {
            name.push(initial.to_ascii_uppercase());
        }
        name.push_str(chars.as_str());
    }
    name
}

fn read<'a>(v: &'a Value, path: &str) -> &'a Value {
    path.split('.').fold(v, |item, key| &item[key])
}

fn edit<'a>(v: &'a mut Value, path: &str) -> &'a mut Value {
    path.split('.').fold(v, |item, key| &mut item[key])
}

fn property(col: &str) -> String {
    match col {
        "cold_request_guard_enabled" => "coldRequestGuard.enabled".to_owned(),
        "account_mode" => "account".to_owned(),
        "prefix_tool_plus_non_stream_mode" => "prefixToolPlus.nonStream.mode".to_owned(),
        _ if col.starts_with("prefix_tool_plus_small_request_") => format!(
            "prefixToolPlus.smallRequest.{}",
            camel(&col["prefix_tool_plus_small_request_".len()..])
        ),
        _ if col.starts_with("prefix_tool_plus_") => format!(
            "prefixToolPlus.{}",
            camel(&col["prefix_tool_plus_".len()..])
        ),
        _ => camel(col),
    }
}

fn project(name: &str, obj: &Value) -> Value {
    let table = TABLES.iter().find(|t| t.name == name).unwrap();
    let mut row = json!({});
    for &col in table.columns {
        row[col] = if let Some(field) = col.strip_suffix("_state") {
            match obj.get(camel(field)) {
                None => json!("inherit"),
                Some(Value::Null) => json!("clear"),
                Some(_) => json!("set"),
            }
        } else if let Some(field) = col.strip_suffix("_present") {
            json!(obj[camel(field)].is_object())
        } else {
            read(obj, &property(col)).clone()
        };
    }
    row
}

pub(super) fn encode_policies(
    route: &Value,
    mut push: impl FnMut(&'static str, Value) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    for &(table, path) in OBJECTS {
        let obj = read(route, path);
        if obj.is_object() {
            push(table, project(table, obj))?;
        }
    }
    let cache = &route["cachePolicy"];
    let plus = &cache["prefixToolPlus"];
    for (scope, usage) in [
        ("route", &route["reportedUsage"]),
        ("cache", &cache["reportedUsage"]),
    ] {
        if !usage.is_object() {
            continue;
        }
        let mut row = project("route_usage_policies", usage);
        row["policy_scope"] = json!(scope);
        push("route_usage_policies", row)?;
        for &(kind, field) in FIELDS {
            let mut row = project("route_usage_fields", &usage[field]);
            row["policy_scope"] = json!(scope);
            row["field_kind"] = json!(kind);
            push("route_usage_fields", row)?;
        }
    }
    for (scope, control) in [
        ("cache", &cache["creationControl"]),
        ("prefix_tool_plus", &plus["creationFrequency"]),
    ] {
        if control.is_object() {
            let mut row = project("route_cache_creation_controls", control);
            row["policy_scope"] = json!(scope);
            push("route_cache_creation_controls", row)?;
        }
    }
    for side in ["input", "output"] {
        let obj = &cache["zeroUsageRepair"][side];
        if obj.is_object() {
            let mut row = project("route_cache_zero_usage_sides", obj);
            row["usage_side"] = json!(side);
            push("route_cache_zero_usage_sides", row)?;
        }
    }
    if plus.is_object() {
        for &(scope, path) in PROFILES {
            let profile = read(plus, path);
            for &(kind, field) in FIELDS {
                let mut row = project("route_cache_plus_usage_profiles", &profile[field]);
                row["profile_scope"] = json!(scope);
                row["field_kind"] = json!(kind);
                row["cap_overflow_to_input"] = profile["capOverflowToInput"].clone();
                row["min_cost_ratio"] = profile["minCostRatio"].clone();
                push("route_cache_plus_usage_profiles", row)?;
            }
        }
    }
    Ok(())
}

fn field_name(row: &Value) -> anyhow::Result<&'static str> {
    FIELDS
        .iter()
        .find(|(kind, _)| row["field_kind"] == *kind)
        .map(|(_, name)| *name)
        .ok_or_else(|| anyhow::anyhow!("invalid usage field"))
}

pub(super) fn decode_policy(
    route: &mut Value,
    table: &Relation,
    row: &Value,
) -> anyhow::Result<()> {
    let obj = match table.name {
        "route_usage_policies" | "route_usage_fields" => {
            let usage = if row["policy_scope"] == "route" {
                &mut route["reportedUsage"]
            } else {
                &mut route["cachePolicy"]["reportedUsage"]
            };
            if table.name == "route_usage_fields" {
                &mut usage[field_name(row)?]
            } else {
                usage
            }
        }
        "route_cache_creation_controls" => {
            if row["policy_scope"] == "cache" {
                &mut route["cachePolicy"]["creationControl"]
            } else {
                &mut route["cachePolicy"]["prefixToolPlus"]["creationFrequency"]
            }
        }
        "route_cache_zero_usage_sides" => {
            &mut route["cachePolicy"]["zeroUsageRepair"][row["usage_side"].as_str().unwrap()]
        }
        "route_cache_plus_usage_profiles" => {
            let (_, path) = PROFILES
                .iter()
                .find(|(scope, _)| row["profile_scope"] == *scope)
                .ok_or_else(|| anyhow::anyhow!("invalid profile scope"))?;
            let profile = edit(&mut route["cachePolicy"]["prefixToolPlus"], path);
            profile["capOverflowToInput"] = row["cap_overflow_to_input"].clone();
            profile["minCostRatio"] = row["min_cost_ratio"].clone();
            &mut profile[field_name(row)?]
        }
        _ => {
            let (_, path) = OBJECTS
                .iter()
                .find(|(name, _)| *name == table.name)
                .ok_or_else(|| anyhow::anyhow!("unmapped policy {}", table.name))?;
            edit(route, path)
        }
    };
    if obj.is_null() {
        *obj = json!({});
    }
    for &col in table.columns {
        let val = &row[col];
        if val.is_null() {
            continue;
        }
        if let Some(field) = col.strip_suffix("_state") {
            if val == "clear" {
                obj[camel(field)] = Value::Null;
            }
        } else if let Some(field) = col.strip_suffix("_present") {
            if val == true && obj[camel(field)].is_null() {
                obj[camel(field)] = json!({});
            }
        } else if table.name != "route_cache_plus_usage_profiles"
            || !matches!(
                col,
                "profile_mode" | "cap_overflow_to_input" | "min_cost_ratio"
            )
        {
            *edit(obj, &property(col)) = val.clone();
        }
    }
    Ok(())
}
