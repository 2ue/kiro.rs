//! 旧 account 路径兼容桥；账号领域由 accounts 拥有，调度由 dispatch 拥有。

#[cfg(test)]
pub(crate) use crate::accounts::DispatchCounters;
#[allow(unused_imports)]
pub use crate::accounts::{
    Account, AccountAuthType, AccountHeaderProfile, AccountOverrides, AccountTestResponse,
    AccountTlsProfile, AccountWireProfile, AccountsStatusResponse, AutoDisablePolicy,
    CreateAccountRequest, DispatchStatus, ModelMappingMode, SetAccountEnabledRequest,
    StreamRetryMode, UpdateAccountRequest, UsageProjectionMode, mask_account_key,
    normalize_account_header_overrides,
};
pub(crate) use crate::accounts::{AccountEligibility, validate_account_fields};

#[allow(unused_imports)]
pub use crate::dispatch::{
    AccountFinalError, AccountForwardOutcome, AccountManager, AccountReleaseDrainReport,
    AccountRouteRequest, ExternalEarlyCommitDownstream, ExternalLatencyTraceState,
    normalize_account_model_mapping_rules,
};
pub(crate) use crate::dispatch::{
    AccountRouteRequestPreparationCache, apply_account_header_overrides, normalize_catalog_model,
};

#[cfg(test)]
pub(crate) use crate::dispatch::{InFlightObservation, passthrough_test_prepare, tests};
