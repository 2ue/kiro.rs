# 三分支计价发布

日期：2026-12-04。已授权 main、forced-main、claude-main 修改并发布；不包含生产部署或历史费用重算。

## 基线与发布目标

| 分支 | 原版本 | 下一版本 | 状态 |
| --- | --- | --- | --- |
| main | v0.0.279 | v0.0.280 | 双架构镜像成功；并行后续v0.0.281保留修复并已接管latest |
| forced-main | forced-v0.0.290 | forced-v0.0.291 | 完整 CI、双架构及manifest全部成功，latest一致 |
| claude-main | claude-v1.0.21 | claude-v1.0.22 | 完整 CI、双架构及manifest全部成功，latest一致 |

三个原版本的镜像发布工作流均已核对成功：main `47156553935`，forced `47155760034`，claude `46021612809`。版本 authority 为各自 Cargo.toml 的 package.version，仅更新本项目 Cargo.lock 条目。

main 本地定向验证见[初次验证](README.md)。forced/claude 按独立代码结构移植。main 工作区中原有 refusal-account-health.md 与 k1-empty-response-followup-20261202 证据未混入本次提交。

## 最终源码与完整质量门

| 分支 | 功能提交 | 发版提交/标签指向 | 完整 CI | 两 TLS 主套件 | 时序 | 额外负载工具 |
| --- | --- | --- | --- | --- | --- | --- |
| main | `86bff1ab` | `747ba75b` | [47267292819](https://github.com/2ue/kiro.rs/actions/runs/47267292819) success | 各 3296 passed / 0 failed / 19 ignored | 10/10 | 各 31/31 |
| forced-main | `ffc76f1d` | `89f6f08a` | [47267325337](https://github.com/2ue/kiro.rs/actions/runs/47267325337) success | 各 3462 passed / 0 failed / 19 ignored | 10/10 | 各 31/31 |
| claude-main | `a39b0ce8`，UI精确匹配补丁`034dc46a` | 版本提交`4246bf45`，标签指向`034dc46a` | [47267687303](https://github.com/2ue/kiro.rs/actions/runs/47267687303) success | 各 1263 passed / 0 failed / 12 ignored | 8/8 | 不适用 |

三条完整检查都包含 UI、Rust1.92格式、Clippy基线、release构建及真实PgSQL/Redis集成；main/forced Clippy为740/738（基线849），claude594（基线625）。forced/claude本地UI构建也已通过。只更新Cargo当前项目版本及lock内本项目条目，未改依赖版本。

清理后盘点`targets=0 reservations=0 target_processes=0 blockers=0`，没有额外运行本地Rust全量批次；完整批次在GitHub临时runner运行。

## 镜像发布与只读核验

| 镜像 | 发布工作流 | manifest SHA-256 |
| --- | --- | --- |
| `ghcr.io/2ue/kiro-rs:0.0.280` | [47269142185](https://github.com/2ue/kiro.rs/actions/runs/47269142185) success | `bb15e0fd0e798f47064b9e70d80dbe013fec9e30d5011d7fc53fb91eff386611` |
| `ghcr.io/2ue/kiro-rs-forced:0.0.291` | [47269181399](https://github.com/2ue/kiro.rs/actions/runs/47269181399) success | `ef6c1302410aabb88607cc5944d23256dcc01d20f47ba10a2f3d1e2bcdb53ee3` |
| `ghcr.io/2ue/claude-pool:1.0.22` | [47268800953](https://github.com/2ue/kiro.rs/actions/runs/47268800953) success | `314b5652f2dec2c60556b6e4e2db7b10628790be1bc624a716ff50d56644a465` |

每个manifest均包含linux/amd64、linux/arm64。通过`docker buildx imagetools inspect`只读检查，两种架构OCI的version/revision均与版本/标签提交一致。forced和claude的latest摘要等于上述固定版本摘要。工作流同时发布GHCR/Docker Hub，后者依赖发布步骤成功，本轮未单独向Docker Hub拉取核验。

发布等待期间另有并行工作将main推进至`d314ca90`/`v0.0.281`；它是本次发布提交的后代，价格实现、启动接线及价格页面与本次一致。其[发布任务47270031726](https://github.com/2ue/kiro.rs/actions/runs/47270031726)成功，`ghcr.io/2ue/kiro-rs:latest`已核验等于`0.0.281`（`sha256:dfe58072da0b8db6eec6d1abe49d04c224a431c805109b5d4abaf19f538f6f15`），两架构OCI版本`0.0.281`、提交`d314ca90`。本地main已fast-forward保留并行工作，未覆盖或重建任何标签。

本次未启动新镜像服务做运行时冒烟，也未部署17机器；结论限于完整CI、镜像构建/发布、manifest及OCI标签核验。
