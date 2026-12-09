# forced 默认跟随发布验证

日期：2026-12-03。用户明确要求先发布 forced-main，默认跟随用户；通用按模型三态随后在 main 实现并合回。

本轮最小修正：defaultThinkingEnabled=false、defaultThinkingDisplay=model。缺字段/旧配置跟随客户端和外显模型原有行为，保留显式开启/显示/隐藏配置；false不代表强制关闭。客户端显式参数与服务端forceHideThinking优先级保留。

版本基线：当前Cargo0.0.287；远端已发布forced-v0.0.287，GHCR index sha256:b76569f0d7446f4f2e5021d3fd3069a693c707e88eb525d4f70c02b3045e93ff。预计下一patch0.0.288，创建标签前再次核对。

本轮不调用真实上游、不导入账号、不触碰另一checkout占用的19023，不把旧CI当新默认验证。新标签的完整Linux质量门成功后才允许发布清单；本地格式、前端测试与浏览器补充记录在此。

## 完整质量门

[发布任务47050476339](https://github.com/2ue/kiro.rs/actions/runs/47050476339) 在精确发布提交09f9440f0d0c3e70736ee83352186f3d9c876133上，版本、Clippy738≤849、双TLS全量、真实PG/Redis、时序与release均通过。默认与无默认TLS各3447/0/19 ignored，负载工具各31/31，时序10/10。

工作提交1cf9f9a5，版本提交09f9440f；版本权威Cargo.toml与Cargo.lock根包均0.0.288，依赖版本未修改。先推forced-main，再推annotated tag forced-v0.0.288。完整门禁摘要见[CI摘要](full-ci-summary.log)。

本地固定Node22.23.0/pnpm11.11.0构建和112项UI通过，浏览器7项通过，缺字段默认跟随、false保存/刷新、三种显示选项与390px布局均验证。旧19023保持PID19654，preview19056关闭；scoped target与reservation均清理，真实账号/Claude CLI不计通过。

## 发布与镜像核验完成

`forced-v0.0.288` 已发布，完整工作流47050476339成功，GHCR与Docker Hub双架构清单步骤均通过。GHCR固定版本与latest指向同一index `sha256:75f2027305d5e4526c8ade3cfe30c4bd81cc899dc74fd2e0b9cf59ee31908b48`。amd64/arm64的config标签version均0.0.288，revision均09f9440f0d0c3e70736ee83352186f3d9c876133。

发布arm64镜像在无网络临时容器执行`/app/kiro-rs --version`，exit0，输出`kiro-rs 0.0.288`，容器自动删除。未部署生产；19023保持原PID19654，账号和生产配置未改。前端原node_modules symlink保留。本轮raw临时目录归档后清理，scoped target与预留清零。

[完整CI](full-ci-summary.log)、[发布状态](publish-status.json)、[镜像身份](image-manifest.json)、[源码身份](source-hashes.json)、[最终汇总](validation-summary.json)。后续main的按模型思考模式、显示策略与统一页面另计，本次版本只保证默认跟随及既有显式配置能力。
