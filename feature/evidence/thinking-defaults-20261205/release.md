# 思考策略双线发布证据

main 和 forced-main 均已发布。图片与账号模型兜底不属于这两个发布。

| 项目 | main | forced-main |
| --- | --- | --- |
| 版本 | v0.0.285 | forced-v0.0.295 |
| 提交 | 6086462a4a23802b157f72f9ed27dcf4c3511e4e | 4f6c2739908e68c357704f5732e9b050f0636700 |
| 完整质量门 | [47419644764](https://github.com/2ue/kiro.rs/actions/runs/47419644764) | [47444597383](https://github.com/2ue/kiro.rs/actions/runs/47444597383) |
| 镜像发布 | [47439318970](https://github.com/2ue/kiro.rs/actions/runs/47439318970) | [47447777383](https://github.com/2ue/kiro.rs/actions/runs/47447777383) |
| GHCR | ghcr.io/2ue/kiro-rs:0.0.285 | ghcr.io/2ue/kiro-rs-forced:0.0.295 |
| manifest | sha256:b40610ca6dd8a28773a25b045dc67e55d621da3a65126a1fc5d303187020c403 | sha256:06afb3989fbdef9ac6b1f04b3116c20c4176e027bc98149d4a6f721e1bcb1072 |
| amd64 | sha256:7bf1bfae509b69b2ba681a7de7dbad25251e0f75534a2e168b975a4439682c07 | sha256:137ef7161052c7c91bacd2c985e36ef335da1be0846f723019627feb60ac824d |
| arm64 | sha256:82ec46a4b0c56d979f4041b1afdb857cecda4311a6642610a291f20b6a2ce32e | sha256:e83e4d57f275fe19c390033562f8c53058d5dd80b0bcd9d0bc95c9792abe0693 |

上述 Actions 均成功，registry manifest 确认同时含 linux/amd64 和 linux/arm64。镜像 label 核对版本和 revision。

本地验证使用指定 127.0.0.1:19023 项目实例与受控上游，真实 Claude Code 2.1.280 收到 thinking_delta、thinking_tokens=6、最终结果 pong。C1 核实 preserve 缺字段不补、updates 不改、自定义预算 2048 实际出站正确；测试后临时外部池删除，运行配置恢复。

forced 最终定向策略 19、展示 11、入口 21、类型 11、normalized 外部 5、all-target check、真实 PostgreSQL 限制账号持久化测试通过。scoped target 约 1.48 GiB，结束后删除，资源门禁 targets=0、reservations=0、target_processes=0，pass。

失败处理：forced-v0.0.294 的发布未通过，原因是两个 forced 专属测试初始化新增 Clippy 警告，以及另一条旧持久化测试在五秒定时 flush 边界竞争。修复初始化、主动 drain 后检查 durable state，并以 forced-v0.0.295 独立发布；未改写旧 tag、未绕过质量门。

本次未升级或修改 17 机器。图片和账号模型兜底按后续指令暂停，不属于发布内容。
