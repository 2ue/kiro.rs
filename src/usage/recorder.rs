#[allow(unused_imports)]
use super::*;

#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageRecorderStats {
    pub accepting: bool,
    pub in_memory_limit: usize,
    pub in_memory_records: usize,
    pub redis_enabled: bool,
    pub redis_queue_enabled: bool,
    pub redis_queue_capacity: usize,
    pub redis_queue_available: usize,
    pub redis_writer_accepted: u64,
    pub redis_writer_finished: u64,
    pub backpressured_redis_records: u64,
    pub dropped_redis_records: u64,
    pub postgres_enabled: bool,
    pub writer_queue_enabled: bool,
    pub writer_queue_capacity: usize,
    pub writer_queue_available: usize,
    pub writer_accepted: u64,
    pub writer_finished: u64,
    pub pending_persist_records: u64,
    pub abandoned_persist_records: u64,
    pub backpressured_persist_records: u64,
    pub dropped_persist_records: u64,
    pub rejected_after_shutdown: u64,
    pub rejected_by_cleanup_watermark: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageRecordOutcome {
    Accepted,
    RejectedShuttingDown,
    RejectedCleanupWatermark,
    RejectedPersistenceUnavailable,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageWriterDrainStatus {
    pub target: u64,
    pub finished: u64,
    pub drained: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageRecorderDrainReport {
    pub postgres: UsageWriterDrainStatus,
    pub redis: UsageWriterDrainStatus,
    pub timed_out: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct UsageRecorderShutdownReport {
    pub already_started: bool,
    pub drained: bool,
    pub timed_out: bool,
    pub postgres_abandoned: u64,
    pub redis_abandoned: u64,
    pub stats: UsageRecorderStats,
}

#[derive(Default)]
pub(super) struct UsageWriterProgress {
    pub(super) accepted: AtomicU64,
    pub(super) finished: AtomicU64,
    pub(super) changed: Notify,
}

impl UsageWriterProgress {
    pub(super) fn accepted(&self) -> u64 {
        self.accepted.load(Ordering::Acquire)
    }

    pub(super) fn finished(&self) -> u64 {
        self.finished.load(Ordering::Acquire)
    }

    pub(super) fn mark_accepted(&self) {
        self.accepted.fetch_add(1, Ordering::Release);
    }

    pub(super) fn mark_finished(&self, count: usize) {
        self.finished.fetch_add(count as u64, Ordering::Release);
        self.changed.notify_waiters();
    }

    pub(super) async fn wait_until(&self, target: u64) -> u64 {
        loop {
            let changed = self.changed.notified();
            let finished = self.finished();
            if finished >= target {
                return finished;
            }
            changed.await;
        }
    }
}

pub(super) struct UsageWriterControl {
    pub(super) sender: Mutex<Option<mpsc::Sender<UsageRecord>>>,
    pub(super) task: Mutex<Option<JoinHandle<()>>>,
    pub(super) progress: Arc<UsageWriterProgress>,
    cancellation: Option<tokio::sync::watch::Sender<bool>>,
    #[cfg(test)]
    pub(super) waiting_admissions: AtomicU64,
}

pub(super) enum UsageWriterEnqueueError {
    Full(UsageRecord),
    Closed(UsageRecord),
}

impl UsageWriterControl {
    pub(super) fn new(
        sender: mpsc::Sender<UsageRecord>,
        task: JoinHandle<()>,
        progress: Arc<UsageWriterProgress>,
        cancellation: Option<tokio::sync::watch::Sender<bool>>,
    ) -> Self {
        Self {
            sender: Mutex::new(Some(sender)),
            task: Mutex::new(Some(task)),
            progress,
            cancellation,
            #[cfg(test)]
            waiting_admissions: AtomicU64::new(0),
        }
    }

    pub(super) fn enqueue(&self, record: UsageRecord) -> Result<bool, UsageWriterEnqueueError> {
        let Some(sender) = self.sender.lock().as_ref().cloned() else {
            return Err(UsageWriterEnqueueError::Closed(record));
        };
        match sender.try_send(record) {
            Ok(()) => {
                self.progress.mark_accepted();
                Ok(false)
            }
            Err(mpsc::error::TrySendError::Closed(record)) => {
                Err(UsageWriterEnqueueError::Closed(record))
            }
            Err(mpsc::error::TrySendError::Full(record)) => {
                Err(UsageWriterEnqueueError::Full(record))
            }
        }
    }

    pub(super) async fn enqueue_with_backpressure(
        &self,
        record: UsageRecord,
    ) -> Result<(), UsageRecord> {
        let Some(sender) = self.sender.lock().as_ref().cloned() else {
            return Err(record);
        };
        let send = sender.send(record);
        tokio::pin!(send);
        #[cfg(test)]
        {
            let ready = std::future::poll_fn(|cx| {
                std::task::Poll::Ready(std::future::Future::poll(send.as_mut(), cx))
            })
            .await;
            if let std::task::Poll::Ready(result) = ready {
                return match result {
                    Ok(()) => {
                        self.progress.mark_accepted();
                        Ok(())
                    }
                    Err(error) => Err(error.0),
                };
            }
            self.waiting_admissions.fetch_add(1, Ordering::Release);
        }
        match send.await {
            Ok(()) => {
                self.progress.mark_accepted();
                Ok(())
            }
            Err(error) => Err(error.0),
        }
    }

    pub(super) fn close(&self) {
        self.sender.lock().take();
    }

    pub(super) fn take_task(&self) -> Option<JoinHandle<()>> {
        self.task.lock().take()
    }

    pub(super) fn cancel(&self) {
        if let Some(cancellation) = &self.cancellation {
            cancellation.send_replace(true);
        }
    }

    pub(super) fn queue_more_than_half_full(&self) -> bool {
        self.sender
            .lock()
            .as_ref()
            .is_some_and(|sender| sender.capacity() < sender.max_capacity() / 2)
    }

    pub(super) fn queue_stats(&self) -> (bool, usize, usize) {
        self.sender
            .lock()
            .as_ref()
            .map(|sender| (true, sender.max_capacity(), sender.capacity()))
            .unwrap_or((false, 0, 0))
    }
}

pub(super) struct UsageShutdownState {
    pub(super) started: AtomicBool,
    pub(super) complete: AtomicBool,
    pub(super) timed_out: AtomicBool,
    pub(super) changed: Notify,
    cancellation: tokio::sync::watch::Sender<bool>,
    admissions: Mutex<UsageAdmissionCounts>,
}

impl Default for UsageShutdownState {
    fn default() -> Self {
        Self {
            started: AtomicBool::new(false),
            complete: AtomicBool::new(false),
            timed_out: AtomicBool::new(false),
            changed: Notify::new(),
            cancellation: tokio::sync::watch::channel(false).0,
            admissions: Mutex::new(UsageAdmissionCounts::default()),
        }
    }
}

impl UsageShutdownState {
    async fn wait_for_admissions(&self) {
        loop {
            let changed = self.changed.notified();
            if self.admissions.lock().pending == 0 {
                return;
            }
            changed.await;
        }
    }
}

#[derive(Default)]
struct UsageAdmissionCounts {
    pending: u64,
    abandoned: u64,
}

struct UsageAdmission {
    shutdown: Arc<UsageShutdownState>,
    completed: bool,
}

impl UsageAdmission {
    fn new(shutdown: Arc<UsageShutdownState>) -> Self {
        shutdown.admissions.lock().pending += 1;
        Self {
            shutdown,
            completed: false,
        }
    }

    fn complete(&mut self) {
        self.completed = true;
    }
}

impl Drop for UsageAdmission {
    fn drop(&mut self) {
        {
            let mut counts = self.shutdown.admissions.lock();
            if !self.completed {
                counts.abandoned += 1;
            }
            counts.pending -= 1;
        }
        self.shutdown.changed.notify_waiters();
    }
}

async fn usage_admission_cancelled(mut cancellation: tokio::sync::watch::Receiver<bool>) {
    loop {
        if *cancellation.borrow_and_update() {
            return;
        }
        if cancellation.changed().await.is_err() {
            return;
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct CachedUsageDashboard {
    pub(super) timezone: String,
    pub(super) high_cache_threshold: i32,
    pub(super) revision: UsagePostgresCacheRevision,
    pub(super) stored_at: Instant,
    pub(super) response: UsageDashboardResponse,
}

#[derive(Debug, Clone)]
pub(super) struct CachedUsageSummary {
    pub(super) high_cache_threshold: i32,
    pub(super) revision: UsagePostgresCacheRevision,
    pub(super) stored_at: Instant,
    pub(super) response: UsageSummary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct UsagePostgresCacheRevision {
    pub(super) writer_accepted: u64,
    pub(super) writer_finished: u64,
    pub(super) cleanup_watermark_micros: i64,
}

/// Most recent usage records kept in memory, oldest first, with an id index.
///
/// Every request (rejections included) appends here. A record recorded again under the same id
/// (a late update) replaces the earlier one. The index keeps that check O(1); a linear scan over
/// thousands of records under this lock on every request was a hot spot during overloads.
#[derive(Debug, Default)]
pub(super) struct RecentUsageRecords {
    pub(super) records: VecDeque<UsageRecord>,
    pub(super) ids: HashSet<String>,
}

impl RecentUsageRecords {
    pub(super) fn with_capacity(capacity: usize) -> Self {
        Self {
            records: VecDeque::with_capacity(capacity),
            ids: HashSet::with_capacity(capacity),
        }
    }

    /// Appends `record`, replacing an earlier one with the same id, and returns the records
    /// that fell out so the caller can drop them after releasing the lock.
    #[must_use]
    pub(super) fn push_replacing(&mut self, record: UsageRecord, limit: usize) -> Vec<UsageRecord> {
        let mut removed = Vec::new();
        if !self.ids.insert(record.id.clone())
            && let Some(index) = self
                .records
                .iter()
                .position(|existing| existing.id == record.id)
        {
            removed.extend(self.records.remove(index));
        }
        self.records.push_back(record);
        while self.records.len() > limit {
            if let Some(evicted) = self.records.pop_front() {
                self.ids.remove(&evicted.id);
                removed.push(evicted);
            }
        }
        removed
    }

    /// 把记录裁到 `limit` 条以内，从最旧的开始丢；返回被丢的记录，调用方在锁外释放。
    pub(super) fn truncate_to(&mut self, limit: usize) -> Vec<UsageRecord> {
        let mut removed = Vec::new();
        while self.records.len() > limit {
            if let Some(evicted) = self.records.pop_front() {
                self.ids.remove(&evicted.id);
                removed.push(evicted);
            }
        }
        removed
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&UsageRecord) -> bool) {
        let ids = &mut self.ids;
        self.records.retain(|record| {
            let kept = keep(record);
            if !kept {
                ids.remove(&record.id);
            }
            kept
        });
    }
}

impl std::ops::Deref for RecentUsageRecords {
    type Target = VecDeque<UsageRecord>;

    fn deref(&self) -> &Self::Target {
        &self.records
    }
}

pub struct UsageRecorder {
    pub(super) observer: UsageRecordObserver,
    pub(super) records: Mutex<RecentUsageRecords>,
    /// 内存里保留的最近记录条数；运行配置 `usageRecordLimit` 改了即时生效。
    pub(super) limit: AtomicUsize,
    pub(super) postgres_store: Option<Arc<dyn UsagePersistence>>,
    pub(super) redis_store: Option<Arc<dyn UsageObservability>>,
    pub(super) writer: Option<Arc<UsageWriterControl>>,
    pub(super) redis_writer: Option<Arc<UsageWriterControl>>,
    pub(super) dashboard_query_gate: Arc<Semaphore>,
    pub(super) postgres_summary_cache: Mutex<Option<CachedUsageSummary>>,
    pub(super) postgres_dashboard_cache: Mutex<Option<CachedUsageDashboard>>,
    pub(super) lifecycle: Arc<tokio::sync::RwLock<()>>,
    pub(super) accepting: Arc<AtomicBool>,
    pub(super) shutdown: Arc<UsageShutdownState>,
    pub(super) rejected_after_shutdown: AtomicU64,
    pub(super) cleanup_watermark_micros: AtomicI64,
    pub(super) platform_cleanup_watermarks:
        Mutex<HashMap<crate::common::contracts::platform::Platform, i64>>,
    pub(super) rejected_by_cleanup_watermark: AtomicU64,
    pub(super) backpressured_persist_records: AtomicU64,
    /// Local scheduler rejections not persisted because the queue was over half full.
    pub(super) sampled_out_rejection_records: AtomicU64,
    pub(super) rejection_persist_sampler: crate::common::log_throttle::LogThrottle,
    pub(super) backpressured_redis_records: AtomicU64,
    pub(super) dropped_persist_records: Arc<AtomicU64>,
    pub(super) dropped_redis_records: Arc<AtomicU64>,
    /// Per-key usage limits; set once at startup. Every accepted record adds to its key's counters.
    pub(super) key_limits: OnceLock<Arc<RequestKeyLimiter>>,
}

pub(super) fn normalize_error_diagnostics(mut record: UsageRecord) -> UsageRecord {
    if matches!(record.status, UsageRecordStatus::Success)
        && record.error_message.is_none()
        && record.error_detail.is_none()
        && record.error_metadata.is_none()
        && record.raw_upstream_error.is_none()
        && record.public_error_message.is_none()
    {
        return record;
    }

    let (error_message, message_truncated) =
        truncate_error_text(record.error_message.take(), ERROR_DIAGNOSTIC_MAX_TEXT_BYTES);
    let (error_detail, detail_truncated) =
        truncate_error_text(record.error_detail.take(), ERROR_DIAGNOSTIC_MAX_TEXT_BYTES);
    let (public_error_message, public_message_truncated) = truncate_error_text(
        record.public_error_message.take(),
        ERROR_DIAGNOSTIC_MAX_TEXT_BYTES,
    );
    record.error_message = error_message;
    record.error_detail = error_detail;
    record.public_error_message = public_error_message;
    record.error_metadata = sanitize_error_metadata(
        record.error_metadata.take(),
        message_truncated,
        detail_truncated,
        public_message_truncated,
        ERROR_DIAGNOSTIC_MAX_METADATA_BYTES,
    );
    record.raw_upstream_error = record
        .raw_upstream_error
        .take()
        .map(RawUpstreamError::normalize);
    for attempt in &mut record.external_attempts {
        attempt.raw_upstream_error = attempt
            .raw_upstream_error
            .take()
            .map(RawUpstreamError::normalize);
    }
    record
}

pub(super) fn truncate_error_text(
    value: Option<String>,
    max_bytes: usize,
) -> (Option<String>, bool) {
    let Some(value) = value else {
        return (None, false);
    };
    if value.len() <= max_bytes {
        return (Some(value), false);
    }

    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    let mut truncated = value[..end].to_string();
    truncated.push_str("...");
    (Some(truncated), true)
}

pub(super) fn sanitize_error_metadata(
    value: Option<Value>,
    message_truncated: bool,
    detail_truncated: bool,
    public_message_truncated: bool,
    max_bytes: usize,
) -> Option<Value> {
    if value.is_none() && !message_truncated && !detail_truncated && !public_message_truncated {
        return None;
    }
    let mut value = value.unwrap_or_else(|| Value::Object(Map::new()));
    remove_duplicate_error_fields(&mut value);
    let original_bytes = serialized_len(&value);
    let mut metadata_truncated = false;
    if original_bytes > max_bytes {
        metadata_truncated = true;
        shrink_metadata_value(&mut value);
    }

    let mut final_bytes = serialized_len(&value);
    if final_bytes > max_bytes {
        value = Value::Object(Map::from_iter([
            ("metadataTruncated".to_string(), Value::Bool(true)),
            (
                "originalMetadataBytes".to_string(),
                Value::from(original_bytes as u64),
            ),
        ]));
        final_bytes = serialized_len(&value);
    }

    if message_truncated || detail_truncated || public_message_truncated || metadata_truncated {
        ensure_metadata_object_flags(
            &mut value,
            message_truncated,
            detail_truncated,
            public_message_truncated,
            metadata_truncated,
            original_bytes,
            final_bytes,
        );
    }

    Some(value)
}

pub(super) fn serialized_len(value: &Value) -> usize {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .unwrap_or(usize::MAX)
}

pub(super) fn remove_duplicate_error_fields(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let duplicate_keys = map
                .keys()
                .filter(|key| is_duplicate_error_metadata_key(key))
                .cloned()
                .collect::<Vec<_>>();
            for key in duplicate_keys {
                map.remove(&key);
            }
            for value in map.values_mut() {
                remove_duplicate_error_fields(value);
            }
        }
        Value::Array(items) => {
            for value in items {
                remove_duplicate_error_fields(value);
            }
        }
        _ => {}
    }
}

pub(super) fn is_duplicate_error_metadata_key(key: &str) -> bool {
    let normalized = key
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect::<String>();
    matches!(
        normalized.as_str(),
        "errorid"
            | "requestid"
            | "statuscode"
            | "errorstatuscode"
            | "source"
            | "errorsource"
            | "message"
            | "rawmessage"
            | "publicerrortype"
            | "publicstatuscode"
            | "internalsource"
            | "upstreamstatuscode"
    )
}

pub(super) fn shrink_metadata_value(value: &mut Value) {
    match value {
        Value::String(text) => {
            let (truncated, _) = truncate_error_text(
                Some(std::mem::take(text)),
                ERROR_DIAGNOSTIC_MAX_STRING_BYTES,
            );
            *text = truncated.unwrap_or_default();
        }
        Value::Array(items) => {
            if items.len() > ERROR_DIAGNOSTIC_MAX_ARRAY_ITEMS {
                items.truncate(ERROR_DIAGNOSTIC_MAX_ARRAY_ITEMS);
            }
            for item in items {
                shrink_metadata_value(item);
            }
        }
        Value::Object(map) => {
            for value in map.values_mut() {
                shrink_metadata_value(value);
            }
        }
        _ => {}
    }
}

pub(super) fn ensure_metadata_object_flags(
    value: &mut Value,
    message_truncated: bool,
    detail_truncated: bool,
    public_message_truncated: bool,
    metadata_truncated: bool,
    original_bytes: usize,
    final_bytes: usize,
) {
    if !value.is_object() {
        let old = std::mem::take(value);
        let mut map = Map::new();
        map.insert("value".to_string(), old);
        *value = Value::Object(map);
    }
    let Some(map) = value.as_object_mut() else {
        return;
    };
    if message_truncated {
        map.insert("messageTruncated".to_string(), Value::Bool(true));
    }
    if detail_truncated {
        map.insert("detailTruncated".to_string(), Value::Bool(true));
    }
    if public_message_truncated {
        map.insert("publicMessageTruncated".to_string(), Value::Bool(true));
    }
    if metadata_truncated {
        map.insert("metadataTruncated".to_string(), Value::Bool(true));
        map.insert(
            "originalMetadataBytes".to_string(),
            Value::from(original_bytes as u64),
        );
        map.insert(
            "finalMetadataBytes".to_string(),
            Value::from(final_bytes as u64),
        );
    }
}

impl UsageRecorder {
    #[cfg(test)]
    pub fn new(limit: usize) -> Self {
        Self::new_with_observer(limit, ignore_usage_record)
    }

    #[cfg(test)]
    pub fn new_with_observer(limit: usize, observer: UsageRecordObserver) -> Self {
        let limit = limit.max(1);
        Self {
            observer,
            records: Mutex::new(RecentUsageRecords::with_capacity(limit.min(1024))),
            limit: AtomicUsize::new(limit),
            postgres_store: None,
            redis_store: None,
            writer: None,
            redis_writer: None,
            dashboard_query_gate: Arc::new(Semaphore::new(USAGE_DASHBOARD_MAX_CONCURRENT_QUERIES)),
            postgres_summary_cache: Mutex::new(None),
            postgres_dashboard_cache: Mutex::new(None),
            lifecycle: Arc::new(tokio::sync::RwLock::new(())),
            accepting: Arc::new(AtomicBool::new(true)),
            shutdown: Arc::new(UsageShutdownState::default()),
            rejected_after_shutdown: AtomicU64::new(0),
            cleanup_watermark_micros: AtomicI64::new(0),
            platform_cleanup_watermarks: Mutex::new(HashMap::new()),
            rejected_by_cleanup_watermark: AtomicU64::new(0),
            backpressured_persist_records: AtomicU64::new(0),
            sampled_out_rejection_records: AtomicU64::new(0),
            rejection_persist_sampler: crate::common::log_throttle::LogThrottle::new(
                StdDuration::from_secs(1),
            ),
            backpressured_redis_records: AtomicU64::new(0),
            dropped_persist_records: Arc::new(AtomicU64::new(0)),
            dropped_redis_records: Arc::new(AtomicU64::new(0)),
            key_limits: OnceLock::new(),
        }
    }

    /// 运行配置改了 `usageRecordLimit` 时调用：新上限立即用于后续写入，调小时当场裁掉多出的旧记录。
    pub fn set_limit(&self, limit: usize) {
        let limit = limit.max(1);
        self.limit.store(limit, Ordering::Relaxed);
        let evicted = self.records.lock().truncate_to(limit);
        drop(evicted);
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn records_snapshot(&self) -> Vec<UsageRecord> {
        self.records.lock().iter().cloned().collect()
    }

    #[cfg(test)]
    pub(crate) fn with_postgres_and_redis(
        limit: usize,
        postgres_store: Arc<dyn UsagePersistence>,
        redis_store: Option<Arc<dyn UsageObservability>>,
    ) -> Self {
        Self::with_postgres_internal(limit, postgres_store, redis_store, ignore_usage_record)
    }

    pub(super) fn with_postgres_internal(
        limit: usize,
        postgres_store: Arc<dyn UsagePersistence>,
        redis_store: Option<Arc<dyn UsageObservability>>,
        observer: UsageRecordObserver,
    ) -> Self {
        let initial_cleanup_watermark = block_on_usage_store({
            let postgres_store = postgres_store.clone();
            async move { postgres_store.soft_delete_cleanup_watermark().await }
        })
        .unwrap_or_else(|err| {
            tracing::warn!(error = %err, "读取 usage cleanup watermark 失败，启动时暂按未清理处理");
            None
        });
        if let (Some(redis), Some(cutoff)) =
            (redis_store.as_ref(), initial_cleanup_watermark.as_ref())
        {
            redis.note_usage_cleanup_watermark(*cutoff);
        }
        let initial_cleanup_watermark_micros = initial_cleanup_watermark
            .as_ref()
            .map(|cutoff| cutoff.timestamp_micros().max(0))
            .unwrap_or(0);
        let mut initial_platform_watermarks = HashMap::new();
        for platform in crate::common::contracts::platform::Platform::ALL {
            let value = block_on_usage_store({
                let store = postgres_store.clone();
                async move { store.platform_cleanup_watermark(platform).await }
            })
            .unwrap_or_else(|error| {
                tracing::warn!(platform = platform.as_str(), %error, "读取平台清理水位失败");
                None
            });
            if let Some(cutoff) = value {
                initial_platform_watermarks.insert(platform, cutoff.timestamp_micros().max(0));
                if let Some(redis) = &redis_store {
                    redis.note_platform_cleanup_watermark(platform, cutoff);
                }
            }
        }
        let runtime_available = tokio::runtime::Handle::try_current().is_ok();
        let dropped_persist_records = Arc::new(AtomicU64::new(0));
        let dropped_redis_records = Arc::new(AtomicU64::new(0));
        let writer = if runtime_available {
            let (tx, rx) = mpsc::channel(USAGE_WRITER_QUEUE_CAPACITY);
            let progress = Arc::new(UsageWriterProgress::default());
            let (cancellation, cancellation_rx) = tokio::sync::watch::channel(false);
            let store = postgres_store.clone();
            let dropped = dropped_persist_records.clone();
            let worker_progress = progress.clone();
            let task = usage_fallback_runtime().spawn(usage_writer_loop(
                store,
                rx,
                dropped,
                worker_progress,
                cancellation_rx,
            ));
            Some(Arc::new(UsageWriterControl::new(
                tx,
                task,
                progress,
                Some(cancellation),
            )))
        } else {
            tracing::warn!(
                "创建 UsageRecorder 时没有运行中的 Tokio runtime，将同步写入 PgSQL usage"
            );
            None
        };
        let redis_writer = redis_store.as_ref().and_then(|redis| {
            if runtime_available {
                let (tx, rx) = mpsc::channel(USAGE_REDIS_WRITER_QUEUE_CAPACITY);
                let progress = Arc::new(UsageWriterProgress::default());
                let task = usage_fallback_runtime().spawn(usage_redis_writer_loop(
                    redis.clone(),
                    rx,
                    dropped_redis_records.clone(),
                    progress.clone(),
                ));
                Some(Arc::new(UsageWriterControl::new(tx, task, progress, None)))
            } else {
                tracing::warn!(
                    "创建 UsageRecorder 时没有运行中的 Tokio runtime，将同步写入 Redis usage summary"
                );
                None
            }
        });
        Self {
            observer,
            records: Mutex::new(RecentUsageRecords::with_capacity(limit.max(1).min(1024))),
            limit: AtomicUsize::new(limit.max(1)),
            postgres_store: Some(postgres_store),
            redis_store,
            writer,
            redis_writer,
            dashboard_query_gate: Arc::new(Semaphore::new(USAGE_DASHBOARD_MAX_CONCURRENT_QUERIES)),
            postgres_summary_cache: Mutex::new(None),
            postgres_dashboard_cache: Mutex::new(None),
            lifecycle: Arc::new(tokio::sync::RwLock::new(())),
            accepting: Arc::new(AtomicBool::new(true)),
            shutdown: Arc::new(UsageShutdownState::default()),
            rejected_after_shutdown: AtomicU64::new(0),
            cleanup_watermark_micros: AtomicI64::new(initial_cleanup_watermark_micros),
            platform_cleanup_watermarks: Mutex::new(initial_platform_watermarks),
            rejected_by_cleanup_watermark: AtomicU64::new(0),
            backpressured_persist_records: AtomicU64::new(0),
            sampled_out_rejection_records: AtomicU64::new(0),
            rejection_persist_sampler: crate::common::log_throttle::LogThrottle::new(
                StdDuration::from_secs(1),
            ),
            backpressured_redis_records: AtomicU64::new(0),
            dropped_persist_records,
            dropped_redis_records,
            key_limits: OnceLock::new(),
        }
    }

    /// Build the production recorder with PostgreSQL as the only usage data store.
    ///
    /// Scheduler coordination may use Redis independently, but it must not be attached here:
    /// per-request usage materialization can otherwise contend with scheduler operations on the
    /// same single-threaded Redis server.
    #[cfg(test)]
    pub fn with_postgres(limit: usize, postgres_store: Arc<dyn UsagePersistence>) -> Self {
        Self::with_postgres_internal(limit, postgres_store, None, ignore_usage_record)
    }

    /// Build the production recorder with an optional, independently configured observability
    /// Redis. Startup validates that this store does not share the business Redis authority.
    /// `None` deliberately means PostgreSQL-only; it must never be replaced by scheduler Redis.
    pub fn with_postgres_and_observability_redis(
        limit: usize,
        postgres_store: Arc<dyn UsagePersistence>,
        observability_redis_store: Option<Arc<dyn UsageObservability>>,
        observer: UsageRecordObserver,
    ) -> Self {
        assert!(
            observability_redis_store
                .as_ref()
                .is_none_or(|redis| redis.is_observability()),
            "UsageRecorder observability materialization must not use business Redis"
        );
        Self::with_postgres_internal(limit, postgres_store, observability_redis_store, observer)
    }

    /// Counts usage against per-key limits from now on. Later calls are ignored.
    pub fn set_key_limits(&self, limiter: Arc<RequestKeyLimiter>) {
        let _ = self.key_limits.set(limiter);
    }

    fn add_key_usage(&self, record: &UsageRecord, created_at: DateTime<Utc>) {
        let (Some(limiter), Some(key_id)) =
            (self.key_limits.get(), record.request_api_key_id.as_deref())
        else {
            return;
        };
        limiter.spawn_record(
            &record.id,
            key_id,
            created_at,
            key_usage_delta_for_record(record),
        );
    }

    pub fn record(&self, record: UsageRecord) -> UsageRecordOutcome {
        if !self.accepting.load(Ordering::Acquire) {
            self.rejected_after_shutdown.fetch_add(1, Ordering::Relaxed);
            return UsageRecordOutcome::RejectedShuttingDown;
        }
        let lifecycle = match self.lifecycle.try_read() {
            Ok(lifecycle) => lifecycle,
            Err(_) => {
                return match block_on_usage_runtime(self.record_async(record)) {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        let dropped =
                            self.dropped_persist_records.fetch_add(1, Ordering::Relaxed) + 1;
                        tracing::error!(dropped, error = %error, "无法运行 usage 持久化任务");
                        UsageRecordOutcome::RejectedPersistenceUnavailable
                    }
                };
            }
        };
        let record = match self.prepare_record(record) {
            Ok(record) => record,
            Err(outcome) => return outcome,
        };
        self.finish_record(record.clone());
        self.schedule_usage_postgres_sync(record);
        drop(lifecycle);
        UsageRecordOutcome::Accepted
    }

    pub async fn record_async(&self, record: UsageRecord) -> UsageRecordOutcome {
        let cancellation = self.shutdown.cancellation.subscribe();
        let lifecycle = tokio::select! {
            biased;
            _ = usage_admission_cancelled(cancellation) => {
                self.rejected_after_shutdown.fetch_add(1, Ordering::Relaxed);
                return UsageRecordOutcome::RejectedShuttingDown;
            }
            lifecycle = self.lifecycle.clone().read_owned() => lifecycle,
        };
        let record = match self.prepare_record(record) {
            Ok(record) => record,
            Err(outcome) => return outcome,
        };
        self.finish_record(record.clone());
        if let Some(task) = self.schedule_usage_postgres(record, lifecycle) {
            if let Err(error) = task.await {
                tracing::error!(error = %error, "usage 持久化入队任务异常退出");
            }
        }
        UsageRecordOutcome::Accepted
    }

    fn prepare_record(&self, record: UsageRecord) -> Result<UsageRecord, UsageRecordOutcome> {
        if !self.accepting.load(Ordering::Acquire) {
            let rejected = self.rejected_after_shutdown.fetch_add(1, Ordering::Relaxed) + 1;
            if should_log_usage_counter(rejected) {
                tracing::warn!(rejected, "UsageRecorder 已停止接收，拒绝新的 usage record");
            }
            return Err(UsageRecordOutcome::RejectedShuttingDown);
        }
        let record = normalize_error_diagnostics(record);
        (self.observer)(&record);
        let created_at = parse_record_time(&record.created_at).unwrap_or_else(Utc::now);
        let record_micros = created_at.timestamp_micros().max(0);
        let cleanup_watermark = self.cleanup_watermark_micros.load(Ordering::Acquire).max(
            self.platform_cleanup_watermarks
                .lock()
                .get(&record.platform)
                .copied()
                .unwrap_or(0),
        );
        if record_micros < cleanup_watermark {
            let rejected = self
                .rejected_by_cleanup_watermark
                .fetch_add(1, Ordering::Relaxed)
                + 1;
            if should_log_usage_counter(rejected) {
                tracing::debug!(
                    rejected,
                    request_id = %record.id,
                    record_micros,
                    cleanup_watermark,
                    "usage record 早于清理 watermark，拒绝晚到重放"
                );
            }
            return Err(UsageRecordOutcome::RejectedCleanupWatermark);
        }

        self.add_key_usage(&record, created_at);
        Ok(record)
    }

    fn finish_record(&self, record: UsageRecord) {
        // Clone and drop outside the lock: every request records here, and a record carries
        // several strings and diagnostics.
        let in_memory = record.clone();
        let limit = self.limit.load(Ordering::Relaxed);
        let evicted = self.records.lock().push_replacing(in_memory, limit);
        drop(evicted);

        self.record_usage_redis(record);
    }

    fn admit_persist_record(&self, record: &mut UsageRecord, writer: &UsageWriterControl) -> bool {
        if !is_local_scheduler_rejection_record(record) || !writer.queue_more_than_half_full() {
            return true;
        }
        match self.rejection_persist_sampler.admit() {
            Some(skipped) => {
                if skipped > 0 {
                    let note =
                        format!(" (persist sampled: {skipped} similar rejections not stored)");
                    match record.error_detail.as_mut() {
                        Some(detail) => detail.push_str(&note),
                        None => record.error_detail = Some(note.trim_start().to_string()),
                    }
                }
                true
            }
            None => {
                self.sampled_out_rejection_records
                    .fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    fn schedule_usage_postgres(
        &self,
        mut record: UsageRecord,
        lifecycle: tokio::sync::OwnedRwLockReadGuard<()>,
    ) -> Option<JoinHandle<()>> {
        if let Some(writer) = &self.writer {
            // Under an overload most records are local scheduler rejections (queue full),
            // multiplied by gateway retries. Once the persist queue is half full they would
            // crowd out the records that matter (successes, billing) and keep the writer behind
            // for minutes. Keep one rejection a second then, carrying how many it stands for.
            if !self.admit_persist_record(&mut record, writer) {
                drop(lifecycle);
                return None;
            }
            match writer.enqueue(record) {
                Ok(false) => {
                    drop(lifecycle);
                    None
                }
                Ok(true) => {
                    self.backpressured_persist_records
                        .fetch_add(1, Ordering::Relaxed);
                    drop(lifecycle);
                    None
                }
                Err(UsageWriterEnqueueError::Full(record)) => {
                    let count = self
                        .backpressured_persist_records
                        .fetch_add(1, Ordering::Relaxed)
                        + 1;
                    if should_log_usage_counter(count) {
                        tracing::warn!(count, "PgSQL usage 队列已满，等待写入队列释放容量");
                    }
                    let writer = writer.clone();
                    let store = self.postgres_store.clone();
                    let dropped = self.dropped_persist_records.clone();
                    let admission = UsageAdmission::new(self.shutdown.clone());
                    Some(usage_fallback_runtime().spawn(async move {
                        persist_usage_admission(
                            record,
                            store,
                            Some(writer),
                            dropped,
                            admission,
                            true,
                        )
                        .await;
                        drop(lifecycle);
                    }))
                }
                Err(UsageWriterEnqueueError::Closed(record)) => {
                    let count = self
                        .backpressured_persist_records
                        .fetch_add(1, Ordering::Relaxed)
                        + 1;
                    if should_log_usage_counter(count) {
                        tracing::warn!(
                            count,
                            "PgSQL usage writer 已关闭，对当前记录执行异步持久化回退"
                        );
                    }
                    let writer = writer.clone();
                    let store = self.postgres_store.clone();
                    let dropped = self.dropped_persist_records.clone();
                    let admission = UsageAdmission::new(self.shutdown.clone());
                    Some(usage_fallback_runtime().spawn(async move {
                        persist_usage_admission(
                            record,
                            store,
                            Some(writer),
                            dropped,
                            admission,
                            false,
                        )
                        .await;
                        drop(lifecycle);
                    }))
                }
            }
        } else if self.postgres_store.is_some() {
            let store = self.postgres_store.clone();
            let dropped = self.dropped_persist_records.clone();
            let admission = UsageAdmission::new(self.shutdown.clone());
            Some(usage_fallback_runtime().spawn(async move {
                persist_usage_admission(record, store, None, dropped, admission, false).await;
                drop(lifecycle);
            }))
        } else {
            drop(lifecycle);
            None
        }
    }

    fn schedule_usage_postgres_sync(&self, mut record: UsageRecord) {
        if let Some(writer) = &self.writer {
            if !self.admit_persist_record(&mut record, writer) {
                return;
            }
            match writer.enqueue(record) {
                Ok(false) => {}
                Ok(true) => {
                    self.backpressured_persist_records
                        .fetch_add(1, Ordering::Relaxed);
                }
                Err(UsageWriterEnqueueError::Full(record)) => {
                    let count = self
                        .backpressured_persist_records
                        .fetch_add(1, Ordering::Relaxed)
                        + 1;
                    if should_log_usage_counter(count) {
                        tracing::warn!(count, "PgSQL usage 队列已满，同步调用将等待异步入队完成");
                    }
                    if self.postgres_store.is_none() {
                        let dropped =
                            self.dropped_persist_records.fetch_add(1, Ordering::Relaxed) + 1;
                        if should_log_usage_counter(dropped) {
                            tracing::warn!(
                                dropped,
                                "PgSQL usage writer 已满且没有持久层回退，丢弃当前记录"
                            );
                        }
                        return;
                    }
                    let writer = writer.clone();
                    let store = self.postgres_store.clone();
                    let dropped_records = self.dropped_persist_records.clone();
                    let admission = UsageAdmission::new(self.shutdown.clone());
                    if let Err(error) = block_on_usage_runtime(async move {
                        persist_usage_admission(
                            record,
                            store,
                            Some(writer),
                            dropped_records,
                            admission,
                            true,
                        )
                        .await;
                    }) {
                        let dropped =
                            self.dropped_persist_records.fetch_add(1, Ordering::Relaxed) + 1;
                        tracing::error!(dropped, error = %error, "等待 PgSQL usage 写入队列失败");
                    }
                }
                Err(UsageWriterEnqueueError::Closed(record)) => {
                    let count = self
                        .backpressured_persist_records
                        .fetch_add(1, Ordering::Relaxed)
                        + 1;
                    if should_log_usage_counter(count) {
                        tracing::warn!(
                            count,
                            "PgSQL usage writer 已关闭，对当前记录执行持久化回退"
                        );
                    }
                    self.persist_usage_postgres_fallback_sync(record, Some(writer));
                }
            }
        } else if self.postgres_store.is_some() {
            self.persist_usage_postgres_fallback_sync(record, None);
        }
    }

    fn persist_usage_postgres_fallback_sync(
        &self,
        record: UsageRecord,
        writer: Option<&Arc<UsageWriterControl>>,
    ) {
        let store = self.postgres_store.clone();
        let writer = writer.cloned();
        let dropped_records = self.dropped_persist_records.clone();
        let admission = UsageAdmission::new(self.shutdown.clone());
        if let Err(error) = block_on_usage_runtime(async move {
            persist_usage_admission(record, store, writer, dropped_records, admission, false).await;
        }) {
            let dropped = self.dropped_persist_records.fetch_add(1, Ordering::Relaxed) + 1;
            tracing::error!(dropped, error = %error, "无法运行 PgSQL usage 持久化回退");
        }
    }

    pub(super) fn record_usage_redis(&self, record: UsageRecord) {
        if self.redis_store.is_none() {
            return;
        }
        if let Some(writer) = &self.redis_writer {
            match writer.enqueue(record) {
                Ok(false) => {}
                Ok(true) => {
                    self.backpressured_redis_records
                        .fetch_add(1, Ordering::Relaxed);
                }
                Err(UsageWriterEnqueueError::Full(_record)) => {
                    let count = self
                        .backpressured_redis_records
                        .fetch_add(1, Ordering::Relaxed)
                        + 1;
                    let dropped = self.dropped_redis_records.fetch_add(1, Ordering::Relaxed) + 1;
                    if should_log_usage_counter(count) {
                        tracing::warn!(
                            count,
                            dropped,
                            "Redis usage 队列已满，已丢弃本条 summary 记录以避免阻塞主请求"
                        );
                    }
                }
                Err(UsageWriterEnqueueError::Closed(_record)) => {
                    let dropped = self.dropped_redis_records.fetch_add(1, Ordering::Relaxed) + 1;
                    if should_log_usage_counter(dropped) {
                        tracing::warn!(
                            dropped,
                            "Redis usage writer 已关闭，已丢弃本条 summary 记录以避免阻塞主请求"
                        );
                    }
                }
            }
            return;
        }

        let dropped = self.dropped_redis_records.fetch_add(1, Ordering::Relaxed) + 1;
        if should_log_usage_counter(dropped) {
            tracing::warn!(
                dropped,
                "Redis usage writer 不可用，已丢弃本条 summary 记录以避免阻塞主请求"
            );
        }
    }

    pub fn writer_stats(&self) -> UsageRecorderStats {
        let in_memory_records = self.records.lock().len();
        let (writer_queue_enabled, writer_queue_capacity, writer_queue_available) = self
            .writer
            .as_ref()
            .map(|writer| writer.queue_stats())
            .unwrap_or((false, 0, 0));
        let (redis_queue_enabled, redis_queue_capacity, redis_queue_available) = self
            .redis_writer
            .as_ref()
            .map(|writer| writer.queue_stats())
            .unwrap_or((false, 0, 0));
        let admissions = self.shutdown.admissions.lock();
        UsageRecorderStats {
            accepting: self.accepting.load(Ordering::Acquire),
            in_memory_limit: self.limit.load(Ordering::Relaxed),
            in_memory_records,
            redis_enabled: self.redis_store.is_some(),
            redis_queue_enabled,
            redis_queue_capacity,
            redis_queue_available,
            redis_writer_accepted: self
                .redis_writer
                .as_ref()
                .map(|writer| writer.progress.accepted())
                .unwrap_or(0),
            redis_writer_finished: self
                .redis_writer
                .as_ref()
                .map(|writer| writer.progress.finished())
                .unwrap_or(0),
            backpressured_redis_records: self.backpressured_redis_records.load(Ordering::Relaxed),
            dropped_redis_records: self.dropped_redis_records.load(Ordering::Relaxed),
            postgres_enabled: self.postgres_store.is_some(),
            writer_queue_enabled,
            writer_queue_capacity,
            writer_queue_available,
            writer_accepted: self
                .writer
                .as_ref()
                .map(|writer| writer.progress.accepted())
                .unwrap_or(0),
            writer_finished: self
                .writer
                .as_ref()
                .map(|writer| writer.progress.finished())
                .unwrap_or(0),
            pending_persist_records: admissions.pending,
            abandoned_persist_records: admissions.abandoned,
            backpressured_persist_records: self
                .backpressured_persist_records
                .load(Ordering::Relaxed),
            dropped_persist_records: self.dropped_persist_records.load(Ordering::Relaxed),
            rejected_after_shutdown: self.rejected_after_shutdown.load(Ordering::Relaxed),
            rejected_by_cleanup_watermark: self
                .rejected_by_cleanup_watermark
                .load(Ordering::Relaxed),
        }
    }

    pub async fn drain(&self, timeout: StdDuration) -> UsageRecorderDrainReport {
        let deadline = tokio::time::Instant::now() + timeout;
        let lifecycle = self.lifecycle.clone();
        let _lifecycle = match tokio::time::timeout_at(deadline, lifecycle.write_owned()).await {
            Ok(guard) => guard,
            Err(_) => {
                let (mut postgres, _) = drain_usage_writer(self.writer.as_deref(), deadline).await;
                let (mut redis, _) =
                    drain_usage_writer(self.redis_writer.as_deref(), deadline).await;
                postgres.drained = false;
                redis.drained = false;
                return UsageRecorderDrainReport {
                    postgres,
                    redis,
                    timed_out: true,
                };
            }
        };
        drop(_lifecycle);
        let (postgres, postgres_timed_out) =
            drain_usage_writer(self.writer.as_deref(), deadline).await;
        let (redis, redis_timed_out) =
            drain_usage_writer(self.redis_writer.as_deref(), deadline).await;
        UsageRecorderDrainReport {
            postgres,
            redis,
            timed_out: postgres_timed_out || redis_timed_out,
        }
    }

    pub async fn shutdown(&self, timeout: StdDuration) -> UsageRecorderShutdownReport {
        let deadline = tokio::time::Instant::now() + timeout;
        let already_started = self
            .shutdown
            .started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err();
        if !already_started {
            self.accepting.store(false, Ordering::Release);
            let lifecycle = self.lifecycle.clone();
            let writer = self.writer.clone();
            let redis_writer = self.redis_writer.clone();
            let shutdown = self.shutdown.clone();
            usage_fallback_runtime().spawn(async move {
                let mut timed_out = false;
                let _lifecycle = match tokio::time::timeout_at(deadline, lifecycle.write()).await {
                    Ok(guard) => Some(guard),
                    Err(_) => {
                        timed_out = true;
                        shutdown.cancellation.send_replace(true);
                        if let Some(writer) = &writer {
                            writer.close();
                            writer.cancel();
                        }
                        if let Some(writer) = &redis_writer {
                            writer.close();
                        }
                        None
                    }
                };
                if let Some(writer) = &writer {
                    writer.close();
                }
                if let Some(writer) = &redis_writer {
                    writer.close();
                }
                drop(_lifecycle);
                let postgres_timed_out =
                    wait_usage_writer_task("PgSQL", writer.as_deref(), deadline).await;
                let redis_timed_out =
                    wait_usage_writer_task("Redis", redis_writer.as_deref(), deadline).await;
                shutdown.cancellation.send_replace(true);
                let admissions_timed_out = tokio::time::timeout(
                    USAGE_WRITER_ABORT_JOIN_TIMEOUT,
                    shutdown.wait_for_admissions(),
                )
                .await
                .is_err();
                shutdown.timed_out.store(
                    timed_out || postgres_timed_out || redis_timed_out || admissions_timed_out,
                    Ordering::Release,
                );
                shutdown.complete.store(true, Ordering::Release);
                shutdown.changed.notify_waiters();
            });
        }

        let wait_timed_out = tokio::time::timeout_at(deadline, self.wait_for_shutdown())
            .await
            .is_err();
        self.shutdown_report(already_started, wait_timed_out)
    }

    pub(super) async fn wait_for_shutdown(&self) {
        loop {
            let changed = self.shutdown.changed.notified();
            if self.shutdown.complete.load(Ordering::Acquire) {
                return;
            }
            changed.await;
        }
    }

    pub(super) fn shutdown_report(
        &self,
        already_started: bool,
        wait_timed_out: bool,
    ) -> UsageRecorderShutdownReport {
        let stats = self.writer_stats();
        let postgres_abandoned = stats.writer_accepted.saturating_sub(stats.writer_finished)
            + stats.pending_persist_records
            + stats.abandoned_persist_records;
        let redis_abandoned = stats
            .redis_writer_accepted
            .saturating_sub(stats.redis_writer_finished);
        let timed_out = wait_timed_out || self.shutdown.timed_out.load(Ordering::Acquire);
        UsageRecorderShutdownReport {
            already_started,
            drained: self.shutdown.complete.load(Ordering::Acquire)
                && !timed_out
                && postgres_abandoned == 0
                && redis_abandoned == 0,
            timed_out,
            postgres_abandoned,
            redis_abandoned,
            stats,
        }
    }

    pub fn query(&self, query: UsageRecordQuery) -> UsageRecordsResult {
        if let Some(store) = &self.postgres_store {
            let store = store.clone();
            let db_query = query.clone();
            return block_on_usage_store(async move { store.query(db_query).await })
                .unwrap_or_else(|err| {
                    tracing::warn!("查询 PgSQL usage records 失败，回退内存记录: {}", err);
                    self.query_memory(query)
                });
        }
        self.query_memory(query)
    }

    pub(super) fn query_memory(&self, query: UsageRecordQuery) -> UsageRecordsResult {
        let limit = normalize_limit(query.limit);
        let mut matched: Vec<UsageRecord> = self
            .records
            .lock()
            .iter()
            .rev()
            .filter(|record| record_matches(record, &query))
            .cloned()
            .collect();
        let total = matched.len();
        matched.truncate(limit);
        UsageRecordsResult {
            total,
            records: matched,
        }
    }

    pub fn query_page(
        &self,
        query: UsageRecordQuery,
        page: usize,
        limit: usize,
    ) -> UsageRecordsPageResult {
        if let Some(store) = &self.postgres_store {
            let store = store.clone();
            let query_for_fallback = query.clone();
            return block_on_usage_store(async move { store.query_page(query, page, limit).await })
                .unwrap_or_else(|err| {
                    tracing::warn!(
                        "分页查询 PgSQL usage records 失败，回退 Redis/内存记录: {}",
                        err
                    );
                    self.query_page_without_postgres(query_for_fallback, page, limit)
                });
        }

        self.query_page_without_postgres(query, page, limit)
    }

    pub(super) fn query_page_without_postgres(
        &self,
        query: UsageRecordQuery,
        page: usize,
        limit: usize,
    ) -> UsageRecordsPageResult {
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let redis_query = query.clone();
            match block_on_usage_store(async move {
                redis.usage_records_page(redis_query, page, limit).await
            }) {
                Ok(Some(result)) => return result,
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!("分页查询 Redis usage records 失败，回退内存记录: {}", err)
                }
            }
        }

        self.query_page_memory(query, page, limit)
    }

    pub(super) fn query_page_memory(
        &self,
        query: UsageRecordQuery,
        page: usize,
        limit: usize,
    ) -> UsageRecordsPageResult {
        let page = normalize_page(page);
        let limit = normalize_page_limit(limit);
        let start = page.saturating_sub(1).saturating_mul(limit);
        let mut records: Vec<UsageRecord> = self
            .records
            .lock()
            .iter()
            .rev()
            .filter(|record| record_matches(record, &query))
            .skip(start)
            .take(limit.saturating_add(1))
            .cloned()
            .collect();
        let has_next = records.len() > limit;
        if has_next {
            records.truncate(limit);
        }

        UsageRecordsPageResult {
            page,
            limit,
            has_next,
            records,
        }
    }

    pub fn summary(&self, high_cache_threshold: i32) -> UsageSummary {
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            match block_on_usage_store(
                async move { redis.usage_summary(high_cache_threshold).await },
            ) {
                Ok(Some(summary)) => return summary,
                Ok(None) => {}
                Err(err) => tracing::warn!("读取 Redis usage summary 失败，回退 PgSQL: {}", err),
            }
        }
        if let Some(store) = &self.postgres_store {
            let revision = self.postgres_cache_revision();
            if let Some(cached) = self.cached_postgres_summary(high_cache_threshold, revision) {
                return cached;
            }
            let store = store.clone();
            let summary =
                block_on_usage_store(async move { store.summary(high_cache_threshold).await })
                    .unwrap_or_else(|err| {
                        tracing::warn!("汇总 PgSQL usage records 失败，回退内存记录: {}", err);
                        self.summary_memory(high_cache_threshold)
                    });
            self.store_postgres_summary_cache(high_cache_threshold, revision, &summary);
            return summary;
        }
        self.summary_memory(high_cache_threshold)
    }

    pub(super) fn dashboard_query<T, Fut>(
        &self,
        label: &'static str,
        timeout_secs: u64,
        future: Fut,
    ) -> anyhow::Result<T>
    where
        T: Send + 'static,
        Fut: std::future::Future<Output = anyhow::Result<T>> + Send + 'static,
    {
        let gate = self.dashboard_query_gate.clone();
        block_on_usage_store(async move {
            let permit = match tokio::time::timeout(
                StdDuration::from_millis(USAGE_DASHBOARD_GATE_WAIT_MS),
                gate.acquire_owned(),
            )
            .await
            {
                Ok(Ok(permit)) => permit,
                Ok(Err(_)) => anyhow::bail!("usage dashboard 查询入口已关闭"),
                Err(_) => anyhow::bail!("usage dashboard 查询繁忙，请稍后重试"),
            };

            let result = tokio::time::timeout(StdDuration::from_secs(timeout_secs), future).await;
            drop(permit);

            match result {
                Ok(result) => result,
                Err(_) => anyhow::bail!(
                    "读取 {} 超过 {} 秒，已中止本次后台查询",
                    label,
                    timeout_secs
                ),
            }
        })
    }

    pub(super) fn postgres_cache_revision(&self) -> UsagePostgresCacheRevision {
        let (writer_accepted, writer_finished) = self
            .writer
            .as_ref()
            .map(|writer| (writer.progress.accepted(), writer.progress.finished()))
            .unwrap_or((0, 0));
        UsagePostgresCacheRevision {
            writer_accepted,
            writer_finished,
            cleanup_watermark_micros: self.cleanup_watermark_micros.load(Ordering::Acquire).max(
                self.platform_cleanup_watermarks
                    .lock()
                    .values()
                    .copied()
                    .max()
                    .unwrap_or(0),
            ),
        }
    }

    pub(super) fn cached_postgres_summary(
        &self,
        high_cache_threshold: i32,
        revision: UsagePostgresCacheRevision,
    ) -> Option<UsageSummary> {
        let cached = self.postgres_summary_cache.lock();
        cached.as_ref().and_then(|cached| {
            if cached.high_cache_threshold == high_cache_threshold
                && cached.revision == revision
                && cached.stored_at.elapsed() <= USAGE_POSTGRES_FALLBACK_CACHE_TTL
            {
                Some(cached.response.clone())
            } else {
                None
            }
        })
    }

    pub(super) fn store_postgres_summary_cache(
        &self,
        high_cache_threshold: i32,
        revision: UsagePostgresCacheRevision,
        response: &UsageSummary,
    ) {
        *self.postgres_summary_cache.lock() = Some(CachedUsageSummary {
            high_cache_threshold,
            revision,
            stored_at: Instant::now(),
            response: response.clone(),
        });
    }

    pub(super) fn cached_postgres_dashboard(
        &self,
        timezone: &str,
        high_cache_threshold: i32,
        revision: UsagePostgresCacheRevision,
    ) -> Option<UsageDashboardResponse> {
        let cached = self.postgres_dashboard_cache.lock();
        cached.as_ref().and_then(|cached| {
            if cached.timezone == timezone
                && cached.high_cache_threshold == high_cache_threshold
                && cached.revision == revision
                && cached.stored_at.elapsed() <= USAGE_POSTGRES_FALLBACK_CACHE_TTL
            {
                Some(cached.response.clone())
            } else {
                None
            }
        })
    }

    pub(super) fn store_postgres_dashboard_cache(
        &self,
        timezone: String,
        high_cache_threshold: i32,
        revision: UsagePostgresCacheRevision,
        response: &UsageDashboardResponse,
    ) {
        *self.postgres_dashboard_cache.lock() = Some(CachedUsageDashboard {
            timezone,
            high_cache_threshold,
            revision,
            stored_at: Instant::now(),
            response: response.clone(),
        });
    }

    pub fn dashboard(
        &self,
        timezone: Option<&str>,
        high_cache_threshold: i32,
    ) -> anyhow::Result<UsageDashboardResponse> {
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let timezone = timezone.map(str::to_string);
            match block_on_usage_store(async move {
                match tokio::time::timeout(
                    StdDuration::from_secs(USAGE_DASHBOARD_REDIS_TIMEOUT_SECS),
                    redis.usage_dashboard(timezone.as_deref(), high_cache_threshold),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => anyhow::bail!(
                        "读取 Redis usage dashboard 超过 {} 秒",
                        USAGE_DASHBOARD_REDIS_TIMEOUT_SECS
                    ),
                }
            }) {
                Ok(Some(dashboard)) => return Ok(dashboard),
                Ok(None) => {}
                Err(err) => tracing::warn!("读取 Redis usage dashboard 失败，回退 PgSQL: {}", err),
            }
        }
        if let Some(store) = &self.postgres_store {
            let store = store.clone();
            let timezone_input = timezone.map(str::to_string);
            let cache_timezone = usage_dashboard_timezone(timezone).0;
            let revision = self.postgres_cache_revision();
            if let Some(cached) =
                self.cached_postgres_dashboard(&cache_timezone, high_cache_threshold, revision)
            {
                return Ok(cached);
            }
            let dashboard = self.dashboard_query(
                "PgSQL usage dashboard",
                USAGE_DASHBOARD_POSTGRES_TIMEOUT_SECS,
                async move {
                    store
                        .dashboard(timezone_input.as_deref(), high_cache_threshold)
                        .await
                },
            )?;
            self.store_postgres_dashboard_cache(
                cache_timezone,
                high_cache_threshold,
                revision,
                &dashboard,
            );
            return Ok(dashboard);
        }

        anyhow::bail!("usage dashboard 的精确窗口与 P95 需要 PgSQL 聚合存储")
    }

    pub fn dashboard_overview(
        &self,
        spec: UsageOverviewSpec,
    ) -> anyhow::Result<UsageOverviewResponse> {
        let Some(store) = &self.postgres_store else {
            anyhow::bail!("usage overview 需要 PgSQL 聚合存储");
        };
        let store = store.clone();
        self.dashboard_query(
            "PgSQL usage overview",
            USAGE_DASHBOARD_POSTGRES_TIMEOUT_SECS,
            async move { store.dashboard_overview(&spec).await },
        )
    }

    /// 按账号的总耗时 / 首字延迟分位数；扫明细，走同一个 dashboard 查询闸门。
    pub fn account_latency(
        &self,
        spec: UsageOverviewSpec,
        account_id: Option<u64>,
    ) -> anyhow::Result<UsageAccountLatencyResponse> {
        let Some(store) = &self.postgres_store else {
            anyhow::bail!("账号延迟分位需要 PgSQL usage 明细存储");
        };
        let store = store.clone();
        self.dashboard_query(
            "PgSQL account latency percentiles",
            USAGE_DASHBOARD_POSTGRES_TIMEOUT_SECS,
            async move { store.account_latency(&spec, account_id).await },
        )
    }

    /// 按路由前缀的总耗时 / 首字延迟分位数；扫明细，走同一个 dashboard 查询闸门。
    pub fn route_latency(
        &self,
        spec: UsageOverviewSpec,
    ) -> anyhow::Result<UsageRouteLatencyResponse> {
        let Some(store) = &self.postgres_store else {
            anyhow::bail!("路由延迟分位需要 PgSQL usage 明细存储");
        };
        let store = store.clone();
        self.dashboard_query(
            "PgSQL route latency percentiles",
            USAGE_DASHBOARD_POSTGRES_TIMEOUT_SECS,
            async move { store.route_latency(&spec).await },
        )
    }

    pub fn dashboard_windows(
        &self,
        timezone: Option<&str>,
        high_cache_threshold: i32,
    ) -> anyhow::Result<UsageDashboardWindowsResponse> {
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let timezone = timezone.map(str::to_string);
            match block_on_usage_store(async move {
                match tokio::time::timeout(
                    StdDuration::from_secs(USAGE_DASHBOARD_REDIS_TIMEOUT_SECS),
                    redis.usage_dashboard_windows_only(timezone.as_deref(), high_cache_threshold),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => anyhow::bail!(
                        "读取 Redis usage dashboard windows 超过 {} 秒",
                        USAGE_DASHBOARD_REDIS_TIMEOUT_SECS
                    ),
                }
            }) {
                Ok(Some((generated_at, timezone, windows))) => {
                    return Ok(UsageDashboardWindowsResponse {
                        generated_at,
                        timezone,
                        windows,
                    });
                }
                Ok(None) => {}
                Err(err) => tracing::warn!(
                    "读取 Redis usage dashboard windows 失败，回退 PgSQL: {}",
                    err
                ),
            }
        }
        if let Some(store) = &self.postgres_store {
            let store = store.clone();
            let timezone = timezone.map(str::to_string);
            let (generated_at, timezone, windows) = self.dashboard_query(
                "PgSQL usage dashboard windows",
                USAGE_DASHBOARD_POSTGRES_TIMEOUT_SECS,
                async move {
                    store
                        .dashboard_windows_only(timezone.as_deref(), high_cache_threshold)
                        .await
                },
            )?;
            return Ok(UsageDashboardWindowsResponse {
                generated_at,
                timezone,
                windows,
            });
        }
        anyhow::bail!("usage dashboard windows 的精确人口与 P95 需要 PgSQL 聚合存储")
    }

    pub fn dashboard_series(
        &self,
        timezone: Option<&str>,
    ) -> anyhow::Result<UsageDashboardSeriesResponse> {
        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            let timezone = timezone.map(str::to_string);
            match block_on_usage_store(async move {
                match tokio::time::timeout(
                    StdDuration::from_secs(USAGE_DASHBOARD_REDIS_TIMEOUT_SECS),
                    redis.usage_dashboard_series_only(timezone.as_deref()),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => anyhow::bail!(
                        "读取 Redis usage dashboard series 超过 {} 秒",
                        USAGE_DASHBOARD_REDIS_TIMEOUT_SECS
                    ),
                }
            }) {
                Ok(Some((generated_at, timezone, series))) => {
                    return Ok(UsageDashboardSeriesResponse {
                        generated_at,
                        timezone,
                        series,
                    });
                }
                Ok(None) => {}
                Err(err) => tracing::warn!(
                    "读取 Redis usage dashboard series 失败，回退 PgSQL: {}",
                    err
                ),
            }
        }
        if let Some(store) = &self.postgres_store {
            let store = store.clone();
            let timezone = timezone.map(str::to_string);
            let (generated_at, timezone, series) = self.dashboard_query(
                "PgSQL usage dashboard series",
                USAGE_DASHBOARD_POSTGRES_TIMEOUT_SECS,
                async move { store.dashboard_series_only(timezone.as_deref()).await },
            )?;
            return Ok(UsageDashboardSeriesResponse {
                generated_at,
                timezone,
                series,
            });
        }
        anyhow::bail!("usage dashboard series 需要 Redis 或 PgSQL 聚合存储")
    }

    pub fn dashboard_top(
        &self,
        timezone: Option<&str>,
        window_key: Option<&str>,
    ) -> anyhow::Result<UsageDashboardTopResponse> {
        let window_key = window_key
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("lifetime");
        if window_key != "lifetime" {
            if let Some(store) = &self.postgres_store {
                let store = store.clone();
                let timezone = timezone.map(str::to_string);
                let window_key = window_key.to_string();
                let (generated_at, top) = self.dashboard_query(
                    "PgSQL usage dashboard window top",
                    USAGE_DASHBOARD_POSTGRES_TIMEOUT_SECS,
                    async move {
                        store
                            .dashboard_top_for_window(timezone.as_deref(), &window_key)
                            .await
                    },
                )?;
                return Ok(UsageDashboardTopResponse { generated_at, top });
            }
            anyhow::bail!("usage dashboard window top 需要 PgSQL 聚合存储")
        }

        if let Some(redis) = &self.redis_store {
            let redis = redis.clone();
            match block_on_usage_store(async move {
                match tokio::time::timeout(
                    StdDuration::from_secs(USAGE_DASHBOARD_REDIS_TIMEOUT_SECS),
                    redis.usage_dashboard_top_only(),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => anyhow::bail!(
                        "读取 Redis usage dashboard top 超过 {} 秒",
                        USAGE_DASHBOARD_REDIS_TIMEOUT_SECS
                    ),
                }
            }) {
                Ok(Some((generated_at, top))) => {
                    return Ok(UsageDashboardTopResponse { generated_at, top });
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!("读取 Redis usage dashboard top 失败，回退 PgSQL: {}", err)
                }
            }
        }
        if let Some(store) = &self.postgres_store {
            let store = store.clone();
            let (generated_at, top) = self.dashboard_query(
                "PgSQL usage dashboard top",
                USAGE_DASHBOARD_POSTGRES_TIMEOUT_SECS,
                async move { store.dashboard_top_only().await },
            )?;
            return Ok(UsageDashboardTopResponse { generated_at, top });
        }
        anyhow::bail!("usage dashboard top 需要 Redis 或 PgSQL 聚合存储")
    }

    pub fn dashboard_breakdown(
        &self,
        timezone: Option<&str>,
        window_key: &str,
    ) -> anyhow::Result<UsageDashboardBreakdownResponse> {
        if let Some(store) = &self.postgres_store {
            let store = store.clone();
            let timezone = timezone.map(str::to_string);
            let window_key = window_key.to_string();
            let (generated_at, timezone, window_key, status_breakdown, usage_source_breakdown) =
                self.dashboard_query(
                    "PgSQL usage dashboard breakdown",
                    USAGE_DASHBOARD_POSTGRES_TIMEOUT_SECS,
                    async move {
                        store
                            .dashboard_breakdown_only(timezone.as_deref(), &window_key)
                            .await
                    },
                )?;
            return Ok(UsageDashboardBreakdownResponse {
                generated_at,
                timezone,
                window_key,
                status_breakdown,
                usage_source_breakdown,
            });
        }
        anyhow::bail!("usage dashboard breakdown 的精确窗口人口需要 PgSQL 聚合存储")
    }

    pub fn dashboard_account_billing(
        &self,
        timezone: Option<&str>,
        window_key: &str,
    ) -> anyhow::Result<UsageDashboardAccountBillingResponse> {
        if let Some(store) = &self.postgres_store {
            let store = store.clone();
            let timezone = timezone.map(str::to_string);
            let window_key = window_key.to_string();
            let (generated_at, timezone, window_key, account_billing_by_pool) = self
                .dashboard_query(
                    "PgSQL usage dashboard account billing",
                    USAGE_DASHBOARD_POSTGRES_TIMEOUT_SECS,
                    async move {
                        store
                            .dashboard_account_billing_only(timezone.as_deref(), &window_key)
                            .await
                    },
                )?;
            return Ok(UsageDashboardAccountBillingResponse {
                generated_at,
                timezone,
                window_key,
                account_billing_by_pool,
            });
        }
        anyhow::bail!("usage dashboard account billing 的精确窗口人口需要 PgSQL 聚合存储")
    }

    pub fn account_usage_risk(
        &self,
        query: UsageAccountRiskQuery,
        cost_config: UsageAccountRiskCostConfig,
    ) -> anyhow::Result<UsageAccountRiskResponse> {
        if let Some(store) = &self.postgres_store {
            let store = store.clone();
            return self.dashboard_query(
                "PgSQL account usage risk",
                USAGE_DASHBOARD_POSTGRES_TIMEOUT_SECS,
                async move { store.account_usage_risk(query, cost_config).await },
            );
        }
        anyhow::bail!("账号 usage 风控需要 PgSQL usage 明细存储")
    }

    pub(super) fn summary_memory(&self, high_cache_threshold: i32) -> UsageSummary {
        let records = self.records.lock();
        let mut summary = UsageSummary {
            total_requests: records.len(),
            success_requests: 0,
            error_requests: 0,
            high_cache_requests: 0,
            total_input_tokens: 0,
            total_output_tokens: 0,
            total_cache_read_input_tokens: 0,
            total_cache_creation_input_tokens: 0,
            total_estimated_cost_usd: 0.0,
            total_original_cost_usd: 0.0,

            priced_requests: 0,
            unpriced_requests: 0,
            local_prompt_cache_requests: 0,
            local_prompt_cache_input_tokens: 0,
            local_prompt_cache_read_input_tokens: 0,
            local_prompt_cache_creation_input_tokens: 0,
            simulated_requests: 0,
            upstream_metadata_requests: 0,
            account_billing: UsageAccountBillingSummary::default(),
            realtime: UsageRealtimeStats::empty(REALTIME_USAGE_WINDOW_SECS),
            top_credentials: Vec::new(),
            top_conversations: Vec::new(),
        };
        let mut credentials: HashMap<String, UsageAggregate> = HashMap::new();
        let mut conversations: HashMap<String, UsageAggregate> = HashMap::new();
        let realtime_cutoff =
            Utc::now() - chrono::Duration::seconds(REALTIME_USAGE_WINDOW_SECS as i64);
        let mut realtime_requests = 0usize;
        let mut realtime_success_requests = 0usize;
        let mut realtime_error_requests = 0usize;
        let mut realtime_input_tokens = 0i64;
        let mut realtime_output_tokens = 0i64;
        let mut realtime_billable_input_tokens = 0i64;

        for record in records.iter() {
            if record.status == UsageRecordStatus::Success {
                summary.success_requests += 1;
            } else {
                summary.error_requests += 1;
            }
            if record.cache_read_input_tokens >= high_cache_threshold {
                summary.high_cache_requests += 1;
            }
            if record.simulated {
                summary.simulated_requests += 1;
            }
            if record.usage_source == UsageSource::UpstreamMetadata {
                summary.upstream_metadata_requests += 1;
            }
            if record.route_kind == Some(UsageRouteKind::Account) {
                summary.account_billing.requests += 1;
                if let Some(billing) = &record.account_billing {
                    if billing.pricing_available {
                        summary.account_billing.priced_requests += 1;
                    } else {
                        summary.account_billing.unpriced_requests += 1;
                    }
                    if billing.cost_floor_applied {
                        summary.account_billing.cost_floor_applied_requests += 1;
                    }
                    summary.account_billing.raw_cost_usd += billing.raw_cost_usd;
                    summary.account_billing.shaped_cost_usd += billing.effective_shaped_cost_usd();
                    summary.account_billing.uplifted_cost_usd +=
                        billing.effective_uplifted_cost_usd();
                    summary.account_billing.profit_usd += billing.effective_profit_usd();
                    summary.account_billing.reported_cost_usd += billing.reported_cost_usd;
                    summary.account_billing.billable_cost_usd += billing.billable_cost_usd;
                    summary.account_billing.cost_floor_delta_usd += billing.cost_floor_delta_usd;
                } else {
                    summary.account_billing.unpriced_requests += 1;
                }
            }
            summary.total_input_tokens += record.total_input_tokens as i64;
            summary.total_output_tokens += record.output_tokens as i64;
            summary.total_cache_read_input_tokens += record.cache_read_input_tokens as i64;
            summary.total_cache_creation_input_tokens += record.cache_creation_input_tokens as i64;
            summary.total_estimated_cost_usd += record.estimated_cost_usd;
            summary.total_original_cost_usd += record.original_cost_usd;
            if record.pricing_available {
                summary.priced_requests += 1;
            } else {
                summary.unpriced_requests += 1;
            }
            if record.usage_source == UsageSource::LocalPromptCache {
                summary.local_prompt_cache_requests += 1;
                summary.local_prompt_cache_input_tokens += record.total_input_tokens as i64;
                summary.local_prompt_cache_read_input_tokens +=
                    record.cache_read_input_tokens as i64;
                summary.local_prompt_cache_creation_input_tokens +=
                    record.cache_creation_input_tokens as i64;
            }
            if DateTime::parse_from_rfc3339(&record.created_at)
                .map(|created_at| created_at.with_timezone(&Utc) >= realtime_cutoff)
                .unwrap_or(false)
            {
                realtime_requests += 1;
                if record.status == UsageRecordStatus::Success {
                    realtime_success_requests += 1;
                } else {
                    realtime_error_requests += 1;
                }
                realtime_input_tokens += record.total_input_tokens as i64;
                realtime_output_tokens += record.output_tokens as i64;
                realtime_billable_input_tokens += record.billable_input_tokens as i64;
            }

            if let Some(id) = record.credential_id {
                let key = id.to_string();
                let entry = credentials.entry(key.clone()).or_insert(UsageAggregate {
                    key,
                    label: record.credential_label.clone(),
                    requests: 0,
                    cache_read_input_tokens: 0,
                    cache_creation_input_tokens: 0,
                    estimated_cost_usd: 0.0,
                    original_cost_usd: 0.0,
                });
                entry.requests += 1;
                entry.cache_read_input_tokens += record.cache_read_input_tokens as i64;
                entry.cache_creation_input_tokens += record.cache_creation_input_tokens as i64;
                entry.estimated_cost_usd += record.estimated_cost_usd;
                entry.original_cost_usd += record.original_cost_usd;
                if entry.label.is_none() {
                    entry.label = record.credential_label.clone();
                }
            }

            if let Some(conversation_id) = &record.conversation_id {
                let entry =
                    conversations
                        .entry(conversation_id.clone())
                        .or_insert(UsageAggregate {
                            key: conversation_id.clone(),
                            label: None,
                            requests: 0,
                            cache_read_input_tokens: 0,
                            cache_creation_input_tokens: 0,
                            estimated_cost_usd: 0.0,
                            original_cost_usd: 0.0,
                        });
                entry.requests += 1;
                entry.cache_read_input_tokens += record.cache_read_input_tokens as i64;
                entry.cache_creation_input_tokens += record.cache_creation_input_tokens as i64;
                entry.estimated_cost_usd += record.estimated_cost_usd;
                entry.original_cost_usd += record.original_cost_usd;
            }
        }

        summary.top_credentials = top_aggregates(credentials);
        summary.top_conversations = top_aggregates(conversations);
        summary.realtime = UsageRealtimeStats::from_totals_with_status(
            REALTIME_USAGE_WINDOW_SECS,
            realtime_requests,
            realtime_success_requests,
            realtime_error_requests,
            realtime_input_tokens,
            realtime_output_tokens,
            realtime_billable_input_tokens,
        );
        summary
    }

    pub async fn advance_platform_cleanup_watermark(
        &self,
        platform: crate::common::contracts::platform::Platform,
        cutoff: DateTime<Utc>,
    ) -> anyhow::Result<usize> {
        let (cutoff, removed) = {
            let _lifecycle = self.lifecycle.write().await;
            let candidate = cutoff.timestamp_micros().max(0);
            let platform_cutoff = {
                let mut watermarks = self.platform_cleanup_watermarks.lock();
                let value = watermarks.entry(platform).or_default();
                *value = (*value).max(candidate);
                *value
            };
            let effective_cutoff =
                platform_cutoff.max(self.cleanup_watermark_micros.load(Ordering::Acquire));
            let cutoff = DateTime::from_timestamp_micros(effective_cutoff)
                .ok_or_else(|| anyhow::anyhow!("invalid platform cleanup watermark"))?;
            (
                cutoff,
                self.remove_platform_memory_records_before(platform, cutoff),
            )
        };
        if let Some(redis) = &self.redis_store {
            redis
                .advance_platform_cleanup_watermark(platform, cutoff)
                .await?;
        }
        self.invalidate_derived_caches();
        Ok(removed)
    }

    pub fn remove_platform_memory_records_before(
        &self,
        platform: crate::common::contracts::platform::Platform,
        cutoff: DateTime<Utc>,
    ) -> usize {
        let mut records = self.records.lock();
        let before = records.len();
        records.retain(|record| {
            record.platform != platform
                || DateTime::parse_from_rfc3339(&record.created_at)
                    .map(|value| value.with_timezone(&Utc) >= cutoff)
                    .unwrap_or(true)
        });
        before.saturating_sub(records.len())
    }

    pub async fn advance_cleanup_watermark(&self, cutoff: DateTime<Utc>) -> anyhow::Result<usize> {
        let cutoff_micros = cutoff.timestamp_micros().max(0);
        self.cleanup_watermark_micros
            .fetch_max(cutoff_micros, Ordering::AcqRel);
        let removed = self.remove_memory_records_before(cutoff);
        if let Some(redis) = &self.redis_store {
            redis.advance_usage_cleanup_watermark(cutoff).await?;
        }
        Ok(removed)
    }

    pub fn remove_memory_records_before(&self, cutoff: DateTime<Utc>) -> usize {
        let mut records = self.records.lock();
        let before = records.len();
        records.retain(|record| {
            DateTime::parse_from_rfc3339(&record.created_at)
                .map(|created_at| created_at.with_timezone(&Utc) >= cutoff)
                .unwrap_or(true)
        });
        before.saturating_sub(records.len())
    }

    /// Drop in-process Postgres-derived dashboard caches after an explicit
    /// summary purge. Normal detail cleanup changes the cleanup watermark and
    /// naturally invalidates these revisions; a full aggregate purge does not.
    pub fn invalidate_derived_caches(&self) {
        *self.postgres_summary_cache.lock() = None;
        *self.postgres_dashboard_cache.lock() = None;
    }
}

pub(super) async fn drain_usage_writer(
    writer: Option<&UsageWriterControl>,
    deadline: tokio::time::Instant,
) -> (UsageWriterDrainStatus, bool) {
    let Some(writer) = writer else {
        return (UsageWriterDrainStatus::default(), false);
    };
    let target = writer.progress.accepted();
    let finished = writer.progress.finished();
    if finished >= target {
        return (
            UsageWriterDrainStatus {
                target,
                finished,
                drained: true,
            },
            false,
        );
    }
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return (
            UsageWriterDrainStatus {
                target,
                finished,
                drained: false,
            },
            true,
        );
    }
    match tokio::time::timeout(remaining, writer.progress.wait_until(target)).await {
        Ok(finished) => (
            UsageWriterDrainStatus {
                target,
                finished,
                drained: true,
            },
            false,
        ),
        Err(_) => (
            UsageWriterDrainStatus {
                target,
                finished: writer.progress.finished(),
                drained: false,
            },
            true,
        ),
    }
}

async fn persist_usage_admission(
    record: UsageRecord,
    store: Option<Arc<dyn UsagePersistence>>,
    writer: Option<Arc<UsageWriterControl>>,
    dropped_records: Arc<AtomicU64>,
    mut admission: UsageAdmission,
    enqueue: bool,
) {
    let cancellation = admission.shutdown.cancellation.subscribe();
    let persist = async {
        let record = if enqueue {
            if let Some(writer) = &writer {
                match writer.enqueue_with_backpressure(record).await {
                    Ok(()) => return,
                    Err(record) => record,
                }
            } else {
                record
            }
        } else {
            record
        };
        let Some(store) = store else {
            let dropped = dropped_records.fetch_add(1, Ordering::Relaxed) + 1;
            if should_log_usage_counter(dropped) {
                tracing::error!(dropped, request_id = %record.id, "PgSQL usage store 不可用，记录无法持久化");
            }
            return;
        };
        // Admission owns an unqueued fallback until persistence completes.
        // Publish writer progress together so cancellation is counted only once.
        persist_usage_batch_with_retry(&store, vec![record], &dropped_records).await;
        if let Some(writer) = &writer {
            writer.progress.mark_accepted();
            writer.progress.mark_finished(1);
        }
    };
    tokio::select! {
        biased;
        _ = usage_admission_cancelled(cancellation) => {}
        _ = persist => admission.complete(),
    }
}

pub(super) async fn wait_usage_writer_task(
    writer_name: &'static str,
    writer: Option<&UsageWriterControl>,
    deadline: tokio::time::Instant,
) -> bool {
    let Some(writer) = writer else {
        return false;
    };
    let Some(mut task) = writer.take_task() else {
        return false;
    };
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if !remaining.is_zero() {
        match tokio::time::timeout(remaining, &mut task).await {
            Ok(Ok(())) => return false,
            Ok(Err(err)) => {
                tracing::warn!(writer_name, "usage writer 异常退出: {}", err);
                return false;
            }
            Err(_) => {}
        }
    }
    writer.cancel();
    task.abort();
    let stopped = tokio::time::timeout(USAGE_WRITER_ABORT_JOIN_TIMEOUT, &mut task)
        .await
        .is_ok();
    if !stopped {
        tracing::warn!(
            writer_name,
            timeout_ms = USAGE_WRITER_ABORT_JOIN_TIMEOUT.as_millis() as u64,
            "等待已取消的 usage writer 退出再次超时"
        );
    }
    tracing::warn!(
        writer_name,
        stopped,
        "等待 usage writer 排空超时，已请求停止 writer"
    );
    true
}

/// A request rejected before an upstream attempt. These records have no usage or billing data,
/// so overload persistence can retain a rate-limited sample without affecting billed usage.
pub(super) fn is_local_scheduler_rejection_record(record: &UsageRecord) -> bool {
    if record.status != UsageRecordStatus::Error
        || record.credential_id.is_some()
        || !matches!(
            record.usage_source,
            UsageSource::None | UsageSource::RequestEstimate
        )
        || record.raw_usage.is_some()
        || record.raw_upstream_usage.is_some()
        || !record.external_attempts.is_empty()
        || record.account_billing.is_some()
        || (record.usage_source == UsageSource::None && record.total_input_tokens != 0)
        || record.compat_input_tokens != 0
        || record.billable_input_tokens != 0
        || record.output_tokens != 0
        || record.cache_read_input_tokens != 0
        || record.cache_creation_input_tokens != 0
        || record.cache_creation_5m_input_tokens != 0
        || record.cache_creation_1h_input_tokens != 0
        || record.estimated_cost_usd != 0.0
        || record.original_cost_usd != 0.0
        || record.account_cost_usd != 0.0
    {
        return false;
    }
    let known_capacity_error = matches!(
        record.error_type.as_deref(),
        Some(
            "account_capacity_full"
                | "account_queue_full"
                | "account_wait_timeout"
                | "account_coordinator_unavailable"
        )
    );
    let known_local_detail = record.error_detail.as_deref().is_some_and(|detail| {
        detail.contains("账号调度等待队列已满")
            || detail.contains("账号调度排队等待超时")
            || detail.contains("本地账号调度容量暂不可用")
            || detail.starts_with("account_capacity_full:")
            || detail.starts_with("account_queue_full:")
            || detail.starts_with("account_wait_timeout:")
            || detail.starts_with("account_coordinator_unavailable:")
    });
    known_capacity_error || known_local_detail
}

pub(super) fn should_log_usage_counter(value: u64) -> bool {
    value == 1 || value.is_power_of_two()
}

pub(super) async fn usage_writer_loop(
    store: Arc<dyn UsagePersistence>,
    mut rx: mpsc::Receiver<UsageRecord>,
    dropped_records: Arc<AtomicU64>,
    progress: Arc<UsageWriterProgress>,
    mut cancellation: tokio::sync::watch::Receiver<bool>,
) {
    let mut cancellation_open = true;
    'writer: loop {
        if *cancellation.borrow_and_update() {
            break 'writer;
        }
        let first = tokio::select! {
            biased;
            changed = cancellation.changed(), if cancellation_open => {
                if changed.is_err() {
                    cancellation_open = false;
                } else if *cancellation.borrow() {
                    break 'writer;
                }
                continue 'writer;
            }
            record = rx.recv() => record,
        };
        let Some(first) = first else {
            break 'writer;
        };
        let mut records = Vec::with_capacity(USAGE_WRITER_BATCH_MAX);
        records.push(first);
        drain_usage_writer_queue(&mut rx, &mut records);
        if records.len() < USAGE_WRITER_BATCH_MAX {
            let next_record = tokio::select! {
                biased;
                changed = cancellation.changed(), if cancellation_open => {
                    if changed.is_err() {
                        cancellation_open = false;
                    } else if *cancellation.borrow() {
                        break 'writer;
                    }
                    None
                }
                result = tokio::time::timeout(USAGE_WRITER_BATCH_COALESCE_DELAY, rx.recv()) => {
                    match result {
                        Ok(Some(record)) => Some(record),
                        Ok(None) | Err(_) => None,
                    }
                }
            };
            if let Some(record) = next_record {
                records.push(record);
                drain_usage_writer_queue(&mut rx, &mut records);
            }
        }
        let record_count = records.len();
        let persist = persist_usage_batch_with_retry(&store, records, &dropped_records);
        tokio::pin!(persist);
        loop {
            tokio::select! {
                biased;
                _ = &mut persist => break,
                changed = cancellation.changed(), if cancellation_open => {
                    if changed.is_err() {
                        cancellation_open = false;
                    } else if *cancellation.borrow() {
                        break 'writer;
                    }
                }
            }
        }
        progress.mark_finished(record_count);
    }
}

pub(super) fn drain_usage_writer_queue(
    rx: &mut mpsc::Receiver<UsageRecord>,
    records: &mut Vec<UsageRecord>,
) {
    while records.len() < USAGE_WRITER_BATCH_MAX {
        match rx.try_recv() {
            Ok(record) => records.push(record),
            Err(mpsc::error::TryRecvError::Empty) => break,
            Err(mpsc::error::TryRecvError::Disconnected) => break,
        }
    }
}

pub(super) async fn persist_usage_batch_with_retry(
    store: &Arc<dyn UsagePersistence>,
    records: Vec<UsageRecord>,
    dropped_records: &Arc<AtomicU64>,
) {
    let first_request_id = records
        .first()
        .map(|record| record.id.as_str())
        .unwrap_or_default()
        .to_string();
    let record_count = records.len();
    let mut attempt = 1;
    loop {
        let result = tokio::time::timeout(
            StdDuration::from_secs(USAGE_WRITER_POSTGRES_TIMEOUT_SECS),
            store.record_batch(records.clone()),
        )
        .await;
        match result {
            Ok(Ok(())) => break,
            Err(_) if attempt < USAGE_WRITER_MAX_ATTEMPTS => {
                let delay_ms = 100u64.saturating_mul(2u64.saturating_pow(attempt - 1));
                tracing::warn!(
                    request_id = %first_request_id,
                    record_count,
                    attempt,
                    timeout_secs = USAGE_WRITER_POSTGRES_TIMEOUT_SECS,
                    "批量写入 PgSQL usage record 超时，准备重试"
                );
                tokio::time::sleep(StdDuration::from_millis(delay_ms)).await;
                attempt += 1;
            }
            Err(_) => {
                let dropped = dropped_records.fetch_add(record_count as u64, Ordering::Relaxed)
                    + record_count as u64;
                tracing::warn!(
                    request_id = %first_request_id,
                    record_count,
                    attempt,
                    timeout_secs = USAGE_WRITER_POSTGRES_TIMEOUT_SECS,
                    dropped,
                    "批量写入 PgSQL usage record 最终超时，已放弃本批持久化"
                );
                break;
            }
            Ok(Err(err)) if attempt < USAGE_WRITER_MAX_ATTEMPTS => {
                let delay_ms = 100u64.saturating_mul(2u64.saturating_pow(attempt - 1));
                tracing::warn!(
                    request_id = %first_request_id,
                    record_count,
                    attempt,
                    "批量写入 PgSQL usage record 失败，准备重试: {}",
                    err
                );
                tokio::time::sleep(StdDuration::from_millis(delay_ms)).await;
                attempt += 1;
            }
            Ok(Err(err)) => {
                let dropped = dropped_records.fetch_add(record_count as u64, Ordering::Relaxed)
                    + record_count as u64;
                tracing::warn!(
                    request_id = %first_request_id,
                    record_count,
                    attempt,
                    dropped,
                    "批量写入 PgSQL usage record 最终失败，已放弃本批持久化: {}",
                    err
                );
                break;
            }
        }
    }
}

pub(super) async fn usage_redis_writer_loop(
    redis: Arc<dyn UsageObservability>,
    mut rx: mpsc::Receiver<UsageRecord>,
    dropped_records: Arc<AtomicU64>,
    progress: Arc<UsageWriterProgress>,
) {
    while let Some(first) = rx.recv().await {
        let mut records = Vec::with_capacity(USAGE_REDIS_WRITER_BATCH_MAX);
        records.push(first);
        drain_usage_redis_writer_queue(&mut rx, &mut records);
        if records.len() < USAGE_REDIS_WRITER_BATCH_MAX {
            match tokio::time::timeout(USAGE_REDIS_WRITER_BATCH_COALESCE_DELAY, rx.recv()).await {
                Ok(Some(record)) => {
                    records.push(record);
                    drain_usage_redis_writer_queue(&mut rx, &mut records);
                }
                Ok(None) | Err(_) => {}
            }
        }
        let record_count = records.len();
        persist_usage_redis_batch_with_timeout(&redis, records, &dropped_records).await;
        progress.mark_finished(record_count);
    }
}

pub(super) fn drain_usage_redis_writer_queue(
    rx: &mut mpsc::Receiver<UsageRecord>,
    records: &mut Vec<UsageRecord>,
) {
    while records.len() < USAGE_REDIS_WRITER_BATCH_MAX {
        match rx.try_recv() {
            Ok(record) => records.push(record),
            Err(mpsc::error::TryRecvError::Empty) => break,
            Err(mpsc::error::TryRecvError::Disconnected) => break,
        }
    }
}

pub(super) async fn persist_usage_redis_batch_with_timeout(
    redis: &Arc<dyn UsageObservability>,
    records: Vec<UsageRecord>,
    dropped_records: &Arc<AtomicU64>,
) {
    let record_count = records.len();
    let first_request_id = records
        .first()
        .map(|record| record.id.as_str())
        .unwrap_or_default()
        .to_string();
    let started_at = Instant::now();
    let results = run_bounded_usage_batch(
        records,
        StdDuration::from_secs(USAGE_REDIS_WRITER_TIMEOUT_SECS),
        |record| async move { redis.record_usage_summary(&record).await.map(|_| ()) },
    )
    .await;
    let mut failed = 0u64;
    let mut last_error: Option<String> = None;
    for result in results {
        if let Err(err) = result {
            failed += 1;
            last_error = Some(err.to_string());
        }
    }
    if failed > 0 {
        let dropped = dropped_records.fetch_add(failed, Ordering::Relaxed) + failed;
        tracing::warn!(
            request_id = %first_request_id,
            record_count,
            failed,
            dropped,
            timeout_secs = USAGE_REDIS_WRITER_TIMEOUT_SECS,
            elapsed_ms = started_at.elapsed().as_millis() as u64,
            error = ?last_error,
            "写入 Redis usage summary 失败，已丢弃部分观测记录"
        );
    } else {
        let elapsed = started_at.elapsed();
        if elapsed >= StdDuration::from_millis(250) {
            tracing::debug!(
                request_id = %first_request_id,
                record_count,
                elapsed_ms = elapsed.as_millis() as u64,
                "Redis usage summary 批量写入耗时较长"
            );
        }
    }
}

pub(super) async fn run_bounded_usage_batch<T, F, Fut>(
    items: Vec<T>,
    batch_timeout: StdDuration,
    write: F,
) -> Vec<anyhow::Result<()>>
where
    F: Fn(T) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    let deadline = tokio::time::Instant::now() + batch_timeout;
    let mut results = Vec::with_capacity(items.len());
    for item in items {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            results.push(Err(anyhow::anyhow!(
                "usage batch timed out after {}ms before the operation started",
                batch_timeout.as_millis()
            )));
            continue;
        }
        let result = tokio::time::timeout(remaining, write(item))
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "usage batch timed out after {}ms",
                    batch_timeout.as_millis()
                )
            })
            .and_then(|result| result);
        results.push(result);
    }
    results
}

pub(super) fn block_on_usage_store<T: Send>(
    future: impl std::future::Future<Output = anyhow::Result<T>> + Send,
) -> anyhow::Result<T> {
    let started_at = Instant::now();
    let result = block_on_usage_runtime(future)?;
    let elapsed = started_at.elapsed();
    if elapsed >= StdDuration::from_millis(100) {
        tracing::warn!(
            elapsed_ms = elapsed.as_millis() as u64,
            "同步 usage 存储操作耗时较长"
        );
    }
    result
}

pub(super) fn block_on_usage_runtime<T: Send>(
    future: impl std::future::Future<Output = T> + Send,
) -> anyhow::Result<T> {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        match handle.runtime_flavor() {
            RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(|| block_on_usage_fallback_thread(future))
            }
            _ => block_on_usage_fallback_thread(future),
        }
    } else {
        Ok(tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(future))
    }
}

pub(super) fn block_on_usage_fallback_thread<T: Send>(
    future: impl std::future::Future<Output = T> + Send,
) -> anyhow::Result<T> {
    std::thread::scope(|scope| {
        scope
            .spawn(move || usage_fallback_runtime().block_on(future))
            .join()
            .map_err(|_| anyhow::anyhow!("usage 存储线程异常退出"))
    })
}

pub(super) fn usage_fallback_runtime() -> &'static Runtime {
    static FALLBACK_RUNTIME: OnceLock<Runtime> = OnceLock::new();
    FALLBACK_RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("pool-usage-store")
            .enable_all()
            .build()
            .expect("创建 usage 存储 runtime 失败")
    })
}
