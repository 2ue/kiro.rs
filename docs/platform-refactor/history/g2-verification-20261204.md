# G2 路由平台入口与容量分区本地验收

基线G1 `b2f57c80`；实施仅在独立worktree `../2ue_kiro.rs-platform-refactor`、分支 `feat/platform-refactor`。G2实现入口分派、路由平台快照与容量分区，Gemini完整转发适配器在G4实现；显式启用的Gemini入口完成鉴权和allowedRoutes后按阶段返回503。

## 实现

- 路由总开关与每平台开关相交，默认Claude开/Gemini关；平台modelRule非null整体替换，null继承共享规则，默认platforms不改变旧序列化形状。严格拒绝平台子对象未知字段。
- 外层入口先按协议选择，shared GET仅按x-goog头/query key存在性分派，再鉴权；关闭先404，启用再校验路径和密钥，空高优先值不回退。Claude原router与中间件顺序保留。
- 调度selection/failover及七个has-pool预检显式请求平台；Gemini精确模型匹配，不展开Claude族。模型列表过滤同一平台enabled/rule/账号。
- CapacitySignal按已知平台创建；Redis Gemini queue/global inflight精确分区，同pool/queue/leaseID与tombstone隔离，降级global permits与唤醒双向隔离。Claude旧Redis key/Lua不变。
- management/effective/scenario/config包带platforms并规范Gemini模型规则；场景包与直接保存共用验证，非法包原子拒绝。旧uncoveredExternalRoutes保留全部Claude账号的规则覆盖语义，新byPlatform按启用且未自动禁用账号计算。
- 入站header与所有解码后query key脱敏；重复/encoded/空key均覆盖。UI路由策略import/export完整保留platforms，旧shape保持。

## 最终门禁

S2最终默认1449/0/13（1351.08s）、无默认1449/0/13（1309.25s）、独立时序8/0（82.64s）；Clippy573≤598，无默认生产check/fmt/debug候选构建全部通过。270源码/Cargo文件冻结零漂移，59旧golden/快照资产与11旧SQL全字节相同；两强制checker0/0。UI184/0和生产构建通过。全部Cargo以Rust1.92/jobs1复用共享target串行运行。

冻结候选SHA256 `7540d4a24f0a11c8654c9aead72375c7fa606a72c174a21eb9da4475708347c7`；未重跑R9三小时负载。

## 动态HTTP

本任务专用PG35432、Redis36379/13、19392/19393 owned runner实际执行成功：[378项检查全部通过](g2-evidence-20261204/runtime/summary.json)，六项清理全部通过。检查包括五前缀/双版本默认404、开启后鉴权/allowedRoutes及阶段503、空高优先密钥不回退、平台规则规范/继承/覆盖、非法写原子拒绝、旧场景覆盖兼容与新平台可用性、配置包真实修改再恢复/规范持久/幂等、重启后业务内容一致。synthetic上游请求0，目录同步2次实际触达本地拒网代理；无真实上游调用。

104项离线自检只证明runner结构，不代替上述动态结果。生命周期复制自已提交G1权威源码，仅五处固定G1→G2前缀替换；工具不编译/搜索target，接收冻结二进制与SHA。finally核owned进程、端口、随机DB、Redis前缀及DB13空、raw目录删除、候选hash不变。

## 原失败与证据

S1默认完整1448/0/13通过后发现配置包场景校验绕过与旧覆盖语义改变，两处修复后S2重新冻结。S2首次在测试编译阶段被主中断，无测试结果，随后同源重启；定向27/0、UI184/0。未弱化旧Claude golden/旧断言。G2未运行真实上游、真实Gemini客户端或重新执行R9三小时负载。

门禁原日志、freeze、静态审阅、HTTP脱敏summary及可复查工具统一归档在 [证据入口](g2-evidence-20261204/README.md)。真实G3录制/官方目录与B15/G7发布仍单列待验；本地mock实现继续推进。
