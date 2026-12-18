use super::policies::{decode_policy, encode_policies};
use super::*;

pub(super) fn encode<'a>(
    set: i64,
    routes: impl Iterator<Item = (usize, &'a RouteConfig)>,
) -> anyhow::Result<RouteRows> {
    let mut rows = RouteRows::default();
    for (position, route) in routes {
        let id = i64::try_from(route.id)?;
        anyhow::ensure!(id > 0, "route id must be positive");
        let mut push = |name: &'static str, mut row: Value| {
            let table = TABLES
                .iter()
                .find(|t| t.name == name)
                .expect("unknown route table");
            row["set_id"] = json!(set);
            row["route_id"] = json!(id);
            rows.add(table, row)
        };
        push(
            "routes",
            json!({
                "normalized_prefix": crate::config::routes::normalize_route_prefix(&route.prefix),
                "name": route.name, "enabled": route.enabled, "platform":route.platform.as_str(),
                "position":i32::try_from(position)?, "target_mode":route.account_rule.mode.as_str(),
                "target_match_all":route.account_rule.rules.iter().any(|r|r.trim()=="*"),
                "model_mode":route.model_rule.mode.as_str(),
                "model_match_all":route.model_rule.rules.iter().any(|r|r.trim()=="*")
            }),
        )?;
        for (index, target) in route.account_rule.rules.iter().enumerate() {
            let target = target.trim();
            let target_id = if target == "*" {
                None
            } else {
                Some(i64::try_from(target.parse::<u64>()?)?)
            };
            push(
                "route_target_rules",
                json!({"target_id":target_id,"match_all":target_id.is_none(),"position":index,"enabled":true}),
            )?;
        }
        for (index, pattern) in route.model_rule.rules.iter().enumerate() {
            push(
                "route_model_rules",
                json!({"position":index,"pattern":pattern,"rule_kind":"supported_model","enabled":true}),
            )?;
        }
        for (injection, item) in &route.prompt_injection {
            push(
                "route_injection_items",
                json!({"injection_id":injection.as_str(),"enabled":item.enabled}),
            )?;
        }
        if let Some(attempts) = route.retry_max_attempts {
            push("route_retry_policies", json!({"max_attempts":attempts}))?;
        }
        encode_policies(&serde_json::to_value(route)?, push)?;
    }
    Ok(rows)
}

pub(super) fn decode(mut rows: RouteRows) -> anyhow::Result<Vec<RouteConfig>> {
    let mut routes = BTreeMap::<i64, (i64, Value)>::new();
    for table in TABLES {
        for (key, row) in rows.tables.remove(table.name).unwrap_or_default() {
            if table.name == "routes" {
                let route = json!({
                    "id":key.id, "name":row["name"], "prefix":row["normalized_prefix"],
                    "platform":row["platform"], "enabled":row["enabled"],
                    "accountRule":{"mode":row["target_mode"], "rules":[]},
                    "modelRule":{"mode":row["model_mode"], "rules":[]},
                    "promptInjection":{}, "features":{}, "cachePolicy":{}
                });
                routes.insert(key.id, (row["position"].as_i64().unwrap(), route));
                continue;
            }
            let (_, route) = routes
                .get_mut(&key.id)
                .ok_or_else(|| anyhow::anyhow!("missing route {}", key.id))?;
            match table.name {
                "route_target_rules" => {
                    let rule = if row["match_all"] == true {
                        "*".into()
                    } else {
                        row["target_id"]
                            .as_i64()
                            .ok_or_else(|| anyhow::anyhow!("missing target id"))?
                            .to_string()
                    };
                    route["accountRule"]["rules"]
                        .as_array_mut()
                        .unwrap()
                        .push(Value::String(rule));
                }
                "route_model_rules" => route["modelRule"]["rules"]
                    .as_array_mut()
                    .unwrap()
                    .push(row["pattern"].clone()),
                "route_injection_items" => {
                    route["promptInjection"][&key.scope] = json!({"enabled":row["enabled"]})
                }
                "route_retry_policies" => route["retryMaxAttempts"] = row["max_attempts"].clone(),
                _ => decode_policy(route, table, &row)?,
            }
        }
    }
    let mut ordered = routes.into_values().collect::<Vec<_>>();
    ordered.sort_by_key(|(position, _)| *position);
    ordered
        .into_iter()
        .map(|(_, route)| Ok(serde_json::from_value(route)?))
        .collect()
}
