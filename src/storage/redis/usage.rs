#[allow(unused_imports)]
use super::*;

#[derive(Debug, Clone)]
pub(super) struct RedisAccountIndexItem {
    pub(super) id: String,
    pub(super) label: String,
}

#[derive(Debug, Default)]
pub(super) struct DashboardBucketCache {
    pub(super) buckets: HashMap<String, HashMap<String, String>>,
}

impl DashboardBucketCache {
    pub(super) fn sum_bucket(
        &self,
        dimension: &str,
        key: &str,
        spec: &UsageDashboardWindowSpec,
    ) -> HashMap<String, String> {
        let epochs = usage_dashboard_hour_epochs(spec.from, spec.to);
        sum_usage_hash_refs(epochs.iter().filter_map(|epoch| {
            self.buckets
                .get(&usage_dashboard_bucket_key(dimension, key, *epoch))
        }))
    }

    pub(super) fn high_cache_requests(
        &self,
        spec: &UsageDashboardWindowSpec,
        high_cache_threshold: i32,
    ) -> usize {
        usage_dashboard_hour_epochs(spec.from, spec.to)
            .iter()
            .filter_map(|epoch| {
                self.buckets
                    .get(&usage_dashboard_cache_read_bucket_key(*epoch))
            })
            .flat_map(|bucket| bucket.iter())
            .filter_map(|(tokens, requests)| {
                let tokens = tokens.parse::<i32>().ok()?;
                let requests = requests.parse::<usize>().ok()?;
                (tokens >= high_cache_threshold).then_some(requests)
            })
            .sum()
    }
}

pub(super) const USAGE_SUMMARY_TOTALS_KEY: &str = "usage:summary:totals";
pub(super) const USAGE_SUMMARY_CACHE_READ_KEY: &str = "usage:summary:cache_read";
pub(super) const USAGE_SUMMARY_CACHE_READ_INDEX_KEY: &str = "usage:summary:cache_read:index";
pub(super) const USAGE_SUMMARY_TOP_CREDENTIALS_KEY: &str = "usage:summary:top:credentials";
pub(super) const USAGE_SUMMARY_TOP_CONVERSATIONS_KEY: &str = "usage:summary:top:conversations";
pub(super) const USAGE_REALTIME_BUCKET_TTL_SECS: usize = REALTIME_USAGE_WINDOW_SECS as usize * 3;
pub(super) const USAGE_SUMMARY_SEEN_TTL_SECS: usize = 60 * 60;
pub(super) const USAGE_DASHBOARD_BUCKET_TTL_SECS: usize = 35 * 24 * 60 * 60;
pub(super) const USAGE_DASHBOARD_TOP_MODELS_KEY: &str = "usage:dashboard:top:models";
pub(super) const USAGE_DASHBOARD_TOP_CREDENTIALS_KEY: &str = "usage:dashboard:top:credentials";
pub(super) const USAGE_DASHBOARD_TOP_ENDPOINTS_KEY: &str = "usage:dashboard:top:endpoints";
pub(super) const USAGE_DASHBOARD_TOP_ERRORS_KEY: &str = "usage:dashboard:top:errors";
pub(super) const USAGE_DASHBOARD_TOP_ACCOUNTS_KEY: &str = "usage:dashboard:top:accounts";
pub(super) const USAGE_DASHBOARD_ACCOUNT_LIMIT: isize = 19;
pub(super) const USAGE_RECORDS_INDEX_KEY: &str = "usage:records:index";
pub(super) const USAGE_RECORDS_TTL_SECS: usize = 35 * 24 * 60 * 60;
pub(super) const USAGE_RECORDS_MAX_CACHED: usize = 100_000;
pub(super) const DEFAULT_USAGE_SUMMARY_WRITE_PERMITS: usize = 1;

pub(super) const USAGE_CLEANUP_WATERMARK_KEY: &str = "usage:cleanup:soft_delete_cutoff_micros";
pub(super) const USAGE_DERIVED_CACHE_INVALIDATED_KEY: &str =
    "usage:cleanup:derived_cache_invalidated";
pub(super) const USAGE_RECORDS_TRIM_BATCH: usize = 512;
pub(super) const USAGE_RECORDS_QUERY_SCAN_LIMIT: usize = 5_000;
pub(super) const USAGE_CACHE_READ_INLINE_BUCKET_LIMIT: usize = 4_096;
pub(super) const USAGE_CACHE_READ_INLINE_WARN_BUCKET_LIMIT: usize = 1_024;

pub(super) const DELETE_MATCHING_USAGE_SNAPSHOT_SCRIPT: &str = r#"
    if redis.call('GET', KEYS[1]) ~= ARGV[1] then
        return 0
    end
    local removed = redis.call('UNLINK', KEYS[1])
    redis.call('ZREM', KEYS[2], ARGV[2])
    return removed
"#;

pub(super) const DELETE_MATCHING_USAGE_SNAPSHOT_DEL_SCRIPT: &str = r#"
    if redis.call('GET', KEYS[1]) ~= ARGV[1] then
        return 0
    end
    local removed = redis.call('DEL', KEYS[1])
    redis.call('ZREM', KEYS[2], ARGV[2])
    return removed
"#;

pub(super) const ADVANCE_USAGE_CLEANUP_WATERMARK_SCRIPT: &str = r#"
    local current = tonumber(redis.call('GET', KEYS[1]) or '0')
    local candidate = tonumber(ARGV[1]) or 0
    if candidate > current then
        redis.call('SET', KEYS[1], candidate)
        current = candidate
    end
    return current
"#;
pub(super) const READ_USAGE_TOTALS_IF_VALID_SCRIPT: &str = r#"
    if redis.call('EXISTS', KEYS[1]) == 1 then
        return {}
    end
    return redis.call('HGETALL', KEYS[2])
"#;

pub(super) const GUARDED_IDEMPOTENT_USAGE_PIPELINE_SCRIPT: &str = r#"
    local function command_failed(result)
        return type(result) == 'table' and result['err'] ~= nil
    end
    local function call_succeeded(command, args)
        return not command_failed(redis.pcall(command, unpack(args)))
    end
    local function invalidate_and_fail(effective_cutoff)
        redis.call('SET', KEYS[2], '1')
        return {-1, effective_cutoff, 0}
    end

    local record_micros = tonumber(ARGV[1]) or 0
    local local_cutoff = tonumber(ARGV[2]) or 0
    local seen_ttl = tonumber(ARGV[3]) or 1
    local cache_read_bucket = ARGV[4]
    local cache_read_bucket_limit = tonumber(ARGV[5]) or 0
    local snapshot_ttl = tonumber(ARGV[6]) or 1
    local snapshot_member = ARGV[7]
    local snapshot_score = tonumber(ARGV[8]) or 0
    local snapshot_cutoff_ms = tonumber(ARGV[9]) or 0
    local snapshot_max_cached = tonumber(ARGV[10]) or 1
    local snapshot_trim_batch = tonumber(ARGV[11]) or 1
    local snapshot_item_key_prefix = ARGV[12]
    local snapshot_encoded = ARGV[13]

    local persisted_cutoff_result = redis.pcall('GET', KEYS[1])
    if command_failed(persisted_cutoff_result) then
        return invalidate_and_fail(local_cutoff)
    end
    local persisted_cutoff = tonumber(persisted_cutoff_result or '0') or 0
    local platform_cutoff_result = redis.pcall('GET', KEYS[8])
    if command_failed(platform_cutoff_result) then return invalidate_and_fail(local_cutoff) end
    local persisted_platform_cutoff = tonumber(platform_cutoff_result or '0') or 0
    local platform_cutoff = math.max(persisted_platform_cutoff, tonumber(ARGV[14]) or 0)
    if platform_cutoff > persisted_platform_cutoff and not call_succeeded('SET', {KEYS[8], platform_cutoff}) then
        return invalidate_and_fail(math.max(local_cutoff, persisted_cutoff, platform_cutoff))
    end
    local global_cutoff = math.max(persisted_cutoff, local_cutoff)
    local effective_cutoff = math.max(global_cutoff, platform_cutoff)
    if local_cutoff > persisted_cutoff then
        if not call_succeeded('SET', {KEYS[1], local_cutoff}) then
            return invalidate_and_fail(effective_cutoff)
        end
        effective_cutoff = math.max(local_cutoff, platform_cutoff)
    end
    if record_micros < effective_cutoff then
        return {0, global_cutoff, platform_cutoff}
    end
    if redis.call('EXISTS', KEYS[2]) == 1 then
        return {0, global_cutoff, platform_cutoff}
    end
    if redis.call('EXISTS', KEYS[3]) == 1 then
        return {2, global_cutoff, platform_cutoff}
    end

    if cache_read_bucket_limit > 0 then
        for key_index = 4, 5 do
            local key_type_result = redis.call('TYPE', KEYS[key_index])
            local key_type = key_type_result
            if type(key_type_result) == 'table' then
                key_type = key_type_result['ok']
            end
            if key_type ~= 'none' and key_type ~= 'hash' then
                return invalidate_and_fail(effective_cutoff)
            end
            if redis.call('HEXISTS', KEYS[key_index], cache_read_bucket) == 0
                and redis.call('HLEN', KEYS[key_index]) >= cache_read_bucket_limit then
                redis.call('SET', KEYS[2], '1')
                return {0, global_cutoff, platform_cutoff}
            end
        end
    end

    if not call_succeeded('SETEX', {KEYS[6], snapshot_ttl, snapshot_encoded})
        or not call_succeeded('ZADD', {KEYS[7], snapshot_score, snapshot_member})
        or not call_succeeded('EXPIRE', {KEYS[7], snapshot_ttl}) then
        return invalidate_and_fail(effective_cutoff)
    end

    local expired = redis.pcall(
        'ZRANGEBYSCORE', KEYS[7], '-inf', snapshot_cutoff_ms,
        'LIMIT', 0, snapshot_trim_batch
    )
    if command_failed(expired) then
        return invalidate_and_fail(effective_cutoff)
    end
    for _, old_member in ipairs(expired) do
        if not call_succeeded('DEL', {snapshot_item_key_prefix .. old_member})
            or not call_succeeded('ZREM', {KEYS[7], old_member}) then
            return invalidate_and_fail(effective_cutoff)
        end
    end

    local cached_count = redis.pcall('ZCARD', KEYS[7])
    if command_failed(cached_count) then
        return invalidate_and_fail(effective_cutoff)
    end
    local overflow = (tonumber(cached_count) or 0) - snapshot_max_cached
    if overflow > 0 then
        local overflow_limit = math.min(overflow, snapshot_trim_batch)
        local old_members = redis.pcall('ZRANGE', KEYS[7], 0, overflow_limit - 1)
        if command_failed(old_members) then
            return invalidate_and_fail(effective_cutoff)
        end
        for _, old_member in ipairs(old_members) do
            if not call_succeeded('DEL', {snapshot_item_key_prefix .. old_member})
                or not call_succeeded('ZREM', {KEYS[7], old_member}) then
                return invalidate_and_fail(effective_cutoff)
            end
        end
    end

    local command_count = tonumber(ARGV[15]) or 0
    local cursor = 16
    for _ = 1, command_count do
        local argc = tonumber(ARGV[cursor]) or 0
        cursor = cursor + 1
        local command = ARGV[cursor]
        cursor = cursor + 1
        local args = {}
        for arg_index = 2, argc do
            args[#args + 1] = ARGV[cursor]
            cursor = cursor + 1
        end
        if command == '__USAGE_DURATION_MAX__' then
            local current_result = redis.pcall('HGET', args[1], 'duration_ms_max')
            if command_failed(current_result) then
                return invalidate_and_fail(effective_cutoff)
            end
            local current = tonumber(current_result or '0') or 0
            local candidate = tonumber(args[2]) or 0
            if candidate > current
                and not call_succeeded('HSET', {args[1], 'duration_ms_max', candidate}) then
                return invalidate_and_fail(effective_cutoff)
            end
            if not call_succeeded('EXPIRE', {args[1], args[3]}) then
                return invalidate_and_fail(effective_cutoff)
            end
        elseif not call_succeeded(command, args) then
            return invalidate_and_fail(effective_cutoff)
        end
    end
    if not call_succeeded('SET', {KEYS[3], '1', 'EX', seen_ttl}) then
        return invalidate_and_fail(effective_cutoff)
    end
    return {1, global_cutoff, platform_cutoff}
"#;

#[derive(Default)]
pub(super) struct GuardedUsagePipeline {
    pub(super) commands: Vec<Vec<Vec<u8>>>,
}

impl GuardedUsagePipeline {
    pub(super) fn atomic(&mut self) -> &mut Self {
        self
    }

    pub(super) fn cmd(&mut self, command: &str) -> &mut Self {
        self.commands.push(vec![command.as_bytes().to_vec()]);
        self
    }

    pub(super) fn arg<T: ToRedisArgs>(&mut self, value: T) -> &mut Self {
        let args = value.to_redis_args();
        self.commands
            .last_mut()
            .expect("a guarded usage command must precede its arguments")
            .extend(args);
        self
    }

    pub(super) async fn query_guarded_idempotent(
        &self,
        manager: &mut ConnectionManager,
        watermark_key: &str,
        platform_watermark_key: &str,
        local_platform_cutoff: i64,
        invalidated_key: &str,
        seen_key: &str,
        cache_read_key: &str,
        dashboard_cache_read_key: &str,
        record_micros: i64,
        local_cutoff_micros: i64,
        seen_ttl_secs: usize,
        cache_read_bucket: &str,
        cache_read_bucket_limit: usize,
        snapshot_key: &str,
        snapshot_index_key: &str,
        snapshot_ttl_secs: usize,
        snapshot_member: &str,
        snapshot_score: i64,
        snapshot_cutoff_ms: i64,
        snapshot_max_cached: usize,
        snapshot_trim_batch: usize,
        snapshot_item_key_prefix: &str,
        snapshot_encoded: &str,
    ) -> redis::RedisResult<(bool, i64, i64)> {
        let mut command = redis::cmd("EVAL");
        command
            .arg(GUARDED_IDEMPOTENT_USAGE_PIPELINE_SCRIPT)
            .arg(8)
            .arg(watermark_key)
            .arg(invalidated_key)
            .arg(seen_key)
            .arg(cache_read_key)
            .arg(dashboard_cache_read_key)
            .arg(snapshot_key)
            .arg(snapshot_index_key)
            .arg(platform_watermark_key)
            .arg(record_micros)
            .arg(local_cutoff_micros)
            .arg(seen_ttl_secs.max(1))
            .arg(cache_read_bucket)
            .arg(cache_read_bucket_limit.max(1))
            .arg(snapshot_ttl_secs.max(1))
            .arg(snapshot_member)
            .arg(snapshot_score)
            .arg(snapshot_cutoff_ms)
            .arg(snapshot_max_cached.max(1))
            .arg(snapshot_trim_batch.max(1))
            .arg(snapshot_item_key_prefix)
            .arg(snapshot_encoded)
            .arg(local_platform_cutoff)
            .arg(self.commands.len());
        for guarded_command in &self.commands {
            command.arg(guarded_command.len());
            for arg in guarded_command {
                command.arg(arg);
            }
        }
        let (accepted, global_cutoff, platform_cutoff): (i64, i64, i64) =
            command.query_async(manager).await?;
        if accepted < 0 {
            return Err(redis::RedisError::from((
                redis::ErrorKind::TypeError,
                "Redis usage summary pipeline invalidated after a command/type error",
            )));
        }
        Ok((accepted != 0, global_cutoff, platform_cutoff))
    }
}

impl RedisStore {
    #[cfg(test)]
    pub async fn clear_usage_summary(&self) -> anyhow::Result<usize> {
        let mut stats = self.clear_usage_summary_aggregates_bounded(None).await?;
        stats.merge(self.clear_usage_record_snapshots_bounded(None).await?);
        if stats.pass_limit_reached {
            anyhow::bail!(
                "Redis usage summary cleanup did not converge after {} passes",
                REDIS_PATTERN_DELETE_MAX_PASSES
            );
        }
        Ok(stats.deleted_keys)
    }

    pub(super) fn ensure_observability_usage_store(
        &self,
        operation: &'static str,
    ) -> anyhow::Result<()> {
        if cfg!(not(test)) && !self.is_observability() {
            anyhow::bail!(
                "{operation} must use observability Redis; business scheduler Redis cannot be used for usage materialization"
            );
        }
        Ok(())
    }

    pub(super) async fn dashboard_bucket_cache(
        &self,
        window_specs: &[UsageDashboardWindowSpec],
        hourly_specs: &[UsageDashboardWindowSpec],
        daily_specs: &[UsageDashboardWindowSpec],
        account_index: &[RedisAccountIndexItem],
    ) -> anyhow::Result<DashboardBucketCache> {
        let mut suffixes = Vec::new();
        let mut seen = HashSet::new();
        for spec in window_specs {
            collect_dashboard_window_bucket_keys(&mut suffixes, &mut seen, spec, account_index);
        }
        for spec in hourly_specs.iter().chain(daily_specs.iter()) {
            collect_dashboard_global_bucket_keys(&mut suffixes, &mut seen, spec);
        }
        if suffixes.is_empty() {
            return Ok(DashboardBucketCache::default());
        }
        self.ensure_dashboard_cache_read_buckets_inline_safe(&suffixes)
            .await?;

        let mut pipe = redis::pipe();
        for suffix in &suffixes {
            pipe.cmd("HGETALL").arg(self.key(suffix));
        }
        let mut manager = self.manager.clone();
        let buckets: Vec<HashMap<String, String>> = pipe.query_async(&mut manager).await?;
        let buckets = suffixes
            .into_iter()
            .zip(buckets)
            .filter(|(_, bucket)| !bucket.is_empty())
            .collect();
        Ok(DashboardBucketCache { buckets })
    }

    pub(super) async fn dashboard_bucket_cache_for_suffixes(
        &self,
        suffixes: Vec<String>,
    ) -> anyhow::Result<DashboardBucketCache> {
        if suffixes.is_empty() {
            return Ok(DashboardBucketCache::default());
        }
        self.ensure_dashboard_cache_read_buckets_inline_safe(&suffixes)
            .await?;

        let mut pipe = redis::pipe();
        for suffix in &suffixes {
            pipe.cmd("HGETALL").arg(self.key(suffix));
        }
        let mut manager = self.manager.clone();
        let buckets: Vec<HashMap<String, String>> = pipe.query_async(&mut manager).await?;
        let buckets = suffixes
            .into_iter()
            .zip(buckets)
            .filter(|(_, bucket)| !bucket.is_empty())
            .collect();
        Ok(DashboardBucketCache { buckets })
    }

    pub(super) async fn ensure_dashboard_cache_read_buckets_inline_safe(
        &self,
        suffixes: &[String],
    ) -> anyhow::Result<()> {
        let cache_read_suffixes = suffixes
            .iter()
            .filter(|suffix| usage_dashboard_cache_read_bucket_suffix(suffix))
            .collect::<Vec<_>>();
        if cache_read_suffixes.is_empty() {
            return Ok(());
        }

        let mut pipe = redis::pipe();
        for suffix in &cache_read_suffixes {
            pipe.cmd("HLEN").arg(self.key(*suffix));
        }
        let mut manager = self.manager.clone();
        let bucket_counts: Vec<usize> = pipe.query_async(&mut manager).await?;
        let mut max_bucket_count = 0usize;
        let mut oversized_suffixes = 0usize;
        for count in bucket_counts {
            max_bucket_count = max_bucket_count.max(count);
            if count > USAGE_CACHE_READ_INLINE_BUCKET_LIMIT {
                oversized_suffixes += 1;
            }
        }
        if oversized_suffixes > 0 {
            tracing::warn!(
                cache_read_bucket_count = cache_read_suffixes.len(),
                oversized_cache_read_buckets = oversized_suffixes,
                max_cache_read_fields = max_bucket_count,
                inline_bucket_limit = USAGE_CACHE_READ_INLINE_BUCKET_LIMIT,
                "Redis usage dashboard cache-read bucket read skipped due to high cardinality"
            );
            anyhow::bail!(
                "Redis usage dashboard cache-read bucket cardinality exceeds inline limit"
            );
        }
        if max_bucket_count >= USAGE_CACHE_READ_INLINE_WARN_BUCKET_LIMIT {
            tracing::debug!(
                cache_read_bucket_count = cache_read_suffixes.len(),
                max_cache_read_fields = max_bucket_count,
                inline_bucket_limit = USAGE_CACHE_READ_INLINE_BUCKET_LIMIT,
                "Redis usage dashboard cache-read bucket read is nearing inline limit"
            );
        }
        Ok(())
    }

    pub(super) async fn dashboard_series_cache(
        &self,
        specs: &[UsageDashboardWindowSpec],
    ) -> anyhow::Result<DashboardBucketCache> {
        let mut suffixes = Vec::new();
        let mut seen = HashSet::new();
        for spec in specs {
            collect_dashboard_global_bucket_keys(&mut suffixes, &mut seen, spec);
        }
        self.dashboard_bucket_cache_for_suffixes(suffixes).await
    }

    pub(super) fn dashboard_breakdown_from_cache(
        &self,
        spec: &UsageDashboardWindowSpec,
        dimension: &str,
        keys: &[&str],
        label: fn(&str) -> String,
        total_requests: usize,
        cache: &DashboardBucketCache,
    ) -> Vec<UsageBreakdownItem> {
        let mut items = Vec::with_capacity(keys.len());
        for key in keys {
            let totals = cache.sum_bucket(dimension, key, spec);
            let requests = usage_usize(&totals, "total_requests");
            if requests == 0 {
                continue;
            }
            items.push(UsageBreakdownItem {
                key: (*key).to_string(),
                label: label(key),
                requests,
                ratio: usage_ratio(requests, total_requests),
            });
        }
        items.sort_by_key(|item| std::cmp::Reverse(item.requests));
        items
    }

    pub(super) fn dashboard_account_billing_by_pool_from_cache(
        &self,
        spec: &UsageDashboardWindowSpec,
        account_index: &[RedisAccountIndexItem],
        cache: &DashboardBucketCache,
    ) -> Vec<UsageAccountBillingByPool> {
        if account_index.is_empty() {
            return Vec::new();
        }

        let mut items = Vec::with_capacity(account_index.len());
        for pool in account_index {
            let totals = cache.sum_bucket("account", &pool.id, spec);
            let requests = usage_usize(&totals, "account_requests");
            if requests == 0 {
                continue;
            }
            items.push(UsageAccountBillingByPool {
                pool_id: pool.id.parse::<u64>().unwrap_or(0),
                pool_name: pool.label.clone(),
                requests,
                priced_requests: usage_usize(&totals, "account_priced_requests"),
                unpriced_requests: usage_usize(&totals, "account_unpriced_requests"),
                cost_floor_applied_requests: usage_usize(
                    &totals,
                    "account_cost_floor_applied_requests",
                ),
                raw_cost_usd: usage_f64(&totals, "account_raw_cost_usd"),
                shaped_cost_usd: usage_f64(&totals, "account_shaped_cost_usd"),
                uplifted_cost_usd: usage_f64(&totals, "account_uplifted_cost_usd"),
                profit_usd: usage_f64(&totals, "account_profit_usd"),
                reported_cost_usd: usage_f64(&totals, "account_reported_cost_usd"),
                billable_cost_usd: usage_f64(&totals, "account_billable_cost_usd"),
                cost_floor_delta_usd: usage_f64(&totals, "account_cost_floor_delta_usd"),
            });
        }
        items.sort_by(|left, right| {
            right
                .uplifted_cost_usd
                .partial_cmp(&left.uplifted_cost_usd)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| right.requests.cmp(&left.requests))
                .then_with(|| left.pool_id.cmp(&right.pool_id))
        });
        items
    }

    pub(super) fn dashboard_series_from_cache(
        &self,
        specs: &[UsageDashboardWindowSpec],
        cache: &DashboardBucketCache,
    ) -> Vec<UsageSeriesPoint> {
        let mut points = Vec::with_capacity(specs.len());
        for spec in specs {
            let totals = cache.sum_bucket("global", "all", spec);
            points.push(UsageSeriesPoint {
                key: spec.key.clone(),
                label: spec.label.clone(),
                from: spec.from.to_rfc3339(),
                to: spec.to.to_rfc3339(),
                requests: usage_usize(&totals, "total_requests"),
                success_requests: usage_usize(&totals, "success_requests"),
                error_requests: usage_usize(&totals, "error_requests"),
                total_input_tokens: usage_i64(&totals, "total_input_tokens"),
                billable_input_tokens: usage_i64(&totals, "billable_input_tokens"),
                total_output_tokens: usage_i64(&totals, "total_output_tokens"),
                total_estimated_cost_usd: usage_f64(&totals, "total_estimated_cost_usd"),
                total_original_cost_usd: usage_f64(&totals, "total_original_cost_usd"),
            });
        }
        points
    }

    pub fn note_platform_cleanup_watermark(
        &self,
        platform: crate::common::contracts::platform::Platform,
        cutoff: DateTime<Utc>,
    ) -> i64 {
        let mut watermarks = self.platform_cleanup_watermarks.lock();
        let entry = watermarks.entry(platform).or_default();
        *entry = (*entry).max(cutoff.timestamp_micros().max(0));
        *entry
    }

    pub async fn advance_platform_cleanup_watermark(
        &self,
        platform: crate::common::contracts::platform::Platform,
        cutoff: DateTime<Utc>,
    ) -> anyhow::Result<i64> {
        self.ensure_observability_usage_store("advance platform cleanup watermark")?;
        let candidate = self.note_platform_cleanup_watermark(platform, cutoff);
        let mut manager = self.manager.clone();
        let value: i64 = redis::cmd("EVAL")
            .arg(ADVANCE_USAGE_CLEANUP_WATERMARK_SCRIPT)
            .arg(1)
            .arg(self.key(format!(
                "{USAGE_CLEANUP_WATERMARK_KEY}:platform:{}",
                platform.as_str()
            )))
            .arg(candidate)
            .query_async(&mut manager)
            .await?;
        self.note_platform_cleanup_watermark(
            platform,
            DateTime::from_timestamp_micros(value)
                .ok_or_else(|| anyhow::anyhow!("invalid Redis platform cleanup watermark"))?,
        );
        Ok(value)
    }

    pub async fn clear_platform_usage_snapshots(
        &self,
        platform: crate::common::contracts::platform::Platform,
        cutoff: DateTime<Utc>,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<RedisPatternDeleteStats> {
        self.ensure_observability_usage_store("clear platform usage snapshots")?;
        let mut stats = RedisPatternDeleteStats::default();
        let index = self.key(USAGE_RECORDS_INDEX_KEY);
        let prefix = self.key("usage:records:item:");
        let mut manager = self.manager.clone();
        let mut converged = false;
        for _ in 0..REDIS_PATTERN_DELETE_MAX_PASSES {
            if cancel.is_some_and(|value| value.load(Ordering::Acquire)) {
                stats.cancelled = true;
                break;
            }
            stats.scan_passes = stats.scan_passes.saturating_add(1);
            let mut cursor = 0_u64;
            let mut matched_this_pass = 0_usize;
            loop {
                let (next, entries): (u64, Vec<(String, f64)>) = redis::cmd("ZSCAN")
                    .arg(&index)
                    .arg(cursor)
                    .arg("COUNT")
                    .arg(REDIS_PATTERN_DELETE_SCAN_COUNT)
                    .query_async(&mut manager)
                    .await?;
                stats.scan_calls = stats.scan_calls.saturating_add(1);
                for (member, _) in entries {
                    if cancel.is_some_and(|value| value.load(Ordering::Acquire)) {
                        stats.cancelled = true;
                        break;
                    }
                    let item_key = format!("{prefix}{member}");
                    let encoded: Option<String> = manager.get(&item_key).await?;
                    let Some(encoded) = encoded else {
                        continue;
                    };
                    let record: crate::usage::UsageRecord = serde_json::from_str(&encoded)?;
                    let before = DateTime::parse_from_rfc3339(&record.created_at)
                        .map(|value| value.with_timezone(&Utc) < cutoff)
                        .unwrap_or(false);
                    if record.platform != platform || !before {
                        continue;
                    }
                    matched_this_pass = matched_this_pass.saturating_add(1);
                    let result: redis::RedisResult<i64> = redis::cmd("EVAL")
                        .arg(DELETE_MATCHING_USAGE_SNAPSHOT_SCRIPT)
                        .arg(2)
                        .arg(&item_key)
                        .arg(&index)
                        .arg(&encoded)
                        .arg(&member)
                        .query_async(&mut manager)
                        .await;
                    stats.delete_commands = stats.delete_commands.saturating_add(1);
                    stats.max_command_keys = stats.max_command_keys.max(1);
                    let removed = match result {
                        Ok(removed) => removed,
                        Err(error) if redis_unlink_is_unsupported(&error) => {
                            let removed = redis::cmd("EVAL")
                                .arg(DELETE_MATCHING_USAGE_SNAPSHOT_DEL_SCRIPT)
                                .arg(2)
                                .arg(&item_key)
                                .arg(&index)
                                .arg(&encoded)
                                .arg(&member)
                                .query_async::<i64>(&mut manager)
                                .await?;
                            stats.delete_commands = stats.delete_commands.saturating_add(1);
                            stats.used_del_fallback = true;
                            removed
                        }
                        Err(error) => return Err(error.into()),
                    };
                    stats.deleted_keys = stats.deleted_keys.saturating_add(removed.max(0) as usize);
                    tokio::task::yield_now().await;
                }
                if stats.cancelled {
                    break;
                }
                cursor = next;
                if cursor == 0 {
                    break;
                }
                tokio::task::yield_now().await;
            }
            if stats.cancelled {
                break;
            }
            if matched_this_pass == 0 {
                converged = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        stats.pass_limit_reached = !stats.cancelled && !converged;
        Ok(stats)
    }

    pub fn note_usage_cleanup_watermark(&self, cutoff: DateTime<Utc>) -> i64 {
        let cutoff_micros = cutoff.timestamp_micros().max(0);
        self.usage_cleanup_watermark_micros
            .fetch_max(cutoff_micros, Ordering::AcqRel)
            .max(cutoff_micros)
    }

    pub async fn advance_usage_cleanup_watermark(
        &self,
        cutoff: DateTime<Utc>,
    ) -> anyhow::Result<i64> {
        self.ensure_observability_usage_store("advance usage cleanup watermark")?;
        let local_cutoff = self.note_usage_cleanup_watermark(cutoff);
        let mut manager = self.manager.clone();
        let effective_cutoff: i64 = redis::cmd("EVAL")
            .arg(ADVANCE_USAGE_CLEANUP_WATERMARK_SCRIPT)
            .arg(1)
            .arg(self.key(USAGE_CLEANUP_WATERMARK_KEY))
            .arg(local_cutoff)
            .query_async(&mut manager)
            .await?;
        self.usage_cleanup_watermark_micros
            .fetch_max(effective_cutoff, Ordering::AcqRel);
        Ok(effective_cutoff)
    }

    pub async fn invalidate_usage_derived_cache(&self) -> anyhow::Result<()> {
        self.ensure_observability_usage_store("invalidate usage derived cache")?;
        let mut manager = self.manager.clone();
        let _: () = manager
            .set(self.key(USAGE_DERIVED_CACHE_INVALIDATED_KEY), "1")
            .await?;
        Ok(())
    }

    pub(super) async fn usage_derived_cache_is_invalidated(&self) -> anyhow::Result<bool> {
        let mut manager = self.manager.clone();
        manager
            .exists(self.key(USAGE_DERIVED_CACHE_INVALIDATED_KEY))
            .await
            .map_err(Into::into)
    }

    pub(super) async fn usage_totals_if_valid(
        &self,
    ) -> anyhow::Result<Option<HashMap<String, String>>> {
        let mut manager = self.manager.clone();
        let totals: HashMap<String, String> = redis::cmd("EVAL")
            .arg(READ_USAGE_TOTALS_IF_VALID_SCRIPT)
            .arg(2)
            .arg(self.key(USAGE_DERIVED_CACHE_INVALIDATED_KEY))
            .arg(self.key(USAGE_SUMMARY_TOTALS_KEY))
            .query_async(&mut manager)
            .await?;
        if totals.is_empty() {
            Ok(None)
        } else {
            Ok(Some(totals))
        }
    }

    pub async fn record_usage_summary(&self, record: &UsageRecord) -> anyhow::Result<bool> {
        self.ensure_observability_usage_store("record usage summary")?;
        self.record_usage_summary_with_cache_read_limit(
            record,
            USAGE_CACHE_READ_INLINE_BUCKET_LIMIT,
        )
        .await
    }

    pub(super) async fn record_usage_summary_with_cache_read_limit(
        &self,
        record: &UsageRecord,
        cache_read_bucket_limit: usize,
    ) -> anyhow::Result<bool> {
        let created_at = DateTime::parse_from_rfc3339(&record.created_at)
            .map(|created_at| created_at.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now());
        let permit = self
            .usage_summary_write_gate
            .acquire()
            .await
            .map_err(|_| anyhow::anyhow!("Redis usage summary 写入 gate 已关闭"))?;
        let snapshot_member = usage_dimension_hash(&record.id);
        let seen_key = self.key(format!("usage:summary:seen:{snapshot_member}"));
        let snapshot_key = self.key(usage_record_key(&snapshot_member));
        let snapshot_index_key = self.key(USAGE_RECORDS_INDEX_KEY);
        let snapshot_item_key_prefix = self.key("usage:records:item:");
        let snapshot_encoded = serde_json::to_string(record)?;
        let snapshot_cutoff_ms = Utc::now()
            .timestamp_millis()
            .saturating_sub((USAGE_RECORDS_TTL_SECS as i64).saturating_mul(1000));
        let mut manager = self.manager.clone();
        let realtime_key = usage_realtime_bucket_key(created_at.timestamp());
        let totals_key = self.key(USAGE_SUMMARY_TOTALS_KEY);
        let cache_read_key = self.key(USAGE_SUMMARY_CACHE_READ_KEY);
        let cache_read_index_key = self.key(USAGE_SUMMARY_CACHE_READ_INDEX_KEY);
        let cache_read_bucket = record.cache_read_input_tokens.max(0).to_string();
        let dashboard_cache_read_key = self.key(usage_dashboard_cache_read_bucket_key(
            usage_dashboard_hour_start(created_at.clone()).timestamp(),
        ));
        let realtime_key = self.key(realtime_key);

        let mut pipe = GuardedUsagePipeline::default();
        pipe.atomic()
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("total_requests")
            .arg(1i64)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg(if record.status == UsageRecordStatus::Success {
                "success_requests"
            } else {
                "error_requests"
            })
            .arg(1i64)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg(if record.stream {
                "stream_requests"
            } else {
                "non_stream_requests"
            })
            .arg(1i64)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("total_input_tokens")
            .arg(record.total_input_tokens as i64)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("total_output_tokens")
            .arg(record.output_tokens as i64)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("total_cache_read_input_tokens")
            .arg(record.cache_read_input_tokens as i64)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("total_cache_creation_input_tokens")
            .arg(record.cache_creation_input_tokens as i64)
            .cmd("HINCRBYFLOAT")
            .arg(&totals_key)
            .arg("total_estimated_cost_usd")
            .arg(record.estimated_cost_usd)
            .cmd("HINCRBYFLOAT")
            .arg(&totals_key)
            .arg("total_original_cost_usd")
            .arg(record.original_cost_usd)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg(if record.pricing_available {
                "priced_requests"
            } else {
                "unpriced_requests"
            })
            .arg(1i64)
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("simulated_requests")
            .arg(if record.simulated { 1i64 } else { 0i64 })
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("upstream_metadata_requests")
            .arg(if record.usage_source == UsageSource::UpstreamMetadata {
                1i64
            } else {
                0i64
            })
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("local_prompt_cache_requests")
            .arg(if record.usage_source == UsageSource::LocalPromptCache {
                1i64
            } else {
                0i64
            })
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("local_prompt_cache_input_tokens")
            .arg(if record.usage_source == UsageSource::LocalPromptCache {
                record.total_input_tokens as i64
            } else {
                0i64
            })
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("local_prompt_cache_read_input_tokens")
            .arg(if record.usage_source == UsageSource::LocalPromptCache {
                record.cache_read_input_tokens as i64
            } else {
                0i64
            })
            .cmd("HINCRBY")
            .arg(&totals_key)
            .arg("local_prompt_cache_creation_input_tokens")
            .arg(if record.usage_source == UsageSource::LocalPromptCache {
                record.cache_creation_input_tokens as i64
            } else {
                0i64
            })
            .cmd("HINCRBY")
            .arg(&cache_read_key)
            .arg(&cache_read_bucket)
            .arg(1i64)
            .cmd("ZADD")
            .arg(&cache_read_index_key)
            .arg(record.cache_read_input_tokens)
            .arg(&cache_read_bucket)
            .cmd("HINCRBY")
            .arg(&realtime_key)
            .arg("requests")
            .arg(1i64)
            .cmd("HINCRBY")
            .arg(&realtime_key)
            .arg(if record.status == UsageRecordStatus::Success {
                "success_requests"
            } else {
                "error_requests"
            })
            .arg(1i64)
            .cmd("HINCRBY")
            .arg(&realtime_key)
            .arg("input_tokens")
            .arg(record.total_input_tokens as i64)
            .cmd("HINCRBY")
            .arg(&realtime_key)
            .arg("output_tokens")
            .arg(record.output_tokens as i64)
            .cmd("HINCRBY")
            .arg(&realtime_key)
            .arg("billable_input_tokens")
            .arg(record.billable_input_tokens as i64)
            .cmd("EXPIRE")
            .arg(&realtime_key)
            .arg(USAGE_REALTIME_BUCKET_TTL_SECS);

        append_account_usage_summary(&mut pipe, &totals_key, record);
        append_usage_top_aggregate(
            &mut pipe,
            &self.key(USAGE_SUMMARY_TOP_CREDENTIALS_KEY),
            record.credential_id.map(|id| id.to_string()),
            record.credential_label.clone(),
            record,
            |key| self.key(usage_top_metrics_key("credential", key)),
        );
        append_usage_top_aggregate(
            &mut pipe,
            &self.key(USAGE_SUMMARY_TOP_CONVERSATIONS_KEY),
            record.conversation_id.clone(),
            None,
            record,
            |key| self.key(usage_top_metrics_key("conversation", key)),
        );
        append_usage_dashboard_rollups(&mut pipe, self, record, created_at);
        append_usage_dashboard_top_aggregate(
            &mut pipe,
            &self.key(USAGE_DASHBOARD_TOP_MODELS_KEY),
            "model",
            Some(non_empty_or_unknown(&record.model)),
            None,
            record,
            |key| self.key(usage_dashboard_top_metrics_key("model", key)),
        );
        append_usage_dashboard_top_aggregate(
            &mut pipe,
            &self.key(USAGE_DASHBOARD_TOP_CREDENTIALS_KEY),
            "credential",
            record.credential_id.map(|id| id.to_string()),
            record.credential_label.clone(),
            record,
            |key| self.key(usage_dashboard_top_metrics_key("credential", key)),
        );
        append_usage_dashboard_top_aggregate(
            &mut pipe,
            &self.key(USAGE_DASHBOARD_TOP_ENDPOINTS_KEY),
            "endpoint",
            Some(non_empty_or_unknown(&record.endpoint)),
            None,
            record,
            |key| self.key(usage_dashboard_top_metrics_key("endpoint", key)),
        );
        append_usage_dashboard_top_aggregate(
            &mut pipe,
            &self.key(USAGE_DASHBOARD_TOP_ACCOUNTS_KEY),
            "account",
            record.account_id.map(|id| id.to_string()),
            record.account_name.clone(),
            record,
            |key| self.key(usage_dashboard_top_metrics_key("account", key)),
        );
        if record.status != UsageRecordStatus::Success {
            append_usage_dashboard_top_aggregate(
                &mut pipe,
                &self.key(USAGE_DASHBOARD_TOP_ERRORS_KEY),
                "error",
                Some(
                    record
                        .error_type
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .unwrap_or(usage_status_value(record.status))
                        .to_string(),
                ),
                record
                    .error_message
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                record,
                |key| self.key(usage_dashboard_top_metrics_key("error", key)),
            );
        }

        let local_cutoff = self.usage_cleanup_watermark_micros.load(Ordering::Acquire);
        #[cfg(test)]
        self.usage_summary_write_round_trips
            .fetch_add(1, Ordering::Relaxed);
        let local_platform_cutoff = self
            .platform_cleanup_watermarks
            .lock()
            .get(&record.platform)
            .copied()
            .unwrap_or(0);
        let guarded_result = pipe
            .query_guarded_idempotent(
                &mut manager,
                &self.key(USAGE_CLEANUP_WATERMARK_KEY),
                &self.key(format!(
                    "{USAGE_CLEANUP_WATERMARK_KEY}:platform:{}",
                    record.platform.as_str()
                )),
                local_platform_cutoff,
                &self.key(USAGE_DERIVED_CACHE_INVALIDATED_KEY),
                &seen_key,
                &cache_read_key,
                &dashboard_cache_read_key,
                created_at.timestamp_micros().max(0),
                local_cutoff,
                USAGE_SUMMARY_SEEN_TTL_SECS,
                &cache_read_bucket,
                cache_read_bucket_limit,
                &snapshot_key,
                &snapshot_index_key,
                USAGE_RECORDS_TTL_SECS,
                &snapshot_member,
                created_at.timestamp_millis(),
                snapshot_cutoff_ms,
                USAGE_RECORDS_MAX_CACHED,
                USAGE_RECORDS_TRIM_BATCH,
                &snapshot_item_key_prefix,
                &snapshot_encoded,
            )
            .await;
        drop(permit);
        let (accepted, global_cutoff, platform_cutoff) = guarded_result?;
        self.usage_cleanup_watermark_micros
            .fetch_max(global_cutoff, Ordering::AcqRel);
        self.platform_cleanup_watermarks
            .lock()
            .entry(record.platform)
            .and_modify(|value| *value = (*value).max(platform_cutoff))
            .or_insert(platform_cutoff);
        Ok(accepted)
    }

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
        if let Some(request_id) = query
            .request_id
            .as_deref()
            .map(str::trim)
            .filter(|request_id| !request_id.is_empty())
        {
            if page > 1 {
                return Ok(Some(UsageRecordsPageResult {
                    page,
                    limit,
                    has_next: false,
                    records: Vec::new(),
                }));
            }
            let mut manager = self.manager.clone();
            let value: Option<String> = manager
                .get(self.key(usage_record_key(&usage_dimension_hash(request_id))))
                .await?;
            let mut records = Vec::new();
            if let Some(value) = value {
                if let Ok(record) = serde_json::from_str::<UsageRecord>(&value) {
                    if usage_record_matches_query(&record, &query) {
                        records.push(record);
                    }
                }
            }
            return Ok(Some(UsageRecordsPageResult {
                page,
                limit,
                has_next: false,
                records,
            }));
        }
        let target_start = page.saturating_sub(1).saturating_mul(limit);
        let target_len = limit.saturating_add(1);
        let target_matches = target_start.saturating_add(target_len);

        let mut manager = self.manager.clone();
        let index_key = self.key(USAGE_RECORDS_INDEX_KEY);
        let total_indexed: usize = manager.zcard(&index_key).await?;
        if total_indexed == 0 {
            return Ok(None);
        }
        if target_start >= total_indexed {
            return Ok(None);
        }

        let mut offset = 0usize;
        let mut scanned = 0usize;
        let mut matched = Vec::with_capacity(target_matches.min(256));
        while offset < total_indexed
            && matched.len() < target_matches
            && scanned < USAGE_RECORDS_QUERY_SCAN_LIMIT
        {
            let batch_size = (target_matches.saturating_sub(matched.len()))
                .max(limit)
                .min(250);
            let stop = offset
                .saturating_add(batch_size)
                .saturating_sub(1)
                .min(total_indexed.saturating_sub(1));
            let members: Vec<String> = manager
                .zrevrange(&index_key, offset as isize, stop as isize)
                .await?;
            if members.is_empty() {
                break;
            }
            scanned = scanned.saturating_add(members.len());

            let mut pipe = redis::pipe();
            for member in &members {
                pipe.cmd("GET").arg(self.key(usage_record_key(member)));
            }
            let values: Vec<Option<String>> = pipe.query_async(&mut manager).await?;
            for value in values.into_iter().flatten() {
                let Ok(record) = serde_json::from_str::<UsageRecord>(&value) else {
                    continue;
                };
                if usage_record_matches_query(&record, &query) {
                    matched.push(record);
                    if matched.len() >= target_matches {
                        break;
                    }
                }
            }

            offset = stop.saturating_add(1);
        }

        if matched.len() < target_matches
            && offset < total_indexed
            && scanned >= USAGE_RECORDS_QUERY_SCAN_LIMIT
        {
            return Ok(None);
        }

        let mut records = matched
            .into_iter()
            .skip(target_start)
            .take(target_len)
            .collect::<Vec<_>>();
        let has_next = records.len() > limit;
        if has_next {
            records.truncate(limit);
        }

        Ok(Some(UsageRecordsPageResult {
            page,
            limit,
            has_next,
            records,
        }))
    }

    pub async fn usage_summary(
        &self,
        high_cache_threshold: i32,
    ) -> anyhow::Result<Option<UsageSummary>> {
        self.ensure_observability_usage_store("read usage summary")?;
        let Some(totals) = self.usage_totals_if_valid().await? else {
            return Ok(None);
        };

        let Some(high_cache_requests) = self.high_cache_requests(high_cache_threshold).await?
        else {
            tracing::warn!(
                high_cache_threshold,
                "Redis usage summary cache-read bucket cardinality exceeds inline limit; falling back to PgSQL rollup"
            );
            return Ok(None);
        };

        let realtime = self.usage_realtime_stats().await?;
        let top_credentials = self
            .usage_top_aggregates(USAGE_SUMMARY_TOP_CREDENTIALS_KEY, "credential")
            .await?;
        let top_conversations = self
            .usage_top_aggregates(USAGE_SUMMARY_TOP_CONVERSATIONS_KEY, "conversation")
            .await?;

        Ok(Some(UsageSummary {
            total_requests: usage_usize(&totals, "total_requests"),
            success_requests: usage_usize(&totals, "success_requests"),
            error_requests: usage_usize(&totals, "error_requests"),
            high_cache_requests,
            total_input_tokens: usage_i64(&totals, "total_input_tokens"),
            total_output_tokens: usage_i64(&totals, "total_output_tokens"),
            total_cache_read_input_tokens: usage_i64(&totals, "total_cache_read_input_tokens"),
            total_cache_creation_input_tokens: usage_i64(
                &totals,
                "total_cache_creation_input_tokens",
            ),
            total_estimated_cost_usd: usage_f64(&totals, "total_estimated_cost_usd"),
            total_original_cost_usd: usage_f64(&totals, "total_original_cost_usd"),

            priced_requests: usage_usize(&totals, "priced_requests"),
            unpriced_requests: usage_usize(&totals, "unpriced_requests"),
            local_prompt_cache_requests: usage_usize(&totals, "local_prompt_cache_requests"),
            local_prompt_cache_input_tokens: usage_i64(&totals, "local_prompt_cache_input_tokens"),
            local_prompt_cache_read_input_tokens: usage_i64(
                &totals,
                "local_prompt_cache_read_input_tokens",
            ),
            local_prompt_cache_creation_input_tokens: usage_i64(
                &totals,
                "local_prompt_cache_creation_input_tokens",
            ),
            simulated_requests: usage_usize(&totals, "simulated_requests"),
            upstream_metadata_requests: usage_usize(&totals, "upstream_metadata_requests"),
            account_billing: UsageAccountBillingSummary {
                requests: usage_usize(&totals, "account_requests"),
                priced_requests: usage_usize(&totals, "account_priced_requests"),
                unpriced_requests: usage_usize(&totals, "account_unpriced_requests"),
                cost_floor_applied_requests: usage_usize(
                    &totals,
                    "account_cost_floor_applied_requests",
                ),
                raw_cost_usd: usage_f64(&totals, "account_raw_cost_usd"),
                shaped_cost_usd: usage_f64(&totals, "account_shaped_cost_usd"),
                uplifted_cost_usd: usage_f64(&totals, "account_uplifted_cost_usd"),
                profit_usd: usage_f64(&totals, "account_profit_usd"),
                reported_cost_usd: usage_f64(&totals, "account_reported_cost_usd"),
                billable_cost_usd: usage_f64(&totals, "account_billable_cost_usd"),
                cost_floor_delta_usd: usage_f64(&totals, "account_cost_floor_delta_usd"),
            },
            realtime,
            top_credentials,
            top_conversations,
        }))
    }

    pub(super) async fn high_cache_requests(
        &self,
        high_cache_threshold: i32,
    ) -> anyhow::Result<Option<usize>> {
        let mut manager = self.manager.clone();
        let cache_read_key = self.key(USAGE_SUMMARY_CACHE_READ_KEY);
        let cache_read_bucket_count: usize = manager.hlen(&cache_read_key).await?;
        if cache_read_bucket_count == 0 {
            return Ok(Some(0));
        }
        if cache_read_bucket_count > USAGE_CACHE_READ_INLINE_BUCKET_LIMIT {
            tracing::warn!(
                high_cache_threshold,
                cache_read_buckets = cache_read_bucket_count,
                inline_bucket_limit = USAGE_CACHE_READ_INLINE_BUCKET_LIMIT,
                "Redis usage high-cache summary read skipped due to high cardinality"
            );
            return Ok(None);
        }

        let started_at = std::time::Instant::now();
        let cache_read_totals: HashMap<String, String> = manager.hgetall(&cache_read_key).await?;
        let high_cache_requests = cache_read_totals
            .iter()
            .filter_map(|(tokens, requests)| {
                let tokens = tokens.parse::<i32>().ok()?;
                let requests = requests.parse::<usize>().ok()?;
                (tokens >= high_cache_threshold).then_some(requests)
            })
            .sum();

        let elapsed_ms = started_at.elapsed().as_millis();
        if elapsed_ms >= 10 || cache_read_bucket_count >= USAGE_CACHE_READ_INLINE_WARN_BUCKET_LIMIT
        {
            tracing::debug!(
                high_cache_threshold,
                cache_read_buckets = cache_read_bucket_count,
                inline_bucket_limit = USAGE_CACHE_READ_INLINE_BUCKET_LIMIT,
                elapsed_ms = elapsed_ms.min(u128::from(u64::MAX)) as u64,
                "Redis usage high-cache summary read"
            );
        }
        Ok(Some(high_cache_requests))
    }

    pub async fn usage_dashboard(
        &self,
        timezone: Option<&str>,
        high_cache_threshold: i32,
    ) -> anyhow::Result<Option<UsageDashboardResponse>> {
        self.ensure_observability_usage_store("read usage dashboard")?;
        let started_at = std::time::Instant::now();
        let Some(totals) = self.usage_totals_if_valid().await? else {
            return Ok(None);
        };
        let lifetime_requests = usage_usize(&totals, "total_requests");

        let now = Utc::now();
        let (timezone, offset) = usage_dashboard_timezone(timezone);
        let window_specs = usage_dashboard_windows(now, offset);
        let hourly_specs = usage_dashboard_hourly_windows(now, offset);
        let daily_specs = usage_dashboard_daily_windows(now, offset);
        let account_index = self.dashboard_account_index().await?;
        let bucket_cache = self
            .dashboard_bucket_cache(&window_specs, &hourly_specs, &daily_specs, &account_index)
            .await?;
        let mut windows = Vec::with_capacity(window_specs.len());
        for spec in &window_specs {
            windows.push(self.dashboard_window_from_cache(
                spec,
                high_cache_threshold,
                &account_index,
                &bucket_cache,
            ));
        }

        let has_window_data = windows
            .iter()
            .any(|window| window.summary.total_requests > 0);
        if lifetime_requests > 0 && !has_window_data {
            return Ok(None);
        }

        let (models, models_total) = self
            .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_MODELS_KEY, "model")
            .await?;
        let (credentials, credentials_total) = self
            .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_CREDENTIALS_KEY, "credential")
            .await?;
        let (endpoints, endpoints_total) = self
            .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_ENDPOINTS_KEY, "endpoint")
            .await?;
        let (errors, errors_total) = self
            .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_ERRORS_KEY, "error")
            .await?;
        let mut top = UsageDashboardTop::empty("lifetime");
        top.models = models;
        top.credentials = credentials;
        top.endpoints = endpoints;
        top.errors = errors;
        top.models_total = models_total;
        top.credentials_total = credentials_total;
        top.endpoints_total = endpoints_total;
        top.errors_total = errors_total;
        top.models_truncated = models_total > top.models.len();
        top.credentials_truncated = credentials_total > top.credentials.len();
        top.endpoints_truncated = endpoints_total > top.endpoints.len();
        top.errors_truncated = errors_total > top.errors.len();

        let elapsed_ms = started_at.elapsed().as_millis();
        if elapsed_ms >= 250 {
            tracing::warn!(
                elapsed_ms = elapsed_ms.min(u128::from(u64::MAX)) as u64,
                account_count = account_index.len(),
                "Redis usage dashboard read was slow"
            );
        } else {
            tracing::debug!(
                elapsed_ms = elapsed_ms.min(u128::from(u64::MAX)) as u64,
                account_count = account_index.len(),
                "Redis usage dashboard read"
            );
        }

        Ok(Some(UsageDashboardResponse {
            generated_at: now.to_rfc3339(),
            timezone,
            windows,
            series: UsageDashboardSeries {
                hourly_24h: self.dashboard_series_from_cache(&hourly_specs, &bucket_cache),
                daily_7d: self.dashboard_series_from_cache(&daily_specs, &bucket_cache),
            },
            top,
        }))
    }

    pub async fn usage_dashboard_windows_only(
        &self,
        timezone: Option<&str>,
        high_cache_threshold: i32,
    ) -> anyhow::Result<Option<(String, String, Vec<UsageDashboardWindow>)>> {
        self.ensure_observability_usage_store("read usage dashboard windows")?;
        let Some(totals) = self.usage_totals_if_valid().await? else {
            return Ok(None);
        };
        let lifetime_requests = usage_usize(&totals, "total_requests");

        let now = Utc::now();
        let (timezone, offset) = usage_dashboard_timezone(timezone);
        let window_specs = usage_dashboard_windows(now, offset);
        let account_index = self.dashboard_account_index().await?;
        let bucket_cache = self
            .dashboard_bucket_cache(&window_specs, &[], &[], &account_index)
            .await?;
        let mut windows = Vec::with_capacity(window_specs.len());
        for spec in &window_specs {
            windows.push(self.dashboard_window_from_cache(
                spec,
                high_cache_threshold,
                &account_index,
                &bucket_cache,
            ));
        }

        let has_window_data = windows
            .iter()
            .any(|window| window.summary.total_requests > 0);
        if lifetime_requests > 0 && !has_window_data {
            return Ok(None);
        }

        Ok(Some((now.to_rfc3339(), timezone, windows)))
    }

    pub async fn usage_dashboard_series_only(
        &self,
        timezone: Option<&str>,
    ) -> anyhow::Result<Option<(String, String, UsageDashboardSeries)>> {
        self.ensure_observability_usage_store("read usage dashboard series")?;
        let Some(_totals) = self.usage_totals_if_valid().await? else {
            return Ok(None);
        };

        let now = Utc::now();
        let (timezone, offset) = usage_dashboard_timezone(timezone);
        let hourly_specs = usage_dashboard_hourly_windows(now, offset);
        let daily_specs = usage_dashboard_daily_windows(now, offset);
        let hourly_cache = self.dashboard_series_cache(&hourly_specs).await?;
        let daily_cache = self.dashboard_series_cache(&daily_specs).await?;
        Ok(Some((
            now.to_rfc3339(),
            timezone,
            UsageDashboardSeries {
                hourly_24h: self.dashboard_series_from_cache(&hourly_specs, &hourly_cache),
                daily_7d: self.dashboard_series_from_cache(&daily_specs, &daily_cache),
            },
        )))
    }

    pub async fn usage_dashboard_top_only(
        &self,
    ) -> anyhow::Result<Option<(String, UsageDashboardTop)>> {
        self.ensure_observability_usage_store("read usage dashboard top")?;
        let Some(_totals) = self.usage_totals_if_valid().await? else {
            return Ok(None);
        };

        let now = Utc::now();
        Ok(Some((now.to_rfc3339(), {
            let mut top = UsageDashboardTop::empty("lifetime");
            let (models, models_total) = self
                .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_MODELS_KEY, "model")
                .await?;
            let (credentials, credentials_total) = self
                .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_CREDENTIALS_KEY, "credential")
                .await?;
            let (endpoints, endpoints_total) = self
                .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_ENDPOINTS_KEY, "endpoint")
                .await?;
            let (errors, errors_total) = self
                .dashboard_top_aggregates(USAGE_DASHBOARD_TOP_ERRORS_KEY, "error")
                .await?;
            top.models = models;
            top.credentials = credentials;
            top.endpoints = endpoints;
            top.errors = errors;
            top.models_total = models_total;
            top.credentials_total = credentials_total;
            top.endpoints_total = endpoints_total;
            top.errors_total = errors_total;
            top.models_truncated = models_total > top.models.len();
            top.credentials_truncated = credentials_total > top.credentials.len();
            top.endpoints_truncated = endpoints_total > top.endpoints.len();
            top.errors_truncated = errors_total > top.errors.len();
            top
        })))
    }

    pub async fn clear_usage_summary_aggregates_bounded(
        &self,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<RedisPatternDeleteStats> {
        self.ensure_observability_usage_store("clear usage summary aggregates")?;
        let mut stats = self
            .delete_pattern_bounded("usage:summary:*", cancel)
            .await?;
        stats.merge(
            self.delete_pattern_bounded("usage:dashboard:*", cancel)
                .await?,
        );
        Ok(stats)
    }

    pub async fn clear_usage_record_snapshots_bounded(
        &self,
        cancel: Option<&AtomicBool>,
    ) -> anyhow::Result<RedisPatternDeleteStats> {
        self.ensure_observability_usage_store("clear usage record snapshots")?;
        let (initial_index_deleted, initial_fallback) =
            self.unlink_count(USAGE_RECORDS_INDEX_KEY).await?;
        let mut stats = self
            .delete_pattern_bounded("usage:records:item:*", cancel)
            .await?;
        let (final_index_deleted, final_fallback) =
            self.unlink_count(USAGE_RECORDS_INDEX_KEY).await?;
        stats.deleted_keys = stats
            .deleted_keys
            .saturating_add(initial_index_deleted)
            .saturating_add(final_index_deleted);
        stats.delete_commands = stats
            .delete_commands
            .saturating_add(usize::from(initial_index_deleted > 0))
            .saturating_add(usize::from(final_index_deleted > 0));
        stats.max_command_keys = stats.max_command_keys.max(usize::from(
            initial_index_deleted > 0 || final_index_deleted > 0,
        ));
        stats.used_del_fallback |= initial_fallback || final_fallback;
        Ok(stats)
    }

    pub(super) async fn usage_realtime_stats(&self) -> anyhow::Result<UsageRealtimeStats> {
        let now = Utc::now().timestamp();
        let mut pipe = redis::pipe();
        for offset in 0..REALTIME_USAGE_WINDOW_SECS as i64 {
            pipe.cmd("HGETALL")
                .arg(self.key(usage_realtime_bucket_key(now - offset)));
        }
        let mut manager = self.manager.clone();
        let buckets: Vec<HashMap<String, String>> = pipe.query_async(&mut manager).await?;
        let mut requests = 0usize;
        let mut success_requests = 0usize;
        let mut error_requests = 0usize;
        let mut input_tokens = 0i64;
        let mut output_tokens = 0i64;
        let mut billable_input_tokens = 0i64;
        for bucket in buckets {
            requests += usage_usize(&bucket, "requests");
            success_requests += usage_usize(&bucket, "success_requests");
            error_requests += usage_usize(&bucket, "error_requests");
            input_tokens += usage_i64(&bucket, "input_tokens");
            output_tokens += usage_i64(&bucket, "output_tokens");
            billable_input_tokens += usage_i64(&bucket, "billable_input_tokens");
        }
        Ok(UsageRealtimeStats::from_totals_with_status(
            REALTIME_USAGE_WINDOW_SECS,
            requests,
            success_requests,
            error_requests,
            input_tokens,
            output_tokens,
            billable_input_tokens,
        ))
    }

    pub(super) async fn usage_top_aggregates(
        &self,
        index_key: &str,
        dimension: &str,
    ) -> anyhow::Result<Vec<UsageAggregate>> {
        let mut manager = self.manager.clone();
        let keys: Vec<String> = manager.zrevrange(self.key(index_key), 0, 9).await?;
        if keys.is_empty() {
            return Ok(Vec::new());
        }

        let mut pipe = redis::pipe();
        for key in &keys {
            pipe.cmd("HGETALL")
                .arg(self.key(usage_top_metrics_key(dimension, key)));
        }
        let metrics_list: Vec<HashMap<String, String>> = pipe.query_async(&mut manager).await?;
        let mut items = Vec::with_capacity(keys.len());
        for (key, metrics) in keys.into_iter().zip(metrics_list) {
            if metrics.is_empty() {
                continue;
            }
            items.push(UsageAggregate {
                key: metrics.get("key").cloned().unwrap_or(key),
                label: metrics
                    .get("label")
                    .filter(|value| !value.is_empty())
                    .cloned(),
                requests: usage_usize(&metrics, "requests"),
                cache_read_input_tokens: usage_i64(&metrics, "cache_read_input_tokens"),
                cache_creation_input_tokens: usage_i64(&metrics, "cache_creation_input_tokens"),
                estimated_cost_usd: usage_f64(&metrics, "estimated_cost_usd"),
                original_cost_usd: usage_f64(&metrics, "original_cost_usd"),
            });
        }
        Ok(items)
    }

    pub(super) fn dashboard_window_from_cache(
        &self,
        spec: &UsageDashboardWindowSpec,
        high_cache_threshold: i32,
        account_index: &[RedisAccountIndexItem],
        cache: &DashboardBucketCache,
    ) -> UsageDashboardWindow {
        let totals = cache.sum_bucket("global", "all", spec);
        let high_cache_requests = cache.high_cache_requests(spec, high_cache_threshold);
        let total_requests = usage_usize(&totals, "total_requests");
        let mut summary = dashboard_summary_from_values(&totals, high_cache_requests);
        summary.status_breakdown = self.dashboard_breakdown_from_cache(
            spec,
            "status",
            &USAGE_STATUS_VALUES,
            usage_status_label,
            total_requests,
            cache,
        );
        summary.usage_source_breakdown = self.dashboard_breakdown_from_cache(
            spec,
            "usage_source",
            &USAGE_SOURCE_VALUES,
            usage_source_label,
            total_requests,
            cache,
        );
        summary.account_billing_by_pool =
            self.dashboard_account_billing_by_pool_from_cache(spec, account_index, cache);

        UsageDashboardWindow {
            key: spec.key.clone(),
            label: spec.label.clone(),
            from: spec.from.to_rfc3339(),
            to: spec.to.to_rfc3339(),
            summary,
        }
    }

    pub(super) async fn dashboard_account_index(
        &self,
    ) -> anyhow::Result<Vec<RedisAccountIndexItem>> {
        let mut manager = self.manager.clone();
        let pool_ids: Vec<String> = manager
            .zrevrange(
                self.key(USAGE_DASHBOARD_TOP_ACCOUNTS_KEY),
                0,
                USAGE_DASHBOARD_ACCOUNT_LIMIT,
            )
            .await?;
        if pool_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut pipe = redis::pipe();
        for pool_id in pool_ids {
            pipe.cmd("HGETALL")
                .arg(self.key(usage_dashboard_top_metrics_key("account", &pool_id)));
        }
        let metrics_list: Vec<HashMap<String, String>> = pipe.query_async(&mut manager).await?;
        Ok(metrics_list
            .into_iter()
            .map(|metrics| {
                let id = metrics.get("key").cloned().unwrap_or_default();
                let label = metrics
                    .get("label")
                    .filter(|value| !value.trim().is_empty())
                    .cloned()
                    .unwrap_or_else(|| format!("#{}", id));
                RedisAccountIndexItem { id, label }
            })
            .filter(|item| !item.id.trim().is_empty())
            .collect())
    }

    pub(super) async fn dashboard_top_aggregates(
        &self,
        index_key: &str,
        dimension: &str,
    ) -> anyhow::Result<(Vec<UsageTopAggregate>, usize)> {
        let mut manager = self.manager.clone();
        let total: usize = manager.zcard(self.key(index_key)).await?;
        let keys: Vec<String> = manager.zrevrange(self.key(index_key), 0, 9).await?;
        if keys.is_empty() {
            return Ok((Vec::new(), total));
        }

        let mut pipe = redis::pipe();
        for key in &keys {
            pipe.cmd("HGETALL")
                .arg(self.key(usage_dashboard_top_metrics_key(dimension, key)));
        }
        let metrics_list: Vec<HashMap<String, String>> = pipe.query_async(&mut manager).await?;
        let mut items = Vec::with_capacity(keys.len());
        for (key, metrics) in keys.into_iter().zip(metrics_list) {
            if metrics.is_empty() {
                continue;
            }
            items.push(UsageTopAggregate {
                key: metrics.get("key").cloned().unwrap_or(key),
                label: metrics
                    .get("label")
                    .filter(|value| !value.is_empty())
                    .cloned(),
                requests: usage_usize(&metrics, "requests"),
                error_requests: usage_usize(&metrics, "error_requests"),
                total_input_tokens: usage_i64(&metrics, "total_input_tokens"),
                billable_input_tokens: usage_i64(&metrics, "billable_input_tokens"),
                total_output_tokens: usage_i64(&metrics, "total_output_tokens"),
                total_cache_read_input_tokens: usage_i64(&metrics, "total_cache_read_input_tokens"),
                total_cache_creation_input_tokens: usage_i64(
                    &metrics,
                    "total_cache_creation_input_tokens",
                ),
                total_estimated_cost_usd: usage_f64(&metrics, "total_estimated_cost_usd"),
                total_original_cost_usd: usage_f64(&metrics, "total_original_cost_usd"),
            });
        }
        items.sort_by_key(|item| {
            (
                std::cmp::Reverse((item.total_estimated_cost_usd * 1_000_000.0).round() as i64),
                std::cmp::Reverse(item.requests),
                std::cmp::Reverse(item.total_input_tokens),
            )
        });
        items.truncate(10);
        Ok((items, total))
    }
}

pub(super) fn usage_realtime_bucket_key(epoch_sec: i64) -> String {
    format!("usage:summary:rt:{}", epoch_sec)
}

pub(super) fn usage_top_metrics_key(dimension: &str, key: &str) -> String {
    format!(
        "usage:summary:top:{}:{}",
        dimension,
        usage_dimension_hash(key)
    )
}

pub(super) fn usage_dashboard_bucket_key(dimension: &str, key: &str, hour_epoch: i64) -> String {
    format!(
        "usage:dashboard:hour:{}:{}:{}",
        dimension,
        usage_dimension_hash(key),
        hour_epoch
    )
}

pub(super) fn usage_dashboard_cache_read_bucket_key(hour_epoch: i64) -> String {
    format!("usage:dashboard:hour:cache_read:{}", hour_epoch)
}

pub(super) fn usage_dashboard_cache_read_bucket_suffix(suffix: &str) -> bool {
    suffix.starts_with("usage:dashboard:hour:cache_read:")
}

pub(super) fn usage_dashboard_top_metrics_key(dimension: &str, key: &str) -> String {
    format!(
        "usage:dashboard:top:{}:{}",
        dimension,
        usage_dimension_hash(key)
    )
}

pub(super) fn usage_record_key(member: &str) -> String {
    format!("usage:records:item:{}", member)
}

pub(super) fn usage_dimension_hash(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    format!("{:x}", hasher.finalize())
}

pub(super) fn usage_dashboard_hour_start(created_at: DateTime<Utc>) -> DateTime<Utc> {
    created_at
        .with_minute(0)
        .and_then(|value| value.with_second(0))
        .and_then(|value| value.with_nanosecond(0))
        .unwrap_or(created_at)
}

pub(super) fn usage_dashboard_hour_epochs(from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<i64> {
    if to <= from {
        return Vec::new();
    }
    let start = usage_dashboard_hour_start(from);
    let inclusive_to = to - ChronoDuration::seconds(1);
    let end = usage_dashboard_hour_start(inclusive_to.max(from));
    let mut epochs = Vec::new();
    let mut cursor = start;
    while cursor <= end {
        epochs.push(cursor.timestamp());
        cursor += ChronoDuration::hours(1);
    }
    epochs
}

pub(super) fn append_usage_dashboard_rollups(
    pipe: &mut GuardedUsagePipeline,
    store: &RedisStore,
    record: &UsageRecord,
    created_at: DateTime<Utc>,
) {
    let hour_epoch = usage_dashboard_hour_start(created_at).timestamp();
    append_usage_dashboard_bucket_aggregate(
        pipe,
        &store.key(usage_dashboard_bucket_key("global", "all", hour_epoch)),
        record,
    );
    append_usage_dashboard_bucket_aggregate(
        pipe,
        &store.key(usage_dashboard_bucket_key(
            "status",
            usage_status_value(record.status),
            hour_epoch,
        )),
        record,
    );
    append_usage_dashboard_bucket_aggregate(
        pipe,
        &store.key(usage_dashboard_bucket_key(
            "usage_source",
            usage_source_value(record.usage_source),
            hour_epoch,
        )),
        record,
    );
    if let Some(account_id) = record.account_id {
        append_usage_dashboard_bucket_aggregate(
            pipe,
            &store.key(usage_dashboard_bucket_key(
                "account",
                &account_id.to_string(),
                hour_epoch,
            )),
            record,
        );
    }

    let cache_read_key = store.key(usage_dashboard_cache_read_bucket_key(hour_epoch));
    pipe.cmd("HINCRBY")
        .arg(&cache_read_key)
        .arg(record.cache_read_input_tokens.max(0).to_string())
        .arg(1i64)
        .cmd("EXPIRE")
        .arg(&cache_read_key)
        .arg(USAGE_DASHBOARD_BUCKET_TTL_SECS);
}

pub(super) fn append_usage_dashboard_bucket_aggregate(
    pipe: &mut GuardedUsagePipeline,
    key: &str,
    record: &UsageRecord,
) {
    let success = record.status == UsageRecordStatus::Success;
    pipe.cmd("HINCRBY")
        .arg(key)
        .arg("total_requests")
        .arg(1i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg(if success {
            "success_requests"
        } else {
            "error_requests"
        })
        .arg(1i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg(if record.stream {
            "stream_requests"
        } else {
            "non_stream_requests"
        })
        .arg(1i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg("total_input_tokens")
        .arg(record.total_input_tokens as i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg("billable_input_tokens")
        .arg(record.billable_input_tokens as i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg("total_output_tokens")
        .arg(record.output_tokens as i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg("total_cache_read_input_tokens")
        .arg(record.cache_read_input_tokens as i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg("total_cache_creation_input_tokens")
        .arg(record.cache_creation_input_tokens as i64)
        .cmd("HINCRBYFLOAT")
        .arg(key)
        .arg("total_estimated_cost_usd")
        .arg(record.estimated_cost_usd)
        .cmd("HINCRBYFLOAT")
        .arg(key)
        .arg("total_original_cost_usd")
        .arg(record.original_cost_usd)
        .cmd("HINCRBY")
        .arg(key)
        .arg(if record.pricing_available {
            "priced_requests"
        } else {
            "unpriced_requests"
        })
        .arg(1i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg("simulated_requests")
        .arg(if record.simulated { 1i64 } else { 0i64 })
        .cmd("HINCRBY")
        .arg(key)
        .arg("upstream_metadata_requests")
        .arg(if record.usage_source == UsageSource::UpstreamMetadata {
            1i64
        } else {
            0i64
        })
        .cmd("HINCRBY")
        .arg(key)
        .arg("duration_ms_sum")
        .arg(record.duration_ms.min(i64::MAX as u64) as i64)
        .cmd("HINCRBY")
        .arg(key)
        .arg("duration_ms_count")
        .arg(1i64);

    append_account_usage_summary(pipe, key, record);

    pipe.cmd("__USAGE_DURATION_MAX__")
        .arg(key)
        .arg(record.duration_ms.min(i64::MAX as u64) as i64)
        .arg(USAGE_DASHBOARD_BUCKET_TTL_SECS);
}

pub(super) fn append_account_usage_summary(
    pipe: &mut GuardedUsagePipeline,
    totals_key: &str,
    record: &UsageRecord,
) {
    if record.route_kind != Some(UsageRouteKind::Account) {
        return;
    }

    pipe.cmd("HINCRBY")
        .arg(totals_key)
        .arg("account_requests")
        .arg(1i64);
    if let Some(billing) = &record.account_billing {
        pipe.cmd("HINCRBY")
            .arg(totals_key)
            .arg(if billing.pricing_available {
                "account_priced_requests"
            } else {
                "account_unpriced_requests"
            })
            .arg(1i64)
            .cmd("HINCRBY")
            .arg(totals_key)
            .arg("account_cost_floor_applied_requests")
            .arg(if billing.cost_floor_applied {
                1i64
            } else {
                0i64
            })
            .cmd("HINCRBYFLOAT")
            .arg(totals_key)
            .arg("account_raw_cost_usd")
            .arg(billing.raw_cost_usd)
            .cmd("HINCRBYFLOAT")
            .arg(totals_key)
            .arg("account_shaped_cost_usd")
            .arg(billing.effective_shaped_cost_usd())
            .cmd("HINCRBYFLOAT")
            .arg(totals_key)
            .arg("account_uplifted_cost_usd")
            .arg(billing.effective_uplifted_cost_usd())
            .cmd("HINCRBYFLOAT")
            .arg(totals_key)
            .arg("account_profit_usd")
            .arg(billing.effective_profit_usd())
            .cmd("HINCRBYFLOAT")
            .arg(totals_key)
            .arg("account_reported_cost_usd")
            .arg(billing.reported_cost_usd)
            .cmd("HINCRBYFLOAT")
            .arg(totals_key)
            .arg("account_billable_cost_usd")
            .arg(billing.billable_cost_usd)
            .cmd("HINCRBYFLOAT")
            .arg(totals_key)
            .arg("account_cost_floor_delta_usd")
            .arg(billing.cost_floor_delta_usd);
    } else {
        pipe.cmd("HINCRBY")
            .arg(totals_key)
            .arg("account_unpriced_requests")
            .arg(1i64);
    }
}

pub(super) fn append_usage_dashboard_top_aggregate(
    pipe: &mut GuardedUsagePipeline,
    index_key: &str,
    _dimension: &str,
    key: Option<String>,
    label: Option<String>,
    record: &UsageRecord,
    metrics_key: impl FnOnce(&str) -> String,
) {
    let Some(key) = key
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
    else {
        return;
    };
    let metrics_key = metrics_key(&key);
    pipe.cmd("ZINCRBY")
        .arg(index_key)
        .arg(record.estimated_cost_usd)
        .arg(&key)
        .cmd("HSET")
        .arg(&metrics_key)
        .arg("key")
        .arg(&key)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("requests")
        .arg(1i64)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("error_requests")
        .arg(if record.status == UsageRecordStatus::Success {
            0i64
        } else {
            1i64
        })
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("total_input_tokens")
        .arg(record.total_input_tokens as i64)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("billable_input_tokens")
        .arg(record.billable_input_tokens as i64)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("total_output_tokens")
        .arg(record.output_tokens as i64)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("total_cache_read_input_tokens")
        .arg(record.cache_read_input_tokens as i64)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("total_cache_creation_input_tokens")
        .arg(record.cache_creation_input_tokens as i64)
        .cmd("HINCRBYFLOAT")
        .arg(&metrics_key)
        .arg("total_estimated_cost_usd")
        .arg(record.estimated_cost_usd)
        .cmd("HINCRBYFLOAT")
        .arg(&metrics_key)
        .arg("total_original_cost_usd")
        .arg(record.original_cost_usd);
    if let Some(label) = label.filter(|label| !label.trim().is_empty()) {
        pipe.cmd("HSET").arg(&metrics_key).arg("label").arg(label);
    }
}

pub(super) fn append_usage_top_aggregate(
    pipe: &mut GuardedUsagePipeline,
    index_key: &str,
    key: Option<String>,
    label: Option<String>,
    record: &UsageRecord,
    metrics_key: impl FnOnce(&str) -> String,
) {
    let Some(key) = key
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
    else {
        return;
    };
    let metrics_key = metrics_key(&key);
    pipe.cmd("ZINCRBY")
        .arg(index_key)
        .arg(record.estimated_cost_usd)
        .arg(&key)
        .cmd("HSET")
        .arg(&metrics_key)
        .arg("key")
        .arg(&key)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("requests")
        .arg(1i64)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("cache_read_input_tokens")
        .arg(record.cache_read_input_tokens as i64)
        .cmd("HINCRBY")
        .arg(&metrics_key)
        .arg("cache_creation_input_tokens")
        .arg(record.cache_creation_input_tokens as i64)
        .cmd("HINCRBYFLOAT")
        .arg(&metrics_key)
        .arg("estimated_cost_usd")
        .arg(record.estimated_cost_usd)
        .cmd("HINCRBYFLOAT")
        .arg(&metrics_key)
        .arg("original_cost_usd")
        .arg(record.original_cost_usd);
    if let Some(label) = label.filter(|label| !label.trim().is_empty()) {
        pipe.cmd("HSET").arg(&metrics_key).arg("label").arg(label);
    }
}

pub(super) fn dashboard_summary_from_values(
    values: &HashMap<String, String>,
    high_cache_requests: usize,
) -> UsageDashboardSummary {
    let total_requests = usage_usize(values, "total_requests");
    let error_requests = usage_usize(values, "error_requests");
    let total_input_tokens = usage_i64(values, "total_input_tokens");
    let total_cache_read_input_tokens = usage_i64(values, "total_cache_read_input_tokens");
    let duration_count = usage_i64(values, "duration_ms_count");
    let average_duration_ms = if duration_count > 0 {
        usage_i64(values, "duration_ms_sum") as f64 / duration_count as f64
    } else {
        0.0
    };

    UsageDashboardSummary {
        total_requests,
        success_requests: usage_usize(values, "success_requests"),
        error_requests,
        error_rate: usage_ratio(error_requests, total_requests),
        stream_requests: usage_usize(values, "stream_requests"),
        non_stream_requests: usage_usize(values, "non_stream_requests"),
        high_cache_requests,
        total_input_tokens,
        billable_input_tokens: usage_i64(values, "billable_input_tokens"),
        total_output_tokens: usage_i64(values, "total_output_tokens"),
        total_cache_read_input_tokens,
        total_cache_creation_input_tokens: usage_i64(values, "total_cache_creation_input_tokens"),
        cache_read_ratio: token_ratio(total_cache_read_input_tokens, total_input_tokens),
        total_estimated_cost_usd: usage_f64(values, "total_estimated_cost_usd"),
        total_original_cost_usd: usage_f64(values, "total_original_cost_usd"),

        priced_requests: usage_usize(values, "priced_requests"),
        unpriced_requests: usage_usize(values, "unpriced_requests"),
        average_duration_ms,
        p95_duration_ms: usage_i64(values, "duration_ms_max") as u64,

        simulated_requests: usage_usize(values, "simulated_requests"),
        upstream_metadata_requests: usage_usize(values, "upstream_metadata_requests"),
        account_billing: UsageAccountBillingSummary {
            requests: usage_usize(values, "account_requests"),
            priced_requests: usage_usize(values, "account_priced_requests"),
            unpriced_requests: usage_usize(values, "account_unpriced_requests"),
            cost_floor_applied_requests: usage_usize(values, "account_cost_floor_applied_requests"),
            raw_cost_usd: usage_f64(values, "account_raw_cost_usd"),
            shaped_cost_usd: usage_f64(values, "account_shaped_cost_usd"),
            uplifted_cost_usd: usage_f64(values, "account_uplifted_cost_usd"),
            profit_usd: usage_f64(values, "account_profit_usd"),
            reported_cost_usd: usage_f64(values, "account_reported_cost_usd"),
            billable_cost_usd: usage_f64(values, "account_billable_cost_usd"),
            cost_floor_delta_usd: usage_f64(values, "account_cost_floor_delta_usd"),
        },
        account_billing_by_pool: Vec::new(),
        status_breakdown: Vec::new(),
        usage_source_breakdown: Vec::new(),
    }
}

pub(super) fn sum_usage_hash_refs<'a>(
    buckets: impl Iterator<Item = &'a HashMap<String, String>>,
) -> HashMap<String, String> {
    let mut totals: HashMap<String, String> = HashMap::new();
    for bucket in buckets {
        for (key, value) in bucket {
            if key == "duration_ms_max" {
                let current = usage_i64(&totals, key);
                let candidate = value.parse::<i64>().unwrap_or(0).max(0);
                totals.insert(key.clone(), current.max(candidate).to_string());
            } else if usage_hash_field_is_float(key) {
                let next = usage_f64(&totals, key) + value.parse::<f64>().unwrap_or(0.0);
                totals.insert(key.clone(), next.to_string());
            } else {
                let next = usage_i64(&totals, key) + value.parse::<i64>().unwrap_or(0);
                totals.insert(key.clone(), next.max(0).to_string());
            }
        }
    }
    totals
}

pub(super) fn collect_dashboard_window_bucket_keys(
    suffixes: &mut Vec<String>,
    seen: &mut HashSet<String>,
    spec: &UsageDashboardWindowSpec,
    account_index: &[RedisAccountIndexItem],
) {
    for epoch in usage_dashboard_hour_epochs(spec.from, spec.to) {
        push_dashboard_bucket_suffix(
            suffixes,
            seen,
            usage_dashboard_bucket_key("global", "all", epoch),
        );
        push_dashboard_bucket_suffix(suffixes, seen, usage_dashboard_cache_read_bucket_key(epoch));
        for status in USAGE_STATUS_VALUES {
            push_dashboard_bucket_suffix(
                suffixes,
                seen,
                usage_dashboard_bucket_key("status", status, epoch),
            );
        }
        for source in USAGE_SOURCE_VALUES {
            push_dashboard_bucket_suffix(
                suffixes,
                seen,
                usage_dashboard_bucket_key("usage_source", source, epoch),
            );
        }
        for pool in account_index {
            push_dashboard_bucket_suffix(
                suffixes,
                seen,
                usage_dashboard_bucket_key("account", &pool.id, epoch),
            );
        }
    }
}

pub(super) fn collect_dashboard_global_bucket_keys(
    suffixes: &mut Vec<String>,
    seen: &mut HashSet<String>,
    spec: &UsageDashboardWindowSpec,
) {
    for epoch in usage_dashboard_hour_epochs(spec.from, spec.to) {
        push_dashboard_bucket_suffix(
            suffixes,
            seen,
            usage_dashboard_bucket_key("global", "all", epoch),
        );
    }
}

pub(super) fn push_dashboard_bucket_suffix(
    suffixes: &mut Vec<String>,
    seen: &mut HashSet<String>,
    suffix: String,
) {
    if seen.insert(suffix.clone()) {
        suffixes.push(suffix);
    }
}

pub(super) fn usage_hash_field_is_float(key: &str) -> bool {
    key.ends_with("_usd")
}

pub(super) fn usage_ratio(part: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 / total as f64
    }
}

pub(super) fn token_ratio(part: i64, total: i64) -> f64 {
    if total <= 0 {
        0.0
    } else {
        part.max(0) as f64 / total as f64
    }
}

pub(super) fn non_empty_or_unknown(value: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        "unknown".to_string()
    } else {
        value.to_string()
    }
}

pub(super) const USAGE_STATUS_VALUES: [&str; 5] = [
    "success",
    "error",
    "stream_error",
    "upstream_timeout",
    "client_dropped",
];

pub(super) const USAGE_SOURCE_VALUES: [&str; 5] = [
    "upstream_metadata",
    "local_prompt_cache",
    "context_estimate",
    "request_estimate",
    "none",
];

pub(super) fn usage_status_value(status: UsageRecordStatus) -> &'static str {
    match status {
        UsageRecordStatus::Success => "success",
        UsageRecordStatus::Error => "error",
        UsageRecordStatus::StreamError => "stream_error",
        UsageRecordStatus::UpstreamTimeout => "upstream_timeout",
        UsageRecordStatus::ClientDropped => "client_dropped",
    }
}

pub(super) fn usage_source_value(source: UsageSource) -> &'static str {
    match source {
        UsageSource::UpstreamMetadata => "upstream_metadata",
        UsageSource::LocalPromptCache => "local_prompt_cache",
        UsageSource::ContextEstimate => "context_estimate",
        UsageSource::RequestEstimate => "request_estimate",
        UsageSource::None => "none",
    }
}

pub(super) fn usage_status_label(value: &str) -> String {
    match value {
        "success" => "成功",
        "error" => "错误",
        "stream_error" => "流错误",
        "upstream_timeout" => "上游超时",
        "client_dropped" => "客户端断开",
        _ => value,
    }
    .to_string()
}

pub(super) fn usage_source_label(value: &str) -> String {
    match value {
        "upstream_metadata" => "上游 metadata",
        "local_prompt_cache" => "本地 prompt cache",
        "context_estimate" => "上下文估算",
        "request_estimate" => "请求估算",
        "none" => "无缓存",
        _ => value,
    }
    .to_string()
}

pub(super) fn usage_record_matches_query(record: &UsageRecord, query: &UsageRecordQuery) -> bool {
    if query
        .platform
        .is_some_and(|platform| record.platform != platform)
    {
        return false;
    }
    if let Some(request_id) = query.request_id.as_deref() {
        if record.id != request_id {
            return false;
        }
    }
    if let Some(q) = query.q.as_deref() {
        if !usage_record_matches_search(record, q) {
            return false;
        }
    }
    if let Some(endpoint) = query.endpoint.as_deref() {
        let endpoint = endpoint.trim().to_ascii_lowercase();
        if !endpoint.is_empty() && !record.endpoint.to_ascii_lowercase().contains(&endpoint) {
            return false;
        }
    }
    if let Some(route) = query
        .route
        .as_deref()
        .and_then(crate::usage::normalize_usage_route_filter)
        && crate::usage::usage_route_prefix_for_endpoint(&record.endpoint) != route
    {
        return false;
    }
    if let Some(conversation_id) = query.conversation_id.as_deref() {
        if record.conversation_id.as_deref() != Some(conversation_id) {
            return false;
        }
    }
    if let Some(request_api_key_id) = query.request_api_key_id.as_deref() {
        if record.request_api_key_id.as_deref() != Some(request_api_key_id) {
            return false;
        }
    }
    if let Some(credential_id) = query.credential_id {
        if record.credential_id != Some(credential_id) {
            return false;
        }
    }
    if let Some(account_id) = query.account_id {
        if record.account_id != Some(account_id) {
            return false;
        }
    }
    if let Some(route_kind) = query.route_kind {
        if record.route_kind != Some(route_kind) {
            return false;
        }
    }
    if let Some(model) = query.model.as_deref() {
        if record.model != model
            && record.upstream_model.as_deref() != Some(model)
            && record.external_outbound_model.as_deref() != Some(model)
        {
            return false;
        }
    }
    if let Some(status) = query.status {
        if record.status != status {
            return false;
        }
    }
    if let Some(source) = query.source {
        if record.usage_source != source {
            return false;
        }
    }
    if let Some(stream) = query.stream {
        if record.stream != stream {
            return false;
        }
    }
    if let Some(min_cache_read) = query.min_cache_read {
        if record.cache_read_input_tokens < min_cache_read {
            return false;
        }
    }
    if let Some(min_first_token_latency_ms) = query.min_first_token_latency_ms {
        if record
            .first_token_latency_ms
            .map_or(true, |value| value < min_first_token_latency_ms)
        {
            return false;
        }
    }
    if let Some(since) = query.since {
        let Some(created_at) = parse_usage_record_time(&record.created_at) else {
            return false;
        };
        if created_at < since {
            return false;
        }
    }
    if let Some(until) = query.until {
        let Some(created_at) = parse_usage_record_time(&record.created_at) else {
            return false;
        };
        if created_at > until {
            return false;
        }
    }
    true
}

pub(super) fn usage_record_matches_search(record: &UsageRecord, q: &str) -> bool {
    let q = q.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }

    let status = usage_status_value(record.status);
    let source = usage_source_value(record.usage_source);
    let credential_id = record.credential_id.map(|id| id.to_string());
    let account_id = record.account_id.map(|id| id.to_string());
    let estimated_cost = record.estimated_cost_usd.to_string();

    [
        Some(record.id.as_str()),
        Some(record.created_at.as_str()),
        Some(record.endpoint.as_str()),
        Some(record.model.as_str()),
        record.upstream_model.as_deref(),
        record.external_outbound_model.as_deref(),
        record.model_resolution_source.as_deref(),
        record.model_resolution_note.as_deref(),
        record.conversation_id.as_deref(),
        record.request_api_key_id.as_deref(),
        account_id.as_deref(),
        record.account_name.as_deref(),
        record.credential_label.as_deref(),
        Some(status),
        Some(source),
        record.error_type.as_deref(),
        record.error_message.as_deref(),
        record.error_detail.as_deref(),
        record.pricing_model.as_deref(),
        Some(estimated_cost.as_str()),
        credential_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|value| value.to_ascii_lowercase().contains(&q))
}

pub(super) fn parse_usage_record_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

pub(super) fn usage_i64(values: &HashMap<String, String>, key: &str) -> i64 {
    values
        .get(key)
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0)
        .max(0)
}

pub(super) fn usage_usize(values: &HashMap<String, String>, key: &str) -> usize {
    usage_i64(values, key) as usize
}

pub(super) fn usage_f64(values: &HashMap<String, String>, key: &str) -> f64 {
    values
        .get(key)
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.0)
}
