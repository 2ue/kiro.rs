# 账号列表两层分类

Status: Implemented And Locally Verified / 2026-11-17

## 范围与规则

- 第一层：全部、启用、已禁用。第二层：全部、正常、额度用尽、账号异常、待确认；两层交叉筛选，每层内部互斥且覆盖全部账号。
- 正常表达账号健康，临时冷却、RPM 限流、并发满、观察期、代理阻断另作运行状态多选筛选；多选按同时满足处理。
- 切换第一层重置第二层；筛选变化回第一页、清除选中。Tab 计数遵循当前其他筛选条件；第一层排除两层 Tab 条件，第二层保留第一层并排除自身条件。
- 历史认证失败之后已成功调用的账号不继续判为当前认证异常；明确暂停/失效/锁定原因仍优先。残留健康计数不称为连续错误。
- 列表、统计、卡片、导出遵循同一分类规则。未知禁用原因进入待确认，手动禁用的健康账号仍属正常。
- 仅管理查询与 UI，不修改调度、Redis、数据库 schema 或历史记录。2026-11-17 后续已授权发布 main，并将 main 合并到 forced-main 后分别发布。
- 公开账号池保留原单层“正常”筛选口径，避免健康维度调整让禁用账号进入其正常列表。

## 验收

- 476 样本应分为启用 433 / 已禁用 43；账号健康为正常 433 / 额度用尽 41 / 账号异常 2。
- 历史错误恢复、认证持续失败、手动禁用、纯 RPM 限流和组合筛选有定向测试。
- 前端构建与浏览器验证覆盖两层切换、多选、清除、导出筛选和窄屏；Rust 验证走 scoped wrapper。
- 无历史回填、无线上写入。

## 验证

基于本地 `main` 的 `8946fe38`（`0.0.252`）工作区修改。以下验证均于 2026-11-17 执行。

- Rust `1.92.0`，通过 `feature/tests/run-cargo-scoped.sh account-classification-verified -- bash -c 'cargo fmt && cargo test --no-default-features admin:: -- --test-threads=2 && cargo fmt --check'`；设置 `KIRO_VALIDATION_RESERVE_KIB=6291456`、`CARGO_PROFILE_TEST_DEBUG=0`、`CARGO_PROFILE_DEV_DEBUG=0`，保留默认 20 GiB 空间底线。管理模块 **135 passed / 0 failed**，exit 0；包含分类互斥、恢复后的历史认证错误、AND 运行筛选、搜索、导出参数和公开账号池回归。没有运行真实 PgSQL/Redis 集成验证。
- `pnpm -C ui build`，exit 0；包含 TypeScript 检查。Vite 存在现有 bundle 大小提示。
- `node --test ui/tests/*.test.ts`，**80 passed / 0 failed**，exit 0。
- 浏览器只连接本机 Vite + mock API，使用 476 个代码生成的 `example.test` 虚拟账号；没有导入远端账号或调用上游。验证两层计数、禁用/额度分类、切第一层重置第二层、RPM + 并发满只剩 1 个账号、异常卡片、按 ID 搜索、空结果、清除和组合筛选导出。导出 URL 包含 `enabled=true&status=normal&runtimeStatus=concurrency_full,rate_limited`，mock 返回账号 #1。
- 桌面 `1440×1000` 与移动视口 `390×844` 均无横向溢出。没有发现页面运行错误；开发控制台有现有 React Router v7 future flag 提示。截图：[桌面](../../../../../tmp/account-classification/account-tabs-desktop.png)、[移动端](../../../../../tmp/account-classification/account-tabs-mobile.png)。截图为本地临时验证产物。
- `git diff --check`，exit 0；`node feature/tests/inventory-build-artifacts.mjs --gate`，exit 0，`targets=0 reservations=0 target_processes=0 blockers=0`。本次 scoped target 和空间 reservation 已自动释放。
- 本次 mock API、Vite 进程和临时 mock 脚本已清理，端口已释放；保留脱敏截图和本地验证日志。

## 发布跟进

2026-11-17：按后续指令准备主线 `v0.0.253` 和 forced 分支 `forced-v0.0.259`；保留各分支版本和发布流程，forced 合并包含完整 main 历史。两条流水线的最终结果以 GitHub Actions 和镜像 manifest 为准。

## 额度恢复展示修正（2026-12-04）

Status: Implemented And Locally Verified

- 后续有效额度快照确认有余额时，历史 `QuotaExceeded` 不再决定当前“额度用尽”标识；健康分类、筛选、计数及卡片同步恢复。
- **只恢复展示标识**：保留 `disabled`、持久禁用原因、失败计数与所有调度状态；不调用启用、重置或调度恢复接口。
- 耗尽处理将发生时间写入 `last_used_at`；恢复快照必须晚于该时间。缺失快照、无效时间、额度数据不足或仍耗尽时保留标识；旧健康快照不能覆盖较新的耗尽事件。缺失历史发生时间的旧账号允许有效额度快照确认恢复。
- 明确账号异常（失效、暂停、锁定等）继续优先。公开池继续将恢复额度但仍禁用的账号排除在“正常可用”列表之外。
- 验收覆盖耗尽到恢复、快照新旧顺序、缺失/无效数据、账号异常优先、筛选/统计/导出一致，以及展示变化不修改原始禁用状态。

实现位于 `src/admin/service.rs` 的只读健康分类与 `src/admin/public_pool.rs` 的公开展示映射；管理卡片由 `healthStatus` 确认恢复后显示“已禁用”，提示中明确余额恢复和历史原因。单个及批量查询已有的刷新链路会重新获取分类和计数。本次未修改 TokenManager、调度器、存储实现或账号运行态。

验证：`pnpm -C ui build` 通过（TypeScript + Vite）；`node --test ui/tests/*.test.ts` 为 **110 passed / 0 failed**。新增卡片回归确认恢复后的标识、禁用状态不变，以及缺失健康分类时仍保留耗尽提示。

Rust `1.92.0` 通过 `feature/tests/run-cargo-scoped.sh quota-label-recovery -- bash -c 'rustup run 1.92.0 cargo fmt && rustup run 1.92.0 cargo test --no-default-features admin:: -- --test-threads=2 && rustup run 1.92.0 cargo fmt --check'`，管理模块 **170 passed / 0 failed**；新增 3 项后端回归覆盖恢复前后分类和计数、旧/无效/缺失快照、零额度/不一致额度、账号异常优先、公开池禁用状态和展示。测试数据均为构造的本地账号，未调用生产接口或真实上游，未执行真实 PgSQL/Redis 集成验证。2026-12-04 已由子代理发布 main `v0.0.283`；本轮发布不包含生产部署。

`git diff --check` 与构建产物检查通过，scoped target 和 reservation 均已清理：`targets=0 reservations=0 target_processes=0 blockers=0`。


### main 发布结果（2026-12-04）

- 发布方式：`rust-crate`，版本权威为根 `Cargo.toml [package].version`。发布前最新远端 tag 和最后实际发布版本均为 `v0.0.282`，旧 GHCR manifest 为 `sha256:920171ffcb8775d50c4d4d8308619136a4cde61ac9f7fa3c3d571abcf7bf1d65`。
- 功能提交：`d77fbce8`（`fix(admin): clear recovered quota markers without enabling accounts`）；版本提交和 tag 指向：`4c7c166cdbabb503ed84cbb20336d61bade08a02`。仅更新根 Cargo 包版本及 lock 中当前项目条目至 `0.0.283`，未修改依赖要求版本。
- annotated tag：`v0.0.283`，tag object `35fbf83cdca7a369f8f932d0846a503fe5cb46d5`；main 先推送，再推 tag，两者成功，远端 peel 已核验。
- [完整 Quality Gate 47279292977](https://github.com/2ue/kiro.rs/actions/runs/47279292977) 全部成功：两 TLS 主套件各 **3310 passed / 0 failed / 20 ignored**，负载工具各 **31/31**，时序 **10/10**；UI 构建、Rust 格式、release 编译及真实 PgSQL/Redis 测试通过，Clippy **740/849**。
- [Publish Docker Images 47279310756](https://github.com/2ue/kiro.rs/actions/runs/47279310756) 全部成功：release 质量门含真实 PostgreSQL 冒烟 **1/1**，amd64、arm64 构建及 manifest 均成功。工作流同时发布 GHCR 与 Docker Hub，本轮独立核验 GHCR，未单独从 Docker Hub 拉取。
- `ghcr.io/2ue/kiro-rs:0.0.283` manifest：`sha256:a544ae18f99fb879856f0380469f34703a1e7b3dc15fc776792f38d617407652`，`latest` 摘要一致。
- 两架构 OCI `version=0.0.283`、`revision=4c7c166cdbabb503ed84cbb20336d61bade08a02` 均核验一致；amd64 manifest `sha256:c35cf8c29b3a2ed46f083a360048771968164074e63a0ef3155fa6211549d8fb`，arm64 manifest `sha256:dfaa83edb686121d082922a1c56f46bff981fde75add21e576dc78fc44fde6e5`。
- 本轮只发布 main，未移植其他分支、未部署生产。原有 refusal 分析文档和 k1 证据目录未纳入提交，保留在工作区。

发布后记录使用独立文档提交保存，不移动已发布 tag。
