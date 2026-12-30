# 端点与协议选择：现状事实、问题清单与交互重构方案

状态：方案稿（2026-12-30）。本文只写源码可验证的事实与由此得出的交互问题，不含推测。
覆盖文件：`src/kiro/endpoint/*`、`src/model/config.rs`（6295-6480）、`ui/src/features/runtime/version-endpoint-section.tsx`、`src/kiro/model/credentials.rs`。

## 一、端点事实矩阵（全部来自源码）

六个端点实现（`src/kiro/endpoint/`）：

| 端点名 | 请求 URL | 线协议 | 接受的凭据认证类型（`supports_auth_kind`） | 关键请求头 |
|---|---|---|---|---|
| `cli` | `https://runtime.{region}.kiro.dev/`（根路径） | 旧版 `conversationState` + AWS Event Stream | 仅 `ApiKey` | `Authorization: Bearer <ksk_…>`；Content-Type `application/x-amz-json-1.0` |
| `ide` | `https://q.{region}.amazonaws.com/generateAssistantResponse`（开 runtime 域开关时对话/MCP 改发 `runtime.{region}.kiro.dev/generateAssistantResponse`） | 旧版 `conversationState` + AWS Event Stream | `Social` / `Idc` / `ExternalIdp`（OAuth 族；不含 ApiKey） | `Authorization: Bearer <oauth>`；外部 IdP 凭据带 `TokenType: EXTERNAL_IDP` |
| `cli-responses` | `https://runtime.{region}.kiro.dev/v1/responses`，身份 `Cli`（kiro-cli 3.14.0 UA） | OpenAI Responses 风格 SSE | **全部四种**：`ApiKey`、`Social`、`Idc`、`ExternalIdp` | API key 时 Bearer `<ksk_…>`；OAuth 时 Bearer `<oauth>`（+ 外部 IdP 的 TokenType 头） |
| `ide-responses` | 同上 URL，身份 `Ide`（IDE 1.6 UA） | OpenAI Responses 风格 SSE | 仅 OAuth 族（`Social`/`Idc`/`ExternalIdp`） | 同上 |
| `runtime-compat` | 委托 inner（IDE 族）兼容路由 | 旧版 | 同 inner | 同 inner |
| `codewhisperer-compat` | `https://codewhisperer.{region}.amazonaws.com/generateAssistantResponse` | 旧版 + `X-Amz-Target` | 同 IDE（OAuth 族） | 同 ide |
| `amazonq-compat` | `https://q.{region}.amazonaws.com/` + `X-Amz-Target: AmazonQDeveloperStreamingService.SendMessage` | 旧版 + `X-Amz-Target` | 同 IDE（OAuth 族） | 同 ide |

补充事实：

- 认证类型由凭据字段推导（`endpoint_auth_kind`，`endpoint/mod.rs:53`）：凭据带 API key → `ApiKey`；Builder ID/IDC 刷新凭据 → `Idc`；外部 IdP → `ExternalIdp`；其余默认 `Social`。
- 端点候选选择（`endpoint/mod.rs:182-197`）：按 `endpoint.supports_auth_kind(auth_kind) && supports_operation(op)` 过滤——**API Key 凭据在 `ide`/`ide-responses` 上会被过滤掉，OAuth 凭据在 `cli` 上会被过滤掉，这是硬绑定，不是配置项。**
- `/v1/responses` 端点的模型目录走 `https://management.{region}.kiro.dev/`（控制面 `ListAvailableModels`），不随对话端点变化。
- API Key 凭据的 token 即 `kiroApiKey`（`endpoint/mod.rs:484` 注释），无刷新流程；OAuth 凭据走既有刷新链。

## 二、配置模型现状

全局（`src/model/config.rs`）：

- `defaultEndpoint`：8 个可选值 = `cli`、`ide`（抽象协议族）+ `cli-responses`、`ide-responses`（具体端点）+ `responses-compat`、`runtime-compat`、`codewhisperer-compat`、`amazonq-compat`（兼容端点）。
- `cliProtocolVersion`（`responses` 默认 / `legacy`）与 `ideProtocolVersion`（`legacy` 默认 / `responses`）。
- 解析规则 `resolve_default_endpoint`（config.rs:6421）：`cli`+`responses`→`cli-responses`；`cli`+`legacy`→`cli`；`ide`+`responses`→`ide-responses`；`ide`+`legacy`→`ide`；其它端点名原样。
- `kiroEndpointFallbackEnabled` + `kiroEndpointFallbackOrder`（候选默认 `["codewhisperer-compat","amazonq-compat","runtime-compat"]`）；fallback 只在端点/host 故障、候选支持当前认证类型时同账号内切换。

凭据级（`src/kiro/model/credentials.rs:231`）：`endpoint: Option<String>`，显式设置优先于全局解析（`resolve_endpoint_for_credentials`）。API Key 凭据默认 `cli-responses`；OAuth 凭据留空跟随全局。

## 三、问题清单（交互与事实的偏差）

P1 **凭据与端点的绑定关系在页面上不可见。**`supports_auth_kind` 的硬绑定（API Key→CLI 族、OAuth→IDE 族）只存在于代码，页面只有一句脚注（"API Key 账号只能走 CLI 族端点，OAuth 账号只能走 IDE 族与兼容端点"）。用户在全局协议页选了任何值，都无法看出自己的 API Key 账号实际走的是哪条 URL。

P2 **同一个决策要选两次。**全局端点卡里选 `cli`，下面"协议版本切换"再选 CLI 协议版本——这正是 `resolve_default_endpoint` 里的一次映射（`cli`+`responses`→`cli-responses`），被拆成了两个 UI 区块。`ide` 同理。

P3 **三种概念混在同一张卡列表里。**抽象协议族（`cli`/`ide`）、具体端点（`cli-responses`/`ide-responses`）、兼容兜底端点（4 个 compat）平铺成 8 卡，层级关系只能靠描述文案脑补。

P4 **"当前生效"行暴露内部解析过程。**"当前生效：cli-responses（由 cli + 协议版本解析）"——把存储字段和解析中间过程直接展示，用户看到的是实现细节而不是结论。

P5 **兼容端点两处出现。**全局选区可直选 4 个 compat 端点，fallback 候选池又是同一批——它们的主语义是"主路故障时的兜底通道"，不是日常主选路线。

P6 **凭据卡片的"请求端点"下拉同样 8 值平铺。**与全局页同病，且凭据视角下更应突出"这类型凭据能走哪些"的过滤视图。

## 四、重构方案（后端零迁移）

存储字段全部保留（`defaultEndpoint` + 两个协议版本 + fallback 两个字段 + 凭据 `endpoint`），只改 UI 组织：

1. **全局协议页收敛为 2×2 主选网格**：「CLI · 最新（/v1/responses）」「CLI · 旧版（generateAssistantResponse）」「IDE · 最新（/v1/responses）」「IDE · 旧版」。选中即同时写入 `defaultEndpoint` 与对应协议版本字段（UI 映射，非新字段）。删除"协议版本切换"整个区块（P2）。
2. **新增「凭据类型 → 端点绑定」静态展示卡**（P1）：按上表给出两行结论——「API Key 凭据 → CLI 族：`cli-responses`（全部四种认证可用）或 `cli`（仅 API Key）」「OAuth 凭据（Builder ID / IDC / 外部 IdP）→ IDE 族：`ide-responses` / `ide` 与兼容端点」。明确标注"凭据未显式指定端点时按全局默认走，绑定关系由服务端强制校验"。
3. **兼容端点从全局选区移除**（P3/P5）：只保留在 fallback 候选池；候选下拉按当前凭据认证类型显示可选项（服务端 registry 校验已有，UI 同步呈现）。需要把全局钉死为兼容端点的高级用户走凭据级覆盖。
4. **删除"当前生效"解析文案**（P4）：2×2 下所选即所得，仅保留一条"凭据显式端点优先于全局"的说明。
5. **凭据端点下拉分组**（P6）：「常用」组 = 该凭据类型可用的端点（API Key：`cli-responses`、`cli`；OAuth：`ide-responses`、`ide`、compat 组）；「跟随全局」为默认项。

验收口径：任何一类型凭据，在页面上能一眼看到"它走哪个 URL 家族"；全局只做一次选择；兜底端点只出现在 fallback。

## 五、调度特征与防封（现状盘点，可开关化清单）

调度侧已实现的拟真/隔离机制（全部有配置或开关）：

| 机制 | 现状 | 配置 |
|---|---|---|
| 每账号独立出口代理 | 已有（凭据绑定代理资源） | 凭据 `proxyResourceId` |
| 冷启动慢启动 | 新账号从低比例流量线性爬坡 | `credential_warmup_selection_percent` / `credential_warmup_requests` |
| 会话粘性 | 会话粘住账号，不随机漂移 | `account_protection_session_sticky_enabled` |
| 账号冷却与风控阶梯 | CYBER/额度/风控分级冷却 | token_manager 冷却体系 |
| 429 狂暴轮换 | 按「账号 × Region × 轮次」轮换 | `localBerserkModeEnabled` |
| Region 轮换 | us-east-1 / eu-central-1 | 狂暴与端点 fallback 内 |
| 每账号并发/RPM | 流量上限 | 凭据 `maxConcurrentRequests` / `rpm` |
| 流保活 | SSE 空闲期 keepalive | `stream_keepalive_interval_secs` |
| 同账号端点 fallback | 端点/host 故障时同账号切候选 | `kiroEndpointFallbackEnabled` / `Order` |

调度侧目前**没有**的防封维度（候选改造点，可做成开关）：

1. **同账号协议形态轮换**：每凭据钉死单一端点；真实用户会在 CLI/IDE 客户端间切换，可加「凭据级端点轮换策略」（关闭=现状，开启=按请求数在可用端点间轮换）。
2. **凭据级客户端画像**：`kiro_version` / `system_version` / `node_version` 目前是全局一份；改为凭据级可选覆盖（留空继承全局），使每个账号呈现独立但自洽的客户端版本/OS 串。
3. **刷新错峰**：OAuth token 刷新时机目前跟随到期窗口；可加抖动让刷新请求在账号间错开，避免整池同时刷新的集群特征。
4. **RPM/并发抖动**：上限是精确值，可加随机抖动带，让每账号流量包络不那么规整。

## 六、范围外

凭据的生成/续期/调用实测不在本方案内；如需实测 key 与 OAuth 通道调用，另行提供账号。
