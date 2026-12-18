use super::*;

mod legacy;
mod targets;

async fn decode_content(conn: &mut PgConnection, set_id: i64) -> anyhow::Result<serde_json::Value> {
    if let Some(legacy) = legacy::decode_content(conn, set_id).await? {
        return Ok(legacy);
    }
    let routes = super::route_relational::load_routes(conn, set_id).await?;
    let targets = targets::load(conn, set_id).await?;
    Ok(serde_json::json!({"routes":routes,"externalAccounts":targets}))
}

fn routes_for_content(
    content: &serde_json::Value,
) -> anyhow::Result<crate::config::routes::RoutesConfig> {
    let routes = content
        .get("routes")
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    let routes: crate::config::routes::RoutesConfig = serde_json::from_value(routes)?;
    Ok(routes.assign_route_ids())
}

pub(super) async fn backfill_relational_route_sets_in_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<()> {
    let set_ids: Vec<i64> =
        sqlx::query_scalar("SELECT DISTINCT set_id FROM route_scenario_fields ORDER BY set_id")
            .fetch_all(&mut **tx)
            .await?;
    for set_id in set_ids {
        let content = decode_content(&mut **tx, set_id).await?;
        let routes = routes_for_content(&content)?;
        super::route_relational::persist_route_set_in_tx(
            tx,
            set_id,
            super::route_relational::RouteSetKind::Scenario,
            &routes,
        )
        .await?;
        targets::save(tx, set_id, &content).await?;
        sqlx::query("DELETE FROM route_scenario_fields WHERE set_id=$1")
            .bind(set_id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

async fn content_for_revision(
    conn: &mut PgConnection,
    scenario_id: i64,
    revision: i64,
) -> anyhow::Result<serde_json::Value> {
    let set_id = sqlx::query_scalar::<_, i64>(
        "SELECT set_id FROM route_scenario_versions WHERE scenario_id=$1 AND revision=$2",
    )
    .bind(scenario_id)
    .bind(revision)
    .fetch_optional(&mut *conn)
    .await?;
    match set_id {
        Some(set_id) => decode_content(conn, set_id).await,
        None => anyhow::bail!("scenario {scenario_id} revision {revision} has no snapshot"),
    }
}

pub(super) async fn list(store: &PostgresStore) -> anyhow::Result<Vec<RouteScenarioRow>> {
    let mut conn = store.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *conn)
        .await?;
    list_from_conn(&mut conn).await
}

pub(super) async fn list_in_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<Vec<RouteScenarioRow>> {
    list_from_conn(&mut **tx).await
}

async fn list_from_conn(conn: &mut PgConnection) -> anyhow::Result<Vec<RouteScenarioRow>> {
    let rows = sqlx::query("SELECT id, name, description, revision, created_at, updated_at FROM route_scenarios ORDER BY id ASC")
        .fetch_all(&mut *conn).await?;
    let mut scenarios = Vec::with_capacity(rows.len());
    for row in rows {
        let id: i64 = row.try_get("id")?;
        let revision: i64 = row.try_get("revision")?;
        scenarios.push(RouteScenarioRow {
            id: id as u64,
            name: row.try_get("name")?,
            description: row.try_get("description")?,
            content: content_for_revision(conn, id, revision).await?,
            revision: revision.max(0) as u64,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        });
    }
    Ok(scenarios)
}

pub(super) async fn get(
    store: &PostgresStore,
    id: u64,
) -> anyhow::Result<Option<RouteScenarioRow>> {
    let mut conn = store.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *conn)
        .await?;
    let row = sqlx::query("SELECT id, name, description, revision, created_at, updated_at FROM route_scenarios WHERE id=$1")
        .bind(id as i64).fetch_optional(&mut *conn).await?;
    let Some(row) = row else { return Ok(None) };
    let scenario_id: i64 = row.try_get("id")?;
    let revision: i64 = row.try_get("revision")?;
    Ok(Some(RouteScenarioRow {
        id: scenario_id as u64,
        name: row.try_get("name")?,
        description: row.try_get("description")?,
        content: content_for_revision(&mut conn, scenario_id, revision).await?,
        revision: revision.max(0) as u64,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    }))
}

pub(super) async fn insert(
    store: &PostgresStore,
    name: &str,
    description: Option<&str>,
    content: &serde_json::Value,
) -> anyhow::Result<RouteScenarioRow> {
    let mut tx = store.pool.begin().await?;
    let (id, revision, created_at, updated_at) =
        write_scenario_in_tx(&mut tx, None, name, description, content).await?;
    tx.commit().await?;
    Ok(RouteScenarioRow {
        id: id as u64,
        name: name.to_owned(),
        description: description.map(str::to_owned),
        content: content.clone(),
        revision: revision.max(0) as u64,
        created_at,
        updated_at,
    })
}

pub(super) async fn update(
    store: &PostgresStore,
    id: u64,
    name: &str,
    description: Option<&str>,
    content: &serde_json::Value,
) -> anyhow::Result<Option<RouteScenarioRow>> {
    let mut tx = store.pool.begin().await?;
    let existing =
        sqlx::query_scalar::<_, i64>("SELECT id FROM route_scenarios WHERE id=$1 FOR UPDATE")
            .bind(id as i64)
            .fetch_optional(&mut *tx)
            .await?;
    if existing.is_none() {
        tx.rollback().await?;
        return Ok(None);
    }
    let (_, revision, created_at, updated_at) =
        write_scenario_in_tx(&mut tx, Some(id as i64), name, description, content).await?;
    tx.commit().await?;
    Ok(Some(RouteScenarioRow {
        id,
        name: name.to_owned(),
        description: description.map(str::to_owned),
        content: content.clone(),
        revision: revision.max(0) as u64,
        created_at,
        updated_at,
    }))
}

pub(super) async fn delete(store: &PostgresStore, id: u64) -> anyhow::Result<bool> {
    let mut tx = store.pool.begin().await?;
    let exists =
        sqlx::query_scalar::<_, i64>("SELECT id FROM route_scenarios WHERE id=$1 FOR UPDATE")
            .bind(id as i64)
            .fetch_optional(&mut *tx)
            .await?
            .is_some();
    if !exists {
        tx.rollback().await?;
        return Ok(false);
    }
    let set_ids: Vec<i64> =
        sqlx::query_scalar("SELECT set_id FROM route_scenario_versions WHERE scenario_id=$1")
            .bind(id as i64)
            .fetch_all(&mut *tx)
            .await?;
    sqlx::query("DELETE FROM route_scenarios WHERE id=$1")
        .bind(id as i64)
        .execute(&mut *tx)
        .await?;
    if !set_ids.is_empty() {
        sqlx::query("DELETE FROM route_scenario_fields WHERE set_id=ANY($1::bigint[])")
            .bind(&set_ids)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM route_sets WHERE set_id=ANY($1::bigint[])")
            .bind(&set_ids)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(true)
}

pub(super) async fn replace_imported_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    scenarios: &[serde_json::Value],
) -> anyhow::Result<()> {
    let mut scenario_ids = Vec::with_capacity(scenarios.len());
    for value in scenarios {
        let name = value["name"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("场景缺少 name"))?;
        let description = value["description"].as_str();
        let content = value
            .get("content")
            .ok_or_else(|| anyhow::anyhow!("场景缺少 content"))?;
        let existing = sqlx::query_scalar::<_, i64>(
            "SELECT id FROM route_scenarios WHERE name=$1 ORDER BY id LIMIT 1",
        )
        .bind(name)
        .fetch_optional(&mut **tx)
        .await?;
        let (id, _, _, _) = write_scenario_in_tx(tx, existing, name, description, content).await?;
        scenario_ids.push(id);
    }

    let obsolete_set_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT v.set_id FROM route_scenario_versions v WHERE NOT (v.scenario_id = ANY($1::bigint[]))",
    )
    .bind(&scenario_ids)
    .fetch_all(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM route_scenarios WHERE NOT (id = ANY($1::bigint[]))")
        .bind(&scenario_ids)
        .execute(&mut **tx)
        .await?;
    if !obsolete_set_ids.is_empty() {
        sqlx::query("DELETE FROM route_scenario_fields WHERE set_id=ANY($1::bigint[])")
            .bind(&obsolete_set_ids)
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM route_sets WHERE set_id=ANY($1::bigint[])")
            .bind(&obsolete_set_ids)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

async fn write_scenario_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    scenario_id: Option<i64>,
    name: &str,
    description: Option<&str>,
    content: &serde_json::Value,
) -> anyhow::Result<(i64, i64, DateTime<Utc>, DateTime<Utc>)> {
    let row = if let Some(scenario_id) = scenario_id {
        let revision = sqlx::query_scalar::<_, i64>(
            "SELECT revision FROM route_scenarios WHERE id=$1 FOR UPDATE",
        )
        .bind(scenario_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| anyhow::anyhow!("route scenario {scenario_id} disappeared"))?;
        sqlx::query("UPDATE route_scenarios SET name=$2, description=$3, revision=$4, updated_at=now() WHERE id=$1 RETURNING id,revision,created_at,updated_at")
            .bind(scenario_id)
            .bind(name)
            .bind(description)
            .bind(revision + 1)
            .fetch_one(&mut **tx)
            .await?
    } else {
        sqlx::query("INSERT INTO route_scenarios (name,description) VALUES ($1,$2) RETURNING id,revision,created_at,updated_at")
            .bind(name)
            .bind(description)
            .fetch_one(&mut **tx)
            .await?
    };
    let id = row.try_get("id")?;
    let revision = row.try_get("revision")?;
    let created_at = row.try_get("created_at")?;
    let updated_at = row.try_get("updated_at")?;
    write_snapshot(tx, id, revision, content).await?;
    Ok((id, revision, created_at, updated_at))
}

async fn write_snapshot(
    tx: &mut Transaction<'_, Postgres>,
    scenario_id: i64,
    revision: i64,
    content: &serde_json::Value,
) -> anyhow::Result<()> {
    let set_id: i64 = sqlx::query_scalar("SELECT nextval('route_scenario_set_ids')")
        .fetch_one(&mut **tx)
        .await?;
    sqlx::query("INSERT INTO route_sets (set_id,kind,revision) VALUES ($1,'scenario',$2)")
        .bind(set_id)
        .bind(revision)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO route_scenario_versions (scenario_id,revision,set_id) VALUES ($1,$2,$3)",
    )
    .bind(scenario_id)
    .bind(revision)
    .bind(set_id)
    .execute(&mut **tx)
    .await?;
    let routes = routes_for_content(content)?;
    super::route_relational::persist_route_set_in_tx(
        tx,
        set_id,
        super::route_relational::RouteSetKind::Scenario,
        &routes,
    )
    .await?;
    targets::save(tx, set_id, content).await
}

#[cfg(test)]
mod tests;
