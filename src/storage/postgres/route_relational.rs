use super::*;
use crate::config::routes::{RouteConfig, RoutesConfig};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

mod codec;
pub(super) mod globals;
mod policies;
mod tables;
mod write;
use tables::TABLES;

pub(super) const ACTIVE_ROUTE_SET_ID: i64 = 1;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum RouteSetKind {
    Active,
    Scenario,
}

#[derive(Default)]
pub(super) struct RouteSetChanges {
    pub changed: BTreeSet<i64>,
    pub added: BTreeSet<i64>,
    pub removed: BTreeMap<i64, i64>,
}

impl RouteSetChanges {
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.removed.is_empty()
    }
}

struct Relation {
    name: &'static str,
    keys: &'static [&'static str],
    columns: &'static [&'static str],
    revision: bool,
    timestamp: bool,
}

#[derive(Eq, PartialEq, Ord, PartialOrd)]
struct RowKey {
    id: i64,
    position: i64,
    scope: String,
    field: String,
}

type Rows = BTreeMap<RowKey, Value>;

#[derive(Default)]
struct RouteRows {
    tables: BTreeMap<&'static str, Rows>,
    versions: BTreeMap<i64, i64>,
}

impl RouteRows {
    fn add(&mut self, table: &Relation, row: Value) -> anyhow::Result<()> {
        let id = row["route_id"]
            .as_i64()
            .ok_or_else(|| anyhow::anyhow!("invalid route ID"))?;
        let text_key = |idx| {
            table
                .keys
                .get(idx)
                .and_then(|key: &&str| row[*key].as_str())
                .unwrap_or_default()
                .to_owned()
        };
        let key = RowKey {
            id,
            position: if table.name == "routes" {
                0
            } else {
                row["position"].as_i64().unwrap_or_default()
            },
            scope: text_key(2),
            field: text_key(3),
        };
        anyhow::ensure!(
            self.tables
                .entry(table.name)
                .or_default()
                .insert(key, row)
                .is_none(),
            "duplicate row in {} for route {id}",
            table.name
        );
        Ok(())
    }

    async fn load(conn: &mut PgConnection, set: i64) -> anyhow::Result<Self> {
        // UNION projects each table independently so joining multiple collections never multiplies rows.
        static PROJECTION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let query = PROJECTION.get_or_init(|| TABLES.iter().enumerate().map(|(idx, t)| {
            format!("SELECT {idx}::int AS relation, to_jsonb(r) AS fields FROM {} r WHERE set_id=$1", t.name)
        }).collect::<Vec<_>>().join(" UNION ALL "));
        let mut rows = Self::default();
        for row in sqlx::query(query).bind(set).fetch_all(conn).await? {
            let table = &TABLES[row.try_get::<i32, _>("relation")? as usize];
            let mut value: Value = row.try_get("fields")?;
            if table.name == "routes" {
                rows.versions.insert(
                    value["route_id"].as_i64().unwrap(),
                    value["revision"].as_i64().unwrap(),
                );
            }
            let fields = value.as_object_mut().unwrap();
            fields.remove("revision");
            fields.remove("updated_at");
            rows.add(table, value)?;
        }
        Ok(rows)
    }
}

pub(super) async fn persist_route_set_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    set: i64,
    kind: RouteSetKind,
    routes: &RoutesConfig,
) -> anyhow::Result<RouteSetChanges> {
    let previous = RouteRows::load(&mut **tx, set).await?;
    let next = codec::encode(set, routes.routes.iter().enumerate())?;
    write::persist(tx, set, kind, previous, next).await
}

pub(super) async fn persist_edits(
    tx: &mut Transaction<'_, Postgres>,
    previous: &RoutesConfig,
    next: &RoutesConfig,
) -> anyhow::Result<RouteSetChanges> {
    let set = ACTIVE_ROUTE_SET_ID;
    let kind = RouteSetKind::Active;
    // The generation lock validates the in-memory base. Structural changes
    // also need persisted revisions for deletion notices.
    if !previous
        .routes
        .iter()
        .map(|r| r.id)
        .eq(next.routes.iter().map(|r| r.id))
    {
        return persist_route_set_in_tx(tx, set, kind, next).await;
    }
    let edits = previous
        .routes
        .iter()
        .zip(&next.routes)
        .enumerate()
        .filter(|(_, (a, b))| a != b);
    let old = codec::encode(set, edits.clone().map(|(pos, (a, _))| (pos, a)))?;
    let new = codec::encode(set, edits.map(|(pos, (_, b))| (pos, b)))?;
    write::persist(tx, set, kind, old, new).await
}

pub(super) async fn load_routes(
    conn: &mut PgConnection,
    set: i64,
) -> anyhow::Result<Vec<RouteConfig>> {
    codec::decode(RouteRows::load(conn, set).await?)
}

pub(super) async fn record_changes(
    tx: &mut Transaction<'_, Postgres>,
    generation: i64,
    changes: RouteSetChanges,
) -> anyhow::Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let ids = changes.changed.into_iter().collect::<Vec<_>>();
    let added = changes.added.into_iter().collect::<Vec<_>>();
    let (removed, versions): (Vec<_>, Vec<_>) = changes.removed.into_iter().unzip();
    sqlx::query(r#"
        WITH edits AS (
            INSERT INTO config_changes (generation, resource_type, resource_id, operation, resource_revision)
            SELECT $1,'route',route_id,CASE WHEN route_id=ANY($3) THEN 'insert' ELSE 'update' END,revision
            FROM routes WHERE set_id=1 AND route_id=ANY($2)
            UNION ALL SELECT $1,'route',id,'delete',ver FROM unnest($4::bigint[],$5::bigint[]) d(id,ver)
            RETURNING *
        )
        INSERT INTO admin_audit_logs
            (actor,action,object_type,object_id,success,resource_revision,config_generation,structured_version)
        SELECT 'storage','route.'||operation,resource_type,resource_id::text,true,resource_revision,generation,1 FROM edits
    "#).bind(generation).bind(ids).bind(added).bind(removed).bind(versions).execute(&mut **tx).await?;
    Ok(())
}
