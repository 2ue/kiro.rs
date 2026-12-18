//! 账号关系存储和普通管理编辑的领域类型。

use super::*;

impl Account {
    pub(crate) fn from_create(
        request: CreateAccountRequest,
        id: u64,
        created_at: DateTime<Utc>,
    ) -> Self {
        Self {
            id,
            revision: 1,
            created_at,
            updated_at: created_at,
            auto_disabled: false,
            auto_disabled_reason: None,
            auto_disabled_at: None,
            auto_disabled_until: None,
            auto_disabled_last_error: None,
            masked_api_key: None,
            api_key: Some(request.api_key.trim().to_owned()),
            platform: request.platform,
            tags: request.tags,
            proxy_url: request.proxy_url,
            cost_multiplier: request.cost_multiplier,
            overrides: request.overrides,
            name: request.name,
            base_url: request.base_url,
            auth_type: request.auth_type,
            header_profile: request.header_profile,
            append_beta_query: request.append_beta_query,
            header_overrides: request.header_overrides,
            wire_profile: request.wire_profile,
            tls_profile: request.tls_profile,
            enabled: request.enabled,
            priority: request.priority,
            max_concurrent_requests: request.max_concurrent_requests,
            usage_projection_mode: request.usage_projection_mode,
            raw_usage_source: request.raw_usage_source,
            stream_response_mode: request.stream_response_mode,
            auto_disable_policy: request.auto_disable_policy,
            pre_output_stream_retry_mode: request.pre_output_stream_retry_mode,
            model_mapping_mode: request.model_mapping_mode,
            model_mapping_require_match: request.model_mapping_require_match,
            model_mapping_rules: request.model_mapping_rules,
            supported_models: request.supported_models,
            model_filter_mode: request.model_filter_mode,
            route_mode: request.route_mode,
            route_rules: request.route_rules,
            notes: request.notes.map(|value| value.trim().to_owned()),
        }
    }

    pub(crate) fn apply_update(&mut self, edit: UpdateAccountRequest) -> anyhow::Result<()> {
        anyhow::ensure!(
            edit.platform
                .is_none_or(|platform| platform == self.platform),
            "账号平台创建后不可修改"
        );
        if let Some(key) = edit.api_key.filter(|key| !key.trim().is_empty()) {
            self.api_key = Some(key.trim().to_owned());
        }
        if let Some(notes) = edit.notes {
            self.notes = Some(notes);
        }
        if let Some(tags) = edit.tags {
            self.tags = tags;
        }
        if let Some(proxy_url) = edit.proxy_url {
            self.proxy_url = proxy_url;
        }
        self.cost_multiplier = edit.cost_multiplier.unwrap_or(self.cost_multiplier);
        if let Some(overrides) = edit.overrides {
            self.overrides = overrides;
        }
        if let Some(name) = edit.name {
            self.name = name;
        }
        if let Some(base_url) = edit.base_url {
            self.base_url = base_url;
        }
        self.auth_type = edit.auth_type.unwrap_or(self.auth_type);
        self.header_profile = edit.header_profile.unwrap_or(self.header_profile);
        self.append_beta_query = edit.append_beta_query.unwrap_or(self.append_beta_query);
        if let Some(headers) = edit.header_overrides {
            self.header_overrides = headers;
        }
        self.wire_profile = edit.wire_profile.unwrap_or(self.wire_profile);
        self.tls_profile = edit.tls_profile.unwrap_or(self.tls_profile);
        self.enabled = edit.enabled.unwrap_or(self.enabled);
        self.priority = edit.priority.unwrap_or(self.priority);
        self.max_concurrent_requests = edit
            .max_concurrent_requests
            .unwrap_or(self.max_concurrent_requests);
        self.usage_projection_mode = edit
            .usage_projection_mode
            .unwrap_or(self.usage_projection_mode);
        self.raw_usage_source = edit.raw_usage_source.unwrap_or(self.raw_usage_source);
        if let Some(mode) = edit.stream_response_mode {
            self.stream_response_mode = mode;
        }
        self.auto_disable_policy = edit.auto_disable_policy.unwrap_or(self.auto_disable_policy);
        self.pre_output_stream_retry_mode = edit
            .pre_output_stream_retry_mode
            .unwrap_or(self.pre_output_stream_retry_mode);
        self.model_mapping_mode = edit.model_mapping_mode.unwrap_or(self.model_mapping_mode);
        self.model_mapping_require_match = edit
            .model_mapping_require_match
            .unwrap_or(self.model_mapping_require_match);
        if let Some(rules) = edit.model_mapping_rules {
            self.model_mapping_rules = rules;
        }
        if let Some(models) = edit.supported_models {
            self.supported_models = models;
        }
        self.model_filter_mode = edit.model_filter_mode.unwrap_or(self.model_filter_mode);
        self.route_mode = edit.route_mode.unwrap_or(self.route_mode);
        if let Some(rules) = edit.route_rules {
            self.route_rules = rules;
        }
        Ok(())
    }
}
