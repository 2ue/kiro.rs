# W2：Gemini 官方模型目录与内置 seed

日期：2026-12-07。角色：记录本次把 Gemini 内置模型 seed 从「空」补成「官方公开文档整理的最小文本模型目录」的来源、口径与未闭环边界。返回[剩余工作](../../handoff/剩余工作与完成标准.md)、[继续工作指南](../../继续工作指南.md)。

## 1. 做了什么

- 新增 `data/gemini-models.seed.json`（内置种子，`include_str!` 编入二进制），含 5 个官方稳定文本模型。
- `src/platform/gemini/models.rs`：`seed_models()` 由返回空改为解析种子 JSON；新增 `SEED_SOURCE = "gemini-seed"`、`SeedCatalog`、`seed_catalog()`、`normalize_seed_item()` 与静态兜底 `static_seed_models()`。种子只在 Gemini 适配器内实现，`models/core` 不硬编码任何 Gemini 协议。
- 归一：种子 id 经 `normalize`（trim、小写、去 `models/` 前缀）；平台锁定为 `Gemini`；来源锁定为 `gemini-seed`；缺省显示名回退模型 id；缺省输入类型回退 `TEXT`。
- 过滤/隔离：种子来源项在 `models/catalog.rs::resolve_model_with_mapping_for_platform` 中被显式排除，**永不成为调度解析目标**；账号需真实目录或 supportedModels 才能把模型作为上游目标。
- 账号测试回退：`GeminiAccountProbe::test_model` 在无 explicit / supportedModels 时可回退到种子首个 Gemini 模型（此前因种子为空而报错）。

## 2. 种子内容（来源口径）

| 模型 ID | 显示名 | maxInputTokens | maxOutputTokens |
|---|---|---|---|
| gemini-2.5-pro | Gemini 2.5 Pro | 1048576 | 65536 |
| gemini-2.5-flash | Gemini 2.5 Flash | 1048576 | 65536 |
| gemini-2.5-flash-lite | Gemini 2.5 Flash-Lite | 1048576 | 65536 |
| gemini-2.0-flash | Gemini 2.0 Flash | 1048576 | 8192 |
| gemini-2.0-flash-lite | Gemini 2.0 Flash-Lite | 1048576 | 8192 |

- 均标 `supportsPromptCaching=true`、`supportedInputTypes=[TEXT,IMAGE,AUDIO,VIDEO]`、`listed=true`。
- 仅收录具备 `generateContent` 文本生成能力的稳定模型，不含别名、`-thinking` 变体、embedding / Live / Batch 等非生成类模型。

## 3. 来源与采集

- 来源：Google AI for Developers —— Gemini API 模型文档 `https://ai.google.dev/gemini-api/docs/models`，以及官方模型列表端点 `https://generativelanguage.googleapis.com/v1beta/models`。
- 采集方式：整理自官方公开文档；本次 `GET /v1beta/models` 在无真实 key 下返回 `403 PERMISSION_DENIED`（已确认是官方服务端点），**未执行带 key 的 live GET**。
- 采集时间：2026-12-07（UTC）。

## 4. 未闭环边界（诚实记录，不冒认完成）

- **「官方 GET 目录核验」门禁仍为待补**：本次 seed 整理自官方公开文档，没有用真实 key 跑 live `GET /v1beta/models` 逐条核对 ID / 显示名 / inputTokenLimit / outputTokenLimit。有真实 key 后应 live 拉取并与本 seed 比对，差异回写本记录与种子文件。
- **价格与分档阈值不在本包**：由 `pricing_source`（litellm）另行提供，种子只负责目录/能力展示，不臆造价格属性。
- **PG 持久化**：Gemini 目录当前通过 `ModelCapabilitiesCatalog::for_platform` 的内存种子回退对外展示；未改动 `app/stages.rs` 启动时把 Gemini 种子落 PG（与 Claude 的首启落库对称）。如需对称落库，另起小改动并补启动测试，不在本包默认范围。

## 5. 测试

- `src/platform/gemini/tests/models.rs::seed_catalog_lists_official_gemini_text_models_and_locks_platform_and_source`：种子非空、全部平台=Gemini、来源=gemini-seed、id 归一且唯一、含 gemini-2.5-pro/flash 与 gemini-2.0-flash、gemini-2.5-pro 的显示名与上下限正确、不混入 Claude id、输入类型非空。
- `src/models/g1_catalog_tests.rs::gemini_has_no_claude_seed_or_family_resolution`：由「断言种子为空」升级为「种子可用但只是目录知识」——断言种子可用且全为 Gemini、含 gemini-2.5-pro，且仅存在于种子的模型在 ExactOnly 下判不支持（种子非调度目标）。原家族不展开、ExactOnly/Compatible 行为断言保留。

## 6. 本地验证状态

本次为代码改动与静态自检；未在本机跑完整 Rust 门禁（需 Rust 1.92 + 真实 PG/Redis，见 W0）。合入候选最终门禁时，`cargo test -p` 相关模块与两 checker、fmt 应纳入复跑；无产品行为回归预期（种子不进入调度解析路径）。
