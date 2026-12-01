use serde::{Deserialize, Serialize};

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    #[default]
    Claude,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IngressProtocol {
    AnthropicMessages,
}

impl IngressProtocol {
    pub fn platform(self) -> Platform {
        match self {
            Self::AnthropicMessages => Platform::Claude,
        }
    }
}
