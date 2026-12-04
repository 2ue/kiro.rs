# G4 最小接入设计（历史设计）

结论：复用现有 dispatch 选号、lease、缓冲、重试、记账框架；协议实现集中放进 `platform/gemini/`。正式注册前先补四个中立边界：入口上下文、上游目标、每次尝试的 usage 状态、下游写出。当前 52 个 synthetic 场景可推动本地实现，G3 真实录制和 B15 真实客户端仍待验。

本文件保留G4实施前的只读设计。适配器及中立边界现已实施，当前状态与实际验证以 [PROGRESS](../../PROGRESS.md) 和 [G4检查点](../../history/g4-implementation-checkpoints-20261204.md) 为准；以下“当前接口/缺口”描述的是设计时基线。

## 1. 当前真实接口与缺口

| 当前符号 | 已有能力 | G4 所需最小补口 |
|---|---|---|
| `platform::PlatformAdapter`（mod.rs） | 协议 getter、capabilities、history sanitizer | Gemini 完整实现后再注册；不能为通过入口门禁接 Claude adapter |
| `platform::ingress::DownstreamProtocol::resolve_endpoint` | G2 平台选择、action、requested_model、stream、归一 endpoint、route_prefix | `common::contracts::ingress::ProtocolEndpoint` 当前丢弃 `GeminiEndpoint.version`、`downstream_sse`；把它们封装为平台不透明缓存/请求元信息，传到实际入口 |
| `RequestIngress::probe(body, endpoint)`、`extract_downstream_key(headers)` | Claude body probe、header-only auth | Gemini version/query/frame 模式不能从归一 endpoint 恢复；实际新入口需 `Uri/Method` 或已经解析且含不透明缓存的 endpoint。Gemini auth 继续复用 G2 `DownstreamProtocol`，避免再做一次降级取值 |
| `RequestFacts.platform_cache: Arc<dyn Any+Send+Sync>`、`RequestCacheCodec` | 协议缓存、路由 hint、输入估算、投影 DOM、refresh/rebind | Gemini 缓存保存 endpoint 上下文及一次解析 DOM；body.model 不覆盖 URL 模型。现有 `RequestRoutingView` 可用，maxOutputTokens 不强制补齐 |
| `UpstreamRequestAdapter::url(account, policy)` | 账号 base/auth、cooldown | 当前没有 URL model/version/action/query；`transport::account_url_with_adapter` 还忽略 `_endpoint`。新增中立 `UpstreamRequestTarget` 参数，含 `facts`/不透明 cache、`outbound_model` 和已过滤下游 query；Gemini 在自己的 module 解读 |
| `UpstreamRequestAdapter::prepare_body(body, requested, outbound)` | 映射后的顶层字段替换 | 足够；Gemini 只替换已存在的顶层字符串 model，缺字段不新增，不做整个 body JSON 往返 |
| `AccountProbe::request_url(base_url, model)` | 测试/发现 URL | 缺 auth 与 key，无法实现 query_key；改为接 `ProtocolAccountView`（已有 auth+key），同步 admin/service.rs 两 caller，Claude delegate 保持原 URL |
| `UsageCodec::read_slots(value)` | 无状态槽识别、Observe/Commit | 不能看到“前一事件终止、后一事件才 usage”，无法重复 usage 冻结；需要每次尝试生命周期状态，不能把 mutable tracker 塞进 static codec |
| `CommitKind::{Observe,Commit}` | Observe 被传为 `commit_cache_state=false`，已能执行 preview | 文档称 Preview，当前 Observe 即现有实现名称；保留 Claude 枚举语义。Gemini 增加 state 层的 ReuseCommitted（无二次投影/提交），无需强行全局重命名 |
| `stream::StreamBatch { events, bytes }`、`summarize_yielded_chunk` | SSE 解析、模型/usage 处理、语义观测、输出 bytes 一致 | final_bytes 当前必须等于 SSE pieces；数组编码应在这些逻辑之后，另记实际输出 byte_len，不能把 JSON 数组 bytes 交回 SSE 摘要 |
| `forward.rs` streaming unfold | 每请求 buffer、lease、timeout、keepalive，normal/error/EOF 分支 | 增加统一输出编码器状态，所有数据、错误、EOF 路径均经它；数组关闭 keepalive，清洁结束写 `]` 一次 |
| `EarlyCommitProtocol` | supported、keepalive bytes | Gemini supported=false；当前普通流仍通过该对象拿 keepalive，可以返回 `: keepalive\n\n`；数组模式从输出策略禁用定时器 |
| `forward.rs` 非流成功检查 | 拒 HTML、错 SSE、2xx error envelope | 还没有适配器 success validation hook；Gemini 需明确要求 json MIME + 顶层 object + candidates/promptFeedback/usageMetadata 任一 |

## 2. 入口和 URL 的建议落法

将 Gemini G2 的 `GeminiEndpoint` 与解析后的 body cache 放进 `GeminiRequestCache`，不在 gateway/dispatch 分支识别 `v1beta`、`alt=sse`、`modelVersion` 等协议字面量。中立 `ProtocolEndpoint` 可带 `platform_cache` 或 `request_metadata: Arc<dyn Any+Send+Sync>`；`RequestIngress::probe` 接该上下文，Claude 的默认入口可照旧委托。

`protocol_router::compose` 在 Gemini 完整注册时构建真实 Gemini `AppState` / 子 Router，通过已有请求中间件和通用 handler 进入 dispatch。G2 固定 503 仅在未注册时保留。不能只新增 registry 常量而让真实请求仍停在 503。

`UpstreamRequestTarget` 不保留 raw downstream key。Gemini 入口在解析 query 时去掉 key；一般参数可保存到平台缓存中供 URL 使用。必要时区分“运行态原 Uri 仅内存”和“脱敏 diagnostics Uri”，禁止 raw query 进入 UsageRecord/日志/error。已有 G2 capture 脱敏继续保留。

正式 URL 在 `prepare_forward_once` 已得到 `PreparedExternalRequest.outbound_model` 后构造，不能从未映射 URL 或请求 body 重推模型。顺序为：account_prepare_request → mapped model → upstream URL + body → generic headers → adapter auth → header overrides → finalize。query_key 只能使用账号 key。baseUrl 末版本大小写、末尾 slash、query 覆盖、M 单段编码用纯函数矩阵验证。

账号发现/测试必须给同一个 `ProtocolAccountView`，避免 headers 用 query_key 而 URL 不带账号 key。models discovery method=GET；test 无指定 model 时按账号 supportedModels 第一项→内置目录第一项选择 generateContent（当前 admin 无 model 会 GET，正式接入需补此差异）。

## 3. usage 单次提交状态

新增中立 `StreamUsageState`（owned by one upstream attempt，不跨账号、不共享 static）：

- `seen_terminal: bool`
- `committed: Option<{raw,shaped,reported,request_input_tokens}>`
- `platform_state: Box<dyn Any+Send>`，仅在有额外写回形状状态时使用；不要给全部协议强制新的全局 Mutex。

adapter/codec 提供默认兼容的 event usage decision；Gemini 实现按下表，Claude 始终沿用现有 `read_slots`：

| 当前事件 | prior 状态 | 行为 |
|---|---|---|
| 无 usage、无 terminal | 任意 | 只观测，保持状态 |
| 无 usage、有 terminal | 未提交 | 标 seen_terminal，不能跳过（当前 observer.read_slots empty 会早退） |
| 有 usage | 未终止未提交 | Preview，投影但 commit_cache_state=false；不冻结 reported |
| 有 usage | 本事件终止或先前已终止、未提交 | Commit 一次，投影并冻结最终 reported/shape 结果 |
| 有 usage | 已提交 | 原 raw patch 仍可按 rawUsageSource 记录；reported 使用冻结值，禁止再调用会改变整形状态的投影或 zero-repair |

当前 `ExternalStreamObserver` 每个事件临时新建，tracker 不能放进此临时对象；由 forward attempt 的 stream state 持有并传入 pre-output buffer/normal drain/EOF tail 三条路径。`ExternalUsageCapture` 已是 attempt 内 Arc<Mutex>，可容纳中立的 usage tracker，但要避免在持锁时重新进入 capture/投影锁。

zero_usage_repair 当前先于 process_usage；Gemini 只在最终 Commit 那次修复。必须先获得 event decision，再决定 repair，而不能对 Preview/AfterCommit 都修。退号重建状态，无 usage 终止不能误记为 Commit。账号 PassThrough 模式不做路由策略投影；07§6.4 仍明确要求后续usage复用提交时reported，因此可冻结首次提交的raw作为reported并仅在重复usage时写回冻结值。若选择字节级透传重复usage，则需主先修订契约，不能静默用“透传”绕过单次提交/冻结断言。

`UsageCodec` read/write 只操作 usageMetadata 对象。按 08§3.2/3.3 临时读取原 T、H/(O+H)、optional presence、四组 details，然后写回；当前 value 可以每次提供原始形状。AfterCommit 在目标 reported 相同前提下可以保持各事件自己的其余未知字段，不能把整个前一个事件/usage 原样覆盖。

## 4. SSE 与 JSON 数组写出

建议 `platform::stream::DownstreamStreamEncoder`：由 adapter 依据请求上下文创建，拥有 `encode_batch`、`encode_terminal_error`、`finish`、`allows_keepalive`、`content_type`。默认 Claude 实现 identity，Gemini SSE identity，Gemini array 实现 `started/wrote_any/closed` 三布尔。

流水线保持：upstream SSE bytes → parse once → pre-output buffer/inspect/retry → raw capture → usage/model rewrite → existing semantic observation → output encoder → actual bytes。编码器在确认首输出/进入下游后启用；首输出前失败不能泄漏 `[` 或 preview 事件。正常逐对象写 `[`、`,`，清洁 EOF 写 `]`；错误对象最后一个元素后统一 close。客户端主动断开只销毁 state，不承诺还能补齐网络上缺失尾括号。

数组编码使用已解析/已改写 JSON data；comments 不生成数组元素。未知非 JSON data（含 `[DONE]`）无法作为原样数组元素，07“[DONE]普通事件原样转发”与“数组每项必须 response object”存在定义交叉：建议 SSE 保留 sentinel，数组忽略非 JSON sentinel，其他 invalid payload 走协议错误；正式选择需主代理在 checkpoint/07 写明并据实留样本。此包 expectation 没把该未决点伪装成已通过的生产规则，见 README。

通用 forward 当前各 error/read/idle/lease/overflow/EOF 分支分别返回 bytes；统一经过 encoder，不能只包装 normal projected.bytes。保留现有 SSE 完整事件统计，另报告实际 wire byte_len；数组模式不把方括号当 semantic event，不重复累计 tokens。`x-accel-buffering:no` 保留，content-type 必须由选定 framing 覆盖上游 SSE header。上游一律 alt=sse。

## 5. Gemini 完整适配器文件与 trait 映射

| Gemini 文件 | trait/调用面 |
|---|---|
| mod.rs | PlatformAdapter 全部 getter；registry 添加真实 GeminiAdapter |
| ingress.rs + request_cache.rs（新增于计划文件表） | DownstreamProtocol、RequestIngress、RequestCacheCodec；URL 模型、action/version、downstream frame、单次 DOM 缓存 |
| upstream.rs | UpstreamRequestAdapter；byte-level model patch、URL、账号 auth；common header filter继续去 x-goog key |
| stream.rs | StreamSemantics + encoder；全部 candidates/parts；DONE neutral；array no keepalive |
| usage.rs | UsageCodec；顶层 usageMetadata 槽，preview/commit/reuse decision |
| shaping_inputs.rs | ShapingInputs；prefix blocks、token estimate、SHA会话、无TTL；CacheBlockStrategy 全部分支 |
| models.rs + pricing_source.rs（可分文件） | PlatformModelRules、PricingSource；exact resolve、explicit mapping、builtins 与按平台 pricing |
| response_model.rs | ResponseModelRewriter；modelVersion rewrite/补字段、首个真实上游模型 capture |
| errors.rs | G2 renderer 保留；新增 UpstreamErrorClassifier 十二行有序匹配、RetryInfo 优先级 |
| early_commit.rs | supported=false，neutral start/backfill、不启用提前提交 |
| local.rs | LocalEndpointRenderer；models 与 countTokens，本地无账号/额度 |
| probe_account.rs | AccountProbe；GET discovery、POST ping、query_key正确注入 |
| debug.rs | DebugSummarizer；usage 原文与通用 usage、模型/终止/parts 摘要 |
| body_features.rs + features.rs + passthrough_transform.rs（按需小文件） | PlatformBodyFeatures（no payload retry/sanitize）、PlatformRouteFeatures（仅 ReturnRequestModel）、StreamTransform identity |

禁止只实现 09 的列举文件却漏掉现在 trait 的 `request_cache/body_features/route_features/history_sanitizer`，也不能在 Gemini 中偷偷返回 Claude 的消息解析/历史清洗对象。

## 6. shaping 能力位和目录的现有风险

Gemini UsageCapabilities 三位全 false。现有 projection 已有 creation frequency/TTL 一部分守卫，但仍需逐层检查 creation_allowed、最终 creation并input、reportedUsage.creation 和 final creation bounds忽略、cost floor补input/read。不能仅在最终 JSON writer 清零掩盖 raw/shaped/reported 内部出现写入。

`dispatch::usage_projection_route::build_template` 当前 `supports_prompt_caching_for(&model)` 是 Claude wrapper，正式 G4 必须改为 `supports_prompt_caching_for_platform(route.ctx.facts.platform,&model)`。相似 catalog/pricing wrapper 要按请求平台接，不能只改 Gemini codec。

本包 usage/strategy-matrix.json 只有 24 组待实现测试计划，六策略×两种响应×整形/透传均要证明：写入及TTL拆分恒0、上下限、output uplift、账号uplift、cost floor、无 read证据 input差额不转缓存、creation frequency state不变。不要把 Python reference arithmetic当作 Rust shaping PASS。

内置 Gemini 模型清单仍需要真实 GET /v1beta/models 的版本与来源；synthetic模型名和上限不能装进生产种子。旧草稿不含完整 PlatformModelRules/PricingSource，也不能作为当前官方目录依据。

## 7. 旧草稿只读结论

只读 ref `feat/gemini-protocol-draft` = `5ecf87ae3bc8cea839e3ed35cf5943912670a418`，位于 `src/gemini_draft/`，不是 `src/platform/gemini/`。它是 cfg(test) 纯函数草稿，包含 path/auth/upstream/stream/usage/shaping_inputs/models/errors。

可复用思路：URL query覆盖、原字节顶层model patch、UsageShape(T/H/presence/details)、UsageCommitTracker、stream parts语义、details缩放回摊。必须替换本地 GenericUsage/ErrorClass/Block 为真实 contracts，补全部 trait、真实生命周期与调用面。其 shaping PrefixTool 只按最后一条消息截断、StableSegment参数/当前user稳定前缀不完整；不能整目录搬运后宣称已完成。

## 8. 实施与最小门禁顺序

1. G2 完成本地提交后才正式移入 synthetic fixtures（保留source标签），记录 G3_real=pending。
2. 冻结入口/target/probe/stream state/encoder最小接口；Claude兼容默认委托加针对性等价断言；先静态依赖与协议字面量强制0/0。
3. 实现 pure Gemini helper + 全 trait，不注册；用 synthetic case验证每条07规则及08 usage往返；主独占共享target/jobs1，批量一次定向编译。
4. 完整注册与真实子Router、models/countTokens/generate接入；本地受控 mock 证明 B1/B3/B4–B12，含换号前buffer不泄漏、数组所有close分支、两平台不串目录与价格。
5. 六策略24组合、成本下限、零用量commit-only、分档边界；旧 Claude golden、fmt/checkers与所需回归。
6. 主统一J1–J3及G4门禁后中文本地提交；真实录制/真实SDK与CLI/发布按实际输入留待验，不能靠mock冒认。

本文件没有请求新增授权；真实上游调用仍需至少两个账号和可用模型输入，当前准备不执行任何外连。
