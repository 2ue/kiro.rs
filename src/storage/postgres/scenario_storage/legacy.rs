//! Read-only compatibility with the transitional field-path format.
use super::*;

#[derive(Clone, Debug, PartialEq)]
struct ScenarioField {
    path: String,
    kind: String,
    boolean_value: Option<bool>,
    integer_value: Option<i64>,
    numeric_value: Option<String>,
    text_value: Option<String>,
}

impl ScenarioField {
    #[cfg(test)]
    fn from_value(path: String, value: &serde_json::Value) -> Self {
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
        Self {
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
                    .ok_or_else(|| anyhow::anyhow!("missing scenario boolean at {}", self.path))?,
            ),
            "integer" => {
                serde_json::json!(self.integer_value.ok_or_else(|| {
                    anyhow::anyhow!("missing scenario integer at {}", self.path)
                })?)
            }
            "numeric" => serde_json::from_str(
                self.numeric_value
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("missing scenario numeric at {}", self.path))?,
            )?,
            "text" => serde_json::Value::String(
                self.text_value
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("missing scenario text at {}", self.path))?,
            ),
            "array" => serde_json::Value::Array(Vec::new()),
            "object" => serde_json::Value::Object(serde_json::Map::new()),
            kind => anyhow::bail!("unknown scenario value kind {kind}"),
        })
    }
}

#[cfg(test)]
fn escape_pointer(value: &str) -> String {
    value.replace('~', "~0").replace('/', "~1")
}

#[cfg(test)]
fn collect_fields(path: &str, value: &serde_json::Value, rows: &mut Vec<ScenarioField>) {
    let marker = match value {
        serde_json::Value::Object(_) => serde_json::json!({}),
        serde_json::Value::Array(_) => serde_json::json!([]),
        _ => value.clone(),
    };
    rows.push(ScenarioField::from_value(path.to_owned(), &marker));
    match value {
        serde_json::Value::Object(fields) => {
            for (key, child) in fields {
                collect_fields(&format!("{path}/{}", escape_pointer(key)), child, rows);
            }
        }
        serde_json::Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                collect_fields(&format!("{path}/{index}"), child, rows);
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
        .ok_or_else(|| anyhow::anyhow!("invalid scenario field path"))?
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
                current = fields.entry(part.clone()).or_insert_with(|| {
                    if next_is_index {
                        serde_json::json!([])
                    } else {
                        serde_json::json!({})
                    }
                });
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
            _ => anyhow::bail!("scenario field parent is scalar at {path}"),
        }
    }
    Ok(())
}

pub(super) async fn decode_content(
    conn: &mut PgConnection,
    set_id: i64,
) -> anyhow::Result<Option<serde_json::Value>> {
    let rows = sqlx::query("SELECT field_path, value_kind, boolean_value, integer_value, numeric_value, text_value FROM route_scenario_fields WHERE set_id=$1 ORDER BY length(field_path), field_path")
        .bind(set_id).fetch_all(&mut *conn).await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let fields = rows
        .into_iter()
        .map(|row| {
            Ok(ScenarioField {
                path: row.try_get("field_path")?,
                kind: row.try_get("value_kind")?,
                boolean_value: row.try_get("boolean_value")?,
                integer_value: row.try_get("integer_value")?,
                numeric_value: row.try_get("numeric_value")?,
                text_value: row.try_get("text_value")?,
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let mut content = decode_fields(fields)?;
    // Standalone platform migrations can still supply embedded legacy routes.
    if content["routes"].as_array().is_some_and(Vec::is_empty) {
        content["routes"] =
            serde_json::to_value(super::route_relational::load_routes(conn, set_id).await?)?;
    }
    Ok(Some(content))
}

fn decode_fields(fields: Vec<ScenarioField>) -> anyhow::Result<serde_json::Value> {
    let mut root = serde_json::Value::Null;
    for field in fields {
        let value = field.to_value()?;
        if field.path.is_empty() {
            root = value;
        } else {
            insert_path(&mut root, &field.path, value)?;
        }
    }
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_scenario_fields_round_trip_scalars_and_empty_collections() {
        let value = serde_json::json!({
            "enabled": false,
            "attempts": 0,
            "ratio": 0.1234567890123456789,
            "nullable": null,
            "emptyArray": [],
            "emptyObject": {},
            "array": ["one", 2]
        });
        let mut fields = Vec::new();
        collect_fields("", &value, &mut fields);
        assert_eq!(decode_fields(fields.clone()).unwrap(), value);
        assert_eq!(fields[0].kind, "object");
        assert!(fields.iter().any(|field| field.kind == "boolean"));
        assert!(fields.iter().any(|field| field.kind == "integer"));
        assert!(fields.iter().any(|field| field.kind == "numeric"));
        assert!(fields.iter().any(|field| field.kind == "null"));
        assert_eq!(
            fields.iter().filter(|field| field.kind == "array").count(),
            2
        );
        assert_eq!(
            fields.iter().filter(|field| field.kind == "object").count(),
            2
        );
    }
}
