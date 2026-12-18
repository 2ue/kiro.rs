use super::super::policies::{camel, decode_policy, encode_policies};
use super::*;

fn fields(table: &Relation, source: &Value) -> Value {
    let mut row = json!({});
    for &column in table.columns {
        row[column] = source[camel(column)].clone();
    }
    row
}

fn restore(table: &Relation, row: &Value, dest: &mut Value) {
    for &column in table.columns {
        dest[camel(column)] = row[column].clone();
    }
}

pub(super) fn encode(config: &Config) -> anyhow::Result<Settings> {
    let mut data = Settings::default();
    let mut base = config.clone();
    base.routes.routes.clear();
    let value = serde_json::to_value(&base)?;
    for &(name, group) in SINGLETONS {
        let source = if group.is_empty() {
            &value
        } else {
            &value[group]
        };
        let mut row = fields(relation(name), source);
        row["singleton"] = json!(true);
        data.add(name, row)?;
    }
    for (platform, limits) in &config.accounts.platforms {
        data.add("pool_capacity_limits",json!({"platform":platform,"global_max_concurrent_requests":limits.global_max_concurrent_requests,"max_queued_requests":limits.max_queued_requests}))?;
    }
    for (id, item) in &config.prompt_injection.defaults {
        data.add(
            "injection_defaults",
            json!({"injection_id":id,"enabled":item.enabled}),
        )?;
    }
    for (key, text) in &config.prompt_injection.texts {
        data.add("injection_texts", json!({"text_key":key,"content":text}))?;
    }
    for (index, rule) in config.model_mapping.rules.iter().enumerate() {
        data.add("default_model_mappings",json!({"position":index,"enabled":rule.enabled,"source":rule.source,"target":rule.target,"kind":rule.kind,"note":rule.note}))?;
    }
    encode_keys(&mut data, config)?;
    encode_template(
        &mut data,
        "global",
        &json!({"features":config.route_features.defaults,"reportedUsage":config.reported_usage.default}),
    )?;
    for (key, cache) in value["cachePolicy"].as_object().unwrap() {
        encode_template(&mut data, key, &json!({"cachePolicy":cache}))?;
    }
    Ok(data)
}

fn encode_template(data: &mut Settings, template: &str, policy: &Value) -> anyhow::Result<()> {
    encode_policies(policy, |route, mut row| {
        let &(name, _) = TEMPLATES
            .iter()
            .find(|(_, r)| *r == route)
            .ok_or_else(|| anyhow::anyhow!("missing template relation for {route}"))?;
        row["template"] = json!(template);
        data.add(name, row)
    })
}

fn encode_keys(data: &mut Settings, config: &Config) -> anyhow::Result<()> {
    let mut secrets = BTreeSet::new();
    let managed = &config.request_api_key_policies;
    for (kind, index, key) in config
        .api_key
        .iter()
        .map(|k| ("primary", 0, k))
        .chain(
            config
                .api_keys
                .iter()
                .enumerate()
                .map(|(i, k)| ("additional", i, k)),
        )
        .chain(
            managed
                .iter()
                .enumerate()
                .map(|(i, p)| ("policy", i, &p.api_key)),
        )
    {
        let reference = sha256_hex(key);
        if secrets.insert(reference.clone()) {
            data.add(
                "request_api_key_secrets",
                json!({"secret_ref":reference,"secret":key}),
            )?;
        }
        let policy = (kind == "policy").then(|| &managed[index]);
        data.add(
            "request_api_keys",
            json!({
                "source":kind,"position":index,"secret_ref":reference,
                "key_id":crate::common::auth::request_api_key_id(key),
                "name":policy.map(|p|&p.name),"enabled":policy.map(|p|p.enabled),
                "allowed_routes":policy.map(|p|&p.allowed_routes)
            }),
        )?;
        let Some(policy) = policy else { continue };
        if let Some(admission) = &policy.request_admission {
            let mut row = fields(
                relation("request_api_key_admission"),
                &serde_json::to_value(admission)?,
            );
            row["position"] = json!(index);
            data.add("request_api_key_admission", row)?;
        }
        for (ordinal, limit) in policy.usage_limits.iter().enumerate() {
            data.add("request_api_key_limits",json!({"position":index,"ordinal":ordinal,"metric":limit.metric,"period":limit.period,"limit_value":limit.limit}))?;
        }
    }
    Ok(())
}

fn decode_keys(data: &Settings, value: &mut Value) -> anyhow::Result<()> {
    let secrets = data
        .rows("request_api_key_secrets")
        .map(|r| (r["secret_ref"].as_str().unwrap(), &r["secret"]))
        .collect::<BTreeMap<_, _>>();
    let mut policies = Vec::new();
    let mut additional = Vec::new();
    for row in data.ordered("request_api_keys") {
        let key = *secrets
            .get(row["secret_ref"].as_str().unwrap())
            .ok_or_else(|| anyhow::anyhow!("missing key reference"))?;
        match row["source"].as_str() {
            Some("primary")=>value["apiKey"]=key.clone(),
            Some("additional")=>additional.push(key),
            Some("policy")=>policies.push(json!({"apiKey":key,"enabled":row["enabled"],"name":row["name"],"allowedRoutes":row["allowed_routes"],"usageLimits":[]})),
            _=>anyhow::bail!("unknown key source")
        }
    }
    for name in ["request_api_key_admission", "request_api_key_limits"] {
        for row in data.ordered(name) {
            let index = usize::try_from(row["position"].as_i64().unwrap())?;
            let policy = policies
                .get_mut(index)
                .ok_or_else(|| anyhow::anyhow!("missing policy at position {index}"))?;
            if name == "request_api_key_admission" {
                restore(relation(name), row, &mut policy["requestAdmission"]);
            } else {
                policy["usageLimits"].as_array_mut().unwrap().push(json!({"metric":row["metric"],"period":row["period"],"limit":row["limit_value"]}));
            }
        }
    }
    value["apiKeys"] = json!(additional);
    value["requestApiKeyPolicies"] = json!(policies);
    Ok(())
}

pub(super) fn decode(data: &Settings) -> anyhow::Result<Value> {
    let mut value = json!({"promptInjection":{"defaults":{},"texts":{}},"modelMapping":{"rules":[]},"routes":[]});
    for &(name, group) in SINGLETONS {
        let row = data
            .rows(name)
            .next()
            .ok_or_else(|| anyhow::anyhow!("missing global settings {name}"))?;
        let target = if group.is_empty() {
            &mut value
        } else {
            &mut value[group]
        };
        restore(relation(name), row, target);
    }
    for row in data.rows("pool_capacity_limits") {
        restore(
            relation("pool_capacity_limits"),
            row,
            &mut value["accounts"]["platforms"][row["platform"].as_str().unwrap()],
        );
    }
    for row in data.rows("injection_defaults") {
        value["promptInjection"]["defaults"][row["injection_id"].as_str().unwrap()] =
            json!({"enabled":row["enabled"]});
    }
    for row in data.rows("injection_texts") {
        value["promptInjection"]["texts"][row["text_key"].as_str().unwrap()] =
            row["content"].clone();
    }
    for row in data.ordered("default_model_mappings") {
        let mut rule = json!({});
        restore(relation("default_model_mappings"), row, &mut rule);
        value["modelMapping"]["rules"]
            .as_array_mut()
            .unwrap()
            .push(rule);
    }
    decode_keys(data, &mut value)?;
    let mut templates = json!({});
    for &(name, route) in TEMPLATES {
        let table = TABLES.iter().find(|t| t.name == route).unwrap();
        for row in data.rows(name) {
            let template = row["template"].as_str().unwrap();
            decode_policy(&mut templates[template], table, row)?;
        }
    }
    for (name, policy) in templates
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("missing default policies"))?
    {
        if name == "global" {
            value["reportedUsage"]["default"] = policy["reportedUsage"].clone();
            value["routeFeatures"]["defaults"] = policy["features"].clone();
        } else {
            value["cachePolicy"][name] = policy["cachePolicy"].clone();
        }
    }
    // Canonicalize optional fields exactly as the management API does.
    Ok(serde_json::to_value(serde_json::from_value::<Config>(
        value,
    )?)?)
}
