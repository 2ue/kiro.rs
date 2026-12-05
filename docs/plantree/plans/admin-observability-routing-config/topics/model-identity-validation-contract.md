# 模型统一的转换、请求与过滤验收合同

状态：2026-12-05 本轮三分支转换、过滤、持久化、真实存储及完整发布门已验证，精确提交和运行结果见[发布证据](../../../../../feature/evidence/model-identity-governance-20261204/releases.json)。forced 最终候选经官方目录和三个健康 Free 账号完成七目标普通/流式14次及真实Claude CLI成功调用；Haiku5.5、GLM4未获本轮账号权限证据，不声明可调用。本矩阵的调用点描述保留实施前审计语境，作为后续回归合同。

关联：[模型目录治理分析](model-catalog-governance.md)。新增要求：任何格式统一必须同时核对真实请求、转换、账号/池过滤、持久化与历史查询，不能仅做前端显示替换。

## 需要保持的边界

- canonical ID 是配置、目录和正常内部处理的统一身份；输入原文和 upstream wire ID 是独立事实。不得把原始抓包、外部 raw passthrough 和审计历史的字节内容改成 canonical。
- 同一 Claude 语义版本的点号/横杠可作为兼容输入；日期版、版本升级、不同家族不是无条件同义。别名归一不得扩大 ExactOnly、AliasOnly 或显式 fallback 权限。
- 非 Claude 的版本点号、供应商路径与精确型号不得被 Claude 规则改写。未知型号不能通过子串识别变成 Claude。
- Kiro 出站使用实际目录提供的 wire ID；外部池使用自身供应商 ID 或显式映射目标。外部池 pure passthrough 保持原行为。
- “跟随用户 / 强制思考 / 关闭思考”与思考可见性独立，必须分别验证。forced 外显模型策略与实际目标能力分别处理，不能把 Claude 的能力推断套给 Qwen / DeepSeek / MiniMax / GLM。
- 账号 allowlist / denylist、等级策略与 verified catalog 的作用不因格式迁移变化；MCP 无型号辅助请求保持可用。
- 价格匹配、展示名单和调用权限独立；供应商精确价优先；没有价格不能猜价或标成免费。

## 已核对的敏感调用点

| 层 | main / forced 源码 | 现在的行为与迁移风险 |
| --- | --- | --- |
| 输入与公共身份 | `src/model/model_support.rs::normalize_model_id` | 只 trim/lowercase；将它直接改为 canonical 会同时影响名单、缓存与持久化，需要先列出所有调用点 |
| 版本/后缀匹配 | 同文件 `supported_model_match_variants`；`model_capabilities.rs::strip_model_compat_suffixes` | 名单会展开 dated/版本/thinking 变体；不能用目录存储去重替代匹配语义，需检验相邻版本不误放 |
| 解析 | `src/anthropic/model_capabilities.rs::resolve_model_with_catalog_mapping_and_mode` | `ExactOnly` 现为 literal upstream ID；显式规则优先。canonical 转换不能造成隐式换版本或改变规则优先级 |
| 本地请求转换 | `src/anthropic/converter.rs::convert_request_with_resolved_model` | 直接复制 `resolution.upstream_model`，当前无统一出站转换。若先把目录改为横杠，可能直接发送错误 wire ID |
| 当前/历史消息 | 同文件 `convert_request_with_model_id` 与 `converter/history.rs` | 当前和历史 userInputMessage 都带型号；必须同步转换，不能只改当前消息 |
| IDE / CLI 包装 | `src/kiro/endpoint/ide.rs`、`cli.rs`、`compat.rs`、`protocol.rs` | 端点重写、origin/profileArn/headers 独立；转换只能发生一次，不重复替换日期版或非 Claude ID |
| 账号过滤 | `src/kiro/model/credentials.rs::supports_model_with_tier_lists`，`token_manager/capacity.rs` | verified hard evidence → 账号策略 → 等级策略；统一目录先行解析也要覆盖等级独有型号 |
| 外部池映射 | `src/model/model_processing.rs`、`src/external_pool/model_pipeline.rs` | 显式 source 目前按 lowercased 字面匹配，target 保留；迁移 source 时需兼容原请求，不能改变四种处理顺序 |
| 外部池过滤 | `src/external_pool.rs::external_pool_model_filter_allows` | 旧 allowlist 对请求候选解释，denylist 另外检查映射目标；不能为“统一”默默改成只检查最终 ID |
| 思考规则 | `src/model/thinking_policy.rs::resolve` | 精确/末尾星号匹配，点横杠当前不等价；反向排列后缀也需覆盖。迁移不能仅改请求而漏掉规则 |
| usage 查询 | `src/storage/postgres.rs` model 条件、`src/storage/redis_cache.rs` record matcher | 三个型号字段目前字面相等；新 canonical 查询可能漏历史点号记录，必须补读兼容并验证三存储一致 |
| 模型价格 | `src/anthropic/pricing.rs`、`pricing_catalog.rs` | 已有独立 canonical 与供应商精确匹配；目录归一不能让多个供应商价格碰撞，也不能丢失手工价优先级 |
| UI 与测试 | `ui/src/lib/test-models.ts`、supported-model tags、models page、runtime defaults | 本地测试仍有点号硬编码，外部测试独立横杠；必须验证发出的保存/测试请求，不能只核对页面文本 |
| 缓存与运行态 | support cache、model health/cooldown、reasoning cohort、Redis key | 改键不能清空冷却或复活 stale reasoning capability；canonical 合并冲突按确定规则处理 |

claude-main 独立源码对应 `src/account/model_pipeline.rs`、`src/account/response_model.rs`、`src/model/model_processing.rs`、`src/model/model_support.rs`、`src/anthropic/model_capabilities.rs` 及自身存储层。没有本地 Kiro converter，不可从 main 整体合并；仅移植适用契约。

## 必跑矩阵

| 编号 | 场景 | 必须断言 |
| --- | --- | --- |
| ID01 | `claude-opus-4.5` / `claude-opus-4-5`，大小写和首尾空白 | 新保存 canonical 相同，加载再保存幂等，原请求证据仍可追溯 |
| ID02 | `claude-3.5-sonnet-20241022`、`claude-3-5-sonnet-20241022`、modern 日期版 | 日期完整保留，不把另一日期/另一 minor 当同一精确身份 |
| ID03 | `-thinking`、`[1m]`、两者两种排列 | 身份和请求思考/窗口意图分别保留；不重复附加/剥离 |
| ID04 | `deepseek-3.2`、`minimax-m2.5`、`minimax-m2.1`、`qwen3-coder-next`、`glm-5` | 非 Claude ID 在默认、族规则、精确覆盖、存储、转换、过滤中往返不损坏 |
| ID05 | 供应商前缀、ARN、未知 ID、自定义 ID | 不剥供应商、不全局 replace、不猜家族，显式 wire 映射优先 |
| RE01 | compatible / alias_only / exact_only，映射开/关 | 相同输入的解析/拒绝与既有契约一致；只有语法别名兼容，不扩大换型号权限 |
| RE02 | 显式规则命中、自动同版本、同族 fallback、未知未来版本 | 优先级确定，新增目录后不能静默改变显式目标 |
| RE03 | 全局缺型号、等级有型号；相邻等级分别支持不同型号 | 等级型号可解析，调度采用相应策略，绝不取交集或跨等级误选 |
| KI01 | IDE / CLI 当前消息与多轮历史 | 每处 `modelId` 为精确 wire ID；原始 Claude 点号/横杠输入得到同等有效请求 |
| KI02 | 普通、流式、tool_use/tool_result、thinking | 正确事件序列、最终 usage；工具配对不损坏，思考必须有真实块/delta 证据 |
| KI03 | forced 默认/族/精确覆盖到每个目标 | configured canonical、resolved target、实际发送 ID、usage ID 可关联；能力按目标处理 |
| FI01 | 本地 allowlist / denylist、空列表、MCP 无模型 | 格式别名不漏匹配，不跨 minor 误放；空列表和无型号请求沿用兼容语义 |
| FI02 | 外部池 4 种模型处理模式 × allow/deny × 映射命中/未命中 | 原始/处理后/映射后字段明确，不因 canonical 改变候选和黑名单目标检查 |
| FI03 | disabled、quota、verified catalog、cohort 更新 | 不放开账号调度、不忽略新鲜封控、不跨账号借用推理能力 |
| CF01 | 全局/路由/型号思考策略，用户参数有/无，强制显示/隐藏 | 模型条件能兼容旧配置，路由最长匹配正确，计算和可见性互不混淆 |
| CF02 | 规则中精确值、通配值、正则文本、批量粘贴 | 只规范化可证明的型号值；不改正则表达式内容；冲突有预览 |
| ST01 | PG/Redis/内存历史点号记录，用点号或横杠查 requested/upstream/outbound | 三种存储结果和分页计数一致，查询仍用索引兼容路径，不做全表 JSON 文本扫描 |
| ST02 | 旧配置/旧目录导入、新配置导出、重启、升级回退 | 兼容读、新写 canonical，手工覆盖保留，恢复快照能回滚 |
| PR01 | 点横杠、日期、thinking、供应商精确价、未定价、缓存价 | 精确价/手工价优先，别名不串供应商，未知保持未定价，非 Claude 不套 Claude 缓存倍数 |
| UI01 | 模型页、订阅页、账号/库存卡片、批量编辑、测试弹窗、路由和价格页 | 显示与提交 ID 一致，所有入口同一契约；保存刷新回读一致 |
| LS01 | 列出/隐藏、无账号、仅外部池、官方目录拉取失败 | 显示策略不限制计价，last good 不丢失，隐藏不意外变成拒绝调用 |

矩阵必须同时包含正例与反例。例如 `deepseek-3-2` 不能因误改而自动视为 `deepseek-3.2`；`claude-sonnet-4-5` 不能因名单只有 `4-6` 就匹配成功；自定义 target 不得被价格的 family fallback 重写。

## 实施、验证与发布顺序

1. 先建立共享身份契约与黄金输入/输出样本，再修改调用点。规范化函数满足幂等；目录输入 → 保存 → 重载 → 过滤 → wire 转换全程组合验证。
2. main 定向 Rust + UI + fake HTTP 回归先行；forced 合入后单独验证 forced 目标覆盖；claude 独立移植并独立运行对应矩阵。
3. 使用真实 PG/Redis 数据验证旧别名查询、配置升级和回退。对热路径比较名单缓存命中和大目录开销，避免每请求构造全量别名集合。
4. 指定 19023 实例低并发真实账号验证普通/流式/工具/思考，真实 Claude CLI 验证客户端行为。上游鉴权失败不记作模型通过；本地协调失败和服务被拦不记作账号失效。
5. 完整双 TLS、release、UI、存储与构建清理门通过后才进入发布；发布由已授权子代理执行。全部源代码分支都要有相应提交/测试证据，禁止仅靠 main 结果推断其它分支通过。

2026-12-04 本机终端安全明确禁止 `/private/tmp/kiro-empty-billing-final-candidate` 启动，真实号池筛选在 73 条有上游结果后中断。其后 162 条连接错误已改记“未检查/服务受阻”。后续正常产物归入项目 `tmp/validation/`，不移动、改名或重启被拦截程序来规避禁止；恢复执行需终端安全允许。源码审计与不依赖该程序的验证继续进行。

本轮已运行现有前端模型筛选、账号卡片和外部池列表相关回归 `24 passed / 0 failed`。这只证明当前 UI 基线，不能替代上方尚未实施的模型统一矩阵。完整账号覆盖进度与源文件哈希见[筛选进度](../../../../../feature/evidence/model-catalog-audit-20261204/full-free-screening-progress.json)。

2026-12-05更新：后续正常源码构建与既有19023实例已完成根文件235/235账号检查，不再有162条待检查。210条social鉴权拒绝、10条IdC刷新400、15条API Key有50积分；15条正余额账号生成测试全部上游403。新证据取代旧筛选进度中的待检查状态，见[全量复查](../../../../../feature/evidence/model-identity-governance-20261204/full-free-screening-20261205.json)。这未满足KI02/KI03的真实成功断言，完整发布门与最终forced候选验证仍继续。
