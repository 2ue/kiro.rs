use super::super::*;
use super::{migrate_legacy_snapshot, snapshot_string_value};
use std::sync::LazyLock;

static PROJECTION: LazyLock<redis::Script> =
    LazyLock::new(|| redis::Script::new(include_str!("../lua/usage_cleanup_projection.lua")));
static CLEANUP: LazyLock<redis::Script> =
    LazyLock::new(|| redis::Script::new(include_str!("../lua/usage_cleanup_batch.lua")));
// 每个批次还要声明全局索引和平台索引两个键。
const CLEANUP_BATCH: usize = REDIS_PATTERN_DELETE_COMMAND_KEY_LIMIT - 2;

struct CleanupCandidate {
    member: String,
    fingerprint: String,
    action: &'static str,
    score: i64,
}

impl RedisStore {
    pub async fn clear_platform_usage_snapshots(
        &self,
        platform: Platform,
        cutoff: DateTime<Utc>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<RedisPatternDeleteStats> {
        self.ensure_observability_usage_store("clear platform usage snapshots")?;
        let mut stats = RedisPatternDeleteStats::default();
        let mut manager = self.manager.clone();
        let global_index = self.key(USAGE_RECORDS_INDEX_KEY);
        // 全局索引是旧版本唯一稳定入口。按平台字段筛选后同步维护平台索引，
        // 这样升级期间没有平台索引的历史记录也能被清理。
        let index = global_index.clone();
        let platform_index = self.key(platform_index(platform));
        let prefix = self.key("usage:records:item:");
        let mut converged = false;
        for _ in 0..REDIS_PATTERN_DELETE_MAX_PASSES {
            if cancelled(cancel, &mut stats) {
                break;
            }
            stats.scan_passes += 1;
            let mut matched = 0;
            let mut retained_offset = 0;
            loop {
                if cancelled(cancel, &mut stats) {
                    break;
                }
                let members: Vec<String> = redis::cmd("ZRANGEBYSCORE")
                    .arg(&index)
                    .arg("-inf")
                    .arg(cutoff.timestamp_millis())
                    .arg("LIMIT")
                    .arg(retained_offset)
                    .arg(CLEANUP_BATCH)
                    .query_async(&mut manager)
                    .await?;
                stats.scan_calls += 1;
                if members.is_empty() {
                    break;
                }
                let values = read_candidates(&mut manager, &prefix, &members).await?;
                let mut candidates = Vec::with_capacity(members.len());
                for (member, mut fields) in members.into_iter().zip(values) {
                    if fields.first().and_then(Option::as_deref) == Some("string") {
                        if let Some(raw) = fields.get(1).and_then(Option::as_deref) {
                            if let Ok(record) = serde_json::from_str::<UsageRecord>(raw) {
                                migrate_legacy_snapshot(self, &mut manager, &member, raw, &record)
                                    .await?;
                                fields = read_candidates(
                                    &mut manager,
                                    &prefix,
                                    std::slice::from_ref(&member),
                                )
                                .await?
                                .pop()
                                .unwrap_or_default();
                            } else {
                                // 无法识别的原文保留，交给持久层修复或过期淘汰。
                                retained_offset += 1;
                                continue;
                            }
                        }
                    }
                    let Some(candidate) = classify(member, fields, platform, cutoff) else {
                        retained_offset += 1;
                        continue;
                    };
                    candidates.push(candidate);
                }
                if !candidates.is_empty() {
                    let result = execute_batch(
                        &mut manager,
                        &global_index,
                        &platform_index,
                        &prefix,
                        &candidates,
                        cutoff.timestamp_millis(),
                        "UNLINK",
                    )
                    .await;
                    stats.delete_commands += 1;
                    stats.max_command_keys = stats.max_command_keys.max(candidates.len() + 2);
                    let (deleted, retained) = match result {
                        Ok(value) => value,
                        Err(error) if redis_unlink_is_unsupported(&error) => {
                            stats.used_del_fallback = true;
                            stats.delete_commands += 1;
                            execute_batch(
                                &mut manager,
                                &global_index,
                                &platform_index,
                                &prefix,
                                &candidates,
                                cutoff.timestamp_millis(),
                                "DEL",
                            )
                            .await?
                        }
                        Err(error) => return Err(error.into()),
                    };
                    matched += deleted;
                    stats.deleted_keys += deleted;
                    retained_offset += retained;
                }
                tokio::task::yield_now().await;
            }
            if stats.cancelled {
                break;
            }
            if matched == 0 {
                converged = true;
                break;
            }
        }
        stats.pass_limit_reached = !stats.cancelled && !converged;
        Ok(stats)
    }
}

fn cancelled(cancel: Option<&AtomicBool>, stats: &mut RedisPatternDeleteStats) -> bool {
    let value = cancel.is_some_and(|flag| flag.load(Ordering::Acquire));
    stats.cancelled |= value;
    value
}

async fn read_candidates(
    manager: &mut ConnectionManager,
    prefix: &str,
    members: &[String],
) -> redis::RedisResult<Vec<Vec<Option<String>>>> {
    let mut command = PROJECTION.prepare_invoke();
    for member in members {
        command.key(format!("{prefix}{member}"));
    }
    command.invoke_async(manager).await
}

fn classify(
    member: String,
    fields: Vec<Option<String>>,
    platform: Platform,
    cutoff: DateTime<Utc>,
) -> Option<CleanupCandidate> {
    let field = |index| fields.get(index).and_then(Option::as_deref);
    let kind = field(0)?;
    let fingerprint = field(1).unwrap_or_default().to_owned();
    let mut score = 0;
    let action = if kind == "none" {
        "unindex"
    } else if kind != "hash" {
        return None;
    } else if fingerprint.is_empty() {
        "unindex"
    } else if field(2).map(snapshot_string_value) != Some(platform.as_str()) {
        "other_platform"
    } else {
        let created_at = field(3).map(snapshot_string_value)?;
        let time = DateTime::parse_from_rfc3339(created_at).ok()?;
        if time < cutoff {
            "delete"
        } else {
            score = time.timestamp_millis();
            "retain"
        }
    };
    Some(CleanupCandidate {
        member,
        fingerprint,
        action,
        score,
    })
}

async fn execute_batch(
    manager: &mut ConnectionManager,
    global_index: &str,
    platform_index: &str,
    prefix: &str,
    candidates: &[CleanupCandidate],
    cutoff_ms: i64,
    delete_command: &str,
) -> redis::RedisResult<(usize, usize)> {
    let mut command = CLEANUP.prepare_invoke();
    command.key(global_index).key(platform_index);
    for candidate in candidates {
        command.key(format!("{prefix}{}", candidate.member));
    }
    command.arg(delete_command);
    for candidate in candidates {
        command
            .arg(&candidate.member)
            .arg(&candidate.fingerprint)
            .arg(candidate.action)
            .arg(candidate.score);
    }
    command.arg(cutoff_ms).invoke_async(manager).await
}
