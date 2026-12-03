# forced 分支默认思考与显示

状态：forced-v0.0.288已发布，默认跟随用户；2026-12-03。后续main按模型双三态与统一页另计。

最终发布要求：强制映射思考和显示可配置，默认跟随用户及外显模型原有行为；之前的默认开启/显示要求被本轮明确改为默认跟随。根目录账号包含235条KIRO FREE（210 social、10 idc、15 api_key）；只读身份统计，不复制密钥到证据。

已核实：实际默认目标是Haiku4.5，支持extended thinking；当前外显模型规格决定是否自动开启，部分外显型号默认omitted。forceHideThinking=false，extractThinking=true。官方参考：https://platform.claude.com/docs/en/build-with-claude/extended-thinking 。

执行合同：

- `forcedModelMapping.defaultThinkingEnabled=false`：缺省跟随客户端及外显模型原有行为。显式开启后，客户端没传thinking时也启用；false不等于强制关闭。
- `forcedModelMapping.defaultThinkingDisplay=model`，可选summarized/omitted/model；只补未指定的display，默认保留外显型号的原显示行为。
- 客户端显式thinking/display按原有协议处理，`forceHideThinking=true`始终覆盖可见文本。设置仅作用于本地强制映射，普通main与外部号池保持原合同。
- 对Haiku4.5的adaptive/effort沿用enabled+长度兼容转换；可见输出要求沿用可控thinking输出策略，不能把标签生成等同于上游完整内部推理证明。
- UI在“运行→强制模型收敛”配置两项，说明客户端/服务端优先级；旧配置缺字段默认跟随，不自动强制开启或展示。
- 验证：新旧默认、显式关闭、显式隐藏、强制隐藏最高优先级、模型与路由范围、真实配置持久化、UI保存/刷新；真实账号只在指定项目实例验证，限制请求量，保存脱敏结果。
- 当前19023由同一GitHub项目的另一checkout会话持有；真实验证前核实实例归属、当前占用、备份和恢复路径，不新开并行服务。

回滚：关闭defaultThinkingEnabled并把defaultThinkingDisplay设为model；完全隐藏由forceHideThinking控制。默认启用会增加上游思考token、延迟，实际成本不以隐藏开关降低。

实现提交9ce3af4a，UI111、浏览器7项、定向Rust62项通过；[完整Linux质量门](https://github.com/2ue/kiro.rs/actions/runs/47033120747)双TLS/真实存储/release全部成功。详情见[证据](../../../../../feature/evidence/forced-thinking-defaults-20261203/README.md)。

2026-12-03高优先级发布：先将forced默认设为跟随并发布，再在main实现按模型选择强制开启/强制关闭/跟随，最后合并回forced；本轮不提前扩展通用三态。证据见[默认跟随发布](../../../../../feature/evidence/forced-follow-release-20261203/README.md)。

最终发布：[forced-v0.0.288证据](../../../../../feature/evidence/forced-follow-release-20261203/README.md)。两种TLS各3447项、负载工具各31、时序10、UI112与浏览器7项通过，双架构镜像及版本冒烟通过。
