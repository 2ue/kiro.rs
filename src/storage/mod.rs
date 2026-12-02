pub mod account_events;
pub mod postgres;
pub mod redis;
/// 重构过渡：旧路径 `storage::redis_cache`，R8 删除。
pub use redis as redis_cache;
pub mod usage_demo_seed;
mod usage_ports;

#[cfg(test)]
pub(crate) fn integration_test_url(variable: &'static str) -> Option<String> {
    match std::env::var(variable) {
        Ok(value) if !value.trim().is_empty() => Some(value),
        Ok(_) | Err(_) if integration_tests_are_required() => {
            panic!("{variable} must be set when CLAUDE_POOL_REQUIRE_STORAGE_TESTS=1")
        }
        Ok(_) | Err(_) => None,
    }
}

#[cfg(test)]
fn integration_tests_are_required() -> bool {
    std::env::var("CLAUDE_POOL_REQUIRE_STORAGE_TESTS").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        )
    })
}
