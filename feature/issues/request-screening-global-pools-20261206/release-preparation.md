# 全局按池筛查发布准备

此文档为审阅和父线发布准备，不是已发布收据。最终同运行逻辑完整测试和独立Rust审查已通过，版本308仅元数据核验后提交。实施代理未push/tag/build/publish镜像、未变更K1 runtime/库存/路由或其他生产服务。

## 代码与镜像来源

- 实现与UI共树：`/root/code/kiro.rs-global-pool-screening-20261206`，branch `codex/global-pool-screening-20261206`。
- Git源仓库：`https://github.com/2ue/kiro.rs`；origin `https://github.com/2ue/kiro.rs.git`。
- 2026-12-06 本轮只读 `git ls-remote --heads origin main`：`34e064a8f9965ecd5b8d007b1d968acb5bd9932a`，与本树base一致；`v0.0.307`同指纹，未见308及以上tag。此结论需正式发布前再次实时确认。
- 基线已含：34e064a8协调器timing隔离、11cb5310避免未变更payload重复重试/streamed delivery diagnostics、fcd2cb96 effort兼容、a901ee7d missing-user校验及main303计费/传输修复。不能用旧版本checkout替代这些基线修复。若remote main推进，先review差异并合并后重新跑受影响门禁，不能盲目覆盖。
- 经父线确认，Cargo.toml/Cargo.lock仅包版本从307顺延308，依赖未改；check-release-version匹配v0.0.308已通过，实际版本编译与runtime/UI字节不变证明单独保存，不能复用v0.0.307发布标签。
- 镜像模板：`ghcr.io/2ue/kiro-rs:<version>`，同时workflow按DockerHub仓库secret定义镜像。`docker-compose.deploy.yml`通过`KIRO_RS_IMAGE`/`KIRO_RS_VERSION`选择；正式部署以不可变digest核对image revision=批准commit。
- `.github/workflows/docker-build.yaml`：v* tag先digest构建，manifest等待release quality与同SHA full Quality Gate成功；不要设置ALLOW_RELEASE_WITHOUT_FULL_QUALITY绕过。

## K1最小配置改变

最新运行配置必须在更新前实时GET读回，并保存受限本地快照；核对当前版本/路由/账号/规则计数后，仅presence-aware patch `requestScreening.globalPolicy`四个布尔值：

```json
{
  "requestScreening": {
    "globalPolicy": {
      "enabled": true,
      "localPoolEnabled": true,
      "externalPoolEnabled": false,
      "riskFallbackEnabled": true
    }
  }
}
```

请求筛查使用一个全局开关和独立两侧作用域，动作Off/Observe/Block保持独立。不能用整份旧runtime PUT覆盖新热改，也不能附带旧rules数组、sessionProtection对象或account/route/inventory数据。服务的presence-aware merge在省略字段时保留旧值；patch前后要再次GET证明只有指定globalPolicy发生预期变化。

按父线最新K1读回的规则计数44 ExternalOnly / 2 Observe / 1 Off，启用上述Explicit本地检查后含义如下：

| 现存动作 | 在实际选到本地账号时 | 在实际选到外部池时 |
| --- | --- | --- |
| 44 ExternalOnly | 作为Block别名参与匹配，命中才触发风险；原路由硬许可外部池时generic fallback，锁定外部侧不回本地 | 免检，不因这些规则终止 |
| 2 Observe | 匹配仅记录，继续本地；不拒绝、不转池、不写hold | 免检 |
| 1 Off | 不参与匹配或动作 | 免检 |

这不意味着44条规则无条件转池，也不意味着路由原来禁止外部池时被扩权。命中后外部侧仍遵守原模型/route/禁用/容量/重试/等待/总deadline；外部侧失败不能回被风险封住的本地侧，内部记录准确原因。已公开响应或工具副作用后不跨池重放。

父线告知的sessionProtection.enabled=false、reasoning guard=false不随此更新打开，独立handlingFee启用/金额0.5及其markers/模式保持原读回值，不以新默认覆盖。全局开关只管内容规则/guard/hold动作，handlingFee仍独立按真实原文匹配一次，转移后的目标技术终因不被源fee改200。

## 更新与回滚边界

父线根据用户授权在充分验证及独立审阅批准后执行发布与K1更新。实施代理只准备可审核提交和证据。部署前记录当前image digest、compose解析、服务配置版本和受限runtime快照；部署后read-back版本/image revision/globalPolicy及现有47条动作、session/guard/fee完整对象均对比。

保持K1/lanjie既有采集与恢复调度，不stop后台采集，不启用原停用/库存账号，不修改F1-F5/K2。若新版本发生严重可用性问题，父线可按用户已授权执行回滚镜像或最小globalPolicy关闭并持续观察；保留原始计量、逐次账号与route证据。回滚配置也须最新动态读回后只patch目标namespace，避免覆盖并发运营更改。

## 同版门禁

- 最终Rust/Cargo/config指纹：`bfa07924ea5b0452afcabc1bf5d9bd847069808b9d473fbb0d6178678f6eea7c`，本地`global-owner-final-v8-start-manifest.json`逐文件清单。
- 最新专项12实例真实E429→Local parse/media/image400已通过106.51s；两侧风险/重试/手续费/真实KeyLimiter/cancel等前轮global35测试通过，最新最终同版完整default与no-default均3541通过/0失败/21原有ignore，分别另有loadtest31通过；start/end清单一致。
- 最新固定Rust1.92 Clippy基线检查736 warnings ≤849通过；baseline文件未提高。fmt/diff检查通过。
- UI由父线负责，已120测试/tsc/build/隔离浏览器8实例基础收据，最终父线复验已完成，同180份源码hash一致，和Rust一并提交。
- 同版全部full结果、source end清单一致、21既有ignore未改、17 typed消费者与20终结owner复核通过后才可以交付发布；任何仍未完成的门禁都明确保持未批准。

参考：`全局作用域与单侧风险fallback最终合同.md`、`typed-control-consumers.md`、`fee-terminal-owners.md`和本地`/root/ops/kiro-pool-screening-research-20261206/independent-pool-scope-audit/`收据。原文case及凭据不得提交仓库。
