# R9 第一期发布检查清单

候选：`feat/platform-refactor` 独立worktree，R8基线`7f7a712d`，R9本地实施/验证已完成（本提交）。本文是待审阅清单，不是发布证据。本轮授权仅本地实施、验证、中文提交；未执行推送、tag、远程workflow或镜像发布。

| 项目 | 当前状态 / 完成证据 |
|---|---|
| 本地源码与最终提交 | S3冻结260源码/SQL且常规门禁、A12、A13两版完整六场与字段对照全部通过，219行本地核销完成；diff/链接/冻结/资源轻量核对通过，由本提交归档，见[R9验收](r9-verification-20261203.md) |
| 版本权威 | Cargo当前1.0.21；根package/ui仍1.0.19。发布步骤须三源统一到待发布版本，不改依赖版本 |
| 计划版本 | 第一期claude-v1.1.0；本地tag最新claude-v1.0.21且已有1.0.19。执行前仍须核远程最新tag未占用，不覆盖已有tag |
| Quality Gate | build.yaml的full profile包含UI、fmt、两强制检查、Clippy、release build及双测试矩阵；远程同commit结果尚未取得 |
| 本地独立时序 | S3原8项全部通过，78.00s；远程timing job允许失败，不能仅凭workflow成功证明此项 |
| 真实PG/Redis与迁移 | S3双完整矩阵均1373/0/13，含迁移冒烟；十SQL原字节/checksum及静态证据已归档；R6合成旧结构正式迁移与HTTP配置包往返证据保留 |
| 负载与客户端 | quick21/defaults8/full37共66场景/209阶段原PASS，每组六清理通过，最终独立审计已归档；usage非零损失据实记录。A13当前/1.0.19完整六场、逐场usage关联及比较字段一致，两组六清理通过，真实CLI对受控上游证明范围不冒认真上游录制 |
| 发布提交 | 版本同步后chore(release)提交尚未准备，不能为取得发布证据跳过最终代码门禁 |
| 推送与tag | 尚未授权/执行。先审具体本地最终差异与门禁，再决定推送维护分支和新tag |
| 双架构镜像 | docker-build.yaml按tag构建linux/amd64与linux/arm64；尚无本候选成功run、digest与manifest |
| 发布后检查 | 需同commit完整Quality Gate与Publish工作流链接/结论、GHCR tag双架构manifest实证；现网部署另行决定 |

R9完成标准见[05](../05-第一期实施步骤.md#r9-检查强制化与文档)与[10](../10-验收.md#3-发布)。第一期真实发布是[09](../09-第二期实施步骤.md)的前置；本地实施完成不越过此门禁。
