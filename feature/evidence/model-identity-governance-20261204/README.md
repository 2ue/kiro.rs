# 模型身份与目录治理验证

2026-12-04，main 基线 `e2a6f898`，实现位于 `feat/model-identity-governance`。本记录不是发布完成声明。

- Claude canonical / Kiro wire 分离；精确身份不混淆日期和非 Claude 版本。
- 分订阅查询支持指定账号、倍率/窗口保存和 TSV/JSON 粘贴。
- 逐型号 listed 只影响发现；独立官方价格快照覆盖无账号和缺价。
- 定向 Rust 100 次执行全部通过；真实 PG 隔离 schema 的 identity 8 项及 capability 51 项通过；前端 115 项与生产构建通过。
- 模拟浏览器已核对指定账号、listed、TSV 保存 payload 与缺价视图。浏览器实际最小宽度 500px，无文档溢出；不声称完成 390px 验证。
- 真实上游未成功。forced 之前 7 目标请求均 403；Free 筛选 73 条鉴权拒绝，162 条未检查。无成功推理或思考输出证据。
- 本轮 Go 缓存、未用 Rust analyzer 缓存及取得 Cargo 锁后的旧 incremental 已清理；活跃构建、源码、数据库、账号和配置保留。可用磁盘从约 16GiB 恢复到 44GiB 以上（受其它任务影响波动）。

详见 [结构化验证](validation.json) 和 [模型治理](../../../docs/plantree/plans/admin-observability-routing-config/topics/model-catalog-governance.md)。

## 2026-12-05 补充边界

复核修复账号/库存 Admin 模型测试：返回 canonical ID，Kiro 请求体采用 resolution 的精确 wire ID。冷却与劣化键统一 canonical；读取 Redis 的旧点号/新横杠并存记录时按最长冷却保留、健康按最近错误与最长观察期合并，不因遍历顺序缩短封控。真实 PG 已覆盖目录 wire、listed 和三个 usage 字段历史查询。此补充等待本轮定向回归及发布专用工作树完整回归，不表示发布已完成。

## 三分支接入与发布门（2026-12-05）

main 适用改动已提交；forced 保留专属模型身份/知识/摘要功能并合入远端 `8278a552` 风控保护，修复摘要 budget 合并。claude-main 以 `26631343` 独立移植，Rust 2+36+12+6 与 UI179/build 通过。官方脚注分段倍率已补入 `17bbf030`，UI helper6/build 通过。账号测试/冷却修复以 `77275ce2` 进入，定向 9+1+44、1原有ignored通过。

发布由子代理在专用工作树执行完整门。首轮揭示 Clippy 嵌套if、旧canonical断言和测试落库竞争，修复 `cb3a6880`；另有PG离线维护锁测试与活跃19023实例共用数据库而冲突，下一批改独立本地测试DB，不停止其它测试进程。尚无本轮新tag发布。

19023 当前由另一 thinking-defaults 会话占用并维护运行配置；未抢占、未并行启动第二个代理。forced 新候选已在项目tmp/validation构建（SHA-256 `4d6c29a3fa6b29fb0c8897708e204c4b3bb473feba563da85d6ae49b74451f6e`），等待实例可用后继续真实账号。该候选早于最后一轮远端合并，真实验证前需更新最终候选。剩余162条仍未检查，禁止算作失效。

## 全量账号复查完成（2026-12-05）

上述“162条未检查”状态已由本检查点取代。复用指定19023实例，经Admin API串行检查剩余162条；与前73条合并后，根文件235条全部有实际上游结果：210条social鉴权拒绝，10条IdC刷新400，15条API Key成功导入并查询到KIRO FREE、50积分。没有把连接失败计成账号失效。

15条正余额账号保持禁用，分别通过指定账号测试接口调用Haiku 4.5，15/15均为上游403/auth_error，没有成功回答。另对其中一个账号测试DeepSeek 3.2、MiniMax M2.5、Qwen3 Coder Next、Claude 3.7和sonnet，结果同样为上游403；账号目录查询为上游400。代码与Admin快照确认使用CLI端点/API_KEY认证；指定账号测试绕过调度，但不累计失败禁用计数。没有修改共享运行配置/模型目录，也没有替换实例。

此结果不能算作forced映射或真实CLI成功。脱敏记录、源文件哈希、逐账号状态和补充请求见[全量复查](full-free-screening-20261205.json)。15个本轮账号暂保留禁用状态，用于最终forced候选验证；最终验证后须清理。

forced `22833e43` 的最终 `cargo fmt --check` 与 `cargo check --bin kiro-rs --tests` 已成功；完整双TLS、真实存储和release检查继续由发布子代理顺序执行。

## 最终UI故障与窄屏验证（2026-12-05）

`62e4fe3f`完整UI生产构建成功，6项模型身份回归通过。独立mock将价格接口固定为503，并提供一个手工9.9x、一个仅ID、一个分段倍率型号；Chrome Dev真实浏览器在1440px与390px均验证：官方29行继续可见、错误提示存在、手工倍率保留、官方0.25x及Haiku5.5两档倍率显示完整、无页面错误或文档横向溢出。此检查验证UI，不证明真实上游能力。

脱敏结果见[桌面](catalog-ui-price-failure-browser.json)与[390px](catalog-ui-price-failure-mobile-browser.json)。本轮mock端口39087、独立headless浏览器和测试profile均已清理。主树构建库存门通过：targets/reservations/targetProcesses/blockers均为0，进程检查完整；Docker磁盘信息超时保持只读，未作Docker清理。最终发布候选采用CI独立PG/Redis完整门，不再在本机重复三分支完整编译。

## 最终forced协议与真实账号验证（2026-12-05）

immutable候选SHA-256 `9625abf0f227a27e4d5f690b81c464a5955f78ed52261c358ab037846ef127a2`，后端源码`f12bb6a8`；完整CI双TLS各3506项、loadtest31项及timing/UI/Clippy/release通过。该本机候选在依赖编译阶段合入最终源码，Cargo缓存的package version为0.0.293、嵌入UI为5e1旧构建，只用于后端验证；正式镜像由最终tag重新完整构建前后端。

旧根文件账号验证七个目标仍上游403，但模拟上游14次普通/流式和真实Claude CLI2.1.280均通过。每个目标检查当前与历史wire ID、外显canonical型号、usage上游目标、非零token和SSE事件。见[协议证据](forced-runtime-validation-20261205.json)。

用户随后提供两份新账号文件。首批7个样本找到3个本机可成功生成的Free账号（2IdC、1Social）；三个账号独立官方目录都包含Qwen3 Coder Next、DeepSeek3.2、MiniMaxM2.5/M2.1、GLM5、Haiku4.5、Sonnet4.5。使用最终候选和这三个真实账号，七个目标各普通/流式14次全部200，真实Claude CLI经Qwen映射也成功，共15项真实验证通过。Haiku5.5和GLM4不在本轮Free官方目录，不声明实际可用。

按用户授权，另对同账号切换87机器SOCKS出口：550积分Free账号本机400、87成功；另外两个账号本机与87均403。因此本机IP不是全面被拒，出口可能影响部分请求，403也可能来自账号/权限。SSH仅临时转发，未修改远端配置或服务。脱敏源文件哈希、指定账号检查、全部真实请求ID/usage和恢复结果见[新账号真实证据](fresh-real-validation-20261205.json)。

最终验证复用19023。另一轮77个账号的原启停状态保存后恢复，原binary、runtime和模型目录恢复；仅删除本轮6个账号。未部署生产。本节取代前文“尚无真实成功推理”的当前状态，前文失败结果作为历史证据保留。

## 三分支发布完成（2026-12-05）

main `v0.0.286`、claude-main `claude-v1.0.23` 与 forced-main `forced-v0.0.298` 均已发布。精确源码、完整CI、版本提交、双架构镜像摘要和OCI标签见[统一发布记录](releases.json)。三线版本标签和各自latest在核验时摘要一致；只发布镜像，未部署生产。最终forced真实14次请求及Claude CLI成功，不把历史403或模拟上游成功计作真实成功。

根目录235条旧账号的历史失败已由新账号有效号池验证补充；Haiku5.5与GLM4不在本轮Free官方目录，不声明权限。运行配置逐键恢复，原模型身份集合恢复后正常同步仅刷新时间戳；临时SSH出口、私有捕获和本轮账号已清理。
