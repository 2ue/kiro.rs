# 三分支模型目录、命名、展示与计价统一分析

状态：2026-12-05 实施与验收完成。main `v0.0.286`、claude-main `claude-v1.0.23` 已发布；forced-main `forced-v0.0.298` 已发布，完整质量门与双架构镜像通过，精确结果见[发布证据](../../../../../feature/evidence/model-identity-governance-20261204/releases.json)。本文件的源码基线与缺口表保留为实施前分析，最终状态以发布证据和[真实验证](../../../../../feature/evidence/model-identity-governance-20261204/fresh-real-validation-20261205.json)为准。

源码基线：main `e1963e97`、forced-main `15473800`、claude-main `034dc46a`。forced 全局映射扩展已单独实现；三分支目录治理暂不混入该功能提交。

## 结论与需求边界

需要收拢重复的型号规范化、元数据和价格查找，而不是把“官方支持”“订阅策略”“账号实际权限”“对外展示”合并成一个名单。它们回答不同问题，合并会继续产生误选账号、隐藏型号影响计价、无账号时价格消失等问题。

- Claude 在显示、配置保存、Admin API 和内部调度中使用标准型号，例如 `claude-opus-4-5`。兼容接收历史点号输入，写入时收敛。仅 Kiro 出站适配器按实际目录的 wire ID 转换，例如 `claude-opus-4.5`。
- 非 Claude 遵循供应商原生规则，禁止对所有 ID 进行点号替换。`deepseek-3.2`、`minimax-m2.5` 保留版本点号，供应商前缀、日期版、大小写敏感的 wire ID 需保留映射信息。
- 官方营销名称和协议 ID 分开存放；本轮页面主要展示 canonical ID，人类名称是辅助信息。不能以展示字符串猜测未知上游 ID。
- 订阅等级模型目录是全局的等级策略，不是某个账号的限制列表。等级目录存在时，优先于统一全局目录；不是二者取交集。
- 账号自身的模型限制与账号新鲜、完整的实测目录仍独立约束调度。等级策略不能证明被封控账号重新获得模型权限。
- 对外列出开关仅控制 `/v1/models` 的可发现性。是否可调用仍由解析和权限决定；隐藏不等于封禁，也不影响价格目录。
- 价格目录独立于账号、订阅、展示与调度目录。官方积分倍率不等于美元 token 单价。
- 用户未写完“成本表只影响”的业务边界；当前提案为价格用于请求费用与估值，采购成本用于成本和利润。上线前应对照已有 raw / shaped / reported / billable / credit 字段逐一命名，不能仅改文案就重解释历史账目。

## 当前能力与缺口

| 范围 | main / forced-main | claude-main | 处理方向 |
| --- | --- | --- | --- |
| 分订阅目录 | 六档固定行，手工多行/逗号粘贴，自动同步；后端已支持指定账号，UI 未提供 | 外部账号架构，没有 Kiro 本地订阅 | main / forced 补手选、结果预览、明确来源；claude 不添加无意义订阅页 |
| 目录元数据 | `SubscriptionModelList.models` 只有字符串；完整模型的 `rateMultiplier/rateUnit` 在投影时丢失 | 外部能力目录有来源发现/采纳 | 共用结构化元数据，等级列表引用 canonical ID 与来源快照，不再叠加独立价格名单 |
| 对外展示 | 一般目录只有 `claudeModelsOnly`，forced 另有 `listedModels` | 已有逐型号 `listed` 和发现/采纳 | 复用交互和显式 listed 覆盖；forced 的外显名单服从同一展示服务 |
| 价格 | 已解除账号库存过滤，保留手工优先、last good、内置回退 | 同样独立，保留供应商精确价 | 增加“官方 Kiro 型号”默认视图和“完整价格库”视图，缺价型号仍可见 |
| 命名 | 目录内部仍大量点号，列表投影转横杠；账号变体展开、UI 和价格别名各自维护 | 外显已多用横杠，内部仍有独立别名逻辑 | 统一 canonical 服务与共享契约，wire ID 单独存；别名只在读入/查询兼容层 |
| 映射 | main 的普通兼容映射；forced 另有全局默认、族规则、型号覆盖 | 独立外部模型处理 | 普通别名解析与 forced 强制换模型分清；强制目标菜单只在 forced |

源码依据（路径按上述各分支根目录解释）：

- `src/admin/service.rs::get_subscription_model_lists / set_subscription_model_list / sync_subscription_model_list`：自动选择该等级第一个启用账号，指定账号会检查等级；空结果不覆盖旧目录。自动选取尚未按额度、最近目录成功与健康程度排序，也没有可靠候选间的有界接力。
- `ui/src/features/models/subscription-model-lists.tsx`：仅自动同步按钮与文本编辑；后端 `SyncSubscriptionModelListRequest.credential_id` 未完整呈现。
- `src/model/config.rs::SubscriptionModelList`：`models/source/updatedAt/sourceCredentialId`，不含倍率或上下文。
- `src/kiro/model/available_models.rs::KiroAvailableModel`：已接收 `rate_multiplier/rate_unit/token_limits/input_types/extra`。
- `src/kiro/model/credentials.rs::supports_model_with_tier_lists`：新鲜 verified catalog 硬证据优先；账号自身非空 allowlist 或 denylist，其次等级列表，无策略则不限制。等级列表为空目前等同未配置，需保留兼容语义。
- `src/anthropic/model_capabilities.rs::resolve_model_with_mapping`：先从全局 capability catalog 解析，排除 seed。即使调度层已经是覆盖关系，等级新增型号仍可能在解析层先失败；需要把有效等级目录合入解析候选空间，不能只改选择账号函数。
- `src/anthropic/handlers.rs::remap_model_for_usable_catalog`：可按可用账号目录做同族回退；canonical 改造必须保持显式模型解析模式和 fallback 诊断，不扩大未知型号回退。
- main `ModelCapabilityItem` 缺少倍率与 listed；claude-main 同名结构已有 listed，`src/admin/service.rs::discover_model_catalog / adopt_model_catalog` 可参考。
- `src/model/model_support.rs::normalize_model_id / expand_claude_supported_model_variants`、`src/anthropic/model_capabilities.rs::normalize_model_id / claude_listing_id`、`src/anthropic/pricing.rs` 和 `ui/src/features/models/models-page.tsx::modelKeyAliases` 分别规范化；`ui/src/lib/test-models.ts` 本地测试选项仍写点号。

## 目标数据与执行顺序

保留一个型号身份与元数据模型，用不同来源快照和策略引用表达差异，不新增互相同步的多套型号真相：

1. **型号身份**：canonical ID、provider、官方名称、输入别名、各 upstream 的精确 wire ID。别名命中不能模糊覆盖供应商精确 ID；不能把 dated 模型误合并为同一价格身份。
2. **官方事实**：来源 URL、获取时间、内容哈希、模型上下文、区域、官方等级资格、积分倍率分段。官方表缺项保持 unknown，不把空列猜作支持。Students / Enterprise 与六档 UI 的关系必须有来源才补充。
3. **等级策略**：六档分别维护自动采样、指定账号采样、手工草稿；同步前预览，手工覆盖不被后台同步静默清除。等级无配置时回退统一目录，配置为空沿用旧“不限制”语义；若需“拒绝全部”应使用显式策略。
4. **账号策略和事实**：自身 allowlist / denylist、目录快照、有效期、认证与额度/调度状态。采样目录不能改写其它账号权限；查额度恢复只清耗尽标识，不擅自恢复禁用调度。
5. **对外展示策略**：canonical 型号到 listed 的显式覆盖，刷新目录后保留。新型号默认沿用现有列出行为，避免升级后列表突然全空。forced 外显列表和映射目标列表通过同一身份服务连接，仍分别配置。
6. **计价与采购成本**：token price book 与 credit multiplier 各有单位、来源、生效时间；手工覆盖优先。未知价为未定价；不以同族最近型号猜价，不因隐藏或目录删除而丢价。

请求顺序：解析输入别名 → 应用普通或 forced 映射 → 以目标模型能力处理请求 → 按账号自身/等级/统一回退策略筛选账号并服从实际权限和健康 → Kiro 出站转换 wire ID。usage 新写入保留 canonical requested/resolved/outbound 身份和实际 wire 信息，原始审计证据保持原样。

候选目录采用统一目录与有效等级目录的并集供解析；选中账号时使用其有效策略，绝不再把统一目录作为第二个 allowlist 取交集。官方公开型号只证明产品支持，不能单独证明某个账号可实际调用。

## 无账号的官方数据来源

2026-12-04 已直接获取公开页面，无账号认证：

- <https://kiro.dev/docs/models/>：29 行模型/Auto，包含上下文、倍率、区域、Free/Pro/Pro+/Pro Max/Power 列及分段脚注。
- <https://kiro.dev/pricing/>：订阅与积分套餐，可辅助定义采购成本；不能代替模型 API token 价格。
- models 页面 SHA-256：`328e3ef1ebeac4f409348e5e243e34168f1366c32e448bf027fe3f1e40138c34`。
- 本次公开表单元格快照：[official-model-table.json](../../../../../feature/evidence/model-catalog-audit-20261204/official-model-table.json)，保留空列，未从营销名称猜测协议 ID。

本次结构化解析保留了空单元格，确认公开 Free 列包含 DeepSeek 3.2 `0.25x`、MiniMax M2.5 `0.25x`、GLM-5 `0.5x`、MiniMax M2.1 `0.15x`、Qwen3 Coder Next `0.05x`。Haiku 5.5 公开存在，倍率 ≤100K `0.06x`、>100K `0.3x`，但该表 Free 列为空；不能据此声称 Free 真实调用通过。GLM-4 未在本次公开表出现。

拉取设计优先使用稳定的官方 Markdown/结构化来源；若只能读取 HTML，使用表头/列数/单元格解析及 schema 校验，拒绝空表、重复冲突、异常倍率、关键字段丢失。成功原子替换 last good，失败展示错误及旧来源时间；内置最近一次可信快照支持离线启动。提供手动拉取、手动补充、批量粘贴，预览归一结果与冲突后保存。公共列表只负责官方事实，不自动将推理能力标记为可用。

页面每种订阅独立展开，以统一表格列展示 canonical ID、上下文、积分倍率、区域、来源与更新时间；相同型号用同一排序和列宽，倍率数字右对齐。查询按钮提供自动/指定账号，账号选项展示等级、剩余额度与健康状态。粘贴至少支持逐行/逗号 ID；可选 TSV/JSON 携带型号、倍率、窗口、区域，按列解析而不是把数字识别成型号。预览显示新增/更新/重复/无效项和字段来源；纯 ID 输入不能清空已有倍率，手工覆盖和自动快照可区分并撤销。

价格页面以官方型号集合左连接独立价格库；未找到价的官方型号也显示“未定价”。完整价格库继续支持外部供应商型号，不因 Kiro 视图而裁剪。积分分段按独立字段显示，禁止把 `0.05x` 当成 `$0.05 / M tokens`。

## 全面命名迁移范围与风险

| 表面 | 迁移要求 |
| --- | --- |
| 能力/官方/等级目录，手工添加、导入导出 | canonical 写入；wire ID 作为单独映射保存 |
| 账号与外部池模型限制、库存、批量粘贴、测试弹窗 | 同一解析契约；预览并去重；未知 ID 不进行猜测转换 |
| 全局普通映射、forced 默认/族/型号覆盖、展示名单 | key 与目标 canonical 化；保持优先级，非 Claude 版本不损坏 |
| 路由模型规则、思考按模型策略、筛查模型条件 | 保留精确/通配/正则语义；只迁移可确定为精确型号的值，不能改写正则文本 |
| PgSQL JSON、目录表、Redis 冷却/健康/粘性/cohort key | 分域版本化、兼容读、canonical 新写；不清空冷却，不使 stale reasoning capability 重新生效 |
| 定价键与缓存 | 精确供应商价优先；手工覆盖冲突可预览/回退，不能用遍历顺序决定价 |
| usage、日志、历史汇总/模型搜索 | 新写 canonical，查询兼容旧别名；不篡改原抓包、不默认全量重写或重算账单 |
| `/v1/models`、所有 Admin DTO、UI 标签/卡片/测试选项 | 统一身份服务输出 canonical；避免仅对显示加 replace |
| Kiro 出站与外部池出站 | Kiro 仅边界使用实际 wire ID；外部池保留自己的显式映射，不能套 Kiro 点号转换 |

重复职责应删除：UI 自造价格别名；多处硬编码测试型号；将型号变体永久扩散进每个账号的列表；目录投影阶段才转显示 ID。应保留：多来源证据、账号硬权限、显式展示策略和实际成本，它们不是冗余。

## 分阶段落地与验收

详细的转换、请求、过滤和历史兼容门禁见[模型统一验收合同](model-identity-validation-contract.md)。该矩阵是本轮新增的上线约束，不代表已执行通过。

1. 统一身份/别名契约和兼容读写，先提供全域引用清单与冲突报告。验证 Claude 点/横杠/日期/thinking 后缀、未知型号、DeepSeek/MiniMax/供应商精确 ID，无价格碰撞。
2. 官方公开快照、倍率分段、等级目录完整元数据；补 UI 自动/指定账号查询、手填和批量预览。0 账号、全失效、低额度、错误等级、目录超时/空表时仍可维护目录并保留 last good。
3. 解析候选与等级策略对齐，逐型号 listed，统一所有账号/库存/路由/测试展示。验证等级新增但统一目录缺失的型号可解析；账号限制和新鲜封控证据仍生效；隐藏不影响调用/计价。
4. 官方价格视图与成本口径，覆盖无账号/只有外部池/缺价/手工优先/精确供应商价/缓存价格，历史数据不自动改写。
5. main 完成后只向 forced-main 合并；claude-main 独立移植适用部分，禁止两者互相整体合并。forced 全局强制目标保留；claude 不新增本地订阅调度。

每阶段完成定向 Rust、UI 构建与浏览器验证；涉及调度/协议时复用指定 19023 实例和 scoped 构建，补真实 Claude CLI 及低量 Free 号池验证。发布仍由获授权的子代理执行，不在此分析中启动发布。

待确定项：采购成本表完整边界；“GLM-4”具体目标与实际上游提供情况。其它可确定的分析和 forced 映射验证继续推进，不因这两项暂停。

## 2026-12-04 实施检查点

main 独立工作树已实现首阶段及目录 UI：共享身份函数、目录 wireModelId、PG 增量字段、请求当前/历史出站转换、精确 usage 别名查询、名单与思考规则兼容、等级候选并集、指定账号查询、倍率/窗口、TSV/JSON 输入、listed、官方价格快照视图。测试证据见 [实施验证](../../../../../feature/evidence/model-identity-governance-20261204/README.md)。

本检查点不表示整体完成：三分支同步、完整发布门和真实成功推理仍待执行。公开表的分段倍率脚注仍需补全；没有协议 ID 证据的营销名称仅保留官方名称，不能猜造可调用 ID。真实上游 403 不计通过。

## 2026-12-05 实施与验证检查点

main实现已同步forced；claude-main以`26631343`独立移植适用身份、配置、查询和UI路径。官方Haiku/GPT/Grok分段倍率已纳入公开快照。forced合入新上游请求预算与风控后，`22833e43`的fmt/check通过。三分支完整发布门由子代理执行，尚未声明本轮发版完成。

根目录235条真实账号已全量复查：210条social鉴权拒绝、10条IdC刷新400、15条API Key查询余额50积分。15条API Key真实Haiku生成全部上游403，补充非Claude请求同样403，没有真实成功推理证据。详见[复查记录](../../../../../feature/evidence/model-identity-governance-20261204/full-free-screening-20261205.json)。余额、模型目录和推理权限分别记录，不互相推断。
