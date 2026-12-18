use super::*;

const OWNER_GLOBAL: &str = "global";
use super::route_relational::{self, ACTIVE_ROUTE_SET_ID, RouteSetKind};

#[derive(Clone, Debug, PartialEq)]
struct FieldRow {
    owner_kind: String,
    owner_id: i64,
    path: String,
    kind: String,
    boolean_value: Option<bool>,
    integer_value: Option<i64>,
    numeric_value: Option<String>,
    text_value: Option<String>,
}

impl FieldRow {
    #[cfg(test)]
    fn from_value(
        owner_kind: &str,
        owner_id: i64,
        position: i32,
        path: String,
        value: &serde_json::Value,
    ) -> Self {
        let (kind, boolean_value, integer_value, numeric_value, text_value) = match value {
            serde_json::Value::Null => ("null", None, None, None, None),
            serde_json::Value::Bool(value) => ("boolean", Some(*value), None, None, None),
            serde_json::Value::Number(value) => match value.as_i64() {
                Some(value) => ("integer", None, Some(value), None, None),
                None => ("numeric", None, None, Some(value.to_string()), None),
            },
            serde_json::Value::String(value) => ("text", None, None, None, Some(value.clone())),
            serde_json::Value::Array(_) => ("array", None, None, None, None),
            serde_json::Value::Object(_) => ("object", None, None, None, None),
        };
        let _ = position;
        Self {
            owner_kind: owner_kind.into(),
            owner_id,
            path,
            kind: kind.into(),
            boolean_value,
            integer_value,
            numeric_value,
            text_value,
        }
    }

    fn to_value(&self) -> anyhow::Result<serde_json::Value> {
        Ok(match self.kind.as_str() {
            "null" => serde_json::Value::Null,
            "boolean" => serde_json::Value::Bool(
                self.boolean_value
                    .ok_or_else(|| anyhow::anyhow!("missing boolean at {}", self.path))?,
            ),
            "integer" => serde_json::json!(
                self.integer_value
                    .ok_or_else(|| anyhow::anyhow!("missing integer at {}", self.path))?
            ),
            "numeric" => serde_json::from_str(
                self.numeric_value
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("missing numeric at {}", self.path))?,
            )?,
            "text" => serde_json::Value::String(
                self.text_value
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("missing text at {}", self.path))?,
            ),
            "array" => serde_json::Value::Array(Vec::new()),
            "object" => serde_json::Value::Object(serde_json::Map::new()),
            kind => anyhow::bail!("unknown configuration value kind {kind}"),
        })
    }
}

#[cfg(test)]
fn escape_pointer(value: &str) -> String {
    value.replace('~', "~0").replace('/', "~1")
}

#[cfg(test)]
fn collect_fields(
    owner_kind: &str,
    owner_id: i64,
    position: i32,
    path: &str,
    value: &serde_json::Value,
    rows: &mut Vec<FieldRow>,
) {
    rows.push(FieldRow::from_value(
        owner_kind,
        owner_id,
        position,
        path.to_owned(),
        value,
    ));
    match value {
        serde_json::Value::Object(fields) => {
            for (key, value) in fields {
                collect_fields(
                    owner_kind,
                    owner_id,
                    position,
                    &format!("{path}/{}", escape_pointer(key)),
                    value,
                    rows,
                );
            }
        }
        serde_json::Value::Array(items) => {
            for (index, value) in items.iter().enumerate() {
                collect_fields(
                    owner_kind,
                    owner_id,
                    position,
                    &format!("{path}/{index}"),
                    value,
                    rows,
                );
            }
        }
        _ => {}
    }
}

fn insert_path(
    root: &mut serde_json::Value,
    path: &str,
    value: serde_json::Value,
) -> anyhow::Result<()> {
    let parts = path
        .strip_prefix('/')
        .ok_or_else(|| anyhow::anyhow!("invalid configuration field path"))?
        .split('/')
        .map(|part| part.replace("~1", "/").replace("~0", "~"))
        .collect::<Vec<_>>();
    let mut current = root;
    for (index, part) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        let next_is_index = parts
            .get(index + 1)
            .is_some_and(|next| next.parse::<usize>().is_ok());
        match current {
            serde_json::Value::Object(fields) => {
                if last {
                    fields.insert(part.clone(), value);
                    return Ok(());
                }
                let child = fields.entry(part.clone()).or_insert_with(|| {
                    if next_is_index {
                        serde_json::json!([])
                    } else {
                        serde_json::json!({})
                    }
                });
                current = child;
            }
            serde_json::Value::Array(items) => {
                let item_index = part.parse::<usize>()?;
                if items.len() <= item_index {
                    items.resize(item_index + 1, serde_json::Value::Null);
                }
                if last {
                    items[item_index] = value;
                    return Ok(());
                }
                if items[item_index].is_null() {
                    items[item_index] = if next_is_index {
                        serde_json::json!([])
                    } else {
                        serde_json::json!({})
                    };
                }
                current = &mut items[item_index];
            }
            _ => anyhow::bail!("configuration field parent is scalar at {path}"),
        }
    }
    Ok(())
}

fn decode_fields(rows: Vec<FieldRow>) -> anyhow::Result<serde_json::Value> {
    let mut root = serde_json::Value::Null;
    for row in rows {
        let value = row.to_value()?;
        if row.path.is_empty() {
            root = value;
        } else {
            insert_path(&mut root, &row.path, value)?;
        }
    }
    Ok(root)
}

async fn read_rows(
    conn: &mut PgConnection,
    owner_kind: &str,
    owner_id: i64,
) -> anyhow::Result<Vec<FieldRow>> {
    let rows = sqlx::query("SELECT owner_kind, owner_id, field_path, value_kind, boolean_value, integer_value, numeric_value, text_value FROM configuration_fields WHERE owner_kind=$1 AND owner_id=$2 ORDER BY cardinality(string_to_array(field_path, '/')), field_path")
        .bind(owner_kind).bind(owner_id).fetch_all(&mut *conn).await?;
    rows.into_iter()
        .map(|row| {
            Ok(FieldRow {
                owner_kind: row.try_get("owner_kind")?,
                owner_id: row.try_get("owner_id")?,
                path: row.try_get("field_path")?,
                kind: row.try_get("value_kind")?,
                boolean_value: row.try_get("boolean_value")?,
                integer_value: row.try_get("integer_value")?,
                numeric_value: row.try_get("numeric_value")?,
                text_value: row.try_get("text_value")?,
            })
        })
        .collect()
}

pub(super) async fn upgrade_fields(tx: &mut Transaction<'_, Postgres>) -> anyhow::Result<()> {
    let global = read_rows(&mut **tx, OWNER_GLOBAL, 0).await?;
    if global.is_empty() {
        return Ok(());
    }
    let mut value = decode_fields(global)?;
    let core = route_relational::load_routes(&mut **tx, ACTIVE_ROUTE_SET_ID).await?;
    let mut routes = std::collections::BTreeMap::new();
    for (position, route) in core.into_iter().enumerate() {
        routes.insert(i32::try_from(position)?, serde_json::to_value(route)?);
    }
    for (id,pos) in sqlx::query_as::<_,(i64,i32)>("SELECT owner_id,position FROM configuration_resources WHERE owner_kind='route' ORDER BY position").fetch_all(&mut **tx).await? {
        let fields=decode_fields(read_rows(&mut **tx,"route",id).await?)?;
        let dest=routes.entry(pos).or_insert_with(||serde_json::json!({}));
        dest.as_object_mut().unwrap().extend(fields.as_object().ok_or_else(||anyhow::anyhow!("invalid stored route {id}"))?.clone());
    }
    value["routes"] = serde_json::Value::Array(routes.into_values().collect());
    let config: Config = serde_json::from_value(value)?;
    config
        .routes
        .validate_with_config(&config)
        .map_err(anyhow::Error::msg)?;
    save_config_in_tx(tx, &config).await?;
    sqlx::query("DELETE FROM configuration_resources")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(super) async fn save_config_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    config: &Config,
) -> anyhow::Result<i64> {
    persist_config_in_tx(tx, config, false).await
}

pub(super) async fn replace_config_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    config: &Config,
) -> anyhow::Result<i64> {
    persist_config_in_tx(tx, config, true).await
}

async fn persist_config_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    config: &Config,
    replacement: bool,
) -> anyhow::Result<i64> {
    let current = lock_revision(
        tx,
        if replacement {
            None
        } else {
            config.storage_revision
        },
    )
    .await?;
    let routes = config.routes.clone().assign_route_ids();
    let changes = route_relational::persist_route_set_in_tx(
        tx,
        ACTIVE_ROUTE_SET_ID,
        RouteSetKind::Active,
        &routes,
    )
    .await?;
    let global_changed = route_relational::globals::save(tx, config).await?;
    if !global_changed && changes.is_empty() && !replacement {
        return Ok(current);
    }
    publish(tx, changes, global_changed || replacement).await
}

pub(super) async fn lock_revision(
    tx: &mut Transaction<'_, Postgres>,
    expected: Option<i64>,
) -> anyhow::Result<i64> {
    let current: i64 = sqlx::query_scalar(
        "SELECT revision FROM configuration_storage_state WHERE singleton FOR UPDATE",
    )
    .fetch_one(&mut **tx)
    .await?;
    if expected.is_some_and(|v| v != current) {
        return Err(crate::config::runtime::ConfigConflict.into());
    }
    Ok(current)
}

pub(super) async fn save_routes_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    expected: i64,
    previous: &crate::config::RoutesConfig,
    next: &crate::config::RoutesConfig,
) -> anyhow::Result<i64> {
    lock_revision(tx, Some(expected)).await?;
    let changes = route_relational::persist_edits(tx, previous, next).await?;
    if changes.is_empty() {
        return Ok(expected);
    }
    publish(tx, changes, false).await
}

async fn publish(
    tx: &mut Transaction<'_, Postgres>,
    changes: route_relational::RouteSetChanges,
    include_global: bool,
) -> anyhow::Result<i64> {
    let revision: i64 = sqlx::query_scalar("UPDATE configuration_storage_state SET migrated=true, revision=GREATEST(revision, COALESCE((SELECT version FROM runtime_config WHERE id='default'), 0))+1, updated_at=now() WHERE singleton=true RETURNING revision")
        .fetch_one(&mut **tx).await?;
    sqlx::query("INSERT INTO runtime_config (id,config,version) VALUES ('default',NULL,$1) ON CONFLICT (id) DO UPDATE SET config=NULL, version=EXCLUDED.version, updated_at=now()")
        .bind(revision).execute(&mut **tx).await?;
    if include_global {
        sqlx::query(
            "WITH edit AS (
                INSERT INTO config_changes (generation,resource_type,resource_id,operation,resource_revision)
                VALUES ($1,'global',0,'update',$1) RETURNING *
             )
             INSERT INTO admin_audit_logs
             (actor,action,object_type,object_id,success,resource_revision,config_generation,structured_version)
             SELECT 'storage','global.update',resource_type,resource_id::text,true,resource_revision,generation,1 FROM edit"
        ).bind(revision).execute(&mut **tx).await?;
    }
    route_relational::record_changes(tx, revision, changes).await?;
    Ok(revision)
}

pub(super) async fn load_config_value_in_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> anyhow::Result<Option<serde_json::Value>> {
    let Some(mut value) = route_relational::globals::read(&mut **tx).await? else {
        return Ok(None);
    };
    value["routes"] =
        serde_json::to_value(route_relational::load_routes(&mut **tx, ACTIVE_ROUTE_SET_ID).await?)?;
    Ok(Some(value))
}

pub(super) async fn load_config(store: &PostgresStore) -> anyhow::Result<Option<Config>> {
    load_if_changed(store, None).await
}

pub(super) async fn load_if_changed(
    store: &PostgresStore,
    previous_revision: Option<i64>,
) -> anyhow::Result<Option<Config>> {
    let mut tx = store.pool.begin().await?;
    let (migrated, mut revision): (bool, i64) = sqlx::query_as(
        "SELECT migrated,revision FROM configuration_storage_state WHERE singleton FOR SHARE",
    )
    .fetch_one(&mut *tx)
    .await?;
    if migrated && previous_revision == Some(revision) {
        tx.commit().await?;
        return Ok(None);
    }
    let mut value = load_config_value_in_tx(&mut tx).await?;
    if value.is_none() && !migrated {
        // Recheck under an exclusive lock before bootstrapping a legacy database.
        tx.rollback().await?;
        tx = store.pool.begin().await?;
        revision = sqlx::query_scalar(
            "SELECT revision FROM configuration_storage_state WHERE singleton FOR UPDATE",
        )
        .fetch_one(&mut *tx)
        .await?;
        value = load_config_value_in_tx(&mut tx).await?;
        if value.is_none() {
            let legacy: Option<serde_json::Value> =
                sqlx::query_scalar("SELECT config FROM runtime_config WHERE id='default'")
                    .fetch_optional(&mut *tx)
                    .await?
                    .flatten();
            if let Some(mut legacy) = legacy.filter(|v| !v.is_null()) {
                crate::config::routes::migrate_path_overrides_to_routes(&mut legacy);
                let config: Config = serde_json::from_value(legacy)?;
                config
                    .routes
                    .validate_with_config(&config)
                    .map_err(anyhow::Error::msg)?;
                revision = save_config_in_tx(&mut tx, &config).await?;
                value = load_config_value_in_tx(&mut tx).await?;
            }
        }
    }
    tx.commit().await?;
    let Some(value) = value else { return Ok(None) };
    let mut config: Config = serde_json::from_value(value)?;
    config.storage_revision = Some(revision);
    config.set_config_path_for_runtime(None);
    Ok(Some(config))
}

#[cfg(test)]
#[path = "configuration_fields_tests.rs"]
mod tests;
