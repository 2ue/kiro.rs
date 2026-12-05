# G7 已完成本地门禁归档复核

**结论：默认与无默认特性两套完整Rust门禁、timing及定向回归均通过；335项最终源码哈希零漂移。** 本轮只读核验已有日志3966项，没有运行Cargo、服务、客户端、数据库或网络。

| 门禁 | 通过 | 失败 | 忽略 | 秒 |
|---|---:|---:|---:|---:|
| default | 1683 | 0 | 13 | 1184.64 |
| noDefault | 1683 | 0 | 13 | 1635.87 |
| timing | 8 | 0 | 0 | 97.29 |
| gemini | 178 | 0 | 0 | 32.82 |
| deadlinePure | 2 | 0 | 0 | 0.00 |
| deadline-final-recheck.log | 1 | 0 | 0 | 4.73 |
| model-retry-final-recheck.log | 1 | 0 | 0 | 3.01 |
| platform-migration-final-recheck.log | 1 | 0 | 0 | 5.78 |
| dashboard-migration-final-recheck.log | 1 | 0 | 0 | 5.91 |

两套完整日志逐测试解析后的1696项名称和结果完全一致，包含1683通过及13忽略；should-panic标记与迁移测试的多行stdout也纳入真实计数，未只依赖末尾summary。原首败四项均在精确单项复测和两套完整运行中为ok。timing单独8/8通过，不能把完整门禁13项ignored写成13项全部另跑。

Clippy最终549项warning，低于既有573基线且无新增分类超标；不称零warning。no-default check与build均完整Finished；fmt和diff日志为空，静态模块依赖及协议字面量各0违规，loadtest纯测试15/15。`run-final-local-gates.sh`启用set -euo pipefail，完成标记只在所有命令及最后源码核验成功后写出；实际`final-local-gates.PASS`为`2026-12-05T02:00:58Z`，stdout为final source freeze matches。

## 最终 deadline 模块位置与历史标记

早期修复manifest记录capacity SHA `e9ff256bc5d6e355907858d35e5b13ce7317b46cac4c685c3098949bc8b6ea64`，其pending字段和hash原样保留。初次Clippy报告items_after_test_module新增1项超标，主线把相同`deadline_tests`模块移到文件末尾；本审计从当时冻结diff重建新增模块，并与当前尾部模块逐字节比较，确认两个测试及全部断言原样保留。最终`source-hashes-final.json`与`final-corrections-source-freeze.json`共同记录capacity SHA `656c2644a5b042c6b2d89ccd6daf7b12163e2aa2a45c1e057ac54aaa466160fb`。这是最终身份，不用新hash重写旧历史标记。

共享deadline真实修复及第二个404原3秒限制均依原测试验收；404现在通过不能反推首败从未发生，已有最终日志也不证明它原来的具体根因。单项model retry总耗时3.01秒包含夹具setup，不代表其外层3秒timeout内部已超时。

PG夹具修复保持原诊断与早期冻结文档；正式迁移SQL未变，两项旧schema/view依赖回归在最终精确测试和双全套中通过。最初文档中的未编译/待动态字段是历史阶段，本报告及完成日志提供后续闭环。

B15仍为42PASS/2FAIL；B2/B16已完成结果另见其审计。full/defaults/quick还在运行或排队，当前归档只选择已经完成的显式资产，不能归为G7全部验收完成。

| 原证据 | 字节 | SHA256 |
|---|---:|---|
| `full-default-final.log` | 212268 | `d5ed78c43b1ed80cfdcbc7edd49e842dc53cbfff56203e591347dd42cd07d1e8` |
| `full-no-default-final.log` | 212368 | `eaae1bf05764fd0ec377eaefae858580dff237d8eb93fea0df8eb219dc3914bb` |
| `timing-final.log` | 19080 | `238e5d371453e9b420944e8d6fff5b8b0cf35c2e6f2c21595a4d251278d386bb` |
| `gemini-final-targeted.log` | 38391 | `6ca04926cabf452381ff183f5058e6981fa8741477f3cb313a26cdf0c56ff829` |
| `capacity-deadline-final.log` | 18015 | `278d0b09e5c28a9b5fa900f68b03cfb7722da9061a785484332505bafc36adf3` |
| `deadline-final-recheck.log` | 17812 | `20306b1bc4cc65575a947bd645a2d154647983e85676f0abdd9d23810d6574c3` |
| `model-retry-final-recheck.log` | 17821 | `030b95e1cf017a082d5f7536613c2a49c73e1428a56f1bac729987ef1007113e` |
| `platform-migration-final-recheck.log` | 17854 | `eab48ee2e543dd83959c0b965635835fae46813262fddf8e861903c82c89796f` |
| `dashboard-migration-final-recheck.log` | 17812 | `ea02e00f0e07c27e00e4457fa75ce374a0fdd9aa719323906a004b6e2aac52b4` |
| `clippy-final.log` | 359 | `7790b793c8039045ed55b5668698a2c33ae0f83ad73c9942dfb580e5358febc9` |
| `check-no-default-final.log` | 44123 | `8ce4d66fc310368b4a3786ff67c30822d45d3477e56b67613f54816ab8794c89` |
| `build-final.log` | 44123 | `90323255a39c97c9035fae24abdabf56cbe502d2cbbdcbfb34cbb927d17dff3e` |
| `fmt-final.log` | 0 | `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855` |
| `diff-final.log` | 0 | `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855` |
| `module-deps-final.log` | 39 | `c57513c11c5bf0289a2ecb985e81c7c6e02583a7545e51544b6244fd09a0620e` |
| `protocol-literals-final.log` | 38 | `e2c9a45b99454c76aee4dc303c11d7aa83b557c5dc1584884f77c6f18faa002b` |
| `loadtest-final-tests.log` | 1668 | `cb02e5a2dfa27fff88146bef2df4ce813bf7e11866686c67297506adea23b4f9` |
| `run-final-local-gates.sh` | 3579 | `5ab2f128e8c15cb08abab4abb2c9915f98942edd4f5e0b68334d48d2a189fd4c` |
| `final-local-gates.PASS` | 21 | `be90b8f6c7df1cd6204920cd5107287ea81994cbe518b1981b2b0ad464d375b0` |
| `final-local-gates.stdout` | 28 | `4b68784c767cc3474a0efb49afbfb1e27d494b0940d88d1b79b2321f0c871f73` |
| `final-local-gates.stderr` | 286 | `e0c054eee975d62a3d1aba53db700d9fdef3491fdc8cda384f62415e57e51b82` |
| `source-hashes-final.json` | 34932 | `04a7c020cf082c2c2b5ff4e532fc36d923b8609acd5f85b1132d81deb50d8bab` |
| `final-corrections-source-freeze.json` | 592 | `3ba46192f4adb8b982998d21cb40361aae3fd5b6a398554c34d27078c1bde9e2` |
| `failover-first-review-manifest.json` | 829 | `e72f0d2ac3b5a3ab73cd5622898eb7807fd032ea189a9c7fdadaa8ab705a83d1` |
| `failover-first-review.md` | 7571 | `07cde3b9f73cb1090ac839443c1996a1095614ed16454af69a42a8049c87c4bb` |
| `migration-fixture-fix.md` | 1684 | `fa703fe75af2a9f3214b6807095de9e4aa32873483d2f79f379d61aa27b5ba74` |
| `migration-fixture-source-freeze.json` | 795 | `42666442fd08e034c9c12763e01730c7551e14fd1cb78756d7375175e79bdc55` |
| `clippy-items-after-test-module-failure.log` | 585 | `2357dd0bb89f53298c21f49dad45a2565f5aeb4ba90989bc53f8ba3b91b0b482` |
| `capacity-deadline-fix.diff` | 10030 | `15f4b7ae573198641be50e39b0d29d67ca10da282d18d98b998044d28609c89c` |
