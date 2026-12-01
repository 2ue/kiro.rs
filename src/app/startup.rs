#[allow(unused_imports)]
use super::*;

pub(crate) async fn retry_startup_dependency<T, F, Fut, R>(
    name: &'static str,
    max_wait: StdDuration,
    mut operation: F,
    mut is_retryable: R,
) -> anyhow::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<T>>,
    R: FnMut(&anyhow::Error) -> bool,
{
    let started_at = Instant::now();
    let mut attempt = 1u32;
    loop {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(err) if !is_retryable(&err) => {
                return Err(err).with_context(|| format!("{} 初始化失败且不可重试", name));
            }
            Err(err) if started_at.elapsed() >= max_wait => {
                return Err(err)
                    .with_context(|| format!("{} 在 {} 秒内未就绪", name, max_wait.as_secs()));
            }
            Err(err) => {
                let delay = startup_retry_delay(attempt);
                tracing::warn!(
                    attempt,
                    retry_in_ms = delay.as_millis() as u64,
                    "{} 暂不可用，准备重试: {}",
                    name,
                    err
                );
                tokio::time::sleep(delay).await;
                attempt = attempt.saturating_add(1);
            }
        }
    }
}

pub(crate) fn postgres_startup_error_is_retryable(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<sqlx::Error>()
            .is_some_and(sqlx_postgres_startup_error_is_retryable)
    })
}

pub(crate) fn sqlx_postgres_startup_error_is_retryable(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::Io(_)
        | sqlx::Error::Protocol(_)
        | sqlx::Error::PoolTimedOut
        | sqlx::Error::PoolClosed
        | sqlx::Error::WorkerCrashed => true,
        sqlx::Error::Database(database_error) => database_error.code().is_some_and(|code| {
            code.starts_with("08")
                || code.starts_with("53")
                || matches!(
                    code.as_ref(),
                    "40001" | "40P01" | "55P03" | "57014" | "57P01" | "57P02" | "57P03"
                )
        }),
        _ => false,
    }
}

pub(crate) fn startup_retry_delay(attempt: u32) -> StdDuration {
    let shift = attempt.saturating_sub(1).min(3);
    let millis = 500u64.saturating_mul(1u64 << shift).min(5_000);
    StdDuration::from_millis(millis)
}

pub(crate) fn apply_service_bind_env_overrides(config: &mut Config) {
    if let Ok(host) = std::env::var("CLAUDE_POOL_HOST") {
        let host = host.trim();
        if !host.is_empty() {
            config.host = host.to_string();
        }
    }

    if let Ok(port) = std::env::var("CLAUDE_POOL_PORT") {
        let port = port.trim();
        if port.is_empty() {
            return;
        }
        match port.parse::<u16>() {
            Ok(port) => config.port = port,
            Err(err) => tracing::warn!(
                value = port,
                error = %err,
                "忽略无效的 CLAUDE_POOL_PORT 环境变量"
            ),
        }
    }
}
