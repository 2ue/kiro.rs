# R9 文档候选核证清单

本候选只描述当前源码，未修改仓库、包版本、源码或CI，未执行Cargo、服务、数据库、客户端或负载。三份完整文件保持仓库相对路径，主代理评审后应用；不代表R9完整验收已完成。

| 文档陈述 | 核对源码/证据 | 结果与范围 |
|---|---|---|
| 当前版本由Cargo权威提供 | Cargo.toml `[package].version=1.0.21`、config/arg.rs clap version | README不写死1.0.19/1.0.14，运行/镜像/tag示例从Cargo读取；未改root/UI package版本 |
| main只建runtime，装配在app | src/main.rs、app/mod.rs、app/stages.rs、startup/shutdown/runtime_events/health/cli | 当前目录树逐路径核对 |
| 当前只有Claude适配器 | common/contracts/platform.rs、platform/registry.rs | enum仅Claude、registry一项；Gemini只明确为第二期，未写已实现 |
| 平台沿facts/account/lease/usage传递 | common/contracts/facts.rs、accounts/mod.rs、dispatch/selection.rs、lease.rs、usage/record.rs | 不按模型名推平台，候选首条件平台相等 |
| gateway只调平台契约 | gateway/router/auth/body/entry/request_entry/local_endpoints.rs、platform/ingress/features/local.rs | 请求事实、不透明缓存、FeatureOutcome、原Json rejection职责与源码相符 |
| 运行配置与存储依赖分离 | config/runtime.rs、storage/postgres/config.rs、usage/ports.rs、storage/usage_ports.rs | 文档描述trait注入，未把config写成依赖具体PG |
| 请求改写分阶段 | platform/claude/features/body_patch.rs、common/contracts/body_patch.rs、common/body_patch.rs、platform/claude/upstream.rs | 空patch原字节、单model字节快路、其它必要Value；没有全链路同一个patch列表 |
| TTL只改协议标记 | platform/claude/body.rs、upstream.rs | 已有ephemeral设5m/补ttl，跳过schema/input/metadata；不改变下游展示TTL策略 |
| serde preserve_order已启用 | Cargo.toml serde_json features | 不再写“需要再加” |
| 头构造与过滤 | dispatch/transport.rs、platform/claude/upstream.rs、accounts/mod.rs、common/auth.rs | generic中立过滤、adapter画像/鉴权、calleroverride、adapterfinalize顺序；R9共同凭据helper不预写不存在接口 |
| 响应白名单 | transport::should_forward_response_header | 仅5类，不再说放行ratelimit/organization；id由renderer写 |
| body上限 | transport.rs ACCOUNT_ERROR_RESPONSE_MAX_BYTES / ACCOUNT_NON_STREAM_RESPONSE_MAX_BYTES | 1MiB/16MiB实值，不扩大限制 |
| SSE单次解析/协议委托 | dispatch/stream/sse/stream_runtime.rs、platform/claude/stream/early_commit/usage.rs | terminal/commit/error由adapter，保活实际ping、间隔1–5秒，删旧comment帧/500ms/pubsub描述 |
| 通用模型归一与Claude规则分开 | common/model_id.rs、models/id.rs、platform/claude/model_support.rs | 通用仅trim/ASCII小写；anthropic/前缀归适配器 |
| 账号容量默认值 | config/defaults.rs、accounts.rs | 1024/256/60/180/180/45，与README旧512/64/120冲突已直接替换 |
| 平台容量/信号/降级 | config/accounts.rs、dispatch/capacity/lease/mod.rs、storage/redis/coordination.rs | overrides继承、Claude旧key、按platform释放/通知、真正open才有限降级 |
| 历史数据平台来源 | R6 history验收、storage/postgres usage读写/cleanup | 不将SQL默认列误当历史JSON已物化来源 |
| 稳定会话id | platform/claude/conversation_id.rs、shaping_inputs.rs | 命名空间/输入/hash/UUID格式来自当前实现；不复用不同UUID校验语义 |
| 测试物理归属与逻辑挂载 | dispatch/tests/mod.rs、dispatch/mod.rs path、shaping/golden_tests.rs | 明说跨层集成仍挂dispatch；README测试命令改真实dispatch::golden_tests |
| 远程CI/发布 | docs/platform-refactor/10验收与R9只读计划 | 不声称本地实现等于真实CLI/远程CI/发布完成 |

25个本地Markdown链接及对应fragment均可解析，详见 `link-check.json`。全部json代码块通过Python JSON语法检查；这只是文档语法检查，不声称实际Config加载通过。README源码结构链接已指向真实 `02-总体方案.md`。

有意不改其它旧章节，但本次02/11中的旧目录、旧行号、旧架构图和更正叙事已直接重写。源码未实际存在的platform_rules不列为已落地文件，common/auth保留按实际共享职责描述，额度运行态直接归usage/key_limits；这些与迁移表目标的偏差另由逐行审计保留，不以本文现状描述代替需求核销。
