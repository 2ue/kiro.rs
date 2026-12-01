# 空回计费与历史thinking协议联合发布结果

原任务先计费优先，后续明确要求已经完成的协议修复合并同批发布。因此最终main v0.0.274同时包含计费和历史thinking协议修复，未完成的统一恢复策略与账号健康各自后续发布，不以本文改动重发旧tag。

| 发布线 | tag | commit | 完整质量门禁 | 实际镜像发布 |
| --- | --- | --- | --- | --- |
| main | v0.0.274 | ef936041 | [46686969498](https://github.com/2ue/kiro.rs/actions/runs/46686969498) success | [46690856463](https://github.com/2ue/kiro.rs/actions/runs/46690856463) success |
| forced-main | forced-v0.0.281 | 4b518af6 | [46688928796](https://github.com/2ue/kiro.rs/actions/runs/46688928796) success | [46692099926](https://github.com/2ue/kiro.rs/actions/runs/46692099926) success |

两条线均已完成amd64、arm64、GHCR和DockerHub多架构manifest。GHCR版本tag与latest远端内容相同。main digest为`sha256:735cb0e32df3cb1682c4bc8223ff0c98f68380d996c77b3a2ad08de8349e87ab`；forced digest为`sha256:e552cc7fd1b0c14ab48dbe2a40694a0091c4f0c14cffbadf037d47f5f6ae33c3`。实际读取amd64 OCI labels，Cargo版本、tag数值和revision一致；架构digest详见同目录evidence。

计费回归真实PG/Redis：专项9/9、Anthropic1364通过、external_pool442通过；main和forced远端default/no-default/timing/frontend/clippy/release门禁全部成功。fully empty落error/0费用；thinking/部分正文按实际交付计费；usage保留原始上游用量、成本和积分，Key额度独立结算，PG窗口和更新删除一致。controlled HTTP/CLI结果见hotfix文档。

forced合并保留其客户模型定价、身份输出、interleaved thinking过滤顺序和内部summary边界。forced特有signature测试跨模块可见性在该分支修复；未覆盖main生产逻辑。协议局部回归通过，但其C1/C2原生fixture未完成的限制仍保留；无法用本轮证明真实Kiro safeguards触发率下降。

本轮只发布仓库和镜像，未部署到17机器k1。所有本地scoped targets/预留已清理，最新inventory为targets0/reservations0/processes0/blockers0。没有修改依赖版本、覆盖已有tag或force push。
