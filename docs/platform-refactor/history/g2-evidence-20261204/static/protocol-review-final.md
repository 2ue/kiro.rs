# G2 Gemini 协议、配置与容量集成最终静态审阅

结论：当前 G2 入口解析、鉴权优先级、查询凭据脱敏、平台配置默认值及 Redis 容量分区未发现静态可确认的阻断问题。发现两项真实的错误值契约兼容问题：Gemini renderer 忽略调用方 PublicError 的独立 x-error-id，并再次追加编号；另有容量错误先被通用 dispatch 改成 529、再被 Gemini renderer 映射 500 的状态码差异。当前 G2 未注册完整 GeminiAdapter，因此入口短路不会触发，G4 接入真实 dispatch 前必须统一。不能把当前结果表述为动态门禁通过。

审阅基线：HEAD `b2f57c8033c704b3541b4f2a685fb2adda26c413`，工作树 G2 集成中。所有命令显式工作目录；本代理只读源码、只写 /tmp，未运行 Cargo、Rust 测试、HTTP、PG、Redis 或服务，未提交。`git diff --check` 返回 0。文件 SHA 见同名 `.json`，该 SHA 是本报告读取版本，不是主代理后续修改的冻结承诺。

## 第一次审阅：逐条件读取解析器和渲染器

1. `src/platform/gemini/ingress.rs:124–148` 先检查原始模型段不能含 `/`，POST 使用 `rsplit_once(':')` 再精确选择三个动作，未知动作返回固定 404。编码冒号属于模型，不能把 `%3AgenerateContent` 偷换为动作；模型自身包含冒号仍按最后一个原始冒号拆分。GET 单模型保留整个解码模型，不把冒号误当动作。
2. `ingress.rs:172–181,232–254` 严格验证每个 `%HH` 和最终 UTF-8，仅解码一次；`%`、`%2`、`%GG`、无效 UTF-8、NUL 和其它控制字符返回 400；空或纯空白模型返回 400。路径中的 `+` 保持加号，查询里的 `+` 才解释为空格。
3. 去掉一次 `models/` 后，任何剩余斜杠均 404，因此 `tunedModels%2Fid`、`models%2FtunedModels%2Fid` 均拒绝。`tunedModels%252Fid` 解码后是字面模型 `tunedModels%2Fid`，不成为 tunedModels 资源：当前无第二次解码或上游构造，不能据此报告已绕过。G4 必须把该完整字面模型作为一个路径段编码，保留 `%` 为 `%25`，不能再解码或用 URL join 解释资源路径。
4. `ingress.rs:199–229` 按 x-goog-api-key、Bearer、query 首个存在值返回；高优先级空值或非法 header UTF-8 返回 `Some("")`，不会退到有效低优先值。重复 query key 使用第一项；非法 `%HH`/UTF-8 首值返回空且阻止后值。非 Bearer scheme 不占 Bearer 凭据位置，可以用 query。`claims_shared_models` 按存在性，与值有效性无关；Bearer-only shared GET 归 Claude。
5. `errors.rs:15–24,67–74,109–129` 状态映射符合 07§8.2：400/401/403/404/429/503 对应固定 Google 状态，其它映射 500；4xx 强制 x-should-retry:false，retry-after 保留，错误体不输出内部 error_type；流中错误固定 503，SSE 仅 data 行。request-id/x-request-id 为本地请求编号。正常流 builder 尚未发送错误时没有 x-error-id，不能因此报告“所有错误缺头”。

## 第二次审阅：沿实际调用链反查第一轮结论

- `gateway/protocol_router.rs:25–74` 使用 OriginalUri，仅传 uri.path() 检查平台开关；平台关闭优先 404，然后 resolve，再 auth，再 allowedRoutes，最终未注册适配器 503。unknown action 和未挂载 files/cachedContents 都在鉴权前 resolve 成 404。虽然 `owns_request` 接管整个 `/v1beta/`，当前分派顺序仍不会把未知 endpoint 变成 401/503，此点不是缺陷。G2 没有将 Gemini 请求送往 Claude adapter，也没有 body 解析、选号或真实上游。
- `endpoint_label` 由 prefix/version/固定 models 占位/受限 action 构造，不含模型或 query；query 不被复制到 ProtocolEndpoint。原 Uri 保留供鉴权，未发现当前新入口把它输出到错误文案或 tracing。
- `gateway/ingress_capture.rs:48,67` 两条路径都使用 `redacted_query`，包括已知超限分支；`diagnostics/capture.rs:670` 按 form 解码每个键名后再脱敏，覆盖 `%6Bey`、重复 key、空 key，重编码不保留原密钥。默认 header capture 已加入 x-goog-api-key。includeSecrets=true 仍按原接口允许 header 明文，而 query 始终脱敏；这不是默认泄漏。G4 出站 URL 删除 key、wireDebug/usageDebug 的覆盖需要在真实上游实现后验证，当前零上游不能冒认这些路径已通过。
- `config/routes.rs:45–135` 平台子对象与 modelRule 禁未知字段；缺 platforms/空对象/缺 Claude.enabled 为 Claude=true、Gemini=false；Gemini 缺 enabled=false；modelRule:null 继承，非 null 整体替换。序列化默认 platforms 省略以保留旧 shape。编译复制两份平台有效 enabled/modelRule，公共 cache/features/injections 仍只计算一份；旧编译快照不会被后续配置修改。
- `CompiledRoutes::endpoint_enabled_for_platform` 按最长有效 route 前缀之后的相对路径检查版本边界，Gemini 支持 v1/v1beta，Claude 仅 v1，不把 /v1beta2 或 /cc-other 当入口；外层关闭仍覆盖两平台子开关。
- AccountsConfig 生产逻辑本轮未改，新增定向测试确认平台字段 None 逐字段沿用当前默认、Some(0) 保留；不能从测试定义推定已执行成功。

## 具体问题：PublicError 的独立错误编号会丢失并形成双编号

**P2，当前 G2 入口不触发，G4 真实 dispatch 接线前必须修正。**

- `src/platform/gemini/errors.rs:112–121` 只保留 retry-after，丢弃包括 x-error-id 在内的 PublicError.headers，再把 x-error-id 强制设为 request_id；`response_value:93–94` 和 `render_error_value:36` 总是给 error.message 再追加 `(error id: request_id)`。
- 当前 `src/dispatch/errors.rs:160,176–180` 已将 `self.public_message(&self.error_id)` 放入 PublicError.message，并以 `headers=[("x-error-id",self.error_id)]` 携带独立错误编号。该文案由 `common/public_error::public_message_with_error_id` 加上 `(request-id: error_id)`；Claude renderer 会保留该头。
- 因此当 G4 只返回 Gemini renderer 而沿用现有通用 dispatch，最终正文会成为 `固定文案 (request-id: err_A) (error id: req_B)`，HTTP x-error-id 为 req_B，usage/日志 error_id 仍 err_A。流错误 `dispatch/stream_runtime.rs:769` 也预装 mask.error_id 后缀，存在相同重复。
- 现有 Gemini 测试 `tests.rs:381–404` 将 `x-error-id=wrong-id` 当作应覆盖输入，无法证明与真实 PublicError 契约兼容。PublicError 是调度生成的公开值，并非任意上游 header；不能把所有额外公开头都解释为非可信上游。

建议在接线前明确统一契约：PublicError 携带未装饰固定文案及独立错误编号字段，renderer 负责一次协议装饰；保留 request-id/x-request-id 与错误编号的各自关联，合法额外公开头按已声明契约处理。若 07 选择错误编号严格等于 request_id，应在平台中立的调度边界同步 usage/日志编号并停止预装饰，保留 Claude golden；不能仅靠 Gemini renderer 丢头和二次追加遮蔽差异。最小回归应直接使用“有独立 error_id 的真实 AccountFinalError”构造 renderer 输入，核正文只带一次编号、HTTP/body/usage 关联一致；无需运行真实上游。

## 具体问题：通用最终容量状态先转为529，Gemini会误映射500

**P2，当前 G2 入口不触发，G4 真实 dispatch 接线前必须修正。**

`src/dispatch/errors.rs:193–206` 的 AccountFinalError::public_status 仍按原 Claude 规则：容量与上游过载统一返回 529。`into_response_with_adapter` 在选择 renderer 之前已经调用该函数，PublicError.status 因此是529。Gemini renderer 的 downstream_status 只把503映射 UNAVAILABLE，529落入其它→500 INTERNAL。故未来 Gemini 真实账号容量/排队超时/上游过载即使内部状态为503，沿现有调用链也无法得到 07§8.2 要求的503 UNAVAILABLE。现有 renderer 测试直接传503，覆盖不到这次预映射。

建议将协议公开状态的转换归属 renderer，或把最终公开错误构造改为明确的平台中立类型再由renderer映射，保留Claude既有529行为；不要在gateway散落Gemini状态特判。最小回归使用真实 AccountFinalError 的容量/过载构造，分别断言Claude529、Gemini503，并检查usage public status与HTTP status一致。此处是未来接线所需的精确兼容修复，不代表G2当前未注册503短路返回错误。

## Redis 容量测试与生产 Lua 的语义核对

`src/storage/redis/capacity_platform_g2_tests.rs` 未发现必失败的 ID 冲突或 tombstone 预期错误。

1. 相同 pool_id=7 与 lease_id 是有意验证 namespace；Claude/Gemini 的 queue、pool/global last_seen/acquired/released 均为不同实际 key。DB 的账号 ID 全局唯一不会让不同 key 的合成同 ID 测试无效；未创建共享 cooldown key，所以无账号级冷却干扰。
2. `coordination.rs:1283–1305` 仅非 Claude 分支去掉 suffix 的 global:，Gemini 精确为 `account:platform:gemini:queue_leases:v1` 与 `account:platform:gemini:inflight:{last_seen,acquired,released}`，账号级 inflight:7 保留；Claude 分支原字符串完全不变，Lua未改。
3. acquire Lua 先检查 epoch/recovery，再 prune/计数，再检查该平台该 pool 的 released tombstone；pending release 在该 pool released ZSET 写 5分钟 tombstone，然后移除对应平台 pool/global 四个 ZSET 的 lease 成员。故 Gemini 同 ID 重试返回 Released，Claude 同 ID 保持在途，符合测试。
4. confirmed release 的 pending=false 不创建 tombstone；原 Claude 无 tombstone，释放后同 ID 可重新 acquire。另一平台的 tombstone 不会阻塞。pool8 的阻断预期为 GlobalCapacityFull，因为 pool8 无在途而该平台 global 已满，检查顺序正确。
5. snapshot 的空 cooldown_keys 合法，只有 acquire 显式拒绝空列表；snapshot 0/1 断言不违反调用约束。60秒 max_age、无 sleep 的少量往返不会主动触发过期，但环境暂停应据实保留失败。
6. store key_prefix 使用随机 UUID；`del_pattern("*")` 内部先 store.key，清理局限该 namespace。先保存 anyhow result、再 cleanup、再 unwrap，逻辑断言失败也会清理；不是 FLUSHDB。
7. `DispatchManager::new` 现在按 Platform::ALL 初始化独立 CapacitySignal 并给 release dispatcher 共享同一 map；degraded global limiter 既有 key 为 (Platform,max)。当前 Redis 测试仅覆盖 Redis 路径，未直接执行进程内 signal/semaphore。
8. storage tests 的强制开关准确名称为 `CLAUDE_POOL_REQUIRE_STORAGE_TESTS=1`，Redis地址为 `CLAUDE_POOL_TEST_REDIS_URL`。缺 URL 时测试会跳过，主门禁须防止跳过冒认通过。

## 尚需主统一门禁确认的边界

- 本报告是两轮源码审阅，不是编译、类型检查、Axum oneshot 或 Redis 实测。
- 新纯解析测试已覆盖严格百分号、单次解码、invalid/empty 优先级、重复 query、固定状态和常见 P；建议加入显式 `tunedModels%252Fid` literal 与 后续 outbound 段编码配对断言，防 G4 二次解码回归。当前已有 `models%252Ffoo` 测试，缺该专名案例不等于当前已绕过。
- 当前 ProtocolEndpoint 仅保留 action/model/stream/endpoint/prefix，版本和 downstream_sse 可由 G4 ingress 再解析或扩展中立契约；未注册入口阶段用不到，不能据此提前宣称完整流式支持。
- G2 当前 Gemini 终点统一503，没有调用推理准入/额度/usage记录，不能称 Gemini 真实请求的429和跨平台额度已验证；G4接生成时必须复用共享机制。
- 查询密钥在当前 capture 默认路径未见原文落盘；未实现出站不提供“上游剥 key 已验证”证据。
