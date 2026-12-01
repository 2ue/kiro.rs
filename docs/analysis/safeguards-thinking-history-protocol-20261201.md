# 历史 thinking 协议修复与 safeguards 证据边界

日期：2026-12-01。基线：远端 `main` 的 `e1a29f7f`（0.0.274），独立分支 `fix/safeguards-protocol`。状态：本地实现和局部验证完成，已交统一发布；本文件不表示镜像已发布或生产已升级。

## 已定位的协议问题

`converter/history.rs` 原实现将两种不具备上游原生签名的历史块拼进 assistant 的普通 `content`：缺失/空 `signature` 的 thinking，以及本代理或旧 kirogo 产生的 synthetic signature。拼接结果形如 `<thinking>历史推理</thinking>\n\n可见正文`。这保持 JSON 合法，却把 reasoning 重新分类成可见 assistant 正文。

线上 `discardHistoricalThinking` 不能完整抵消该路径。`payload_guard.rs` 的完整工具续接保护会保留最新 assistant 的全部 thinking；保护依据是 tool_use/tool_result 配对，并不证明 thinking 有上游签名。因此最新受保护工具回合中的 unsigned/synthetic reasoning 仍能进入正文化分支。

合并连续 assistant 的另一条分支会重新识别自己生成的 XML 前缀，并把它当作可信边界绕开最终 transcript 扫描。本次随 XML 生成路径一起删除该豁免，保持原生 reasoning 在结构字段中传递，最终扫描只处理可见正文。

## 本次修改契约

| 输入历史 | 转换结果 |
| --- | --- |
| thinking，缺失/空 signature | 省略该历史 reasoning；保留普通 text 和工具 |
| thinking，本代理当前/旧 marker 或旧 kirogo marker | 省略该历史 reasoning；marker 不作为原生签名使用，不要求与已省略 display 文本匹配 |
| thinking，不透明非 synthetic signature | 沿用原生 `reasoningContent.reasoningText`，text/signature 原样传递 |
| redacted_thinking，data 为 JSON string | 沿用 `reasoningContent.redactedContent`；不解码、不重编码 |
| 当前轮 thinking / output_config | 沿用当前模型的 native reasoning/effort 或现有兼容控制，不因历史修复整体关闭 |
| 普通 text 中出现字面 `<thinking>` | 仍是普通正文；本次不会按字符串删除 XML 示例 |
| thinking-only / tool-only 历史 | 保留 Kiro 要求的非空 content 占位；占位不代表产生了回答 |

工具 ID、输入和 tool_result 配对不变。现有多 native block 单 union 的选择策略不在本次修改范围：不拼接签名、不改写不透明块，也不把尚未实测的数组格式发给上游。连续 assistant 含多个不能无损合并的 native block 仍沿用已有显式错误/历史整形处理。

## 与上游和社区证据的关系

- [ZyphrZero/kiro.rs #167](https://github.com/ZyphrZero/kiro.rs/pull/167) / [v0.9.9](https://github.com/ZyphrZero/kiro.rs/releases/tag/v0.9.9)：历史 reasoning 放结构字段，省略 unsigned/placeholder；该项目发布说明同时保留了真实凭据验证不足的限制。
- [ZyphrZero #158](https://github.com/ZyphrZero/kiro.rs/issues/158)、[#164](https://github.com/ZyphrZero/kiro.rs/issues/164)：普通编码和工具回合出现 safeguards，存在同一转换路径的报告。
- [Stallion-X #9](https://github.com/Stallion-X/kiro.rs/pull/9)：也修 unsigned thinking 正文化，但还改了其它提示词，不能把效果归因到一个变量。
- [ZyphrZero #180](https://github.com/ZyphrZero/kiro.rs/issues/180)：0.9.9 后仍有普通请求 safeguards 报告，说明同一客户端文案可能有多个原因。

本次生产调查已经包含一小时 usage、多类 CONTENT_FILTERED 抓包、无 thinking marker 仍触发 REASONING_EXTRACTION 的反例和模型权限对照。协议修复处理的是可由源码证明的语义误转换；不能据此声称所有 safeguards 均由 thinking 或注入造成。明确 `Your access to this model is restricted` 的账号/型号访问状态归属后续分类与恢复逻辑；本提交不通过账号轮换处理内容拒答。

## 验收矩阵与结果

新增回归覆盖缺失签名、空签名、当前 synthetic marker、旧 kirogo marker；与预转换历史整形开关、完整工具续接、当前轮 disabled/adaptive、ClaudeCode/AnthropicStrict profile 交叉验证。断言最终 Kiro 请求不含私有历史 reasoning、不新增 XML、工具 ID 与结果仍配对、当前轮 effort 保留。

原有 signed/redacted、多 native union、consecutive assistant、transcript reconstructed scan、omitted display 和 native effort 回归继续执行。普通正文的字面 XML 另外验证，避免通过粗暴字符串删除误伤正文。

验证结果：

- converter：202 passed / 0 failed。
- payload_guard：90 passed / 0 failed / 1 ignored。
- signature：4 passed / 0 failed。
- `cargo fmt --check` 和 `cargo check --locked --bin kiro-rs` 通过；debug 候选成功构建。
- release 构建在最终 kiro-rs 编译阶段因独立 worktree 尚无 `ui/dist` 失败；这不是 release 构建通过。统一发布由已构建前端的发布 worktree 完成最终门禁。
- 两组已有 Node source-contract：8 passed / 6 failed。对干净基线 `e1a29f7f` 提取相同源码后复跑，六个失败名称完全相同；是既有 source-window/占位及文件拆分契约漂移，本次未扩大修改范围。
- C1/C2 runtime 未完成。指定实例停机后，Node `spawn` 的子进程卡在 exec 前；尚未导入假凭据，尚未发出 inference。停止卡住的 Node 后恢复了 `/tmp/kiro-empty-billing-final-candidate`，Admin API 返回200、凭据总数0，假上游端口已停止。不能把此轮写成 HTTP/真实 CLI 通过。

测试误差与恢复边界：Node 脚本只把原 DB runtime snapshot 保留在内存，进程中止后无法证明整份逐字还原。可验证的字段恢复为：上游 override 删除；warmup=3；claudeModelsOnly=false；inference attempts=4；credential attempts=0；externalPools.enabled=false。defaultEndpoint 恢复为仓库缺省 `ide`，缺失启动前精确值证据；已向协调代理明确报告该限制。原配置文件未改动，凭据为0，无生产修改。后续脚本必须先把 snapshot 落到权限0600的临时文件，并以 SQL JSON 相等检查恢复。

真实上游账号触发率不能由 fixture 或单元测试证明。指定实例 `127.0.0.1:19023` 与计费发布验证串行使用，不能同时重启争用。

## 发布与 forced-main 边界

本修复不含计费、账号保护、重试配置、版本号或 UI 修改。最新指令要求已完成协议修复合入本轮紧急发布；本提交由发布代理合并到计费候选，统一通过 Quality Gate 并发布，再把 main 合并进 forced-main。后续未完成分类/重试不进入本提交。

forced-main 需要核对相同 converter 是否适用：它的模型/identity/inventory 特色不能被 main 的版本或目录行为覆盖。历史 unsigned/synthetic 不能成为上游 reasoning 凭据，与 forced 模型选择无关；实际合并仍必须比较源文件、解决冲突并运行回归，不能仅凭原理认定适配完成。
