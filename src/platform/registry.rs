use super::{Platform, PlatformAdapter, claude, gemini};

static CLAUDE_ADAPTER: claude::ClaudeAdapter = claude::ClaudeAdapter;
static GEMINI_ADAPTER: gemini::GeminiAdapter = gemini::GeminiAdapter;
static ADAPTERS: [&'static dyn PlatformAdapter; 2] = [&CLAUDE_ADAPTER, &GEMINI_ADAPTER];

pub fn registry() -> &'static [&'static dyn PlatformAdapter] {
    &ADAPTERS
}
pub fn adapter(platform: Platform) -> &'static dyn PlatformAdapter {
    registered_adapter(platform).expect("request platform must have a registered adapter")
}

pub fn registered_adapter(platform: Platform) -> Option<&'static dyn PlatformAdapter> {
    registry()
        .iter()
        .copied()
        .find(|adapter| adapter.platform() == platform)
}

pub(crate) fn downstream_protocol(
    platform: Platform,
) -> Option<&'static dyn super::ingress::DownstreamProtocol> {
    match platform {
        Platform::Gemini => Some(&super::gemini::GeminiIngress),
        Platform::Claude => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_data_platform_has_its_own_protocol_registration() {
        assert!(registered_adapter(Platform::Claude).is_some());
        assert!(registered_adapter(Platform::Gemini).is_some());
        assert_eq!(
            super::super::IngressProtocol::GeminiGenerateContent.platform(),
            Platform::Gemini
        );
    }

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
