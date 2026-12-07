# 换机接手补充：本地测试产物归档

归档日期2026-12-07；原产物产生于12-04/05平台重构。此包58文件，约3.8MB，来自仍存在的本地target，不是新的产品验证结果。返回[跨机器接手入口](../../继续工作指南.md)。[manifest](manifest.json)逐文件记录source路径、源/归档SHA、大小、用途及转换。

## 包含哪些资料

| 路径 | 内容 | 使用方法与限制 |
|---|---|---|
| sdk/run-owned-sdk.py | 原本地B15完整生命周期：网关/mock/正式迁移/schema/独立业务Redis/账号/模型/路由/客户端/postflight/清理 | 归档版本保原固定资源，只经脱敏；用[恢复工具](../../handoff/prepare_sdk_tools.py)复制为新机器路径，禁止直接在历史目录写运行产物 |
| sdk/sdk/ | Python/JS/CLI矩阵、mock、CLI netguard与离线自检 | scenario/oracle保持，依赖venv/JS/CLI需新机安装；真实上游禁止此工具，严格synthetic/loopback |
| claude/tools/ | 此前未完整版本化的B16生命周期、六场工具和selfcheck | REPO用占位符替换，不能原样执行；按W0适配副本的repo/依赖来源，原usage全集/断言保留 |
| browser/tools/ | G6最终浏览器合成服务、DTO/状态夹具、自检与三场截图脚本 | source-defaults支持G6_MOCK_REPO；复制到target下原g6-final-browser布局，Playwright/Chrome路径需本机配置 |
| browser/screenshots/ | 16张历史合成页面及四模型编辑入口截图 | 都有合成mock来源；不证明真实后端/真实账号。最后隐藏模型/cleanup/history三场图片原已在[G6证据包](../g6-evidence-20261205/README.md)版本化 |
| browser/reports/ | 当时页面观察、picker、fixture自检和停止状态 | 历史“未执行/准备”措辞保留，不覆盖原[G6最终验收](../g6-verification-20261205.md) |
| reviews/ | 本地CLI/SDK依赖核对、registry历史快照及最后边界复核 | 当时latest不等于今天最新；不得据此证明原CLI两FAIL已修 |
| logs/与reports/ | 定向Gemini/UI/工具日志压缩件和SDK生命周期离线结果 | 补充原证据，未重跑；是否原字节gzip按manifest转换字段核对 |

## 截图索引

| 范围 | 历史截图 |
|---|---|
| 账号/路由/场景/模板 | [账号](browser/screenshots/accounts-gemini.jpg)、[路由](browser/screenshots/routes-gemini.jpg)、[场景](browser/screenshots/route-scenarios-gemini.jpg)、[模板](browser/screenshots/policy-templates-gemini.jpg) |
| 模型/运行/安全/迁移 | [模型](browser/screenshots/models-gemini.jpg)、[运行](browser/screenshots/runtime-gemini.jpg)、[安全](browser/screenshots/security-gemini.jpg)、[配置迁移](browser/screenshots/settings-transfer-gemini.jpg) |
| 总览/usage/风险/审计 | [总览](browser/screenshots/overview-final-gemini.jpg)、[usage](browser/screenshots/usage-gemini-final.jpg)、[风险](browser/screenshots/account-risk-gemini.jpg)、[审计](browser/screenshots/audit-gemini.jpg) |
| 四类模型选择器 | [单编辑](browser/screenshots/account-picker-final-gemini.jpg)、[快速修改](browser/screenshots/account-quick-picker-final-gemini.jpg)、[批量](browser/screenshots/account-batch-picker-final-gemini.jpg)、[导入](browser/screenshots/account-import-picker-final-gemini.jpg) |

## 归档与恢复规则

1. 图片原字节保留，文本去除真实key形状、PG口令和原机用户名路径。`<ORIGINAL_WORKTREE>`/`<ORIGINAL_HOME>`是历史占位符，不是可执行路径；源/归档hash分别记，不能说脱敏文件等于原字节。
2. 不含真实账号/config/数据库/raw capture；不含旧Mac候选、217MB native CLI、node_modules、venv和Cargo缓存。它们不能跨架构复用且能在新机重建；版本、包身份与历史hash仍由旧证据可查。
3. 不复制原G7 full/defaults/quick已经入Git的重复大包；本包补的是此前本地才有的生命周期/夹具/截图。尚未纳入的target文件依然只是本地缓存，不自动成为权威。
4. [仓库核验脚本](../../handoff/verify_checkout.py)会验证本包58文件的archive hash；恢复SDK时只修改仓库定位和工具路径，Lifecycle业务AST与scenario/oracle保持。
5. 本轮只有归档、静态/离线自检和迁移检查，没有Docker/服务/CLI真实推理/Cargo/上游请求；历史B15两FAIL、G3录制和官方目录缺口不变。

迁移自检首次发现CLI离线自检仍读旧cwd相对路径，原机因旧target存在而未暴露；恢复工具现将该自检读取路径改为自身模块目录，原15条断言保持。最终不同目录/空HOME复验通过，见[核验报告](../../handoff/交接文档核验-20261207.json)。
