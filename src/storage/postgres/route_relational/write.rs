use super::*;

impl Relation {
    pub(super) fn same_values(&self, old: &Value, row: &Value) -> bool {
        self.columns.iter().all(|&col| {
            let (a, b) = (&old[col], &row[col]);
            // PostgreSQL can project an integral float such as 1.0 as 1.
            a == b || (a.is_f64() || b.is_f64()) && a.as_f64() == b.as_f64()
        })
    }
    pub(super) fn upsert_sql(&self) -> String {
        let name = self.name;
        let cols = [self.keys, self.columns].concat().join(",");
        let keys = self.keys.join(",");
        let mut updates = self
            .columns
            .iter()
            .map(|col| format!("{col}=EXCLUDED.{col}"))
            .collect::<Vec<_>>();
        if self.revision {
            updates.push(format!("revision={name}.revision+1"));
        }
        if self.timestamp {
            updates.push("updated_at=now()".into());
        }
        format!(
            "INSERT INTO {name} ({cols}) SELECT {cols} FROM jsonb_populate_recordset(NULL::{name}, $1) ON CONFLICT ({keys}) DO UPDATE SET {}",
            updates.join(",")
        )
    }
    pub(super) fn delete_sql(&self) -> String {
        let name = self.name;
        let condition = self
            .keys
            .iter()
            .map(|key| format!("s.{key}=d.{key}"))
            .collect::<Vec<_>>()
            .join(" AND ");
        format!(
            "DELETE FROM {name} s USING jsonb_populate_recordset(NULL::{name}, $1) d WHERE {condition}"
        )
    }
}

pub(super) async fn persist(
    tx: &mut Transaction<'_, Postgres>,
    set: i64,
    kind: RouteSetKind,
    mut old: RouteRows,
    mut next: RouteRows,
) -> anyhow::Result<RouteSetChanges> {
    let mut changes = RouteSetChanges::default();
    let mut edits = Vec::new();
    let mut deletes = Vec::new();
    let mut core_changes = BTreeSet::new();
    for table in TABLES {
        let mut before = old.tables.remove(table.name).unwrap_or_default();
        let mut updates = Vec::new();
        for (key, row) in next.tables.remove(table.name).unwrap_or_default() {
            let original = before.remove(&key);
            if original
                .as_ref()
                .is_some_and(|old| table.same_values(old, &row))
            {
                continue;
            }
            if table.name == "routes" {
                core_changes.insert(key.id);
                if original.is_none() {
                    changes.added.insert(key.id);
                }
            }
            changes.changed.insert(key.id);
            updates.push(row);
        }
        if !updates.is_empty() {
            edits.push((table, updates));
        }
        if table.name == "routes" {
            for key in before.keys() {
                changes.removed.insert(key.id, old.versions[&key.id] + 1);
            }
        } else {
            before.retain(|key, _| !changes.removed.contains_key(&key.id));
            changes.changed.extend(before.keys().map(|key| key.id));
        }
        if !before.is_empty() {
            deletes.push((table, before.into_values().collect::<Vec<_>>()));
        }
    }
    if changes.is_empty() {
        return Ok(changes);
    }
    for (table, rows) in deletes.into_iter().rev() {
        sqlx::query(&table.delete_sql())
            .bind(Value::Array(rows))
            .execute(&mut **tx)
            .await?;
    }
    for (table, rows) in edits {
        sqlx::query(&table.upsert_sql())
            .bind(Value::Array(rows))
            .execute(&mut **tx)
            .await?;
    }
    let policies_only = changes
        .changed
        .difference(&core_changes)
        .copied()
        .collect::<Vec<_>>();
    if !policies_only.is_empty() {
        sqlx::query("UPDATE routes SET revision=revision+1,updated_at=now() WHERE set_id=$1 AND route_id=ANY($2)")
            .bind(set).bind(policies_only).execute(&mut **tx).await?;
    }
    if kind == RouteSetKind::Active {
        sqlx::query("UPDATE route_sets SET revision=revision+1,updated_at=now() WHERE set_id=$1 AND kind='active'")
            .bind(set).execute(&mut **tx).await?;
    }
    Ok(changes)
}
