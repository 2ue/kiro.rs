# forced 默认跟随发布验证

日期：2026-12-03。用户明确要求先发布 forced-main，默认跟随用户；通用按模型三态随后在 main 实现并合回。

本轮最小修正：defaultThinkingEnabled=false、defaultThinkingDisplay=model。缺字段/旧配置跟随客户端和外显模型原有行为，保留显式开启/显示/隐藏配置；false不代表强制关闭。客户端显式参数与服务端forceHideThinking优先级保留。

版本基线：当前Cargo0.0.287；远端已发布forced-v0.0.287，GHCR index sha256:b76569f0d7446f4f2e5021d3fd3069a693c707e88eb525d4f70c02b3045e93ff。预计下一patch0.0.288，创建标签前再次核对。

本轮不调用真实上游、不导入账号、不触碰另一checkout占用的19023，不把旧CI当新默认验证。新标签的完整Linux质量门成功后才允许发布清单；本地格式、前端测试与浏览器补充记录在此。
