//! 按索引扫描短字段，只有请求页的命中项才读取完整快照。
use super::super::{
    ConnectionManager, RedisStore, USAGE_RECORDS_INDEX_KEY, USAGE_RECORDS_QUERY_SCAN_LIMIT,
    UsageRecord, UsageRecordQuery, UsageRecordsPageResult, decode_snapshot,
    migrate_legacy_snapshot, usage_dimension_hash, usage_record_key,
};
use super::projection::{Match, Projection};
use redis::AsyncCommands;
use std::{collections::HashMap, sync::LazyLock};

static PROJECT: LazyLock<redis::Script> =
    LazyLock::new(|| redis::Script::new(include_str!("../lua/usage_snapshot_projection.lua")));
static SEARCH: LazyLock<redis::Script> =
    LazyLock::new(|| redis::Script::new(include_str!("../lua/usage_snapshot_search.lua")));

const DETAIL_BATCH: usize = 32;
type Row = Vec<Option<String>>;

struct Candidate {
    key: String,
    fingerprint: String,
}

impl RedisStore {
    pub async fn usage_records_page(
        &self,
        query: UsageRecordQuery,
        page: usize,
        limit: usize,
    ) -> anyhow::Result<Option<UsageRecordsPageResult>> {
        self.ensure_observability_usage_store("read usage record snapshots")?;
        if self.usage_derived_cache_is_invalidated().await? {
            return Ok(None);
        }
        let page = page.max(1);
        let limit = if limit == 0 { 20 } else { limit.min(1000) };
        let mut manager = self.manager.clone();
        let projection = Projection::new(&query);
        let mut candidates = Vec::with_capacity(limit + 1);
        if let Some(id) = query
            .request_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            if page == 1 {
                let Some(matched) = self
                    .matching_snapshots(&mut manager, &[usage_dimension_hash(id)], &projection)
                    .await?
                else {
                    return Ok(None);
                };
                candidates = matched;
            }
        } else {
            // 平台索引只覆盖已迁移的记录，升级期间从全局索引找候选以免漏行。
            let index = self.key(USAGE_RECORDS_INDEX_KEY);
            let total: usize = manager.zcard(&index).await?;
            let mut skip = (page - 1).saturating_mul(limit);
            if skip >= total || skip >= USAGE_RECORDS_QUERY_SCAN_LIMIT {
                return Ok(None);
            }
            let mut offset = 0;
            let stop = total.min(USAGE_RECORDS_QUERY_SCAN_LIMIT);
            while offset < stop && candidates.len() <= limit {
                let end = (offset + (limit + 1).clamp(64, 250)).min(stop);
                let members: Vec<String> = manager
                    .zrevrange(&index, offset as isize, (end - 1) as isize)
                    .await?;
                if members.is_empty() {
                    return Ok(None);
                }
                offset += members.len();
                let Some(matches) = self
                    .matching_snapshots(&mut manager, &members, &projection)
                    .await?
                else {
                    return Ok(None);
                };
                let ignored = skip.min(matches.len());
                skip -= ignored;
                candidates.extend(
                    matches
                        .into_iter()
                        .skip(ignored)
                        .take(limit + 1 - candidates.len()),
                );
            }
            if offset < total && candidates.len() <= limit {
                return Ok(None);
            }
        }
        let has_next = candidates.len() > limit;
        candidates.truncate(limit);
        let Some(records) = load_page(&mut manager, &candidates).await? else {
            return Ok(None);
        };
        if self.usage_derived_cache_is_invalidated().await? {
            return Ok(None);
        }
        Ok(Some(UsageRecordsPageResult {
            page,
            limit,
            has_next,
            records,
        }))
    }

    async fn matching_snapshots(
        &self,
        manager: &mut ConnectionManager,
        members: &[String],
        projection: &Projection<'_>,
    ) -> anyhow::Result<Option<Vec<Candidate>>> {
        let keys: Vec<_> = members
            .iter()
            .map(|member| self.key(usage_record_key(member)))
            .collect();
        let mut rows: Vec<Row> = PROJECT
            .key(&keys)
            .arg(&projection.fields)
            .invoke_async(manager)
            .await?;
        if rows.len() != members.len() {
            return Ok(None);
        }
        let mut legacy = Vec::new();
        for (i, row) in rows.iter_mut().enumerate() {
            if row.first().and_then(Option::as_deref) != Some("legacy") {
                continue;
            }
            let Some(encoded) = row.get(1).and_then(Option::as_deref) else {
                continue;
            };
            if let Ok(record) = serde_json::from_str::<UsageRecord>(encoded) {
                migrate_legacy_snapshot(self, manager, &members[i], encoded, &record).await?;
                legacy.push(i);
            }
            row.clear();
        }
        if !legacy.is_empty() {
            let migrated: Vec<_> = legacy.iter().map(|&i| &keys[i]).collect();
            let updated: Vec<Row> = PROJECT
                .key(migrated)
                .arg(&projection.fields)
                .invoke_async(manager)
                .await?;
            if updated.len() != legacy.len() {
                return Ok(None);
            }
            for (i, row) in legacy.into_iter().zip(updated) {
                rows[i] = row;
            }
        }
        let mut matches = vec![false; rows.len()];
        let mut search = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            match projection.classify(row) {
                Match::Miss => {}
                Match::Hit => matches[i] = true,
                Match::SearchDiagnostics => search.push(i),
                Match::Incomplete => return Ok(None),
            }
        }
        for batch in search.chunks(DETAIL_BATCH) {
            let lookup: Vec<_> = batch.iter().map(|&i| &keys[i]).collect();
            let hits: Vec<bool> = SEARCH
                .key(lookup)
                .arg(&projection.search)
                .invoke_async(manager)
                .await?;
            for (&i, hit) in batch.iter().zip(hits) {
                matches[i] = hit;
            }
        }
        Ok(Some(
            keys.into_iter()
                .zip(rows)
                .zip(matches)
                .filter_map(|((key, mut row), hit)| {
                    if !hit {
                        return None;
                    }
                    Some(Candidate {
                        key,
                        fingerprint: row[0].take()?,
                    })
                })
                .collect(),
        ))
    }
}

async fn load_page(
    manager: &mut ConnectionManager,
    candidates: &[Candidate],
) -> anyhow::Result<Option<Vec<UsageRecord>>> {
    let mut records = Vec::with_capacity(candidates.len());
    for batch in candidates.chunks(DETAIL_BATCH) {
        let mut pipe = redis::pipe();
        for candidate in batch {
            pipe.cmd("HGETALL").arg(&candidate.key);
        }
        let rows: Vec<HashMap<String, String>> = pipe.query_async(manager).await?;
        for (row, candidate) in rows.into_iter().zip(batch) {
            // 候选在读取明细前已过期或被更正，交给上层整体回退。
            if row.get("__fingerprint") != Some(&candidate.fingerprint)
                || row.get("incomplete").is_some_and(|value| value == "b:true")
            {
                return Ok(None);
            }
            records.push(decode_snapshot(row)?);
        }
    }
    Ok(Some(records))
}
