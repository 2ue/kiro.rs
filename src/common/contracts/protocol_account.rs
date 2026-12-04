//! 上游请求构造使用的只读账号协议字段。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProtocolAuth {
    Bearer,
    ApiKeyHeader,
    GoogleApiKeyHeader,
    ApiKeyQuery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProtocolHeaderProfile {
    Generic,
    NativePassthrough,
    CodeClientMimic,
}

#[derive(Clone, Copy)]
pub(crate) struct ProtocolAccountView<'a> {
    pub base_url: &'a str,
    pub api_key: Option<&'a str>,
    pub auth: ProtocolAuth,
    pub header_profile: ProtocolHeaderProfile,
    pub append_beta_query: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ProtocolPreparePolicy {
    pub protocol_error_cooldown_secs: u64,
}
