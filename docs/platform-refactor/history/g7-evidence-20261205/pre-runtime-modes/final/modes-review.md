# G7 defaults / quick 完成轮只读复核

**结论：defaults8/8、quick21/21原始场景全部PASS，两轮exit0且各cleanup6/6；原full仍保留FAIL。** 本轮只读189项文件核验，不启动二进制、Cargo、服务、数据库、客户端或网络。

| 模式 | 场景数 | PASS | FAIL | 秒 | 清理 |
|---|---:|---:|---:|---:|---|
| defaults | 8 | 8 | 0 | 784.771 | 6/6 |
| quick | 21 | 21 | 0 | 1832.783 | 6/6 |

两轮完整JSON人口分别为8场/21场加各自lifecycle，无缺项或多项。原SUMMARY逐项PASS与各JSON一致，scheduler逐phase原verdict/状态人口核对，quick的5个overload最终inflight/queue/unfinished均0、尾5条queue均0、无account并发/RPM超限。所有场景start/end均有存活与资源采样。

两轮都使用冻结候选`96d8ac0fc0b53b1fbbf3e4da556fda650556db5cb8a199a0058d1361ee1a46b7`。本审计只读取现有二进制流式重算SHA，核对候选记录及两份lifecycle；没有启动或打包二进制。`source-hashes-final.json`的335项产品源码仍零漂移。defaults runner明确USE_CODE_DEFAULTS=1；本审计核其保留mode/报告，没有重新请求管理API读取配置。

## quick queue_overflow 与原 full 分别保留

| 轮次 | 原verdict | 最终inflight | queue | unfinished | 尾5条queue |
|---|---|---:|---:|---:|---|
| 原full d | FAIL | 39 | 8 | 266 | 8,8,8,8,8 |
| quick f | PASS | 0 | 0 | 0 | 0,0,0,0,0 |

quick复核通过仅是该独立运行的结果。原full的34PASS/4FAIL、usage丢弃证据与exit1未覆盖或改判。两mode报告没有提供独立完整的usage持久化证据，不能由场景PASS推导usage无丢失。工具将补采五个postdrain样本及管理请求phase/path，后续full重跑应使用新目录与身份，不能覆盖原full。

## 逐场原verdict

| 模式 | 场景 | 类别 | 阶段数 | 原verdict |
|---|---|---|---:|---|
| defaults | normal | scheduler | 1 | PASS |
| defaults | sudden_burst | scheduler | 3 | PASS |
| defaults | sustained_overload | scheduler | 2 | PASS |
| defaults | burst_with_errors_recovering | scheduler | 4 | PASS |
| defaults | heterogeneous_accounts | scheduler | 4 | PASS |
| defaults | long_streams_hold_slots | scheduler | 3 | PASS |
| defaults | mid_stream_resets | scheduler | 2 | PASS |
| defaults | sudden_burst_sustained | scheduler | 3 | PASS |
| quick | normal | scheduler | 1 | PASS |
| quick | sudden_burst | scheduler | 3 | PASS |
| quick | sustained_overload | scheduler | 2 | PASS |
| quick | burst_with_errors_recovering | scheduler | 4 | PASS |
| quick | burst_with_short_outage | scheduler | 4 | PASS |
| quick | burst_with_long_outage | scheduler | 3 | PASS |
| quick | single_account_failing | scheduler | 2 | PASS |
| quick | connection_resets | scheduler | 2 | PASS |
| quick | long_stream_burst | scheduler | 2 | PASS |
| quick | mid_stream_resets | scheduler | 2 | PASS |
| quick | client_timeouts | scheduler | 2 | PASS |
| quick | burst_errors_then_recover | scheduler | 4 | PASS |
| quick | burst_errors_never_recover | scheduler | 3 | PASS |
| quick | sudden_burst_sustained | scheduler | 3 | PASS |
| quick | heterogeneous_accounts | scheduler | 4 | PASS |
| quick | accounts_suspended_then_restored | scheduler | 4 | PASS |
| quick | steady_ok | overload | 2 | PASS |
| quick | spike_sub2api | overload | 4 | PASS |
| quick | storm_5xx | overload | 4 | PASS |
| quick | storm_429 | overload | 4 | PASS |
| quick | queue_overflow | overload | 4 | PASS |

归档以原SUMMARY、各场JSON及lifecycle的原始字节gzip保存，固定原SHA并在解压后核对。原始JSON只有在递归凭据脱敏器确认不会改变任何结构值时才允许使用该格式；含凭据原日志不纳入。

## 原证据SHA

| 证据 | 字节 | SHA256 |
|---|---:|---|
| `candidate/sha256.txt` | 191 | `cd5005af3440b0719646ab6cf361a3cec7a8e8fbc35a9377ddb57f9fd792c985` |
| `source-hashes-final.json` | 34932 | `04a7c020cf082c2c2b5ff4e532fc36d923b8609acd5f85b1132d81deb50d8bab` |
| `scripts/loadtest/run-acceptance-matrix.sh` | 5665 | `81a3453ee3778f71d95d988a97bad9a631d8465d8fac8d8685d8cf6c03bf2743` |
| `runtime/defaults-final_20261205_e-results/SUMMARY.md` | 2714 | `c3074691bec3a1760bed5e58fd4f3eded57e3a89fbcd2b85bffc53042d926095` |
| `runtime/defaults-final_20261205_e-results/lifecycle.json` | 721 | `928b4ed3a61ca0f2a61a801e2cc7aba742b71d1f2a7bb938e2a05e5dce7462ca` |
| `runtime/defaults-final_20261205_e-results/normal.json` | 6962 | `769743da025360695515ef57ed441cb5b5d7c684a9ff3dd72aa69f0426edd71b` |
| `runtime/defaults-final_20261205_e-results/sudden_burst.json` | 19172 | `1706cb032a999a217f41bac1ff8b859b93b6ee02ceff00fc65795db194cdca8d` |
| `runtime/defaults-final_20261205_e-results/sustained_overload.json` | 20358 | `92a023f9d7b13243e845d79e393fa51f9db3dfe2b91ab057ee1903626a3375b1` |
| `runtime/defaults-final_20261205_e-results/burst_with_errors_recovering.json` | 21058 | `c1b6eee0023ebce7f286bd62d8bd23714fde9c23514804dc51c5be22c64e8e88` |
| `runtime/defaults-final_20261205_e-results/heterogeneous_accounts.json` | 45093 | `43fcd661c28ef757178ef3ba633d19d8b15c45a1d3f2e678b003d66be90c4315` |
| `runtime/defaults-final_20261205_e-results/long_streams_hold_slots.json` | 39157 | `98ab7bbf653ed8ccbc9a415c95e0476d6da11241a952c0b14770e87a926fdb2c` |
| `runtime/defaults-final_20261205_e-results/mid_stream_resets.json` | 15366 | `b8e80dff4297dfaaeb2dd867d05805774122591e7b1f17948d4ef3e331c6e90a` |
| `runtime/defaults-final_20261205_e-results/sudden_burst_sustained.json` | 54251 | `d7c8ef835eda94600ddeef54bb6ed3f76d594c64a111ceba8c4ec3d3103e5c05` |
| `runtime/quick-final_20261205_f-results/SUMMARY.md` | 7468 | `3053c82859e582b6312965c96b3968f0821d630d0c3a2100ded8d22af6844366` |
| `runtime/quick-final_20261205_f-results/lifecycle.json` | 716 | `f6fc8d718f71f929d76efeb84a01821e76035c7a716209cfa9a89bf87998c6cd` |
| `runtime/quick-final_20261205_f-results/normal.json` | 7873 | `c58612d774cee11d4d34168b8d1814b494b37982809de1ee6d5e6343c8ede344` |
| `runtime/quick-final_20261205_f-results/sudden_burst.json` | 22876 | `503d9f41fef1d7522aa925eb45e703fab15c8b4386d72345f1c33dbabc9fdc33` |
| `runtime/quick-final_20261205_f-results/sustained_overload.json` | 28240 | `360e3d03eadb6c20e7086f2f371bcad8f25141cce84712880df51bdaa7a03ba9` |
| `runtime/quick-final_20261205_f-results/burst_with_errors_recovering.json` | 30490 | `6aad253b01c017309f43ff26c5fa4ac9092b58ffb94a6577681ca567c02fa68c` |
| `runtime/quick-final_20261205_f-results/burst_with_short_outage.json` | 25198 | `37bbcb9208dce45d115d3b443a46cc0b5900cd1e8652cc49700eeada0bd62b71` |
| `runtime/quick-final_20261205_f-results/burst_with_long_outage.json` | 32014 | `f71d7c85ac4211e46f924e33adab5d6fbf03642aec018e0847096eb758aff4b6` |
| `runtime/quick-final_20261205_f-results/single_account_failing.json` | 16291 | `e952eef554422314f90bb73a6f5d867e926b1ad46b1f99a47814e48d6fbdd8bf` |
| `runtime/quick-final_20261205_f-results/connection_resets.json` | 15055 | `0bc12ec7c05d1f2e8811eade77c4cd4baaa2a23a7eb6f3a495ca5984c8306fee` |
| `runtime/quick-final_20261205_f-results/long_stream_burst.json` | 19867 | `b4901662662af020966fc234c6ea5d741423f05f4b59cb837410271617d31ada` |
| `runtime/quick-final_20261205_f-results/mid_stream_resets.json` | 14910 | `084df7385135261eedd69b58a8e32259e6f0fbdf4cba4a3d8429d35be1d5ac60` |
| `runtime/quick-final_20261205_f-results/client_timeouts.json` | 13018 | `cfe5d52b4a23a26bbabcc6266bfe962d9dd440efab57d88f0ff51f3e981189a5` |
| `runtime/quick-final_20261205_f-results/burst_errors_then_recover.json` | 41146 | `d2e33902e9df0df2bff09517ad98cd284d7692554365b87c3329a502f1d7ae1e` |
| `runtime/quick-final_20261205_f-results/burst_errors_never_recover.json` | 72997 | `69a2ca09325c145a8ad91625c81a01015ef8a895d7e6fcc0d2e3e3b30a17da76` |
| `runtime/quick-final_20261205_f-results/sudden_burst_sustained.json` | 55700 | `2cea5528e0533b662dd5d7b1106d1efdceae8e4198ac55619db4f9664897cbac` |
| `runtime/quick-final_20261205_f-results/heterogeneous_accounts.json` | 71072 | `7f3013dafdbc48d4a4670b40f4452d2b3fde5c45b7f3d21e253bed9b715c8ee4` |
| `runtime/quick-final_20261205_f-results/accounts_suspended_then_restored.json` | 63025 | `bc1bdd395860a347c3f8d8da541dc849c1f0b6acca6eed3f19d6c8198d84c1c2` |
| `runtime/quick-final_20261205_f-results/steady_ok.json` | 87730 | `89991b96218d265dfcebd843df59d583d880067977db3db9f6ce3f01752c24b9` |
| `runtime/quick-final_20261205_f-results/spike_sub2api.json` | 188866 | `f6147215d9f2ef91a69c1c7a3aac7d1fdcf973048631c39a53b0b358a32f9eb5` |
| `runtime/quick-final_20261205_f-results/storm_5xx.json` | 114436 | `29cbd249b6557a4710517d7b6c3eea6852d90a85bcbb131f5663673ea7317654` |
| `runtime/quick-final_20261205_f-results/storm_429.json` | 115905 | `d52f4be7d76085b2b170df31ac6f925572f0c1aab17c7936e851d303035c10a4` |
| `runtime/quick-final_20261205_f-results/queue_overflow.json` | 116075 | `a475d83028d30bc3e6e7fcadcf3b5c0a8bfe41ebdd76f12f02709d086f5c7aeb` |
| `runtime/full-final_20261205_d-results/queue_overflow.json` | 140111 | `7b08d494c8a1efc48d4fb808306e035fa1c4b5635413f0f73ad52131cc5866f6` |
| `runtime/full-final_20261205_d-results/lifecycle.json` | 714 | `6cb5d5fc95fbebbce9068d7c6d1139fa43d0c9c86f9caefa5c753fc0f3b5db2c` |
