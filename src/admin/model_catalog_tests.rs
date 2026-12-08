use super::*;
use crate::common::contracts::models::ModelMappingMode;
use crate::config::ModelMappingRule;

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

fn set(values: &[&str]) -> BTreeSet<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

fn rule(source: &str, target: &str) -> ModelMappingRule {
    ModelMappingRule {
        enabled: true,
        source: source.into(),
        target: target.into(),
        kind: Default::default(),
        note: None,
    }
}

fn account(mode: ModelMappingMode, rules: Vec<ModelMappingRule>) -> Account {
    let mut account = crate::dispatch::tests::test_pool("http://127.0.0.1:9", false);
    account.model_mapping_mode = mode;
    account.model_mapping_rules = rules;
    account.model_mapping_require_match = false;
    account
}

fn global(rules: Vec<ModelMappingRule>) -> ModelMappingConfig {
    ModelMappingConfig {
        enabled: true,
        rules,
    }
}

fn item(model: &str, source: &str, listed: bool) -> ModelCapabilityItem {
    ModelCapabilityItem {
        platform: Platform::Claude,
        listed,
        model: model.to_string(),
        display_name: model.to_string(),
        description: None,
        max_input_tokens: Some(200_000),
        max_output_tokens: Some(64_000),
        supports_prompt_caching: Some(true),
        supported_input_types: vec!["TEXT".to_string()],
        source: Some(source.to_string()),
    }
}

#[test]
fn account_without_mapping_serves_exactly_what_upstream_reports() {
    let account = account(ModelMappingMode::PassthroughMapping, vec![]);
    assert_eq!(
        account_servable_models(
            Platform::Claude,
            &account,
            &strings(&[" Claude-Opus-5-5 ", "provider-custom", ""]),
            &global(vec![]),
        ),
        set(&["claude-opus-5-5", "provider-custom"])
    );
}

/// 上游只有 opus-5-5，账号把 opus-5 映射到 opus-5-5：opus-5 也算这个账号能接的。
#[test]
fn mapping_source_counts_when_its_target_is_reported_by_upstream() {
    let upstream = strings(&["claude-opus-5-5"]);
    for mode in [
        ModelMappingMode::PassthroughMapping,
        ModelMappingMode::DirectMapping,
        ModelMappingMode::ProcessedMapping,
    ] {
        let mapped = account(mode, vec![rule("claude-opus-5", "Claude-Opus-5-5")]);
        assert_eq!(
            account_servable_models(Platform::Claude, &mapped, &upstream, &global(vec![])),
            set(&["claude-opus-5", "claude-opus-5-5"]),
            "{mode:?}"
        );
        // 映射目标不在上游模型里：映射前的名字不算。
        let dangling = account(mode, vec![rule("claude-opus-5", "claude-opus-9")]);
        assert_eq!(
            account_servable_models(Platform::Claude, &dangling, &upstream, &global(vec![])),
            set(&["claude-opus-5-5"]),
            "{mode:?}"
        );
        // 停用的规则不算。
        let mut disabled_rule = rule("claude-opus-5", "claude-opus-5-5");
        disabled_rule.enabled = false;
        let disabled = account(mode, vec![disabled_rule]);
        assert_eq!(
            account_servable_models(Platform::Claude, &disabled, &upstream, &global(vec![])),
            set(&["claude-opus-5-5"]),
            "{mode:?}"
        );
    }
    // “直接使用请求模型”的账号不走规则。
    let passthrough = account(
        ModelMappingMode::Passthrough,
        vec![rule("claude-opus-5", "claude-opus-5-5")],
    );
    assert_eq!(
        account_servable_models(Platform::Claude, &passthrough, &upstream, &global(vec![])),
        set(&["claude-opus-5-5"])
    );
}

/// 账号规则把上游有的模型名改发成上游没有的名字：这个名字实际发不到上游，不算。
#[test]
fn upstream_model_rewritten_to_an_unknown_name_is_not_servable() {
    let rewritten = account(
        ModelMappingMode::PassthroughMapping,
        vec![rule("claude-opus-5-5", "somewhere-else")],
    );
    assert_eq!(
        account_servable_models(
            Platform::Claude,
            &rewritten,
            &strings(&["claude-opus-5-5", "claude-sonnet-5"]),
            &global(vec![]),
        ),
        set(&["claude-sonnet-5"])
    );
}

#[test]
fn account_requiring_a_mapping_hit_only_serves_mapped_names() {
    let mut strict = account(
        ModelMappingMode::PassthroughMapping,
        vec![rule("claude-opus-5", "claude-opus-5-5")],
    );
    strict.model_mapping_require_match = true;
    assert_eq!(
        account_servable_models(
            Platform::Claude,
            &strict,
            &strings(&["claude-opus-5-5", "claude-sonnet-5"]),
            &global(vec![]),
        ),
        set(&["claude-opus-5"])
    );
}

/// 全局映射的来源名：看全局映射结果的账号能接，不看的账号接不了。
#[test]
fn global_mapping_source_counts_for_accounts_that_follow_the_global_mapping() {
    let upstream = strings(&["claude-opus-5-5"]);
    let mapping = global(vec![rule("claude-opus-5", "claude-opus-5-5")]);
    for mode in [
        ModelMappingMode::DirectMapping,
        ModelMappingMode::ProcessedMapping,
    ] {
        assert_eq!(
            account_servable_models(
                Platform::Claude,
                &account(mode, vec![]),
                &upstream,
                &mapping
            ),
            set(&["claude-opus-5", "claude-opus-5-5"]),
            "{mode:?}"
        );
    }
    for mode in [
        ModelMappingMode::Passthrough,
        ModelMappingMode::PassthroughMapping,
    ] {
        assert_eq!(
            account_servable_models(
                Platform::Claude,
                &account(mode, vec![]),
                &upstream,
                &mapping
            ),
            set(&["claude-opus-5-5"]),
            "{mode:?}"
        );
    }
    let mut off = mapping.clone();
    off.enabled = false;
    assert_eq!(
        account_servable_models(
            Platform::Claude,
            &account(ModelMappingMode::ProcessedMapping, vec![]),
            &upstream,
            &off
        ),
        set(&["claude-opus-5-5"])
    );
}

#[test]
fn gemini_upstream_names_lose_the_resource_prefix() {
    let mut gemini = account(
        ModelMappingMode::PassthroughMapping,
        vec![rule("gemini-4-neon", "models/Gemini-4-Carbon")],
    );
    gemini.platform = Platform::Gemini;
    assert_eq!(
        account_servable_models(
            Platform::Gemini,
            &gemini,
            &strings(&["models/gemini-4-carbon"]),
            &global(vec![]),
        ),
        set(&["gemini-4-carbon", "gemini-4-neon"])
    );
}

#[test]
fn sync_plan_intersects_with_builtin_and_keeps_custom_entries() {
    let builtin = vec![
        item("claude-opus-5-5", "anthropic-seed", true),
        item("claude-opus-5", "anthropic-seed", true),
        item("claude-sonnet-5", "anthropic-seed", true),
        item("claude-haiku-5-5", "anthropic-seed", true),
    ];
    let current = vec![
        item("claude-opus-5-5", "anthropic-seed", false),
        item("claude-haiku-5-5", "anthropic-seed", true),
        item("provider-custom", "manual", true),
        item("litellm-only", "synced", true),
    ];
    // 上游自己的名字（provider-upstream）不在内置表里，不进清单。
    let servable = set(&[
        "claude-opus-5",
        "claude-opus-5-5",
        "claude-sonnet-5",
        "provider-upstream",
    ]);
    let plan = plan_account_sync(&current, &builtin, &servable);
    assert_eq!(
        plan,
        AccountSyncPlan {
            // 按内置表的顺序。
            models: strings(&["claude-opus-5-5", "claude-opus-5", "claude-sonnet-5"]),
            kept_custom: strings(&["provider-custom", "litellm-only"]),
            added: strings(&["claude-opus-5", "claude-sonnet-5"]),
            removed: strings(&["claude-haiku-5-5"]),
        }
    );
    let items = synced_catalog_items(&current, &builtin, &plan.models);
    assert_eq!(
        items
            .iter()
            .map(|item| item.model.as_str())
            .collect::<Vec<_>>(),
        vec![
            "claude-opus-5-5",
            "claude-opus-5",
            "claude-sonnet-5",
            "provider-custom",
            "litellm-only"
        ]
    );
    // 清单里已有的条目沿用现有的（这里是关掉了“列出”的 opus-5-5），新加的用内置条目。
    assert!(!items[0].listed);
    assert!(items[1].listed);
    assert_eq!(items[3].source.as_deref(), Some("manual"));
}

#[test]
fn sync_plan_with_nothing_servable_keeps_only_custom_entries() {
    let builtin = vec![item("claude-opus-5", "anthropic-seed", true)];
    let current = vec![
        item("claude-opus-5", "anthropic-seed", true),
        item("provider-custom", "manual", true),
    ];
    let plan = plan_account_sync(&current, &builtin, &set(&["provider-upstream"]));
    assert!(plan.models.is_empty());
    assert_eq!(plan.kept_custom, strings(&["provider-custom"]));
    assert_eq!(plan.removed, strings(&["claude-opus-5"]));
    assert!(plan.added.is_empty());
}

#[test]
fn batch_add_items_accept_plain_names_and_objects() {
    let request: ModelCatalogBatchAddRequest = serde_json::from_value(json!({
        "platform": "gemini",
        "models": [
            "gemini-4-carbon",
            { "model": "gemini-4-carbon-custom", "inheritFrom": "gemini-4-carbon" },
            { "model": "plain-object" }
        ]
    }))
    .unwrap();
    assert_eq!(request.platform, Platform::Gemini);
    assert!(request.listed);
    assert_eq!(
        request
            .models
            .iter()
            .map(ModelCatalogAddItem::parts)
            .collect::<Vec<_>>(),
        vec![
            ("gemini-4-carbon", None),
            ("gemini-4-carbon-custom", Some("gemini-4-carbon")),
            ("plain-object", None),
        ]
    );
}

/// 旧版控制台或脚本保存运行配置时还会带上已取消的字段：照常接受，多出来的字段忽略。
#[test]
fn runtime_update_request_tolerates_removed_model_resolution_fields() {
    let request: crate::admin::types::UpdateRuntimeConfigRequest = serde_json::from_value(json!({
        "modelResolutionMode": "compatible",
        "modelMapping": {
            "enabled": true,
            "autoGenerateRules": true,
            "allowVersionFallback": true,
            "allowCrossFamilyFallback": false,
            "rules": [{"source": "opus", "target": "claude-opus-5-5", "kind": "alias"}]
        }
    }))
    .unwrap();
    let mapping = request.model_mapping.unwrap();
    assert!(mapping.enabled);
    assert_eq!(mapping.target_for("opus"), Some("claude-opus-5-5"));
}
