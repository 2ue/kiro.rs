use super::{Platform, PlatformAdapter, claude};

static CLAUDE_ADAPTER: claude::ClaudeAdapter = claude::ClaudeAdapter;
static ADAPTERS: [&'static dyn PlatformAdapter; 1] = [&CLAUDE_ADAPTER];

pub fn registry() -> &'static [&'static dyn PlatformAdapter] {
    &ADAPTERS
}
pub fn adapter(platform: Platform) -> &'static dyn PlatformAdapter {
    match platform {
        Platform::Claude => registry()[0],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_platforms_have_unique_ids_and_stable_adapter_identity() {
        let mut seen = std::collections::HashSet::new();
        for registered in registry() {
            assert!(seen.insert(registered.platform()));
            assert!(std::ptr::eq(*registered, adapter(registered.platform())));
        }
        let platform: Platform = serde_json::from_str("\"claude\"").unwrap();
        assert_eq!(serde_json::to_string(&platform).unwrap(), "\"claude\"");
        assert_eq!(
            super::super::IngressProtocol::AnthropicMessages.platform(),
            platform
        );
    }
}
