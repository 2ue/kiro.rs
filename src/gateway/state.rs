//! 入口共享状态。

use std::sync::Arc;

use crate::billing::catalog::PricingCatalog;
use crate::common::auth::RequestApiKeyStore;
use crate::config::runtime::RuntimeConfigStore;
use crate::dispatch::DispatchManager;
use crate::models::catalog::ModelCapabilitiesCatalog;
use crate::shaping::creation_control::PromptCacheCreationController;
use crate::shaping::tracker::PromptCacheTracker;
use crate::usage::UsageRecorder;

/// 应用共享状态
#[derive(Clone)]
pub struct AppState {
    pub(crate) request_context: Option<crate::common::contracts::facts::PlatformRequestCache>,
    pub adapter: &'static dyn crate::platform::PlatformAdapter,
    pub runtime: Arc<RuntimeConfigStore>,
    /// 客户端请求 API Key 内存索引。
    pub request_api_keys: Arc<RequestApiKeyStore>,
    /// 请求级 usage 记录器。
    pub usage_recorder: Arc<UsageRecorder>,
    /// 模型价格目录。仅用于统计计价，失败不影响请求。
    pub pricing_catalog: Arc<PricingCatalog>,
    /// 模型能力目录。仅用于 /models 和后台观测，失败不影响请求调度。
    pub model_capabilities: Arc<ModelCapabilitiesCatalog>,
    /// 本地 prompt-cache tracker。
    pub prompt_cache: Arc<PromptCacheTracker>,
    /// 本地 prompt-cache creation 上报频次控制器。
    pub prompt_cache_creation_controller: Arc<PromptCacheCreationController>,
    /// 账号池管理器。
    pub account_manager: Option<Arc<DispatchManager>>,
}

impl AppState {
    /// 创建新的应用状态。
    pub fn new(
        request_api_keys: Arc<RequestApiKeyStore>,
        usage_recorder: Arc<UsageRecorder>,
        prompt_cache: Arc<PromptCacheTracker>,
        prompt_cache_creation_controller: Arc<PromptCacheCreationController>,
    ) -> Self {
        Self {
            request_context: None,
            adapter: crate::platform::adapter(crate::platform::Platform::Claude),
            runtime: RuntimeConfigStore::new(crate::config::Config::default(), None),
            request_api_keys,
            usage_recorder,
            pricing_catalog: Arc::new(PricingCatalog::new()),
            model_capabilities: Arc::new(ModelCapabilitiesCatalog::new()),
            prompt_cache,
            prompt_cache_creation_controller,
            account_manager: None,
        }
    }

    pub fn with_adapter(mut self, adapter: &'static dyn crate::platform::PlatformAdapter) -> Self {
        self.adapter = adapter;
        self
    }

    pub fn with_runtime(mut self, runtime: Arc<RuntimeConfigStore>) -> Self {
        self.runtime = runtime;
        self
    }

    pub fn with_pricing_catalog(mut self, pricing_catalog: Arc<PricingCatalog>) -> Self {
        self.pricing_catalog = pricing_catalog;
        self
    }

    pub fn with_model_capabilities(
        mut self,
        model_capabilities: Arc<ModelCapabilitiesCatalog>,
    ) -> Self {
        self.model_capabilities = model_capabilities;
        self
    }

    pub fn with_account_manager(mut self, account_manager: Arc<DispatchManager>) -> Self {
        self.account_manager = Some(account_manager);
        self
    }
}
