# G7 full g轮审阅：runtime产品修复前候选

**结论：g轮原始总结果仍FAIL，38项完整，37PASS/1FAIL；20个既有scheduler与17个overload全部PASS，唯一失败为内嵌B2 setup的HTTP500。** 307项只读核对完成，原d失败文件逐份SHA保持，g结果另存。

候选SHA为`96d8ac0fc0b53b1fbbf3e4da556fda650556db5cb8a199a0058d1361ee1a46b7`。**所有96d8候选结果均属于正在实施的runtime worker-lock产品修复前身份，不能当作当前修改源码的最终验收。** 旧Rust全套、SDK/CLI、B2/B16、defaults/quick及full d/g历史结论均只在各自当时身份下有效。源码快照现已发现`src/config/runtime.rs`与原335文件freeze不同；此后它还会变化，本报告不追写当前hash为最终hash。

| 类别 | 场景数 | 原PASS | 原FAIL |
|---|---:|---:|---:|
| Scheduler | 21 | 20 | 1 |
| Overload | 17 | 17 | 0 |
| 合计 | 38 | 37 | 1 |

full g持续7375.042694秒、exit1、cleanup6/6。原SUMMARY总FAIL与各JSON逐项匹配，未修改原文。

## B2唯一失败与还原证据

失败操作为`setup/configure_runtime`、`PUT /api/admin/config/runtime`、HTTP500；工具deadline30000ms，实际5013.763542ms，errorName=Error。它是服务返回错误，不是工具耗尽30秒。B2没有进入业务测量，phase0/request0；随后runtime恢复PUT200，原10账号active ID及enabled对称还原，missing/unexpected/duplicate均无，partitionDrain/restored均true。管理phase/step/method/path/目标/状态与耗时均来自报告`managementOperations`，不含body或凭据。产品根因与修补由主线代理处理，此审计不重复诊断。

## 17个overload真实排空

每场`requiredSamples>=5`、连续空样本>=5、`completedWithinDeadline=true`。保留timeline尾5条都在原drain开始以后且完成于原截止以内，ready200、open/client/queue/global/pending/upstream均0，最后样本完成时间等于drainEvidence达标时间；最终accountsSummary inflight/global/queue与unfinished也均0。原checker及deadline未在审计中改动或执行。

timeline本身未保存mockReady字段，mock200由实际drain状态器和drainEvidence声明，本审计不声称从不存在的raw字段独立还原mock响应。原d的queue/square/spike失败保留，g三项各自通过证据如下。

| 场景 | 连续空样本 | drain预算秒 | 达标耗时秒 | 原verdict |
|---|---:|---:|---:|---|
| steady_ok | 5 | 90.000 | 9.970 | PASS |
| spike_sub2api | 5 | 90.000 | 10.485 | PASS |
| storm_5xx | 5 | 90.000 | 9.415 | PASS |
| storm_429 | 5 | 90.000 | 9.720 | PASS |
| queue_overflow | 5 | 90.000 | 9.382 | PASS |
| sustained_sub2api | 5 | 90.000 | 12.723 | PASS |
| long_spike | 5 | 90.000 | 48.780 | PASS |
| square_sub2api | 5 | 90.000 | 8.521 | PASS |
| storm_reset | 5 | 90.000 | 9.338 | PASS |
| storm_midstream | 5 | 90.000 | 9.576 | PASS |
| spike_with_errors | 5 | 90.000 | 9.120 | PASS |
| slow_wave | 5 | 90.000 | 12.315 | PASS |
| slow_accounts_spike | 5 | 90.000 | 13.759 | PASS |
| spike_impatient | 5 | 90.000 | 13.442 | PASS |
| long_overload | 5 | 90.000 | 14.013 | PASS |
| pool_hang | 5 | 200.000 | 15.555 | PASS |
| pool_trickle | 5 | 120.000 | 10.687 | PASS |

## Usage持久化仍存在丢弃

observer697行，696有效，最后1行ready/writer均URLError；有效时间从`2026-12-05T05:07:15.933340+00:00`到`2026-12-05T07:03:45.220871+00:00`。首样droppedPersist0，最后274974，backpressuredPersist同274974；writer queue满65次，accepted-finished最大4160。最后accepted=finished114019、queueAvailable4096，表示该样本时已接受队列排空，不能消除已丢弃274974。有效样本runtimeLag峰值4992ms，有1条queued=null保留为不可用遥测。

调度17/17不能写成usage零丢失。droppedPersist与内部拒绝采样计数不同；聚合数据无法判定具体哪些billable或unbillable记录丢失。observer晚于full开始，末条连接错误与最终事务完整性不作推断。

## 工具与夹具证据

工具 lifecycle 修复冻结保留原checker、原profile、原deadline；新增五连续postdrain和B2管理phase/path证据。夹具后来补global/pending字段，原assert不变，完整工具测试20PASS/0FAIL/0skip，9809.983209ms。先前19PASS/1FAIL日志原样保留。工具运行输入逐项匹配`full-recheck-tool-source-hashes.json`；该输入身份与产品修复前candidate一致。旧freeze中source零漂移描述属于当时，不用它声称当前源码仍零漂移。

## 原证据SHA

| 证据 | 字节 | SHA256 |
|---|---:|---|
| `runtime/full-final_20261205_g-results/SUMMARY.md` | 15486 | `7ead1c07f826b2326ce1328253276006da41e052e5e90a38daf78f6e4e8ad3b9` |
| `runtime/full-final_20261205_g-results/normal.json` | 8351 | `9fcc172aec27a407df29a2911229450dfc5db7205aa991cdf518212530398848` |
| `runtime/full-final_20261205_g-results/sudden_burst.json` | 22864 | `020f85908f9e4598dd04580fd62d21940eed38f33aad8fc0f542a87df7f77404` |
| `runtime/full-final_20261205_g-results/sustained_overload.json` | 27786 | `602dc2c6d6718987fb9c3cd1bf890165b6eb06799f8045586186bfb29b36d854` |
| `runtime/full-final_20261205_g-results/burst_with_errors_recovering.json` | 29074 | `b61e95aff4f4fb78bfb87b15e03667e23555208438679ae5e70a16c732127250` |
| `runtime/full-final_20261205_g-results/burst_with_short_outage.json` | 24722 | `91fc60631f4607012cdd00292ed35e36ae0afbc8359bdf1582224d07a8ca7d58` |
| `runtime/full-final_20261205_g-results/burst_with_long_outage.json` | 31560 | `409bfe2e71df82ec66a89df4249aa77f5fa1992206f258a764b1b66e34d573e9` |
| `runtime/full-final_20261205_g-results/single_account_failing.json` | 16284 | `a7936a793a8be988c1a5ce37ac39d92811fb9e4d51f4418d589445919a98d803` |
| `runtime/full-final_20261205_g-results/connection_resets.json` | 14585 | `d68b705d56942f09a8c82d5ed18538b6f98d4c66fe52b220aa8ce494690d7b26` |
| `runtime/full-final_20261205_g-results/long_stream_burst.json` | 20319 | `233d99a4272ba86be1aa012992ea7991e7bafa4cecf5aeb4114f0d632e4b8ec4` |
| `runtime/full-final_20261205_g-results/mid_stream_resets.json` | 14913 | `9a7c80085a6b1866242866453c93cca7d77cb3db76f121734c267efc5937270f` |
| `runtime/full-final_20261205_g-results/client_timeouts.json` | 13029 | `a7b3c178dc137dd54ffa3aa60814fc8b206b30806e4d394581ba2dc4ab09d4bc` |
| `runtime/full-final_20261205_g-results/burst_errors_then_recover.json` | 42514 | `02223e3c5230fb44384707c6a7e4daf8111c869bfc391cb618ab0c970e5adf12` |
| `runtime/full-final_20261205_g-results/burst_errors_never_recover.json` | 68340 | `d95f133620a7b2455e163567aa6a1a6e9cfe645b95de3eae0ff84fcfec0acc93` |
| `runtime/full-final_20261205_g-results/sudden_burst_sustained.json` | 51419 | `e180380c857f71026b18912548517ea942c2ed707bc5e1db2fa647dea9d8e665` |
| `runtime/full-final_20261205_g-results/heterogeneous_accounts.json` | 67760 | `279124d833a0d29fb04273fac9081ff82406bc1a0755575e1167f0ed40e135dc` |
| `runtime/full-final_20261205_g-results/accounts_suspended_then_restored.json` | 62082 | `ee73a876e04cbc8153050982399868a61c2ebe31d6f8e050f4f00f15f07d7f58` |
| `runtime/full-final_20261205_g-results/long_streams_hold_slots.json` | 57847 | `e2b0c24381f165a319b301ffea4fa66ec651ef958f792c034f460077f2db6ac9` |
| `runtime/full-final_20261205_g-results/long_stream_sessions.json` | 379214 | `92a1efbc639a1e1e020cc8d4df530ab4ff77401d2b602c56e64fd760cf60d137` |
| `runtime/full-final_20261205_g-results/mixed_chaos_soak.json` | 317013 | `80ea379735481faaf9698e069e4efc9d7d51834a7c8b202e55f1e0c9718ce847` |
| `runtime/full-final_20261205_g-results/everything_at_once.json` | 255537 | `ba978aaed92c09fb15fd0643bf6779135150155c85327d0da39f5ee85ab227dc` |
| `runtime/full-final_20261205_g-results/mixed_platform_isolation.json` | 23439 | `4659bca8f2e6adbcdbda20c19c1ca9841a3aff10564702d6930c3f2e59b6d39a` |
| `runtime/full-final_20261205_g-results/steady_ok.json` | 96781 | `9ff035527ffdbb9a5291119c7f69f596967151f1a5bfcfe5f4f2259ba6c8f792` |
| `runtime/full-final_20261205_g-results/spike_sub2api.json` | 198575 | `c5f2a8d3b30cf8059c6245d6de8a095ca276f90bec3dd5c65dd112af53808ccc` |
| `runtime/full-final_20261205_g-results/storm_5xx.json` | 124540 | `159df1dbb4e4718175b0da49c6a245048eddafabce3f4bd1d6f0ec49457d27fd` |
| `runtime/full-final_20261205_g-results/storm_429.json` | 123569 | `56e6538b2a3f3512d6cc496d7dc682c8e222901cb98348aab61aed9a6c0e4827` |
| `runtime/full-final_20261205_g-results/queue_overflow.json` | 124129 | `f4898673034fe2c1450deb7d312b7eec415c7a80a6d771927e19d17a22a52409` |
| `runtime/full-final_20261205_g-results/sustained_sub2api.json` | 323420 | `eb27cc168153f6724d50d3b5ccb5ee363d1b749960cf0782080bd9f333350ab8` |
| `runtime/full-final_20261205_g-results/long_spike.json` | 288346 | `75e851cb4930ab029d2cb96f71cc89971818a80368c51afa7759e63d03f872f9` |
| `runtime/full-final_20261205_g-results/square_sub2api.json` | 217537 | `6d367735d2dc48c016deabc9e807274910f8b26fd40159862a64b43f88ec0036` |
| `runtime/full-final_20261205_g-results/storm_reset.json` | 125702 | `fc79fad864c3110734196bc500e7060e6b551ed87917a8c8e40f1571006132f6` |
| `runtime/full-final_20261205_g-results/storm_midstream.json` | 128502 | `2e2c9cfa740a982739890e1a00a666af70f00425f0299321c37312becc59fb80` |
| `runtime/full-final_20261205_g-results/spike_with_errors.json` | 166585 | `fc7bd83db8baa5ec1c5c98a803c6948c667ff3a5275db1fb956b160e269af507` |
| `runtime/full-final_20261205_g-results/slow_wave.json` | 130592 | `c534c15b63bca72c40b68e1e7eec0c69d05d58468ccdec8d586fcc817d1763b5` |
| `runtime/full-final_20261205_g-results/slow_accounts_spike.json` | 87386 | `b352ef5e16c5b7fa95fdc863fbc09399c939afc6f883de6cfe3612e8f4e30310` |
| `runtime/full-final_20261205_g-results/spike_impatient.json` | 78079 | `5bdbcc16337cc1f82a9a9692d0b0808aedf2f76f9d34f527240b2ffaaf5e7585` |
| `runtime/full-final_20261205_g-results/long_overload.json` | 195563 | `9a0e8b3f34251c9da7c4dfb05d2ee75c1953cd04100baf84817c4699f60ac005` |
| `runtime/full-final_20261205_g-results/pool_hang.json` | 158336 | `6920bf2f82a7d1dc31d37390f688001e46cbe0131f75e128e17106caef25c42a` |
| `runtime/full-final_20261205_g-results/pool_trickle.json` | 112873 | `d67b820a8e77c3636ea466ed53e260236753134ecf4c4a53cdd2ce11ed3a84e2` |
| `runtime/full-final_20261205_g-results/lifecycle.json` | 714 | `3734d435f033ef268c9f709a0688154b1a070028d0478fad446e68210dc296a3` |
| `runtime/full-final_20261205_g-results/overload-verdict.log` | 966 | `478c27b560db3ed73e1124ed1fd418b2c0f12a855aea77a8e0fcca3c3a1d0d53` |
| `runtime/full-final_20261205_g-results/usage-observations.jsonl` | 737563 | `778d91ed7723881039c4dd15ad109a314b153aa4b888e6b9115de7cd22d33610` |
| `source-hashes-final.json` | 34932 | `04a7c020cf082c2c2b5ff4e532fc36d923b8609acd5f85b1132d81deb50d8bab` |
| `tool-lifecycle-fix-freeze.json` | 7243 | `b55f0f787cb8f3575cd2459dcbb661ad3ffc58c411bf2a129ba61cc102fcaf19` |
| `tool-fixture-fix-freeze.json` | 2094 | `d97527978e6da7bc0fdb8fdb17040183288a42e554b281b7ebab3ac08a65be06` |
| `tool-lifecycle-final-identities.json` | 839 | `209ab60cfda77b4b42c3f980a0ec399fea834f8c24c3f2ca05983823fa302425` |
| `full-recheck-tool-source-hashes.json` | 2994 | `3b333163007606234ac1c71367331f0c304a53103f165363fe0132732f9da41d` |
| `loadtest-post-fixture-final-tests.log` | 2205 | `777539d2fa912c65683d42ca4583138d69551d6ad622f8104560a506194079a6` |
| `loadtest-post-lifecycle-tests.log` | 3047 | `4157b0e024e7b34c4f30e5e266295181e71729aec31b51e3ab62426ed0f270e9` |
| `tool-lifecycle-fix-review.md` | 3022 | `8aaba6e40648a11fbe492cb9cc8c6fada9ca0cedec46bcac3ce64a0628df1bb2` |
| `tool-fixture-fix-review.md` | 1341 | `b5b97c228e41fec0d1d7fb881204bf6d3ab20b621533a85b3e06541291dfaa26` |
| `scripts/loadtest/lib/overload-drain.mjs` | 904 | `f5788c5d6ea7f4a5253f695f288e2ed9ca8ddb0b9842f0cd16c095cf65bffb39` |
| `scripts/loadtest/lib/b2-management.mjs` | 2520 | `f8c5104fd676c3911631b1787e040e57f5ac1f0238290328c3dd9e3e23d9e1f0` |
| `scripts/loadtest/overload-probe.mjs` | 27952 | `89788a4f09998cab18345795bc6b36d4fe7be0ec0be461a3b495b7c6a4d7eadd` |
| `runtime/full-final_20261205_g-results/server.log` | 141873406 | `de47d1ffec30527696bb928ffc2c4fc214491e19942a697db3cdd81af9fe1a44` |
| `full-final-review.json` | 63428 | `b854b434c5614768fae925b8e9b81ee42051744385fdf8b2b89d3c898bf77a9d` |
