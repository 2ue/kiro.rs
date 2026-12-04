# 独立于账号库存的价格目录

状态：三分支完整实现、CI与双架构镜像发布完成：v0.0.280 / forced-v0.0.291 / claude-v1.0.22；main并行后续v0.0.281保留修复且latest已接管，2026-12-04。

## 问题与决定

启动及管理端手动同步调用 `PricingCatalog::sync_for_models`，用本地模型能力目录过滤 LiteLLM 价格源；目录为空时只查询六个内置 Claude 型号。外部池使用的型号和新增型号即使在价格源中有价格，也可能被过滤掉，导致 usage 未定价。

价格目录改为独立同步价格源中具有有效 token 输入/输出价格的文本生成模型，覆盖 chat / responses / completion；本地账号、订阅和能力目录只负责可用性和调度，不再作为计价同步输入。保留供应商精确型号及已有 Claude 版本、日期、thinking、点号/横线别名处理。图片、音频和按次计价记录不混入 token 目录。同步失败继续保留已有目录；内置回退和持久化继续可用；手工价格在同步后保留优先级。未知型号保持未定价，不猜测新版本价格。

非 Claude 模型使用价格源显式缓存单价；没有显式缓存单价时按普通输入价处理，不套用 Claude 的 5 分钟/1 小时倍数和折扣。

## 验收与范围

- 无任何本地账号/能力目录输入，也能同步新增 Claude 和外部文本模型价格并计算 input/output/cache 成本。
- 精确的供应商价格不被其它供应商覆盖；Claude 同版本日期别名仍能查价。
- 同步不清除手工覆盖，失败不清空可用价格；未定价模型仍标记未定价。
- 启动、管理端同步均去掉能力目录依赖；价格列表支持按型号搜索，说明与账号能力目录独立。
- scoped Rust 计价单测及外部池计价回归、UI 类型检查和构建；检查差异及构建清理。

不改历史 usage 账单，不自动重算历史汇总，不部署生产，不调整账号调度和模型能力发现。2026-12-04 后续指令已授权 main、forced-main、claude-main 全部修改并发布。forced-main 保留既有同档最近版本价格回退、手动价格独立存储和未定价展示；claude-main 保留独立模型来源发现。

## 验证结果

Rust 价格目录 15/15、外部池计价回归 4/4、all-targets check、fmt 和 UI 构建通过。浏览器能力目录为空时仍展示 250 条模拟价格，并通过 100/200 行加载、精准搜索与无匹配空状态检查。scoped target 和 mock 已清理。完整套件、release、真实存储和 CLI 未运行；见[验证证据](../../../../../feature/evidence/account-independent-pricing-20261204/README.md)。

后续发版门已补齐：main两TLS各3296、forced各3462、claude各1263，均0失败，另含负载工具/时序测试、PgSQL/Redis、release构建和UI。真实CLI未运行，见[三分支发布证据](../../../../../feature/evidence/account-independent-pricing-20261204/release.md)。
