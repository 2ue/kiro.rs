use serde::{Deserialize, Serialize};

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    #[default]
    Claude,
    Gemini,
}

impl Platform {
    pub const ALL: [Self; 2] = [Self::Claude, Self::Gemini];

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "claude" => Some(Self::Claude),
            "gemini" => Some(Self::Gemini),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Gemini => "gemini",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IngressProtocol {
    AnthropicMessages,
    GeminiGenerateContent,
}

impl IngressProtocol {
    pub fn platform(self) -> Platform {
        match self {
            Self::AnthropicMessages => Platform::Claude,
            Self::GeminiGenerateContent => Platform::Gemini,
        }
    }
}
