use crate::common::contracts::platform::Platform;

use super::{AccountAuthType, AccountHeaderProfile};

pub(crate) fn default_auth(platform: Platform) -> AccountAuthType {
    match platform {
        Platform::Claude => AccountAuthType::Bearer,
        Platform::Gemini => AccountAuthType::XGoogApiKey,
    }
}

pub(crate) fn validate(
    platform: Platform,
    auth: AccountAuthType,
    header: AccountHeaderProfile,
    append_beta: bool,
) -> anyhow::Result<()> {
    match platform {
        Platform::Claude => {
            anyhow::ensure!(
                matches!(auth, AccountAuthType::Bearer | AccountAuthType::XApiKey),
                "Claude账号authType不受支持"
            );
        }
        Platform::Gemini => {
            anyhow::ensure!(
                matches!(
                    auth,
                    AccountAuthType::Bearer
                        | AccountAuthType::XGoogApiKey
                        | AccountAuthType::QueryKey
                ),
                "Gemini账号authType不受支持"
            );
            anyhow::ensure!(
                header == AccountHeaderProfile::Generic,
                "Gemini账号headerProfile必须为generic"
            );
            anyhow::ensure!(!append_beta, "Gemini账号appendBetaQuery必须为false");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_auth_defaults_are_explicit() {
        assert_eq!(default_auth(Platform::Claude), AccountAuthType::Bearer);
        assert_eq!(default_auth(Platform::Gemini), AccountAuthType::XGoogApiKey);
    }

    #[test]
    fn claude_keeps_all_twelve_existing_combinations() {
        for auth in [AccountAuthType::Bearer, AccountAuthType::XApiKey] {
            for header in [
                AccountHeaderProfile::Generic,
                AccountHeaderProfile::AnthropicPassthrough,
                AccountHeaderProfile::ClaudeCodeMimic,
            ] {
                for beta in [false, true] {
                    validate(Platform::Claude, auth, header, beta).unwrap();
                }
            }
        }
    }

    #[test]
    fn gemini_accepts_three_auth_modes_and_rejects_protocol_mismatches() {
        for auth in [
            AccountAuthType::Bearer,
            AccountAuthType::XGoogApiKey,
            AccountAuthType::QueryKey,
        ] {
            validate(Platform::Gemini, auth, AccountHeaderProfile::Generic, false).unwrap();
            assert!(validate(Platform::Gemini, auth, AccountHeaderProfile::Generic, true).is_err());
            assert!(
                validate(
                    Platform::Gemini,
                    auth,
                    AccountHeaderProfile::AnthropicPassthrough,
                    false
                )
                .is_err()
            );
        }
        assert!(
            validate(
                Platform::Gemini,
                AccountAuthType::XApiKey,
                AccountHeaderProfile::Generic,
                false
            )
            .is_err()
        );
        assert!(
            validate(
                Platform::Claude,
                AccountAuthType::QueryKey,
                AccountHeaderProfile::Generic,
                false
            )
            .is_err()
        );
    }
}
