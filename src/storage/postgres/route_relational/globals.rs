//! Global domains have fixed columns. JSON values here are transient SQL projections.
use super::*;
mod codec;
mod tables;
use tables::{GLOBAL, SINGLETONS, TEMPLATES};

#[derive(Default)]
struct Settings(BTreeMap<&'static str, BTreeMap<Vec<String>, Value>>);

fn relation(name: &str) -> &'static Relation {
    GLOBAL
        .iter()
        .find(|t| t.name == name)
        .expect("registered global relation")
}

impl Settings {
    fn add(&mut self, name: &str, row: Value) -> anyhow::Result<()> {
        let table = relation(name);
        let key = table.keys.iter().map(|&col| row[col].to_string()).collect();
        let old = self.0.entry(table.name).or_default().insert(key, row);
        anyhow::ensure!(old.is_none(), "duplicate row in {}", table.name);
        Ok(())
    }

    fn rows(&self, name: &str) -> impl Iterator<Item = &Value> {
        self.0.get(name).into_iter().flat_map(|rows| rows.values())
    }

    fn ordered(&self, name: &str) -> Vec<&Value> {
        let mut rows = self.rows(name).collect::<Vec<_>>();
        rows.sort_by_key(|row| (row["position"].as_i64(), row["ordinal"].as_i64()));
        rows
    }

    async fn load(conn: &mut PgConnection) -> anyhow::Result<Self> {
        static SQL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let sql = SQL.get_or_init(|| {
            GLOBAL
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    format!(
                        "SELECT {i}::integer, to_jsonb(r) - 'revision' FROM {} r",
                        t.name
                    )
                })
                .collect::<Vec<_>>()
                .join(" UNION ALL ")
        });
        let mut result = Self::default();
        for (idx, row) in sqlx::query_as::<_, (i32, Value)>(sql)
            .fetch_all(conn)
            .await?
        {
            result.add(GLOBAL[idx as usize].name, row)?;
        }
        Ok(result)
    }
}

pub(in crate::storage::postgres) async fn read(
    conn: &mut PgConnection,
) -> anyhow::Result<Option<Value>> {
    let data = Settings::load(conn).await?;
    if data.0.is_empty() {
        return Ok(None);
    }
    Ok(Some(codec::decode(&data)?))
}

pub(in crate::storage::postgres) async fn save(
    tx: &mut Transaction<'_, Postgres>,
    config: &Config,
) -> anyhow::Result<bool> {
    let mut next = codec::encode(config)?;
    let mut old = Settings::load(&mut **tx).await?;
    let mut changed = false;
    for table in GLOBAL {
        let mut before = old.0.remove(table.name).unwrap_or_default();
        let updates = next
            .0
            .remove(table.name)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(key, row)| {
                let original = before.remove(&key);
                (!original
                    .as_ref()
                    .is_some_and(|old| table.same_values(old, &row)))
                .then_some(row)
            })
            .collect::<Vec<_>>();
        if !before.is_empty() {
            sqlx::query(&table.delete_sql())
                .bind(Value::Array(before.into_values().collect()))
                .execute(&mut **tx)
                .await?;
            changed = true;
        }
        if !updates.is_empty() {
            sqlx::query(&table.upsert_sql())
                .bind(Value::Array(updates))
                .execute(&mut **tx)
                .await?;
            changed = true;
        }
    }
    Ok(changed)
}
