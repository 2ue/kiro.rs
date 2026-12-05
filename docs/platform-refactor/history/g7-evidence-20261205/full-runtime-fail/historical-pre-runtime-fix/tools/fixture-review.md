# 工具测试ready夹具补齐

完整Node工具测试现为 **20 PASS / 0 FAIL / 0 skipped**，实际9809.983209毫秒。原失败日志保留，新成功日志为[loadtest-post-fixture-final-tests.log](loadtest-post-fixture-final-tests.log)。

唯一代码修改在 `scripts/loadtest/acceptance-tools.test.mjs` 的fixture ready响应：补 `globalInFlight:0` 与 `pendingRedisReleases:0`。原响应缺这两项，新drain严格拒绝missing字段，导致此前真实probe自测到原90秒截止。此次没有改变旧断言，也没有放宽新drain。除这两字段外，测试文件与HEAD逐字相同。

测试启动了原测试自建的loopback fixture mock，由测试自行关闭清理；未启动产品、PG/Redis、Cargo，也未访问full g资源。Node显式TMPDIR设置为本worktree `target/platform-refactor-validation/g7/tool-fixture-temp`，该目录测试后为空，无/private/tmp产物。精确runtime/tool-tests目录的后续消息到达时本次测试已结束，因此保留实际路径并不重复测试。

此前冻结的15个运行输入、335个源码文件逐项hash零漂移；candidate保持96d8ac0f…1a46b7。正在运行full g输入完全保持。`git diff --check`通过。独立增补冻结见[tool-fixture-fix-freeze.json](tool-fixture-fix-freeze.json)，不覆盖上一份运行输入冻结。
