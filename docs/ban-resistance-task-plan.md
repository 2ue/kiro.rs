# 防封改造任务计划（协议 / 调度特征 / 隔离 / UI）

状态：执行中（2026-12-30）。本文是任务总纲：目标、已核实事实、任务拆分与执行状态。所有"值得改"的判断必须挂证据；证据不足的条目标注待验证，不作为执行依据。

## 目标与三条线

用户目标：防封。三条线（用户原话归纳，已与源码事实核对）：

1. **协议线**：协议升级后效果有限，写死点待清（同账号单一请求形态、指纹/设备包装不足）。
2. **调度特征线**：调度行为（节奏/并发/刷新/轮换）可能是防封关键，做成可开关的实验项。
3. **隔离线**：借鉴 vm2api（dofastted/vm2api，2453 star）的"一个槽位 = 一个账号 = 一套完整独立环境"思想，不纠结其是否原生支持 Kiro。

## 已核实的源码事实（2026-12-30）

- 客户端版本画像全局一份：`kiro_version`（VERIFIED_IDE_CLIENT_VERSION）、`system_version`（按 OS）、`node_version`（22.22.0）全池共享；`machine_id` 是凭据级（已有）。
- 每凭据钉死单一端点：`resolve_endpoint_for_credentials`（config.rs:6451）。
- 端点 × 认证类型硬绑定（`supports_auth_kind`）：API Key 凭据仅 `cli-responses`/`cli`；OAuth 凭据可用除 `cli` 外全部七个端点（含 `cli-responses`，responses.rs:151-160）。
- 调度特征已有九项（详见 endpoint-protocol-selection-redesign.md 第五节表格）。
- 运维事实（本次踩坑）：`KIRO_RS_HOST`/`KIRO_RS_PORT` 系统环境变量覆盖 `--config` 的 host/port（main.rs:1329-1346；本机系统级设置为 0.0.0.0:8991）；PG runtime config 存在时同样覆盖文件配置的 host/port（preview 实例被 8991 备份配置覆盖，清空独立库后恢复）。

## 任务拆分与执行状态

| # | 任务 | 执行者 | 产出 | 状态 |
|---|---|---|---|---|
| T1 | 协议优化分析：本地抓包（D:\kiro\kiro-cli-capture\，mitmdump.log 160MB + parsed/raw/reports/scripts）对照 endpoint 源码与开源实现（cli2api、OmniRoute kiroV3Protocol、open-kiro、kiro-go），产出差异清单与"值得改"判断 | Subagent 1 | docs/protocol-upgrade-analysis.md | 完成（P1 旗标探测+429 降级为最高价值缺口；P2a 模型目录切 CB target；P2b UA 常量对齐+补头；P3 观察项；另有明确不建议动清单） |
| T2 | 凭据级客户端画像（多指纹/多设备）：KiroCredentials 新增 kiro_version/system_version/node_version 三个可选覆盖（留空继承全局），请求组装处按凭据取值，UI 凭据卡补输入框，单元测试 | Subagent 2 | 代码 + 测试 | 完成（fmt/check/ui build/单测全过；UA/刷新/连接池指纹全链路按凭据取值） |
| T3 | UI 层级标注：全局默认路线 / 单账号覆盖 / 故障兜底链 三层各自标明作用域，按决策链排序；凭据卡片展示当前实际端点 | Subagent 3 | version-endpoint-section.tsx、credential-card.tsx | 完成（build 过，Vite 热更即所见） |
| T4 | vm2api 架构方案调研：槽位生命周期、UDS 总线、指纹拟真手段、出口绑定、遥测策略、状态机；映射到 kiro.rs 的分期方案（一期网关内画像独立化约 2-3 人周 / 二期真进程槽位约 2.5-4 人月且收益不确定；auth 账号自动登录为二期先决约束） | Subagent 4 | docs/vm-isolation-approach.md | 完成（实现阶段单开分支，等用户立项） |
| T1-impl | 协议优化实现（按 T1 结论）：P1 GetFeatureConfiguration 旗标探测 + 429 降级到 cli-responses；P2a 模型目录切 KiroControlPlaneBearerService target（带 mock 回退开关）；P2b UA 版本串对齐真实 CLI（1.6.0/0.1.19636/1.94.1）+ 旧 wire 补 attempt/fallback 头 | Subagent 5/6 | 代码 + 测试 | 进行中 |
| T5 | 调度特征开关化候选（四项，均为实验性质、默认关闭）：同账号端点轮换、OAuth 刷新错峰、RPM/并发抖动带、请求节奏平滑 | 待 T1/T4 结论后立项 | 设计稿 | 待定 |
| T6 | 本地预览环境固化：scripts/dev-preview.sh（9022 独立库后端 + 9023 Vite 一键起停，含 KIRO_RS_PORT/HOST 显式覆盖） | 主线程 | 脚本 | 本轮完成 |
| T7 | 未推送提交 e40a3a78（端点绑定矩阵修正 + 文档调度盘点）随本轮发版一并推送 | 主线程 | main push | 待本轮发版 |

## 约定

- 预览环境：后端 `http://127.0.0.1:9022`（独立库 kiro_rs_preview，管理密码 admin1234），UI `http://127.0.0.1:9023/ui/runtime`（Vite 热更新）。预览实例不碰生产测试库。
- 子代理不 commit/push；代码改动留在工作区，主线程统一验证后走既有 main 发版流程。
- 所有"值得改"的结论以 T1/T4 的证据清单为准；证据不足的条目只记录、不执行。
