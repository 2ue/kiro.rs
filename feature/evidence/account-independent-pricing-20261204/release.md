# 三分支计价发布

日期：2026-12-04。已授权 main、forced-main、claude-main 修改并发布；不包含生产部署或历史费用重算。

## 基线与发布目标

| 分支 | 原版本 | 下一版本 | 状态 |
| --- | --- | --- | --- |
| main | v0.0.279 | v0.0.280 | 准备完整 CI |
| forced-main | forced-v0.0.290 | forced-v0.0.291 | 准备完整 CI |
| claude-main | claude-v1.0.21 | claude-v1.0.22 | 准备完整 CI |

三个原版本的镜像发布工作流均已核对成功：main `47156553935`，forced `47155760034`，claude `46021612809`。版本 authority 为各自 Cargo.toml 的 package.version，仅更新本项目 Cargo.lock 条目。

main 本地定向验证见[初次验证](README.md)。forced/claude 按独立代码结构移植，完整验证由相应分支的 GitHub Actions 执行，未完成前不计通过。main 工作区中原有 refusal-account-health.md 与 k1-empty-response-followup-20261202 证据不混入本次提交。
