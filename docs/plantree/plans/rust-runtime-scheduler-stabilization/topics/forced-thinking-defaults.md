# forced 分支默认思考与显示

状态：实现与完整Linux质量门通过，真实账号验证待实例选择，2026-12-03。仅forced-main；接在已发布forced-v0.0.287之后，不改已发布标签。

用户要求：强制映射到Haiku时默认开启思考，可配置；希望可见thinking输出，并授权用项目根目录FREE账号样本导入多个验证。根目录账号包含235条KIRO FREE（210 social、10 idc、15 api_key）；只读身份统计，不复制密钥到证据。

已核实：实际默认目标是Haiku4.5，支持extended thinking；当前外显模型规格决定是否自动开启，部分外显型号默认omitted。forceHideThinking=false，extractThinking=true。官方参考：https://platform.claude.com/docs/en/build-with-claude/extended-thinking 。

执行合同：

- `forcedModelMapping.defaultThinkingEnabled=true`：强制映射生效时，客户端没传thinking也默认开启。关闭此开关恢复外显模型的原默认规则。
- `forcedModelMapping.defaultThinkingDisplay=summarized`，可选summarized/omitted/model；只补未指定的display。model恢复外显型号原默认。
- 客户端显式thinking/display按原有协议处理，`forceHideThinking=true`始终覆盖可见文本。设置仅作用于本地强制映射，普通main与外部号池保持原合同。
- 对Haiku4.5的adaptive/effort沿用enabled+长度兼容转换；可见输出要求沿用可控thinking输出策略，不能把标签生成等同于上游完整内部推理证明。
- UI在“运行→强制模型收敛”配置两项，说明客户端/服务端优先级；旧配置缺字段采用新默认，可恢复旧行为。
- 验证：新旧默认、显式关闭、显式隐藏、强制隐藏最高优先级、模型与路由范围、真实配置持久化、UI保存/刷新；真实账号只在指定项目实例验证，限制请求量，保存脱敏结果。
- 当前19023由同一GitHub项目的另一checkout会话持有；真实验证前核实实例归属、当前占用、备份和恢复路径，不新开并行服务。

回滚：关闭defaultThinkingEnabled并把defaultThinkingDisplay设为model；完全隐藏由forceHideThinking控制。默认启用会增加上游思考token、延迟，实际成本不以隐藏开关降低。

实现提交9ce3af4a，UI111、浏览器7项、定向Rust62项通过；[完整Linux质量门](https://github.com/2ue/kiro.rs/actions/runs/47033120747)双TLS/真实存储/release全部成功。详情见[证据](../../../../../feature/evidence/forced-thinking-defaults-20261203/README.md)。
