# G4 Gemini完整适配器实施检查点

基线G2 `e48455e4`、synthetic样本基础 `57c15910`。仅独立worktree/feat/platform-refactor；不推送、tag、发布或触及现网。

## 已接受边界

完整适配器注册独立于下游协议识别；请求context携版本/action/framing及已剥key查询，URL模型不受body覆盖。共享准入/额度保，所有入口错误按协议处理。上游URL在账号映射后生成，探测使用完整账号认证视图。Gemini全局modelMapping不生效，账号映射保留。

流式joined JSON处理、attempt独有终止/首次commit/复用快照，zero repair只首commit；Claude默认stateless逐行路径保持。外层数组编码保原SSE语义观测并重发布实际字节数，所有normal/error/EOF统一收口，数组源保活关闭。SSE保留DONE，array忽略DONE/comment，其余坏payload公开错误后闭合。

缓存exact指纹保全部业务ID；无marker profile能力与canonical模式独立，默认Claude关闭、Gemini启用。模型能力/价格按平台查询，分档依各次估价真实input+read；无creation能力内部shaped/reported写量并input且TTL清零，成本下限只补input/read。

## 规范澄清

原07错误表“其余500”会把客户端body超限转500，现正式新增413 RESOURCE_EXHAUSTED、415 INVALID_ARGUMENT，并同步HTTP与拒绝usage及固定测试。此为新增Gemini合同澄清，Claude既有413行为保持。公开文案只准备一次，Gemini body/header/usage使用同一公开request_id。

## 当前实施

已整合实际trait与中立补口、真实registry/Router/transport/local/catalog，以及合成固定测试；两checker强制0/0。初次串行类型检查进行中，尚无Rust动态通过结论。旧G1/G2阶段测试仅在完整注册后升级阶段行为，Claude golden/旧断言不得弱化。真实G3录制、官方内置模型目录来源、真实SDK/CLI仍待验；seed保持空，账号测试无明确model/supportedModels时诚实拒绝，不造生产兜底。

## 首次定向测试

类型检查通过，Gemini首轮137通过/3失败。三个新测试配置问题据实修正：body超限阶段expected尚为旧500，同步正式413合同；zero repair测试只设range上下限却保default fallback=keep，明确设range再要求7；sample-max测试手填request_input=10000却body profile实际18049，使preserve与sample取不同基线，统一真实input估算后比较不转移差额。未修改旧Claude断言或为通过弱化生产算法。下一轮同时接入52case fixture回放。

第二轮因fixture新增模块的相对路径错误在编译期失败，修正为完整crate路径。第三轮147通过/1失败，揭示真实production缺陷：Gemini sample-max把差额暂存creation后，被Claude默认finalCacheCreation cap裁掉，最终并回input已丢量。新增能力化reported policy，Gemini忽略creation字段/最终creation caps，保Claude原策略；保严格输入/零read断言，继续验证。HTTP同名价格链路另发现account_billing仍Claude wrapper，补platform-aware入口保旧wrapper默认Claude。

后续真实Router测试已验证映射字节、SSE/array、首输出前error/EOF换号与首输出后错误闭合；仍收口两处：规范出站模型应小写但returnRequestModel保URL原拼写，已在prepare_dispatch/effective_raw_model区分；新价格测试误把顶层totalInputTokens（既有请求本地估算）当raw上游总量，改严格断言raw_usage.total=20、input=16与公开compat=16，成本公式不变。sample-max生产修复进一步确认：无读取证据且不支持写入时，sample input的raw基线和preserve不同；按合同该moveDelta在此条件不生效，能力化policy明确保computed input，旧Claude路径不变。

## 续接核心与生命周期边界

原定向Gemini156/156、核心61/61与Claude48 golden通过后，最终只读审阅发现错误事件后未终流、输出后EOF缺终止语义和Plus写入参数能力漏点。未据原通过结果宣布G4完成。

Plus先将内部creation并回input再放大；无写入能力不运行frequency control或TTL，creation multiplier/min/max/jitter和suppressed target变更不改变Gemini任一投影视图。读取封顶/零价时成本下限再尝试input并保input上限，Claude原cache证据分支保持。新增定点9/9通过；首编因测试引用未导出的枚举路径失败，修正真实模块路径后通过，日志`/tmp/platform-refactor-g4-plus-floor-tests*.log`。

错误事件同batch截断且drop source/lease；array encoder closed通知wrapper及时drop源；首输出后无真实terminal的EOF追加固定Google503并记StreamError，finishReason后的独立usage保留。新增14Router组合与5轻量测试。首轮162/4：新expected缺正常usage事件的modelVersion，且错误对象被模型回写多加字段。正式明确07§6.5错误对象遵守§8固定格式，生产跳过error模型回写；正常usage expected补modelVersion。第二轮165/1：fixture通用模型回写测试对error无条件unwrap，按正式合同增加error原对象保持断言；第三轮167/167通过（95.98s）。原失败不删除，旧Claude断言保持。

G6候选独立合入账号/路由/模型/运行/安全/配置迁移：Node初194/194，全部整合200/200；首build定位ObjectFeature不可能比较returnRequestModel，改为该组全Claude标注，第二次tsc+Vite通过（7.39s）。分析页仍待接入，13面截图未执行。G5候选在/tmp准备，未混入G4完整门禁源码。

## 完整门禁与G6浏览器续接

默认完整1620通过/0失败/13既有忽略（2178.56s）。无默认完整仍在执行，已出现deadline/failover与Gemini Router/health测试失败，保留`/tmp/platform-refactor-g4-full-nodefault.log`，待结束提取断言并定点复核，不提前认定通过。机器同期load约112，作为环境观测记录，不据此排除生产缺陷。Rust freeze持续保持，未另开Cargo。

G6分析/导航全部合入后Node209/209、build通过；真实本机mock121 DTO检查后13页面1280首轮截图归档`/tmp/platform-refactor-g6-browser-evidence`。用量详情原文与通用raw/shaped/reported并排、Gemini写入0、分档读价0、运行容量继承/显式0、配置包v1缺省6项与v2双平台均实操检查。恢复文案将Gemini early_commit误称先提交首包，窄修后211/211与build通过；后续发现共享模型编辑器默认Claude目录，继续补修。截图/上传工具仅允许主workspace路径，改用已捕获图片分块归档和同源合成File，不写main。单次Recharts挂载尺寸0警告保留，未见稳定布局异常。

G5模型/明细/账号审计/清理四候选已在`/tmp/platform-refactor-g5-merge-preview`预合并，两个尾部纯新增测试hunk手合，不动真实worktree。统计新cross/coverage与清理集成仍在候选实施，独立审阅3P1/3P2待修；B2及44项真实客户端打mock脚本已准备，动态尚未执行。

### G4 无默认特性整套首次失败与复核

2026-12-04：默认特性全套1620通过/0失败/13忽略（2178.56s）。无默认特性首次全套1612通过/8失败/13忽略（2918.42s）。8项与panic原文见`/tmp/platform-refactor-g4-failure-review/README.md`、`panic-summary.log`。失败分别是3s/5s测试外层超时、500ms deadline返回合成`account_deadline_exceeded`、剩余请求仅1 attempt、两项Gemini首响应503、fence恢复波未全Current、early-commit第二事件固定位置收到ping；不能统一归因或放宽旧断言。

随后同一已构建无默认测试二进制逐项串行重跑八项，8/8通过，证据`/tmp/platform-refactor-g4-rerun/results.tsv`及各log；它只能证明每项孤立可通过，不消除首次整套失败。313个Rust/Cargo源冻结文件SHA无漂移。同二进制再次全量串行复跑1620通过/0失败/13忽略（1188.88s），`/tmp/platform-refactor-g4-full-nodefault-rerun.log`。8项单独也8/8通过。首次失败尚无确定共同根因，故保留两次相反证据和原panic，不归因为噪声；复跑期间未改Rust源码。

## 独立时序门禁续接

全套通过后独立时序门禁曾出现恢复末轮0/256、fast/slow流量123/133及126/130、PG writer deadline等失败，原始日志保留在本地 `target/platform-refactor-validation/g4-logs/`。没有据机器load将失败排除，也没有修改生产scheduler或放宽断言条件。

`src/dispatch/tests/health.rs` 的恢复夹具将 `degrade_window_secs` 明确设为2秒，与既有probation2秒/ramp1秒匹配；fast/slow夹具由等到最低3个样本改为等到每池64个预热样本，避免detached采样尚未落盘就进入热流量。两处增加最终运行态/quality诊断，保留恢复轮双方有流量及fast>slow条件。窗口修正后仍曾复现恢复失败，因此不能断言默认120秒窗口是唯一根因。

最终独立时序整组8/8通过（88.55s），日志 `target/platform-refactor-validation/g4-logs/timing-final-confirmed.log`。先前默认/无默认整套源码冻结313项的零漂移只对当时成立；最终冻结会明确记录health.rs这一处夹具/readiness/诊断变化，不把它描述为纯诊断或最终零变化。未重新运行两次全套，后续G5/G7会对最终组合源码执行完整门禁。

所有新的验证产物、可执行候选和脚本已改放独立worktree的 `target/platform-refactor-validation/`；复用target也在本worktree内。旧 `/tmp` 证据仅供读取与迁移，不从该目录启动新增任务。

## Clippy收尾

首次最终Clippy为639条，超过当前573基线与R0上限598，没有更新基线。收口新增条件分支、初始化、未使用导入与失去调用的私有兼容入口；测试专用入口限定 `cfg(test)`。Gemini上游/探测与新增trait默认方法继续遵循既有 `UpstreamFailure` 值类型契约，用带理由且可检查是否失效的局部 `expect(clippy::result_large_err)` 表达继承的边界，不扩大全局错误布局。

清理导入时曾误移除旧Claude测试仍需的两项重导出，导致第二轮Clippy五处未解析符号；已恢复为 `cfg(test)` 导入，未修改旧测试。第三轮Clippy通过：558条，低于573基线，原基线未改。原失败及后续通过日志均保留。除前述health夹具外，最后全套之后的源码变化还包含这些lint清理，最终定向回归与冻结会按实际新源码记录，不沿用先前“313项零漂移”结论。
