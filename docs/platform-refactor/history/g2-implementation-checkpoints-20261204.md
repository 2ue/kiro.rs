# G2 路由平台入口与容量配置检查点

基线G1 `b2f57c80`，独立worktree/feat/platform-refactor。本地按序继续；不推送/tag/发布或碰现网。

## 接受的实施选择

- 入口协议识别与完整可转发适配器注册分离；G2提前实现Gemini真实ingress/errors子集，G4完整适配器复用它们。禁止Gemini回退Claude适配器。
- 中立入口先选平台，再oneshot交预构建平台子Router；共享GET `/v1/models*`在鉴权前仅按头/查询key存在性选择，不读模型名。Claude既有中间件顺序保持。
- 路由总开关与平台开关相交，默认Claude开/Gemini关；modelRule非null整体替换，null继承共享规则。默认platforms序列化省略以保持旧配置形状。
- 阶段行为：Gemini关闭返回自身格式404；显式启用但G4适配器未注册时，平台鉴权/allowedRoutes通过后返回自身格式503，不占账号/上游。这是G2阶段availability边界，不是完整生成验收。
- Gemini queue/global inflight key去掉旧泛型构造中多出的global段，按08§2.3精确值；Claude旧key与Lua原字节保留。容量信号按已知数据平台初始化，与完整adapter registry解耦。
- G2开始接收key前补齐入站捕获/通用header/query脱敏，不等G4再补；countTokens与模型GET不占推理准入。

## 实施与验证

已审的/tmp候选于G1本地提交后应用：配置/编译平台快照、容量key和双平台定向测试、Gemini入口/错误子集、前端路由策略数据往返。候选静态/纯Node通过不代表整合后通过，统一串行jobs1验证结果随后记录。


## 集成收口（2026-12-04）

- 补齐selection以外failover两调用与七个has-pool预检，统一显式请求平台归一；Claude旧九函数源码保持。
- 平台关闭检查先于模型解析，非法模型在关闭入口同样404；启用后才返回协议400/401/403或阶段503。
- 平台modelRule子字段严格解析，拒绝拼写错误，旧共享RouteRule兼容解析保持。管理保存/场景应用分别规范平台规则；effective提供平台enabled/modelRule。
- 场景preview按启用平台与启用账号算覆盖，保留旧uncoveredExternalRoutes为Claude桶，新增按平台map；共享缓存/功能/账号规则仍一份。
- 入站query key经解码后全量脱敏，重复/编码/空值均覆盖；新增header脱敏测试。
- 新增实际Redis同ID queue/lease/release/tombstone隔离，以及进程内signal和降级global permit双方向隔离测试。
- 中间类型检查通过；初次G2定向21/0，入口4/0、协议12/0、signal1/0；UI184/0及生产构建通过。这些为中间结果，最终冻结门禁另记。

## G4接线前的审阅尾项

只读审阅已发现、当前G2 stub不会触发：①调度PublicError带独立错误编号及已装饰文案，Gemini renderer不得重复追加/覆盖失联；②旧最终容量状态映射529不能再落到Gemini500，应按协议503。G4必须沿真实最终错误与usage关联链统一，新增回归，不改变Claude golden。

## 后续样本边界

按最新持续实施与mock意见，后续本地实现先采用明确标注synthetic来源的受控样本；G3真实账号录制与真实客户端/上游验证仍单列待验，不冒认真实结果，不因可独立实施部分停工。发布仍不在本轮本地授权内。


## 审阅收口 S2

S1默认完整1448/0/13通过（902.20s），期间只读审阅发现两处admin尾项，因此停止后续旧源门禁，修复后重新冻结S2：配置包场景在normalize_package中走normalize_routes并写回持久内容，新增非法规则反例与规范持久值断言；旧uncoveredExternalRoutes保留全体Claude账号的既有规则覆盖语义，新增byPlatform字段才按启用且未自动禁用账号计算。S2 G2定向27/0通过，旧S1不能冒认为S2完整验证。S2最终门禁启动曾在测试编译阶段被主中断，尚无测试结果，随后同源重启；不把中断日志计为PASS。

## S2最终收口

默认/无默认完整均1449/0/13，时序8/0、Clippy573、生产check/fmt/build、UI184/0通过；270源码零漂移。冻结候选实际HTTP378检查及六清理全部通过，详[G2验收](../history/g2-verification-20261204.md)。无重复Cargo、无R9负载重跑、无真实上游调用。
