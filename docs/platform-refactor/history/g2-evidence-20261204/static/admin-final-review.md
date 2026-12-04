# G2 admin 最终只读审阅

2026-12-04；依据 /tmp/platform-refactor-g2-admin-review-task.txt。主代理接管并冻结源码后，本子代理仅只读。没有修改worktree源码，没有Cargo/服务/DB/Redis/HTTP，也没有将静态推演称为已运行测试。

## 结论

发现1处需修正的配置包场景校验缺口，另1处旧Claude预览行为变化需由主明确接受或保持。平台规则继承、compiled effective开关与场景跨平台账号隔离的主体实现未发现其它阻断。

## F1：配置包里的场景绕过新增平台模型规则校验（P2）

位置：src/admin/config_transfer.rs:518–528；关联src/admin/route_scenarios.rs validate_request/create_route_scenario/update_route_scenario、src/config/routes.rs RoutesConfig::validate/validate_with_config、src/storage/postgres/config.rs场景写入。

复现输入：从合法v2包出发，在routeScenarios添加有效名称与完整routes的场景，将/cc的platforms.gemini设为enabled=true，modelRule={mode:allow_list,rules:["foo*bar"]}。其它账号、Key、引用均合法即可，无须真实Gemini账号。

静态调用链：
- runtimeConfig.routes在validate_package:449明确走normalize_routes，直接POST/PUT场景也走normalize_route_scenario_routes→normalize_routes。
- package.route_scenarios只经SaveRouteScenarioRequest反序列化、validate_request和routes.validate_with_config；RouteRule反序列化只校验字段类型，后两层没有model wildcard/Gemini资源名检查。foo*bar、tunedModels/foo、bad model都能越过此路径。
- import_config将原package.route_scenarios转为顶层snake_case后传replace_current_configuration_transaction；storage remap只改账号ID并serde往返，随后把content写入PG，不调用normalize_routes。
- 因而配置包导入可保存直接场景接口会拒绝的规则；之后应用场景时set_route_scenario_definitions才拒绝，出现“导入成功但不能应用”。同一入口也保留非canonical/未trim场景规则，应用后又可能改变快照。

建议：配置包场景在落库前走同一normalize_routes，并把归一后的routes写回待比较/待落库的package，而不是仅归一临时副本。至少先拒绝非法规则并加配置包反例；有效platforms保留与账号ID重映射仍要核对。此缺口不要求改两admin实现主体。

## F2：旧Claude disabled账号不再算场景覆盖（P2/兼容性决定）

位置：src/admin/route_scenarios.rs:399–403新增pool.enabled && !pool.is_auto_disabled_now()。旧HEAD account_platforms收录全部list_accounts结果，旧uncovered_external_routes会把已停用Claude账号算作规则覆盖；新实现改成不覆盖。

例：只有一个Claude账号、enabled=false、routeMode=allow_all；/cc启用且账号规则allow_all。旧preview的uncoveredExternalRoutes不含/cc，新preview包含/cc。这里旧字段依然只表示Claude，平台不会混合，但数值行为发生变化。

按“可用账号”目标排除停用/自动禁用合理；按J1全部旧Claude对外行为不变则需保留旧字段计算。请主代理明确这个既有问题修正的接受理由，或让旧字段沿用旧覆盖语义、新byPlatform按可用账号计算。当前新增helper测试没有停用账号输入，不能证明此变化经过测试。

## 已核对的正确路径与范围

- normalize_routes保留原account_rule/model_rule归一算法，追加处理Option平台规则；None不改，null/省略仍继承；Some(default/{})仍是显式allow_all替换。Claude平台子规则仅trim/dedup，Gemini借catalog normalize trim/lower/去models/前缀，尾部*保留；非法中间/重复*、残留资源路径、内嵌空白拒绝。
- effective_route新增platforms来自CompiledRoute::for_platform；CompiledRoutePlatform::from_route合并route.enabled与平台enabled并选whole-rule override；旧accountRule/modelRule/features/cache/injections/sources保持。
- uncovered_routes_by_platform遍历Platform::ALL，route.enabled_for_platform与同平台账号映射、route.account_rule、账号场景after policy共同限制；Claude生成路径仅用于路由前缀匹配，不会调用adapter(Gemini)，没有未注册panic。
- RouteScenarioContent持有完整RoutesConfig，序列化/反序列化保platforms；storage remap只改account_rule IDs，不投影或丢平台字段。旧uncoveredExternalRoutes取byPlatform[Claude]，新字段为camelCase与平台枚举键。
- 新3个management测试涵盖归一/继承、非法规则、effective总开关；新场景测试涵盖typed roundtrip与helper隔离/总关闭。它调用helper，不是AdminService::preview_route_scenario的真实PG调用，因此不应称“真实preview测试已执行”。
- G5新增不生效参数列表、账号options平台展示、前端effective/preview新字段呈现仍不在本次G2审阅完成声明内。

## 已读符号

management::normalize_routes/effective_route；route_scenarios::{RouteScenarioContent::normalized,validate_request,RouteScenarioPreview,RouteState,plan_items,uncovered_routes_by_platform,AdminService::route_state,create_route_scenario,update_route_scenario,preview_route_scenario,apply_route_scenario}；config::routes::{RoutePlatformConfig,deserialize_platform_model_rule,RoutePlatformsConfig,RouteConfig::enabled_for_platform/effective_model_rule,RoutesConfig::validate/validate_with_config/compile_with_policy,CompiledRoutePlatform::from_route}；config::legacy::route_rule_matches；models::catalog::normalize_model_id_for_platform；config_transfer::{normalize_package,validate_package,import_config,validate_route_references}；storage::postgres::{replace_current_configuration_transaction,remap_configuration_account_ids}；service::{normalize_route_scenario_routes,set_route_scenario_definitions}。
