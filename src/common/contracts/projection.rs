use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UsageProjectionMode {
    PassThrough,
    CurrentPathPolicy,
}

impl Default for UsageProjectionMode {
    fn default() -> Self {
        Self::CurrentPathPolicy
    }
}

impl UsageProjectionMode {
    pub fn parse(value: &str) -> Self {
        Self::parse_known(value).unwrap_or_default()
    }

    pub(crate) fn parse_known(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "pass_through" | "passthrough" => Some(Self::PassThrough),
            "current_path_policy" => Some(Self::CurrentPathPolicy),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PassThrough => "pass_through",
            Self::CurrentPathPolicy => "current_path_policy",
        }
    }
}
