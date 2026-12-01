#[allow(unused_imports)]
use super::*;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum TlsBackend {
    Rustls,
    NativeTls,
}

impl Default for TlsBackend {
    fn default() -> Self {
        Self::Rustls
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostgresConfig {
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default = "default_postgres_max_connections")]
    pub max_connections: u32,
    /// 独立 usage/dashboard/观测 PgSQL 连接池容量。
    ///
    /// 默认仍使用同一个 Postgres URL，但使用单独 sqlx pool，避免慢 usage 写入或
    /// dashboard 聚合耗尽凭据、运行配置与调度关键路径使用的主业务连接池。
    #[serde(default = "default_postgres_usage_max_connections")]
    pub usage_max_connections: u32,
    #[serde(default = "default_true")]
    pub migrate_on_start: bool,
    #[serde(default)]
    pub compress_usage_rollups_on_start: bool,
}

impl Default for PostgresConfig {
    fn default() -> Self {
        Self {
            url: None,
            max_connections: default_postgres_max_connections(),
            usage_max_connections: default_postgres_usage_max_connections(),
            migrate_on_start: true,
            compress_usage_rollups_on_start: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisConfig {
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default = "default_redis_key_prefix")]
    pub key_prefix: String,
}

impl RedisConfig {
    pub(crate) fn configured_url(&self) -> Option<&str> {
        self.url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RedisAuthorityKey {
    Network { host: String, port: u16 },
    UnixSocket(String),
}

pub(crate) fn normalized_redis_authority_host(host: &str) -> String {
    match host.trim_matches(['[', ']']).to_ascii_lowercase().as_str() {
        "localhost" | "127.0.0.1" | "::1" => "<loopback>".to_string(),
        host => host.to_string(),
    }
}

pub(crate) fn redis_authority_key(value: &str) -> Result<RedisAuthorityKey, String> {
    let parsed = url::Url::parse(value).map_err(|_| {
        "Redis URL must be an absolute redis://, rediss://, or socket URL".to_string()
    })?;
    if !matches!(parsed.scheme(), "redis" | "rediss" | "redis+unix" | "unix") {
        return Err(format!(
            "Redis URL must use redis://, rediss://, redis+unix://, or unix:// (got {})",
            parsed.scheme()
        ));
    }
    if let Some(host) = parsed.host_str() {
        let port = parsed.port().unwrap_or(6379);
        return Ok(RedisAuthorityKey::Network {
            host: normalized_redis_authority_host(host),
            port,
        });
    }

    let path = parsed.path().trim();
    if path.is_empty() || path == "/" {
        return Err("Redis URL does not identify a network authority or socket path".to_string());
    }
    let canonical = std::fs::canonicalize(path)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string());
    Ok(RedisAuthorityKey::UnixSocket(canonical))
}

impl Default for RedisConfig {
    fn default() -> Self {
        Self {
            url: None,
            key_prefix: default_redis_key_prefix(),
        }
    }
}

pub(crate) fn default_observability_redis_config() -> RedisConfig {
    RedisConfig {
        url: None,
        key_prefix: default_observability_redis_key_prefix(),
    }
}

pub(crate) const MAX_REQUEST_API_KEY_RPM: u32 = 1_000_000;
pub(crate) const MAX_REQUEST_API_KEY_CONCURRENT_REQUESTS: u32 = 10_000;
pub(crate) const MAX_REQUEST_API_KEY_QUEUED_REQUESTS: u32 = 100_000;
pub(crate) const MAX_REQUEST_API_KEY_QUEUE_TIMEOUT_MS: u64 = 300_000;
