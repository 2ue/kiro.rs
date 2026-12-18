use super::*;
use serde_json::{Value, json};

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    id: i64,
    #[serde(default)]
    route_mode: crate::config::RouteRuleMode,
    #[serde(default)]
    route_rules: Vec<String>,
}

pub(super) async fn save(
    tx: &mut Transaction<'_, Postgres>,
    set: i64,
    content: &Value,
) -> anyhow::Result<()> {
    let Some(accounts) = content.get("externalAccounts") else {
        return Ok(());
    };
    let accounts: Vec<Target> = serde_json::from_value(accounts.clone())?;
    if accounts.is_empty() {
        return Ok(());
    }
    let mut policies = Vec::with_capacity(accounts.len());
    let mut rules = Vec::new();
    for (pos, target) in accounts.into_iter().enumerate() {
        anyhow::ensure!(target.id >= 0, "invalid scenario target ID");
        policies.push(json!({"set_id":set,"target_id":target.id,"position":pos,"route_mode":target.route_mode}));
        for (index, prefix) in target.route_rules.into_iter().enumerate() {
            rules.push(
                json!({"set_id":set,"target_id":target.id,"position":index,"route_prefix":prefix}),
            );
        }
    }
    sqlx::query("INSERT INTO scenario_target_policies SELECT * FROM jsonb_populate_recordset(NULL::scenario_target_policies, $1)")
        .bind(Value::Array(policies)).execute(&mut **tx).await?;
    if !rules.is_empty() {
        sqlx::query("INSERT INTO scenario_target_rules SELECT * FROM jsonb_populate_recordset(NULL::scenario_target_rules, $1)")
            .bind(Value::Array(rules)).execute(&mut **tx).await?;
    }
    Ok(())
}

pub(super) async fn load(conn: &mut PgConnection, set: i64) -> anyhow::Result<Vec<Value>> {
    let rows = sqlx::query_as::<_, (i64, String, Vec<String>)>(
        "SELECT p.target_id, p.route_mode,
            COALESCE(array_agg(r.route_prefix ORDER BY r.position) FILTER (WHERE r.position IS NOT NULL), ARRAY[]::text[])
         FROM scenario_target_policies p LEFT JOIN scenario_target_rules r USING (set_id,target_id)
         WHERE p.set_id=$1 GROUP BY p.set_id,p.target_id ORDER BY p.position")
        .bind(set).fetch_all(conn).await?;
    Ok(rows
        .into_iter()
        .map(|(id, mode, rules)| json!({"id":id,"routeMode":mode,"routeRules":rules}))
        .collect())
}
