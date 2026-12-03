# 请求筛查与思考策略发布验证

日期：2026-12-03。范围：main、forced-main。用户已授权完整测试后发布，并明确授权重建取消的普通版 `v0.0.277` 标签。

## 发布基线

- main：`ed9e7b3b24349f46ea1258c079764062fbb71c49`；当前crate `0.0.277`。远端最新tag `v0.0.277` 的发布被取消，镜像不存在。最后实际普通镜像 `0.0.276`，GHCR index `sha256:fd9a342d724e9ed68513a98660099964c7ed621408cd3008fa9ae01ec260c402`。本轮复用失败版本，不跳号。
- forced-main：`d20a4195df77bd271ce57ac929fb4e50c4bbfe58`；最新tag/已发布镜像均 `forced-v0.0.286`，GHCR index `sha256:f4b2aae7733513119efa6bc76724dfdd2e3ab33b9b68d98bb79932fb6a04d07b`。目标 `forced-v0.0.287`。
- 两条远端分支均与本地基线一致。仅提交本功能和旧思考策略相关代码/文档；不包含其它会话的拒答专题修改与k1空回调查包。

## 当前验证

完整本地Cargo批次进行中：fmt、Clippy基线、all-targets default/no-default、release bins。所有Cargo命令经过scoped wrapper，固定Rust1.92.0，保留默认磁盘准入门槛；开发/测试无debug info，release使用CI同样的LTO=false与codegen-units=16。真实PgSQL采用本轮独立数据库，Redis测试用随机prefix，不清空共享DB。

指定19023 PID19654位于另一checkout且父会话仍运行。本轮不将旧服务冒充新候选，不停止该会话服务。在线候选C1/真实Claude CLI暂未执行，后续若无可用项目实例将明确保留这一限制。

原始实现阶段证据：[请求筛查](../request-screening-20261203/README.md)、[思考策略](../reasoning-policy-20261203/README.md)。本文件在发布后补齐提交、tag、CI与镜像身份。

## 发布前发现与修正

- 工具结果范围：普通user字符串曾被当作工具结果提取；现只提取`tool_result`内容。已有作用域回归加入普通字符串/文本块反例，防止扩大检测范围。
- PostgreSQL往返测试增加requestScreening规则动作/豁免Key、forceHideThinking及reasoningExtractionGuard断言，验证真实存储没有丢字段。
- Clippy新增needless_borrow、type_complexity、nonminimal_bool已改源码；不扩充基线。
- 原阶段两个兼容日志尾部多余空行已清理；本轮暂存区diff检查通过。

## 扩展Node合同的历史失败

主动扩展的301项Node合同首轮为270通过、9失败、22显式skip。其中7项源码字符串合同在原基线`ed9e7b3b`提取的相同源码/测试上原样重现（两文件14项，7通过7失败），涉及固定字符窗口、旧函数形状与占位符表达式，不能归为本轮新增回归。另2项为并发运行时进程清理时序，正在串行复核；本轮不修改其超时或断言门槛。CI正式门禁与本功能Rust/UI结果单独记录。

工作提交main `417bcbb0`、forced `dff1e73e`；main源码已推送触发完整Linux质量门，镜像发布标签仍待所有必需门禁通过。

## 主线完整Linux门禁通过

[Quality Gate 47022844308](https://github.com/2ue/kiro.rs/actions/runs/47022844308) 在精确工作提交 `417bcbb06232b0c9a00f8438af1421e155b94ce3` 成功。默认与无默认TLS各`3280/0/19 ignored`，负载工具各`31/31`，时序`10/10`；真实PG/Redis、Clippy744≤849、固定前端工具链及release构建均通过。

正式完整CI通过后，停止两条重复本地批次并由wrapper清理；本地只将fmt/Clippy与前端/浏览器记PASS，未完成的全量/release不冒充PASS。forced标签流程仍会在精确版本提交上执行完整门禁后才构建/发布。

额外Node时序合同在串行/固定Node复核仍出现自然清理预算超时；其中wire42项39通过3失败，生命周期合同失败且测试结束后残留句柄，已精确停止自有runner。该结果独立保留，不修改测试或放宽阈值。构建盘点最终清零，旧19023和其它会话状态保留。

主线失败tag已按授权重建：旧/新对象见[标签记录](rebuilt-tag.json)。主线发布任务[47024987974](https://github.com/2ue/kiro.rs/actions/runs/47024987974)进行中。

## 普通版发布完成

`v0.0.277`发布任务47024987974成功，两个架构及manifest均成功，GHCR与Docker Hub清单步骤完成。GHCR固定版本与latest指向同一index：`sha256:0fde51f99d0c90b4df93f945c7a1b7990f67c8caa93a7d32bb6c568eba10e142`。两平台version均0.0.277、revision均417bcbb06232b0c9a00f8438af1421e155b94ce3。

已拉取发布的arm64镜像并在无网络临时容器中运行`/app/kiro-rs --version`，exit0、输出`kiro-rs 0.0.277`。首次调用将`--version`当作Docker CMD，修正为显式可执行文件后通过；未作为产品失败。临时容器已自动删除，镜像缓存保留。

## 最终交付

两个版本均已发布成功，GHCR与Docker Hub双架构清单步骤通过：

| 分支 | 标签 | 发布提交 | 镜像index |
| --- | --- | --- | --- |
| main | v0.0.277 | 417bcbb06232b0c9a00f8438af1421e155b94ce3 | sha256:0fde51f99d0c90b4df93f945c7a1b7990f67c8caa93a7d32bb6c568eba10e142 |
| forced-main | forced-v0.0.287 | fa42c14a00aea0ae21065917e0abe5a360b88cf4 | sha256:b76569f0d7446f4f2e5021d3fd3069a693c707e88eb525d4f70c02b3045e93ff |

[forced发布任务47025026101](https://github.com/2ue/kiro.rs/actions/runs/47025026101)成功。两种TLS各3444/0/19 ignored，负载工具各31/31，时序10/10，Clippy738≤849、release通过。发布后两架构config标签version/revision吻合，固定版本与latest一致。发布arm64镜像无网络执行`/app/kiro-rs --version`返回0.0.287，exit0。

补充生命周期/信号脚本在停止本地编译后用Node22.23.0串行原样复核，63/63通过、无skip；未修改断言或内部超时，前述压力期失败保留为历史。7项旧源码文本合同已在改动前基线复现，仍不计通过。

最终权威：[验证汇总](validation-summary.json)、[main完整CI摘要](main-ci-summary.log)、[forced完整CI摘要](forced-ci-summary.log)、[main镜像身份](kiro-rs-0.0.277-manifest.json)、[forced镜像身份](kiro-rs-forced-0.0.287-manifest.json)、[63项补充复核](node-lifecycle-idle-summary.log)。未部署生产；本次版本的16规则模板及forceHideThinking仍默认关闭。随后“forced默认开启思考且可配置”的新要求作为后续改动处理，不追写已发布标签。
