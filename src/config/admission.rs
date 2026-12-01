#[allow(unused_imports)]
use super::*;

/// Optional per-client admission override for a managed request API Key.
///
/// The secret is intentionally kept in the same runtime configuration surface
/// as the legacy `apiKey`/`apiKeys` fields. Existing deployments therefore do
/// not need a migration step: a policy is only applied when its key is present
/// in this list, while all legacy keys continue to use `requestAdmission`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RequestApiKeyPolicy {
    #[serde(default)]
    pub allowed_routes: Vec<String>,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub request_admission: Option<RequestAdmissionConfig>,
    /// Usage caps (billed amount, credits, tokens) per period; empty means unlimited.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usage_limits: Vec<crate::anthropic::request_key_limits::KeyUsageLimit>,
}

impl RequestApiKeyPolicy {
    pub fn normalized(mut self) -> Option<Self> {
        self.api_key = self.api_key.trim().to_string();
        if self.api_key.is_empty() {
            return None;
        }
        self.name = self.name.trim().chars().take(80).collect();
        self.request_admission = self
            .request_admission
            .map(RequestAdmissionConfig::normalized);
        Some(self)
    }
}

pub(crate) fn default_request_api_key_rpm() -> u32 {
    300
}

pub(crate) fn default_request_api_key_max_concurrent_requests() -> u32 {
    32
}

pub(crate) fn default_request_api_key_max_queued_requests() -> u32 {
    64
}

pub(crate) fn default_request_api_key_queue_timeout_ms() -> u64 {
    1_000
}

/// 每个实例、每个已认证下游请求 API Key 的本地 admission 配置。
///
/// 该状态不跨实例聚合；部署 N 个实例时，同一 Key 的总准入上限最多可近似放大为 N 倍。
///
/// 这是单实例硬限制，不经过 Redis。多实例部署的总上限等于各实例上限之和。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RequestAdmissionConfig {
    /// 每个实例内，每个请求 API Key 每分钟最多进入多少个 `/messages` 请求。0 表示禁用 RPM 限制。
    #[serde(default = "default_request_api_key_rpm")]
    pub rpm: u32,
    /// 每个实例内，每个请求 API Key 最多同时持有多少个 `/messages` response body。0 表示禁用并发限制。
    #[serde(default = "default_request_api_key_max_concurrent_requests")]
    pub max_concurrent_requests: u32,
    /// 并发占满时，每个实例内每个请求 API Key 最多排队多少个请求。0 表示禁用排队并立即返回 429。
    #[serde(default = "default_request_api_key_max_queued_requests")]
    pub max_queued_requests: u32,
    /// 排队最长等待毫秒数。0 表示禁用排队并立即返回 429。
    #[serde(default = "default_request_api_key_queue_timeout_ms")]
    pub queue_timeout_ms: u64,
}

impl Default for RequestAdmissionConfig {
    fn default() -> Self {
        Self {
            rpm: default_request_api_key_rpm(),
            max_concurrent_requests: default_request_api_key_max_concurrent_requests(),
            max_queued_requests: default_request_api_key_max_queued_requests(),
            queue_timeout_ms: default_request_api_key_queue_timeout_ms(),
        }
    }
}

impl RequestAdmissionConfig {
    #[cfg(test)]
    pub fn disabled() -> Self {
        Self {
            rpm: 0,
            max_concurrent_requests: 0,
            max_queued_requests: 0,
            queue_timeout_ms: 0,
        }
    }

    pub fn normalized(self) -> Self {
        let mut normalized = Self {
            rpm: self.rpm.min(MAX_REQUEST_API_KEY_RPM),
            max_concurrent_requests: self
                .max_concurrent_requests
                .min(MAX_REQUEST_API_KEY_CONCURRENT_REQUESTS),
            max_queued_requests: self
                .max_queued_requests
                .min(MAX_REQUEST_API_KEY_QUEUED_REQUESTS),
            queue_timeout_ms: self
                .queue_timeout_ms
                .min(MAX_REQUEST_API_KEY_QUEUE_TIMEOUT_MS),
        };
        if normalized.max_concurrent_requests == 0
            || normalized.max_queued_requests == 0
            || normalized.queue_timeout_ms == 0
        {
            normalized.max_queued_requests = 0;
            normalized.queue_timeout_ms = 0;
        }
        normalized
    }

    pub fn validate(self) -> Result<(), String> {
        if self.rpm > MAX_REQUEST_API_KEY_RPM {
            return Err(format!(
                "requestAdmission.rpm 不能大于 {MAX_REQUEST_API_KEY_RPM}"
            ));
        }
        if self.max_concurrent_requests > MAX_REQUEST_API_KEY_CONCURRENT_REQUESTS {
            return Err(format!(
                "requestAdmission.maxConcurrentRequests 不能大于 {MAX_REQUEST_API_KEY_CONCURRENT_REQUESTS}"
            ));
        }
        if self.max_queued_requests > MAX_REQUEST_API_KEY_QUEUED_REQUESTS {
            return Err(format!(
                "requestAdmission.maxQueuedRequests 不能大于 {MAX_REQUEST_API_KEY_QUEUED_REQUESTS}"
            ));
        }
        if self.queue_timeout_ms > MAX_REQUEST_API_KEY_QUEUE_TIMEOUT_MS {
            return Err(format!(
                "requestAdmission.queueTimeoutMs 不能大于 {MAX_REQUEST_API_KEY_QUEUE_TIMEOUT_MS}"
            ));
        }
        Ok(())
    }

    pub fn enabled(self) -> bool {
        // Queue settings only shape concurrency waiting; they are not an
        // independent admission limit and are canonicalized away when unused.
        self.rpm > 0 || self.max_concurrent_requests > 0
    }
}

pub(crate) fn deserialize_default_on_null<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

pub(crate) fn normalize_request_api_keys(
    keys: impl IntoIterator<Item = impl AsRef<str>>,
) -> Vec<String> {
    let mut normalized = Vec::new();
    for key in keys {
        let key = key.as_ref().trim();
        if key.is_empty() || normalized.iter().any(|existing| existing == key) {
            continue;
        }
        normalized.push(key.to_string());
    }
    normalized
}
