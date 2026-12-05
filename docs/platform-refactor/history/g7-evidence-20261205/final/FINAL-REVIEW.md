# 5804候选最终本地证据总表

**结论：本地可做项已完成；B15 CLI两项失败、G3真实录制、G4官方seed/真实目录、发布条件仍未满足。** 本包只对应5804候选，以先前3629项冻结审计为基础补64项最终增量，不重跑服务或大范围门禁。

候选SHA：`5804e6ca0c50c8da37243895c7785f055e8351f3fd44e071aeff1aa27e719c87`。最终335项source snapshot保持零漂移；源码/测试边界见final-source-hashes。

| 验收项 | 最新结果 | 清理/边界 |
|---|---|---|
| 默认完整 | 1686/0/13，1022.26s | timing测试setup修正前 |
| 无默认完整 | 1686/0/13，1270.37s | timing测试setup修正前 |
| 最终timing | 精确1/1+全套8/8 | 修正后；未声称最终夹具双全套 |
| Clippy/check/build/fmt/static | 549/573及其他通过 | final335source零漂移 |
| 独立B2 h | 六阶段120/120 | cleanup6/6 |
| 完整full i | 38/38，7412.250s | cleanup6/6 |
| defaults l | 8/8，797.799s | cleanup6/6 |
| quick m | 21/21，1895.780s | cleanup6/6 |
| Python/JS SDK j | 各16/16 | SDK总cleanup11/11 |
| Gemini CLI j | 10/12，原两FAIL | Google503后exit0/resultsuccess |
| Claude等长current | 六场PASS | cleanup6/6，精确usage关联 |
| 原比较器 vs旧1.0.19 baseline | 六场全部语义字段一致true | same nativeCLI/mock、旧baseline仅参考 |

quick m人口21唯一、原SUMMARY/JSON及phase verdict通过，5overload按原deadline连续五采样排空。等长Claude真实tools fixtureDir178，与旧baseline相同；真实工具三次totalInputTokens为[392,487,582]，原比较器全部字段一致，无字段删除、输出归一化或mock改动。逐场capture→request_id→usage关联完整；旧k false文件原SHA保留，没有被新true覆盖。

## 最终状态边界

- B15两个Gemini CLI0.36 posterror仍为FAIL；Python/官方JS正确抛503，CLI静默成功。协议兼容不能写成全过。
- G3真实两账号/录制及G4官方seed/真实目录验收没有本地mock替代，相关真实来源仍缺。
- 发布/推送/tag/远程发布门禁未执行，本包供本地提交审阅。
- full i最后观察持久化drop273338；调度38PASS、writer排空不能证明usage零丢失。
- 同候选生产源保持；双完整之后仅ignored恢复测试setup变更，后跑精确/timing全套与Clippy，完整日志及旧timing失败都保留。
- 原先completed-before-pending报告保留当时状态；本最终增量把m与等长Claude从待完成改为实际完成，不追写旧报告。

## 可复制范围

当前目录仅显式选择必要证据，INDEX与manifest给每个source/转换后文件SHA。原门禁日志gzip解压字节核对；runtime原报告保存原字节，SDK/Claude大报告采用标注的结构化摘要。旧baseline只作为1.0.19比较reference明确标记，不混入5804运行验收。server.log只大小/SHA，正文、凭据配置、二进制、依赖、rawcapture不包。

| 证据层 | 审计 |
|---|---|
| 已完成基础快照 | 3629项，SHA `f7dd918041885d865e23ee1db7664373dd90f6d638d68eea305e13ae1cbd367c` |
| quick/Claude最终增量 | 64项，最终335source零漂移 |
| 当前总表 | 本地可做项完成；上列真实/CLI/发布缺口保留 |

## 本次增量原SHA

| 证据 | 字节 | SHA256 |
|---|---:|---|
| `runtime-candidate-final-review.json` | 60877 | `f7dd918041885d865e23ee1db7664373dd90f6d638d68eea305e13ae1cbd367c` |
| `runtime-fix-gates/final-source-hashes.json` | 35903 | `b66ec0383435871e87640868a7061041705f442b9007db015665301a22e63bcd` |
| `runtime/quick-runtime_fix_20261205_m-results/SUMMARY.md` | 7469 | `bae3deb4ee9eff9b07fdaa90ae214d6c7d1865e0eb4d56a048cd273954fed3b7` |
| `runtime/quick-runtime_fix_20261205_m-results/normal.json` | 6975 | `e9dd5ec8b17bb4c0fc1c89496b3bd3678b5602935b79083c51cee2f4c0f43466` |
| `runtime/quick-runtime_fix_20261205_m-results/sudden_burst.json` | 19162 | `69dde3ba86e6e8304b3620a2b32809dac0b347c1bf78670164be9da33a4d6380` |
| `runtime/quick-runtime_fix_20261205_m-results/sustained_overload.json` | 21745 | `461dc04de6ab85c7c02c49ad7aad97880691e1814469c65a92b82112182e0252` |
| `runtime/quick-runtime_fix_20261205_m-results/burst_with_errors_recovering.json` | 25280 | `cf35c6fcddbc216b4b919ee4aac98cb637db1cbe8009f372b4b0042b95285266` |
| `runtime/quick-runtime_fix_20261205_m-results/burst_with_short_outage.json` | 22239 | `f15aa1e0a8ea807128a2bc64fae343223a58c63ee3c73af0d0b4d2b9ad3a9f43` |
| `runtime/quick-runtime_fix_20261205_m-results/burst_with_long_outage.json` | 25348 | `06dfa733497e14fe01b7ef6a88cd0228358ac42be824dda76f06b383694da6a5` |
| `runtime/quick-runtime_fix_20261205_m-results/single_account_failing.json` | 13464 | `49dc306950d17a5d627d6b6077810acfc6f937e2760b637ce64eacb70d09dc08` |
| `runtime/quick-runtime_fix_20261205_m-results/connection_resets.json` | 12700 | `55cb20b21cac91a1f0e7de27ece0c2c8a61b0d6d2fdddaf7909c93f88b5612eb` |
| `runtime/quick-runtime_fix_20261205_m-results/long_stream_burst.json` | 16573 | `d3b28482fa8a60b289dca23f0aaaa2f27a27e958bcfb4668e6c64d83569b38f6` |
| `runtime/quick-runtime_fix_20261205_m-results/mid_stream_resets.json` | 12548 | `7e4900f58b802977169a1454e97108d9da411c652215dd7ac903bad2f4310ccc` |
| `runtime/quick-runtime_fix_20261205_m-results/client_timeouts.json` | 11595 | `944c62b151de4a96dfe973a9206e07c3382649858b115c94f8745a765ec72e8c` |
| `runtime/quick-runtime_fix_20261205_m-results/burst_errors_then_recover.json` | 32239 | `e78447ca1fb1d1c5d58bf750a03d74eb38c1ea7f49d3bcbe9162cd27313210c8` |
| `runtime/quick-runtime_fix_20261205_m-results/burst_errors_never_recover.json` | 47355 | `034ddcb1bd7d769a53c9fd19aba9cbbba558389d2706908d80117dee7d83c270` |
| `runtime/quick-runtime_fix_20261205_m-results/sudden_burst_sustained.json` | 40189 | `7a79ffdd3411fc5a1b156a469c1cdeba415f47c7e7c39af74c76cb8086cc0b23` |
| `runtime/quick-runtime_fix_20261205_m-results/heterogeneous_accounts.json` | 69146 | `e916a6c9f90ba720a4de58b78ed94b3e5f55b9ce4636b40e7a012dbbcf102be3` |
| `runtime/quick-runtime_fix_20261205_m-results/accounts_suspended_then_restored.json` | 63004 | `56f71b86fc9bc409346eaccdce7265c522fca49b336ad1ff130a5f73485e1bec` |
| `runtime/quick-runtime_fix_20261205_m-results/steady_ok.json` | 98986 | `f5a173ad402bb425aedbd8f22eca8b1a8e8a3f650e160827de6f2f7b7fb2e3d6` |
| `runtime/quick-runtime_fix_20261205_m-results/spike_sub2api.json` | 212868 | `b0dba1124a84cea32e3187bc2a3b62bfbeb0ec77027ca24d486987bac9805047` |
| `runtime/quick-runtime_fix_20261205_m-results/storm_5xx.json` | 128658 | `7feac96ec07cbcffba5e73cc2ae186faa963899b8080e01f5fee54e3e64ac910` |
| `runtime/quick-runtime_fix_20261205_m-results/storm_429.json` | 130009 | `9f346c8325c2a3349c68317f9b36621480953dfbf76deec0c8473966528721e0` |
| `runtime/quick-runtime_fix_20261205_m-results/queue_overflow.json` | 132137 | `73bf1698d5be82a5286ad469630cd8bfc72e18f500d041f6d067d22d6ac1350e` |
| `runtime/quick-runtime_fix_20261205_m-results/lifecycle.json` | 738 | `331dcdf8bc3b48715294663ed3f8231d74e3d0be70e0cf62f82f728e7cf8f741` |
| `runtime/claude-runtime-fix-20261205-kkkk/g7-claude-evidence-6q7_87xo/report.json` | 105681 | `ad988e14752da6f8055cce1ad8bd7e2ae029668b9d026128588428cb0f82d809` |
| `runtime/claude-baseline-final-20261205-b/g7-claude-evidence-frchmmyb/report.json` | 104977 | `b421c982e52586cd0ba8500345e6f6ff4c50392eb136642d8363ec0b35a9d9d6` |
| `runtime/claude-runtime-length-matched-comparison-20261205-kkkk.json` | 26330 | `914ffb1daf4091b2f017a229e71303af97efde9c3fed631981d9a003a220f0c9` |
| `runtime/claude-runtime-fix-comparison-20261205-k.json` | 26347 | `d243000853876ac2a8ac95328039a8ee0b59c913ce35ac16fbed77c9987f023b` |
| `runtime-claude-comparison-review.json` | 11214 | `94e83bb67e252e8263091bf97b76ebe769659e1bd198681269dfbf8674d64647` |
