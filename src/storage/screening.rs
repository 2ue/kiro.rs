//! Durable incidents, session holds and append-only human / AI review history.
use crate::model::request_screening::HistoryReview;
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

pub(crate) async fn blocked_prefix(
    pool: &PgPool,
    key: &str,
    prefixes: &[String],
) -> anyhow::Result<Option<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT conversation_id,incident_id FROM screening_session_blocks
         WHERE request_key_id=$1 AND conversation_id=ANY($2) AND released_at IS NULL
         ORDER BY array_position($2,conversation_id) DESC LIMIT 1",
    )
    .bind(key)
    .bind(prefixes)
    .fetch_optional(pool)
    .await?)
}

/// Count a request once across pools, retries and channels. Keep separate latest
/// timestamps so an upstream retry cannot extend a local-only review window.
pub(crate) async fn history_counts(
    pool: &PgPool,
    key: &str,
    subject: &str,
    sessions: &[String],
    request_id: &str,
    policies: &[HistoryReview],
) -> anyhow::Result<Vec<u32>> {
    let (windows, upstream): (Vec<i32>, Vec<bool>) = policies
        .iter()
        .map(|p| (i32::from(p.window_minutes), p.include_upstream))
        .unzip();
    let Some(longest) = windows.iter().max() else {
        return Ok(Vec::new());
    };
    let counts = sqlx::query_scalar::<_, i32>(
        r#"
        WITH candidates AS (
            SELECT i.id, i.request_id, i.created_at, i.source, i.data,
                COALESCE(NULLIF(i.data#>'{requestScreening,facts}','null'),
                         NULLIF(i.data->'requestScreening','null'),
                         NULLIF(i.data#>'{poolScreening,facts}','null'),i.data->'poolScreening') AS facts,
                i.source IN ('upstream_refusal','external_upstream_refusal') AS upstream
            FROM screening_incidents i
            WHERE i.request_key_id=$1 AND i.data->>'downstreamUserHash'=$2
                AND i.conversation_id=ANY($3) AND i.request_id<>$4
                AND i.created_at BETWEEN now()-make_interval(mins => $5) AND now()
        ), requests AS (
            SELECT request_id, max(created_at) AS any_at,
                max(created_at) FILTER (WHERE NOT upstream) AS local_at
            FROM candidates c
            WHERE CASE WHEN upstream THEN
                COALESCE(c.data->>'riskKind','content_refusal')='content_refusal'
                AND NOT (COALESCE(c.data->'signals','[]') ?| ARRAY['selected_model','model_access_restricted'])
                AND (upper(trim(c.data#>>'{upstreamRefusal,stopReason}')) IN ('CONTENT_FILTERED','CONTENT_FILTER','CYBER')
                    OR upper(trim(c.data#>>'{upstreamRefusal,stopDetails,refusal,category}'))='CYBER')
            ELSE
                c.source IN ('local_rule','third_party_moderation','request_screening_observe',
                    'request_screening_observe_local','request_screening_observe_external','screening_error')
                AND ((jsonb_typeof(c.facts->'matchedRules')='number' AND c.facts->'matchedRules'>'0'::jsonb)
                    OR jsonb_typeof(c.facts#>'{hits,0}')='object')
            END
            AND (SELECT r.verdict FROM screening_reviews r
                 WHERE r.incident_id=c.id AND r.actor='human' AND r.verdict<>'release'
                 ORDER BY r.id DESC LIMIT 1) IS DISTINCT FROM 'false_positive'
            GROUP BY request_id
        )
        SELECT least(100, count(r.request_id))::int
        FROM unnest($6::int[], $7::boolean[]) WITH ORDINALITY AS p(minutes, include_upstream, ord)
        LEFT JOIN requests r ON (CASE WHEN p.include_upstream THEN r.any_at ELSE r.local_at END)
            >= now()-make_interval(mins => p.minutes)
        GROUP BY p.ord ORDER BY p.ord"#,
    )
    .bind(key)
    .bind(subject)
    .bind(sessions)
    .bind(request_id)
    .bind(longest)
    .bind(&windows)
    .bind(&upstream)
    .fetch_all(pool)
    .await?;
    Ok(counts.into_iter().map(|count| count as u32).collect())
}

pub(crate) async fn record(
    pool: &PgPool,
    mut item: NewIncident,
    hold: bool,
) -> anyhow::Result<String> {
    let body_hash = hex::encode(Sha256::digest(item.raw_body.as_bytes()));
    item.data["bodySha256"] = json!(body_hash);
    let mut tx = pool.begin().await?;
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

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub(crate) struct IncidentQuery {
    pub page: Option<u32>,
    pub limit: Option<u32>,
    pub since: Option<chrono::DateTime<chrono::Utc>>,
    pub until: Option<chrono::DateTime<chrono::Utc>>,
    pub kind: Option<String>,
    pub signal: Option<String>,
    pub side: Option<String>,
    pub action: Option<String>,
    pub review: Option<String>,
    pub field: Option<String>,
    pub keyword: String,
    pub session_of: Option<String>,
}

impl IncidentQuery {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.page.is_some_and(|p| !(1..=1_000_000).contains(&p))
            || self.limit.is_some_and(|l| !(1..=100).contains(&l))
            || self
                .since
                .zip(self.until)
                .is_some_and(|(start, end)| start > end)
        {
            return Err("页码、每页条数或时间范围无效");
        }
        if self
            .session_of
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 200 || id.contains('\0'))
        {
            return Err("会话来源记录 ID 无效");
        }
        if self.keyword.chars().count() > 200 || self.keyword.contains('\0') {
            return Err("搜索词最多 200 个字符，不能含空字符");
        }
        for (value, valid) in [
            (
                &self.kind,
                &["local", "third_party", "upstream", "error", "session"][..],
            ),
            (&self.side, &["local", "external"][..]),
            (
                &self.signal,
                &[
                    "refusal",
                    "empty_response",
                    "content_filtered",
                    "cyber",
                    "model_access_restricted",
                    "selected_model",
                    "upstream_error_marker",
                ][..],
            ),
            (
                &self.action,
                &["pass", "block", "observe", "external_only", "transfer"][..],
            ),
            (
                &self.review,
                &[
                    "pending",
                    "reviewed",
                    "blocked",
                    "confirm",
                    "false_positive",
                    "uncertain",
                ][..],
            ),
            (&self.field, &["all", "rule", "identity", "raw", "note"][..]),
        ] {
            if value.as_deref().is_some_and(|s| !valid.contains(&s)) {
                return Err("筛查记录过滤条件无效");
            }
        }
        Ok(())
    }
}

// Carry IDs through the count and sort. The raw request joins only when an
// operator explicitly selects body search. Do not send full evidence in lists.
pub(crate) async fn search(pool: &PgPool, q: &IncidentQuery) -> anyhow::Result<Value> {
    q.validate().map_err(anyhow::Error::msg)?;
    let limit = i64::from(q.limit.unwrap_or(25));
    let page = i64::from(q.page.unwrap_or(1));
    let mut sql = sqlx::QueryBuilder::<sqlx::Postgres>::new(
        r#"
        WITH incidents AS (
            SELECT i.*, COALESCE(NULLIF(i.data#>'{requestScreening,facts}','null'),NULLIF(i.data->'requestScreening','null'),
                     NULLIF(i.data#>'{poolScreening,facts}','null'),i.data->'poolScreening') AS facts,
                CASE
                 WHEN i.source='existing_session_hold' THEN 'session'
                 WHEN i.source IN ('screening_error','screening_recovered') THEN 'error'
                 WHEN i.source IN ('upstream_refusal','external_upstream_refusal','upstream_empty') THEN 'upstream'
                 WHEN i.source='third_party_moderation'
                    OR i.data#>>'{requestScreening,facts,thirdPartyModeration,flagged}'='true'
                    OR i.data#>>'{requestScreening,thirdPartyModeration,flagged}'='true'
                    OR i.data#>>'{requestScreening,thirdPartyModeration,reviewSuggested}'='true'
                    THEN 'third_party'
                 ELSE 'local' END AS kind,
                COALESCE(i.data->>'poolSide',i.data#>>'{requestScreening,appliedSide}',i.data#>>'{requestScreening,from}',i.data#>>'{poolScreening,from}',
                    CASE WHEN i.source='external_upstream_refusal' THEN 'external'
                         WHEN i.source='upstream_refusal' THEN 'local' END) AS side,
                COALESCE(i.data->'signals', to_jsonb(array_remove(ARRAY[
                    CASE WHEN i.source IN ('upstream_refusal','external_upstream_refusal') AND COALESCE(i.data->>'riskKind','') NOT IN ('model_access_restricted','upstream_error_marker') THEN 'refusal' END,
                    CASE WHEN i.data->>'riskKind' IN ('model_access_restricted','upstream_error_marker','empty_response') THEN i.data->>'riskKind' END,
                    CASE WHEN upper(i.data#>>'{upstreamRefusal,stopReason}')='CONTENT_FILTERED' AND COALESCE(i.data->>'riskKind','')<>'model_access_restricted' THEN 'content_filtered' END,
                    CASE WHEN upper(i.data#>>'{upstreamRefusal,stopDetails,refusal,category}')='CYBER' THEN 'cyber' END
                ],NULL))) AS signals
            FROM screening_incidents i WHERE TRUE"#,
    );
    if let Some(since) = q.since {
        sql.push(" AND i.created_at >= ").push_bind(since);
    }
    if let Some(until) = q.until {
        sql.push(" AND i.created_at <= ").push_bind(until);
    }
    sql.push(r#"
        ), filtered AS MATERIALIZED (
            SELECT i.id, i.created_at, i.kind, i.side, i.signals,
                (i.kind='error' OR (i.kind IN ('local','third_party')
                    AND i.facts#>>'{thirdPartyModeration,hadFailure}'='true')) AS has_error,
                (SELECT r.verdict FROM screening_reviews r WHERE r.incident_id=i.id AND r.actor='human'
                   AND r.verdict<>'release' ORDER BY r.id DESC LIMIT 1) AS verdict,
                EXISTS (SELECT 1 FROM screening_session_blocks b WHERE b.request_key_id=i.request_key_id
                    AND b.conversation_id=i.conversation_id AND b.released_at IS NULL) AS blocked
            FROM incidents i WHERE TRUE"#);
    if let Some(side) = &q.side {
        sql.push(" AND i.side = ").push_bind(side);
    }
    if let Some(signal) = &q.signal {
        sql.push(" AND i.kind='upstream' AND i.signals ? ")
            .push_bind(signal);
    }
    match q.action.as_deref() {
        Some("transfer") => {
            sql.push(" AND COALESCE(i.data#>>'{requestScreening,target}',i.data#>>'{poolScreening,target}') IN ('local','external')");
        }
        Some(action) => {
            sql.push(" AND i.kind IN ('local','third_party','session') AND i.facts->>'action' = ")
                .push_bind(action);
        }
        None => {}
    }
    if let Some(id) = &q.session_of {
        sql.push(" AND (i.request_key_id,i.conversation_id) = (SELECT request_key_id,conversation_id FROM screening_incidents WHERE id=")
            .push_bind(id).push(")");
    }
    let term = q.keyword.trim();
    if !term.is_empty() {
        let input = match q.field.as_deref().unwrap_or("all") {
            "raw" => {
                "(SELECT e.raw_body FROM screening_evidence e WHERE e.body_sha256=i.body_sha256)"
            }
            "note" => {
                "(SELECT string_agg(r.note,' ') FROM screening_reviews r WHERE r.incident_id=i.id)"
            }
            "rule" => "concat_ws(' ',i.facts->'hits', i.facts->'thirdPartyModeration')",
            "identity" => {
                "concat_ws(' ',i.id,i.request_id,i.request_key_id,i.conversation_id,i.credential_id,i.data->>'downstreamUserHash',i.data->>'ingressId',i.data->>'requestKeyName',i.data->>'credentialLabel',i.data->>'externalPoolId',i.data->>'externalPoolName',(SELECT concat_ws(' ',c.data->>'name',c.data->>'email') FROM credentials c WHERE c.id=i.credential_id))"
            }
            _ => {
                "concat_ws(' ',i.id,i.request_id,i.request_key_id,i.conversation_id,i.credential_id,i.source,i.data->>'downstreamUserHash',i.data->>'model',i.data->>'endpoint',i.data->>'ingressId',i.data->>'requestKeyName',i.data->>'credentialLabel',i.data->>'externalPoolId',i.data->>'externalPoolName',i.facts->'hits',i.facts->'thirdPartyModeration',i.data->'upstreamRefusal',i.data->'matchedErrorMarkers',i.signals,i.data->>'reason',i.data->'riskError',i.data#>>'{requestScreening,evaluationError}',(SELECT concat_ws(' ',c.data->>'name',c.data->>'email') FROM credentials c WHERE c.id=i.credential_id))"
            }
        };
        sql.push(" AND strpos(lower(")
            .push(input)
            .push("),lower(")
            .push_bind(term)
            .push(")) > 0");
    }
    sql.push("), selected AS (SELECT * FROM filtered WHERE TRUE");
    // A recovered channel failure may coexist with a real rule or model hit.
    if q.kind.as_deref() == Some("error") {
        sql.push(" AND has_error");
    } else if let Some(kind) = &q.kind {
        sql.push(" AND kind = ").push_bind(kind);
    }
    match q.review.as_deref() {
        Some("pending") => {
            sql.push(" AND verdict IS NULL");
        }
        Some("reviewed") => {
            sql.push(" AND verdict IS NOT NULL");
        }
        Some("blocked") => {
            sql.push(" AND blocked");
        }
        Some(verdict) => {
            sql.push(" AND verdict = ").push_bind(verdict);
        }
        None => {}
    }
    sql.push("), page AS (SELECT * FROM selected ORDER BY created_at DESC,id DESC LIMIT ").push_bind(limit)
        .push(" OFFSET ").push_bind((page-1)*limit).push(r#")
        SELECT jsonb_build_object(
          'total', (SELECT count(*) FROM selected),
          'summary',(SELECT jsonb_build_object('total',count(*),
              'pending',count(*) FILTER(WHERE verdict IS NULL),
              'upstream',count(*) FILTER(WHERE kind='upstream'),
              'thirdParty',count(*) FILTER(WHERE kind='third_party'),
              'local',count(*) FILTER(WHERE kind='local'),
              'session',count(*) FILTER(WHERE kind='session'),
              'errors',count(*) FILTER(WHERE has_error),
              'blocked',count(*) FILTER(WHERE blocked)) FROM filtered),
          'items', COALESCE((SELECT jsonb_agg(jsonb_build_object(
              'id',i.id,'requestId',i.request_id,'requestKeyId',i.request_key_id,
              'credentialId',i.credential_id,'conversationId',i.conversation_id,'source',i.source,
              'credentialName',COALESCE(c.data->>'name',c.data->>'email',i.data->>'credentialLabel'),
              'kind',p.kind,'side',p.side,'signals',p.signals,'verdict',p.verdict,
              'sessionBlocked',p.blocked,'createdAt',i.created_at,
              'data',jsonb_strip_nulls(jsonb_build_object(
                 'model',i.data->'model','stream',i.data->'stream','endpoint',i.data->'endpoint',
                 'requestKeyName',i.data->'requestKeyName','externalPoolName',i.data->'externalPoolName',
                 'externalPoolId',i.data->'externalPoolId','riskKind',i.data->'riskKind',
                 'reason',i.data->'reason','matchedErrorMarkers',i.data->'matchedErrorMarkers',
                 'stopReason',i.data#>'{upstreamRefusal,stopReason}',
                 'category',i.data#>'{upstreamRefusal,stopDetails,refusal,category}',
                 'requestScreening',CASE WHEN jsonb_typeof(i.data->'requestScreening')='object'
                    THEN (i.data->'requestScreening') - 'sourceEvidence'
                    WHEN jsonb_typeof(i.data->'poolScreening')='object'
                    THEN (i.data->'poolScreening') - 'sourceEvidence' END
              ))) ORDER BY p.created_at DESC,p.id DESC)
              FROM page p JOIN screening_incidents i ON i.id=p.id
              LEFT JOIN credentials c ON c.id=i.credential_id),'[]'::jsonb)
        ) AS result"#);
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL statement_timeout='8s'")
        .execute(&mut *tx)
        .await?;
    let mut result: Value = sql.build().fetch_one(&mut *tx).await?.try_get("result")?;
    tx.commit().await?;
    result["page"] = json!(page);
    result["limit"] = json!(limit);
    Ok(result)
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
    async fn screening_search_pages_filters_reviews_and_never_returns_raw_bodies() {
        let Some(url) = crate::storage::integration_test_url("KIRO_RS_TEST_POSTGRES_URL") else {
            return;
        };
        let mut config = crate::model::config::Config::default();
        config.postgres.url = Some(url);
        let store = crate::storage::postgres::PostgresStore::connect_test(&config)
            .await
            .unwrap();
        let pool = store.pool();
        let rows = [
            (
                "local_rule",
                json!({"poolSide":"local","requestScreening":{"facts":{"hits":[{"name":"拦截规则","matchedKeywords":["abc%_XYZ"]}],"action":"block"},"target":"external"}}),
            ),
            (
                "request_screening_observe_external",
                json!({"poolSide":"external","requestScreening":{"action":"observe","thirdPartyModeration":{"provider":"openai","flagged":true}}}),
            ),
            (
                "upstream_refusal",
                json!({"upstreamRefusal":{"stopDetails":{"refusal":{"category":"CYBER"}},"stopReason":"CONTENT_FILTERED"},"credentialLabel":"QA-credential"}),
            ),
            (
                "upstream_empty",
                json!({"poolSide":"external","signals":["empty_response"],"riskKind":"empty_response",
                "requestScreening":null,"poolScreening":{"facts":{"hits":[{"name":"观察字样"}]},"sourceEvidence":[{"private":"上游长错误正文"}]}}),
            ),
            (
                "screening_error",
                json!({"poolSide":"local","requestScreening":{"evaluationFailed":true}}),
            ),
        ];
        for (i, (source, data)) in rows.into_iter().enumerate() {
            record(
                pool,
                NewIncident {
                    id: format!("inc_{i}"),
                    request_id: format!("req_{i}"),
                    request_key_id: Some(format!("key-{i}")),
                    conversation_id: Some("same-uuid-across-keys".into()),
                    credential_id: None,
                    source: source.into(),
                    data,
                    raw_body: format!("原文 只读敏感数据{i}"),
                },
                i == 0,
            )
            .await
            .unwrap();
        }
        review(pool, "inc_0", "human", "false_positive", "人工复核词", None)
            .await
            .unwrap();
        review(pool, "inc_0", "ai", "confirm", "独立意见", None)
            .await
            .unwrap();
        let run = |v: Value| async move {
            search(pool, &serde_json::from_value(v).unwrap())
                .await
                .unwrap()
        };
        let first = run(json!({"limit":2,"page":1})).await;
        assert_eq!(first["total"], 5);
        assert_eq!(
            first["summary"],
            json!({"total":5,"local":1,"thirdParty":1,"pending":4,"blocked":1,"upstream":2,"errors":1,"session":0})
        );
        assert_eq!(first["items"][0]["id"], "inc_4");
        assert!(!first.to_string().contains("只读敏感"));
        assert_eq!(
            run(json!({"limit":2,"page":3})).await["items"][0]["id"],
            "inc_0"
        );
        assert_eq!(run(json!({"page":3})).await["items"], json!([]));
        for (query, id) in [
            (json!({"sessionOf":"inc_0"}), "inc_0"),
            (
                json!({"field":"rule","keyword":"abc%_xyz","side":"local","action":"block"}),
                "inc_0",
            ),
            (
                json!({"field":"note","keyword":"复核词","review":"false_positive"}),
                "inc_0",
            ),
            (json!({"action":"transfer","review":"blocked"}), "inc_0"),
            (
                json!({"kind":"third_party","action":"observe","keyword":"openai"}),
                "inc_1",
            ),
            (
                json!({"kind":"upstream","signal":"content_filtered","side":"local"}),
                "inc_2",
            ),
            (
                json!({"signal":"cyber","review":"pending","keyword":"qa-credential"}),
                "inc_2",
            ),
            (
                json!({"field":"raw","keyword":"只读敏感数据3","signal":"empty_response"}),
                "inc_3",
            ),
            (json!({"field":"identity","keyword":"key-4"}), "inc_4"),
            (json!({"field":"rule","keyword":"观察字样"}), "inc_3"),
        ] {
            let result = run(query.clone()).await;
            assert_eq!(result["total"], 1, "{query}");
            assert_eq!(result["items"][0]["id"], id);
            assert!(!result.to_string().contains("只读敏感"));
            assert!(!result.to_string().contains("上游长错误正文"));
        }
        assert_eq!(run(json!({"keyword":"只读敏感"})).await["total"], 0);
        assert_eq!(run(json!({"keyword":"' OR TRUE --"})).await["total"], 0);
        assert_eq!(
            run(json!({"until":"2000-01-01T00:00:00Z"})).await["total"],
            0
        );
        assert!(release(pool, "inc_0", "确认解除").await.unwrap());
        assert_eq!(run(json!({"review":"blocked"})).await["total"], 0);
        assert_eq!(run(json!({"review":"false_positive"})).await["total"], 1);
        for (source, status) in [
            ("screening_recovered", "passed"),
            ("third_party_moderation", "blocked"),
        ] {
            let trace = json!({"hadFailure":true, "status":status, "channels":[
                {"status":"failed", "failureAction":"next_stage", "channelName":"初审"},
                {"status":status, "forcedByFailure":true, "channelName":"兜底复核"}
            ]});
            let facts = json!({"thirdPartyModeration": trace});
            let metadata = if status == "blocked" {
                json!({"facts":facts})
            } else {
                facts
            };
            record(
                pool,
                NewIncident {
                    id: format!("inc_{status}"),
                    request_id: format!("req_{status}"),
                    request_key_id: None,
                    conversation_id: None,
                    credential_id: None,
                    source: source.into(),
                    data: json!({"requestScreening":metadata}),
                    raw_body: String::new(),
                },
                false,
            )
            .await
            .unwrap();
        }
        let errors = run(json!({"kind":"error"})).await;
        assert_eq!(errors["total"], 3);
        assert_eq!(errors["summary"]["errors"], 3);
        assert_eq!(
            run(json!({"kind":"error","field":"rule","keyword":"兜底复核"})).await["total"],
            2
        );
        let blocked = run(json!({"kind":"third_party","keyword":"next_stage"})).await;
        assert_eq!(blocked["total"], 1);
        assert_eq!(blocked["items"][0]["id"], "inc_blocked");
        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn history_sampled_pass_is_searchable_without_increasing_risk_count() {
        let Some(url) = crate::storage::integration_test_url("KIRO_RS_TEST_POSTGRES_URL") else {
            return;
        };
        let mut config = crate::model::config::Config::default();
        config.postgres.url = Some(url);
        let store = crate::storage::postgres::PostgresStore::connect_test(&config)
            .await
            .unwrap();
        let session = "0b4445e1-f5be-49e1-87ce-62bbc28ad705";
        record(
            store.pool(),
            NewIncident {
                id: "inc_history_pass".into(),
                request_id: "req_history_pass".into(),
                request_key_id: Some("key_history".into()),
                conversation_id: Some(session.into()),
                credential_id: None,
                source: "third_party_moderation".into(),
                data: json!({
                    "downstreamUserHash":"subject_hash",
                    "requestScreening":{
                        "action":"pass",
                        "matchedRules":0,
                        "hits":[],
                        "thirdPartyModeration":{
                            "status":"passed",
                            "channels":[{"status":"passed","historyReview":{"triggered":true}}]
                        }
                    }
                }),
                raw_body: r#"{"messages":[{"role":"user","content":"complete request"}]}"#.into(),
            },
            false,
        )
        .await
        .unwrap();

        let page = search(
            store.pool(),
            &IncidentQuery {
                kind: Some("third_party".into()),
                action: Some("pass".into()),
                keyword: "req_history_pass".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(page["total"], 1);
        assert_eq!(page["summary"]["thirdParty"], 1);
        assert_eq!(page["items"][0]["source"], "third_party_moderation");
        assert_eq!(
            page["items"][0]["data"]["requestScreening"]["thirdPartyModeration"]["channels"][0]["historyReview"]
                ["triggered"],
            true
        );

        let count = history_counts(
            store.pool(),
            "key_history",
            "subject_hash",
            &[session.into()],
            "next_request",
            &[HistoryReview {
                window_minutes: 60,
                min_requests: 1,
                sample_percent: 100,
                include_upstream: false,
            }],
        )
        .await
        .unwrap();
        assert_eq!(count, [0]);
        store.drop_test_schema().await.unwrap();
    }

    #[tokio::test]
    async fn history_counts_deduplicate_parent_observation_and_summary_refusal() {
        let Some(url) = crate::storage::integration_test_url("KIRO_RS_TEST_POSTGRES_URL") else {
            return;
        };
        let mut config = crate::model::config::Config::default();
        config.postgres.url = Some(url);
        let store = crate::storage::postgres::PostgresStore::connect_test(&config)
            .await
            .unwrap();
        let session = "0b4445e1-f5be-49e1-87ce-62bbc28ad705";
        for (id, source, data) in [
            (
                "inc_parent_observation",
                "local_rule",
                json!({
                    "downstreamUserHash":"subject_hash",
                    "requestScreening":{"facts":{"matchedRules":1,"hits":[{"rule":"observe"}]}}
                }),
            ),
            (
                "inc_summary_refusal",
                "upstream_refusal",
                json!({
                    "downstreamUserHash":"subject_hash",
                    "riskKind":"content_refusal",
                    "signals":["refusal"],
                    "upstreamRefusal":{"stopReason":"CONTENT_FILTERED"}
                }),
            ),
        ] {
            record(
                store.pool(),
                NewIncident {
                    id: id.into(),
                    request_id: "parent_request".into(),
                    request_key_id: Some("key_shared".into()),
                    conversation_id: Some(session.into()),
                    credential_id: None,
                    source: source.into(),
                    data,
                    raw_body: String::new(),
                },
                false,
            )
            .await
            .unwrap();
        }

        let count = history_counts(
            store.pool(),
            "key_shared",
            "subject_hash",
            &[session.into()],
            "next_request",
            &[HistoryReview {
                window_minutes: 60,
                min_requests: 1,
                sample_percent: 100,
                include_upstream: true,
            }],
        )
        .await
        .unwrap();
        assert_eq!(count, [1]);
        store.drop_test_schema().await.unwrap();
    }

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
