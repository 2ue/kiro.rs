# B2 mixed失败鉴权诊断与工具最小修正

结论：`mixed-final_20261205_b-results` 的`gemini_slot_held`不是账号容量或mock控制失败，确定是工具发送了Gemini不接受的下游鉴权头。原FAIL保留，不修改报告或门槛。

原始JSON最后请求marker `B2_3427594565ae4574_gemini_claude_held_0`：HTTP401、1.236708ms、requestId `req_01PwisWBN72n5UPdDLDpyXyv`。10秒内每个held观测Gemini global/queue/account/active/held均0；最终upstreamArrivals没有任何Gemini。Claude warmup/baseline均正常，故不是通用request key错误、service不可达、mock端口问题或PG/Redis不可用。

`mixed-platform-isolation.mjs`原send只带`x-api-key`；Gemini `ingress.rs` 与07§2只接受`x-goog-api-key`、Authorization Bearer、query key。这次路径直接属于Gemini，401发生于鉴权、尚未进入选号/模型过滤/上游映射，不能归因为model listed或supportedModels。临时账号、route开关、capacity已由setup及状态契约检查，held请求没有触达它们；此修正不需要变更账号/模型或生产源码。

最小修复仅工具：导出纯 `b2RequestHeaders`，Gemini使用`x-goog-api-key`、Claude保`x-api-key`，并验证已知平台；send调用该helper。添加纯测试核两个请求头不混用、UTF8 body Content-Length正确、unknown平台拒绝。原真实饱和证据、3连续样本、100ms采样、10秒观测、20请求、成功率0.99、p95×2+150ms与恢复/六清理oracle全部保持。

Node语法/diff检查通过，8项纯工具测试通过，日志 `b2-auth-fixture-tests.log`。未运行任何服务/Cargo/PG/Redis，不操作正在运行默认全套的schema/Redis15。主会按新脚本独立重跑B2以判断真实隔离行为；本修正不把原FAIL升级为PASS。

机器可查诊断与脚本SHA见 `b2-auth-fixture-diagnosis.json`。
