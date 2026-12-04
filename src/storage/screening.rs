//! Durable incidents, session holds and append-only human / AI review history.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};

#[derive(Debug, Clone)]
pub(crate) struct NewIncident {
    pub id: String,
    pub request_id: String,
    pub request_key_id: Option<String>,
    pub conversation_id: Option<String>,
    pub credential_id: Option<u64>,
    pub source: String,
    pub data: Value,
    pub raw_body: String,
}

pub(crate) async fn blocked(
    pool: &PgPool,
    key: &str,
    session: &str,
) -> anyhow::Result<Option<String>> {
    Ok(sqlx::query_scalar("SELECT incident_id FROM screening_session_blocks WHERE request_key_id=$1 AND conversation_id=$2 AND released_at IS NULL")
        .bind(key).bind(session).fetch_optional(pool).await?)
}

pub(crate) async fn record(pool: &PgPool, item: NewIncident, hold: bool) -> anyhow::Result<String> {
    let mut tx = pool.begin().await?;
    let body_hash = hex::encode(Sha256::digest(item.raw_body.as_bytes()));
    sqlx::query("INSERT INTO screening_evidence(body_sha256,raw_body)VALUES($1,$2)ON CONFLICT(body_sha256)DO NOTHING")
        .bind(&body_hash).bind(&item.raw_body).execute(&mut *tx).await?;
    // The deterministic primary key also deduplicates local incidents whose
    // credential_id is NULL (a nullable SQL unique key would not do so).
    sqlx::query("INSERT INTO screening_incidents(id,request_id,request_key_id,conversation_id,credential_id,source,data,body_sha256) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(id) DO NOTHING")
        .bind(&item.id).bind(&item.request_id).bind(&item.request_key_id).bind(&item.conversation_id)
        .bind(item.credential_id.map(|id|id as i64)).bind(&item.source).bind(&item.data).bind(&body_hash)
        .execute(&mut *tx).await?;
    if hold && let (Some(key), Some(session)) = (&item.request_key_id, &item.conversation_id) {
        sqlx::query("INSERT INTO screening_session_blocks(request_key_id,conversation_id,incident_id) VALUES($1,$2,$3) ON CONFLICT(request_key_id,conversation_id) DO UPDATE SET incident_id=EXCLUDED.incident_id,updated_at=now(),released_at=NULL,release_reason=NULL WHERE screening_session_blocks.released_at IS NOT NULL")
            .bind(key).bind(session).bind(&item.id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(item.id)
}

pub(crate) async fn list(
    pool: &PgPool,
    limit: u32,
    before: Option<&str>,
) -> anyhow::Result<Vec<Value>> {
    let rows = sqlx::query("SELECT i.id,i.request_id,i.request_key_id,i.conversation_id,i.credential_id,i.source,i.data,i.created_at::text AS created_at,c.data::jsonb->>'email' AS credential_email,c.data::jsonb->>'name' AS credential_name,b.released_at IS NULL AND b.incident_id IS NOT NULL AS session_blocked,(SELECT count(*) FROM screening_reviews r WHERE r.incident_id=i.id)::bigint AS review_count FROM screening_incidents i LEFT JOIN credentials c ON c.id=i.credential_id LEFT JOIN screening_session_blocks b ON b.request_key_id=i.request_key_id AND b.conversation_id=i.conversation_id WHERE ($2::text IS NULL OR i.id<$2) ORDER BY i.id DESC LIMIT $1")
        .bind(i64::from(limit.clamp(1,200))).bind(before).fetch_all(pool).await?;
    rows.into_iter().map(|r|Ok(json!({
        "id":r.try_get::<String,_>("id")?,"requestId":r.try_get::<String,_>("request_id")?,
        "requestKeyId":r.try_get::<Option<String>,_>("request_key_id")?,
        "conversationId":r.try_get::<Option<String>,_>("conversation_id")?,
        "credentialId":r.try_get::<Option<i64>,_>("credential_id")?,
        "credentialName":r.try_get::<Option<String>,_>("credential_name")?.or(r.try_get::<Option<String>,_>("credential_email")?),
        "source":r.try_get::<String,_>("source")?,"data":r.try_get::<Value,_>("data")?,
        "createdAt":r.try_get::<String,_>("created_at")?,
        "sessionBlocked":r.try_get::<Option<bool>,_>("session_blocked")?.unwrap_or(false),
        "reviewCount":r.try_get::<i64,_>("review_count")?,
    }))).collect()
}

pub(crate) async fn detail(pool: &PgPool, id: &str) -> anyhow::Result<Option<Value>> {
    let Some(row) = sqlx::query("SELECT i.data,e.raw_body,i.request_id,i.request_key_id,i.conversation_id,i.credential_id,i.source,i.created_at::text AS created_at,b.released_at IS NULL AND b.incident_id IS NOT NULL AS session_blocked,b.incident_id AS block_incident_id,c.disabled AS account_disabled,c.data::jsonb->'tags' AS account_tags FROM screening_incidents i JOIN screening_evidence e ON e.body_sha256=i.body_sha256 LEFT JOIN screening_session_blocks b ON b.request_key_id=i.request_key_id AND b.conversation_id=i.conversation_id LEFT JOIN credentials c ON c.id=i.credential_id WHERE i.id=$1")
        .bind(id).fetch_optional(pool).await? else {return Ok(None)};
    let reviews = sqlx::query("SELECT actor,verdict,note,created_at::text AS created_at FROM screening_reviews WHERE incident_id=$1 ORDER BY id")
        .bind(id).fetch_all(pool).await?.into_iter().map(|r|Ok(json!({"actor":r.try_get::<String,_>("actor")?,"verdict":r.try_get::<String,_>("verdict")?,"note":r.try_get::<String,_>("note")?,"at":r.try_get::<String,_>("created_at")?}))).collect::<anyhow::Result<Vec<Value>>>()?;
    Ok(Some(
        json!({"id":id,"data":row.try_get::<Value,_>("data")?,"rawBody":row.try_get::<String,_>("raw_body")?,
        "requestId":row.try_get::<String,_>("request_id")?,"requestKeyId":row.try_get::<Option<String>,_>("request_key_id")?,
        "conversationId":row.try_get::<Option<String>,_>("conversation_id")?,"credentialId":row.try_get::<Option<i64>,_>("credential_id")?,
        "source":row.try_get::<String,_>("source")?,"createdAt":row.try_get::<String,_>("created_at")?,"reviews":reviews,
        "sessionBlocked":row.try_get::<Option<bool>,_>("session_blocked")?.unwrap_or(false),
        "blockIncidentId":row.try_get::<Option<String>,_>("block_incident_id")?,
        "accountDisabled":row.try_get::<Option<bool>,_>("account_disabled")?,"accountTags":row.try_get::<Option<Value>,_>("account_tags")?}),
    ))
}

pub(crate) async fn review(
    pool: &PgPool,
    id: &str,
    actor: &str,
    verdict: &str,
    note: &str,
    reference: Option<&str>,
) -> anyhow::Result<()> {
    anyhow::ensure!(matches!(actor, "human" | "ai"), "审核者必须是human或ai");
    anyhow::ensure!(
        matches!(verdict, "confirm" | "false_positive" | "uncertain"),
        "审核结论无效"
    );
    anyhow::ensure!(
        !note.trim().is_empty() && note.len() <= 16384,
        "审核意见为空或过长"
    );
    sqlx::query(
        "INSERT INTO screening_reviews(incident_id,actor,verdict,note,reference) VALUES($1,$2,$3,$4,$5) ON CONFLICT(reference) DO NOTHING",
    )
    .bind(id)
    .bind(actor)
    .bind(verdict)
    .bind(note)
    .bind(reference)
    .execute(pool)
    .await?;
    Ok(())
}

pub(crate) async fn release(pool: &PgPool, id: &str, note: &str) -> anyhow::Result<bool> {
    anyhow::ensure!(
        !note.trim().is_empty() && note.len() <= 4096,
        "解封原因为空或过长"
    );
    let mut tx = pool.begin().await?;
    let changed=sqlx::query("UPDATE screening_session_blocks SET released_at=now(),updated_at=now(),release_reason=$2 WHERE incident_id=$1 AND released_at IS NULL")
        .bind(id).bind(note).execute(&mut *tx).await?.rows_affected()>0;
    if changed {
        sqlx::query("INSERT INTO screening_reviews(incident_id,actor,verdict,note)VALUES($1,'human','release',$2)")
            .bind(id).bind(note).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(changed)
}

pub(crate) async fn tag_selected_model(pool: &PgPool, id: u64) -> anyhow::Result<bool> {
    tag_upstream_risk(pool, id, "上游selected-model拒答").await
}

pub(crate) async fn tag_upstream_risk(pool: &PgPool, id: u64, tag: &str) -> anyhow::Result<bool> {
    anyhow::ensure!(
        matches!(tag, "上游selected-model拒答" | "上游模型访问受限"),
        "未知风控标签"
    );
    // Older rows can contain JSON null, which SQL COALESCE does not replace.
    let result=sqlx::query("UPDATE credentials SET data=jsonb_set(data::jsonb,'{tags}',(CASE WHEN jsonb_typeof(data::jsonb->'tags')='array' THEN data::jsonb->'tags' ELSE '[]'::jsonb END)||to_jsonb($2::text)),revision=revision+1,updated_at=now() WHERE id=$1 AND deleted_at IS NULL AND NOT (CASE WHEN jsonb_typeof(data::jsonb->'tags')='array' THEN data::jsonb->'tags' ELSE '[]'::jsonb END)?$2 AND jsonb_array_length(CASE WHEN jsonb_typeof(data::jsonb->'tags')='array' THEN data::jsonb->'tags' ELSE '[]'::jsonb END)<32")
        .bind(id as i64).bind(tag).execute(pool).await?;
    Ok(result.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn screening_account_tag_preserves_legacy_null_and_existing_tags() {
        let Some(url) = crate::storage::integration_test_url("KIRO_RS_TEST_POSTGRES_URL") else {
            return;
        };
        let mut config = crate::model::config::Config::default();
        config.postgres.url = Some(url);
        let store = crate::storage::postgres::PostgresStore::connect_test(&config)
            .await
            .unwrap();
        for (id, data) in [
            (41, json!({"tags":null,"name":"旧账号"})),
            (42, json!({"tags":["原有标签"],"name":"旧账号"})),
            (43, json!({"name":"旧账号"})),
        ] {
            sqlx::query("INSERT INTO credentials(id,data)VALUES($1,$2)")
                .bind(id as i64)
                .bind(&data)
                .execute(store.pool())
                .await
                .unwrap();
            assert!(tag_selected_model(store.pool(), id).await.unwrap());
            assert!(!tag_selected_model(store.pool(), id).await.unwrap());
            let actual: Value =
                sqlx::query_scalar("SELECT data->'tags' FROM credentials WHERE id=$1")
                    .bind(id as i64)
                    .fetch_one(store.pool())
                    .await
                    .unwrap();
            assert_eq!(
                actual,
                if id == 42 {
                    json!(["原有标签", "上游selected-model拒答"])
                } else {
                    json!(["上游selected-model拒答"])
                }
            );
            let name: String =
                sqlx::query_scalar("SELECT data->>'name' FROM credentials WHERE id=$1")
                    .bind(id as i64)
                    .fetch_one(store.pool())
                    .await
                    .unwrap();
            assert_eq!(name, data["name"].as_str().unwrap());
        }
        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn screening_postgres_holds_survive_contexts_preserve_evidence_and_require_manual_release()
     {
        let Some(url) = crate::storage::integration_test_url("KIRO_RS_TEST_POSTGRES_URL") else {
            return;
        };
        let mut config = crate::model::config::Config::default();
        config.postgres.url = Some(url);
        config.postgres.max_connections = 2;
        let store = crate::storage::postgres::PostgresStore::connect_test(&config)
            .await
            .unwrap();
        let pool = store.pool();
        let base = NewIncident {
            id: "inc_100_old".into(),
            request_id: "req_test_a".into(),
            request_key_id: Some("key-a".into()),
            conversation_id: Some("0b4445e1-f5be-49e1-87ce-62bbc28ad705".into()),
            credential_id: Some(42),
            source: "upstream_refusal".into(),
            data: json!({"upstreamRefusal":{"stopReason":"CONTENT_FILTERED","stopDetails":{"refusal":{"category":"CYBER"}}}}),
            raw_body: r#"{"messages":[{"role":"user","content":"fixture 原始会话"}]}"#.into(),
        };
        record(pool, base.clone(), true).await.unwrap();
        record(pool, base.clone(), true).await.unwrap();
        let key = base.request_key_id.as_deref().unwrap();
        let session = base.conversation_id.as_deref().unwrap();
        assert_eq!(
            blocked(pool, key, session).await.unwrap(),
            Some(base.id.clone())
        );
        assert_eq!(
            blocked(&pool.clone(), "other-key", session).await.unwrap(),
            None
        );
        assert_eq!(list(pool, 50, None).await.unwrap().len(), 1);
        assert_eq!(
            detail(pool, &base.id).await.unwrap().unwrap()["rawBody"],
            base.raw_body
        );
        review(
            pool,
            &base.id,
            "ai",
            "false_positive",
            "需要人工复核，不自动解封",
            Some("model-run-fixture"),
        )
        .await
        .unwrap();
        review(
            pool,
            &base.id,
            "ai",
            "false_positive",
            "相同回写幂等，不新增第二次审核",
            Some("model-run-fixture"),
        )
        .await
        .unwrap();
        review(
            pool,
            &base.id,
            "human",
            "uncertain",
            "保留封禁等待复核",
            None,
        )
        .await
        .unwrap();
        assert!(blocked(pool, key, session).await.unwrap().is_some());
        assert!(release(pool, &base.id, "").await.is_err());
        assert!(
            release(pool, &base.id, "人工核对原文后允许恢复")
                .await
                .unwrap()
        );
        assert_eq!(blocked(pool, key, session).await.unwrap(), None);
        let next = NewIncident {
            id: "inc_200_new".into(),
            request_id: "req_test_b".into(),
            ..base.clone()
        };
        record(pool, next.clone(), true).await.unwrap();
        assert!(
            !release(pool, &base.id, "旧审核不能解除新封禁")
                .await
                .unwrap()
        );
        assert_eq!(blocked(pool, key, session).await.unwrap(), Some(next.id));
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM screening_evidence")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        let missing = NewIncident {
            id: "inc_300_missing".into(),
            request_id: "req_test_c".into(),
            conversation_id: None,
            ..base.clone()
        };
        record(pool, missing, true).await.unwrap();
        let item = detail(pool, &base.id).await.unwrap().unwrap();
        assert_eq!(item["reviews"].as_array().unwrap().len(), 3);
        store.drop_test_schema().await.unwrap();
    }
}
