use std::time::Duration;

use serde_json::Value;

#[derive(Debug)]
pub struct CacheBlock {
    pub value: Value,
    pub tokens: i32,
    pub ttl: Option<Duration>,
    pub is_message_end: bool,
}
