# R9 优化项落地与验收索引

本表对照[06优化清单](../06-优化清单.md)逐项核代码归属，历史动态证据保持各阶段原口径。R9统一冻结源码的双矩阵、时序与A12负载均已通过，结果见[最终本地验收](r9-verification-20261203.md)；A13当前/1.0.19完整六场及全部比较字段一致，原失败保留，范围限受控上游；不以历史结果冒认本轮门禁。

| 项 | 最终代码 / 核对事实 | 已有阶段证据与本轮保护 |
|---|---|---|
| O1 | Claude tokens::count_request_tokens只调用本地估算；远程配置、函数及全局状态已删除；Claude local记录local来源 | [R2](r2-verification-20261202.md)；旧token/count端点断言保留 |
| O2 | 四个只写不读计数及源码引用均不存在，保留真实raw parse、known tools与projection计数 | [R3](r3-verification-20261202.md)；R9旧计数断言逐令牌保持 |
| O3 | 无调用的parsed_body_pipeline、body_capabilities及其类型已删除；真实raw入口归Claude功能接口 | [R2](r2-verification-20261202.md)、[R5](r5-verification-20261203.md) |
| O4 | router循环按前缀与适配器声明挂载；生成入口post_messages与本地计数入口count_tokens各一个通用handler，OriginalUri取endpoint | [R5](r5-verification-20261203.md)；路由/整形固定快照原字节保持 |
| O5 | common/model_id唯一trim/ASCII小写实现；Claude路由前缀与变体规则在适配器；零caller过渡wrapper删除 | [R2](r2-verification-20261202.md)、[R8](r8-verification-20261203.md)；12模型支持旧测试保持 |
| O6 | dispatch stream解析中立事件，codec/语义/debug/投影复用解析结果；无改写事件原字节；旧链已由独立固定expected取代 | [R4](r4-verification-20261202.md)含单次debug CPU短测与quick，非端到端性能结论；[R8](r8-verification-20261203.md)含双独立legacy导出与384组合固定预期 |
| O7 | AppState不持有模拟枚举；模拟模式按路由策略解析并存ResolvedShapingPolicy | [R3](r3-verification-20261202.md)；legacy fallback及golden保持 |
| O8 | gateway配置代次持有已解析策略Arc；DispatchRequest存统一shaping字段与派生缓存，投影算法归shaping | [R3](r3-verification-20261202.md)、[R5](r5-verification-20261203.md)；逐字段快照保持 |
| O9 | 静态/权威快照同代按平台分桶；Claude单桶复用Arc；候选及即时防线显式平台 | [R7](r7-verification-20261203.md)；桶与选择测试保持 |
| O10 | 核心通过中立契约、trait和usage端口协作，registry为唯一具体适配器组合根 | [R5](r5-verification-20261203.md)、[R8](r8-verification-20261203.md)；R9原检查器强制0违规并接CI |
| O11 | main只建runtime并进入app；装配、事件、CLI、健康检查与退出在app各模块 | R1本地提交5b25ec5f；后续真实本地服务、readyz及退出在R4/R6/R7验证 |
| O12 | config/defaults集中配置默认值，common/serde_defaults唯一default_true | R1本地提交5b25ec5f；Config默认序列化固定快照保持 |
| O13 | 无dispatch_wakeup订阅/构造；运行配置及账号数据事件继续刷新，平台CapacitySignal与周期复核负责容量推进 | [R7](r7-verification-20261203.md)含quick/defaults与资源补证；不把调度PASS称usage零损失 |

R9额外补齐usage来源选择与TTL累计的领域归属，原算法逐字迁入dispatch/capture，适配器改为纯读取UsagePatch。该项不改变整形公式或原断言；详见[检查点](r9-implementation-checkpoints-20261203.md)与[S3最终静态审计](r9-evidence-20261203/s3-static-audit.md)。
