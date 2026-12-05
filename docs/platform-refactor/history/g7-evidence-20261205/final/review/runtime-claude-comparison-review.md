# Runtime修复候选 Claude 比较差异复核

**结论：原comparator=false必须保留；差异可由tool_use.input中的真实owned父路径长度精确解释，未发现计费或终端usage差异。** 本轮35项纯文件核验，不改comparator、mock、runner或报告字段，不启动服务/CLI/Cargo。

原比较绑定baseline b与current k精确SHA。五个场景所有比较字段一致，tools仅proxy_usage第2/3行totalInputTokens分别487→486、582→580；其余endpoint、status、source、compat/billable、output/cache及终端usage逐字段相等。两版各六场PASS、各清理6/6，同native CLI2.1.280/SHA、同mock SHA。

## 精确差异来源

产品的本地输入估算不是BPE。`src/common/tokens.rs`对本例ASCII按字符数/4，再在小于100区间乘1.5，转u64截断；`platform/claude/tokens.rs`把assistant tool_use.input序列化后纳入估算。tool name和id另外计数，真实tool_result也计入。dispatch record将本地request_input_tokens保留为totalInputTokens；成功返回的compat/billable则来自upstream usage。

| 报告 | fixtureDir字符 | file_path字符 | input JSON字符 | JSON本地估算 | 三次totalInputTokens |
|---|---:|---:|---:|---:|---|
| baseline_b | 178 | 189 | 205 | 76 | [392, 487, 582] |
| current_b | 177 | 188 | 204 | 76 | [392, 487, 582] |
| runtime_current_k | 175 | 186 | 202 | 75 | [392, 486, 580] |

旧baseline的JSON205字符，floor(205/4×1.5)=76；旧current204也为76；新k202为75。每轮新增一项tool_use.input，恰好少1，故首请求392不变，第二/三次累计少1/2。两轮pair增量分别95和94，扣掉tool_use input/name/id后每轮其余贡献均12。无需猜测随机分词或反复重跑。

随机owned后缀固定8ASCII、marker固定32hex，它们的字符身份在这个长度估算器中不影响数值。触发差异的是父runtime目录名长度：旧baseline32ASCII，新k29ASCII。

## 固定文件与真实Read回传边界

不变runner为tool-1.txt写`A13_TOOL_ONE\n`、tool-2.txt写`A13_TOOL_TWO\n`，各12UTF-8字节。mock发绝对file_path且严格检查ID/Read/path和成功tool_result marker，三轮真实trace pairs=0/1/2与CLI两个Read吻合。原archive里的runner、mock、comparator SHA与当前文件均相同。

原fixture和raw capture已经清理，因此不能声称重新读取了原文件字节或完整tool_result。固定文件内容由不变runner源码重建；mock只验证完整result中含预期marker，不是整个result字节相同。已知path字段足以精确解释本次差1/2，报告没有把“其余贡献12”伪装成完整原请求重建。

## 保持oracle不变的确定可比重跑

主线使用新候选，现有六场runner参数中runtime_root取：

```text
/Users/yuanfeijie/Desktop/procode/2ue_kiro.rs-platform-refactor/target/platform-refactor-validation/g7/runtime/claude-runtime-fix-20261205-kkkk
```

该目录名32ASCII，完整父路径143字符；mkdtemp生成`g7-claude-owned-<8ASCII>`后，tools fixtureDir178、file_path189、input JSON205，与旧baseline相同，预计JSON估算76、tools totalInputTokens恢复[392,487,582]。只变owned父目录命名，不变真实Read、mock内容、断言、comparator字段或输出。

主线真实完成六场与清理后，使用原comparator与原baseline比较，并保存到新的comparison路径。k原false报告与本诊断保持。该计划是确定输入长度匹配，不是对报告归一化，也不需要随机循环。最终是否一致仍由真实新报告决定。

## 原证据SHA

| 证据 | 字节 | SHA256 |
|---|---:|---|
| `runtime/claude-baseline-final-20261205-b/g7-claude-evidence-frchmmyb/report.json` | 104977 | `b421c982e52586cd0ba8500345e6f6ff4c50392eb136642d8363ec0b35a9d9d6` |
| `runtime/claude-current-final-20261205-b/g7-claude-evidence-bwxdk22g/report.json` | 106375 | `3561ff14819a222eb5554fb0cf55a8105cccc82282beb0588f8e67b83012d137` |
| `runtime/claude-runtime-fix-20261205-k/g7-claude-evidence-otc_e5tz/report.json` | 105565 | `a5c2290de8d762ebea57db679ac0470582bea2df26b5d0f5a3d3cdf5a66bb005` |
| `runtime/claude-runtime-fix-comparison-20261205-k.json` | 26347 | `d243000853876ac2a8ac95328039a8ee0b59c913ce35ac16fbed77c9987f023b` |
| `claude/tools/run_cli_matrix.py` | 16583 | `b6b02036c73f30f436c1c6ec8a0c51ad77c3ed542054272064de7b6c7a85c66b` |
| `claude/tools/cli-controlled-upstream.mjs` | 7890 | `506d3370b9e65518a9a7dba71f6331e77205247e16ce15300637cb7fc2255744` |
| `claude/tools/compare_reports.py` | 6059 | `1268ba5544d8ab9a3873404a4dc0927455cd987f0a385cef16d5144443e228fd` |
| `claude/tools/run_owned_instance.py` | 37245 | `e1cc43b8de52578d87350bde7ce0e4178ea2d65c7bfacd60aa403372004bf84e` |
| `src/common/tokens.rs` | 8209 | `376e0187ed2d3b2758eec6130f709ac7c2c1bccf98ffb3058db666a93ecffab6` |
| `src/platform/claude/tokens.rs` | 12109 | `d234b0c8f7fb07a228a703c37b53251c92f01410ab578e10ee4f7ce2bbf608d3` |
| `src/dispatch/record.rs` | 38841 | `5742026a056dc96720565d67d1336a4e60113f37404af74a09002e149dcd1c27` |
| `src/platform/claude/request_cache.rs` | 22682 | `70c7a35f6cd36c334d1d87089f66dddedd1cfc5d74de50d818c21b4d0fb9bb1f` |
| `archive-completed-before-full-with-marker-20261205/manifest.json` | 42682 | `ffe49ca13f6b9379751eb89558a690c111cea292641e346f634f87c0b5c0aeaa` |
