# G7 full 最终轮原始结果复核

**结论：full原始结果为FAIL，38项完整且唯一，34PASS/4FAIL；生命周期清理6/6。** 本轮只读完成411项核验，不改原SUMMARY、场景verdict或判定门槛，不执行Cargo、客户端、服务、数据库或网络，也不重复其他代理负责的三项overload根因诊断。

| 类别 | 场景数 | PASS | FAIL |
|---|---:|---:|---:|
| Scheduler（含内嵌B2） | 21 | 20 | 1 |
| Overload | 17 | 14 | 3 |
| 合计 | 38 | 34 | 4 |

full持续7663.737秒、exit1，候选SHA为`96d8ac0fc0b53b1fbbf3e4da556fda650556db5cb8a199a0058d1361ee1a46b7`。38项报告与原SUMMARY逐项verdict一致，20个既有scheduler场景的所有phase均PASS。long_stream_sessions真实600/600、20客户端各30轮。内嵌B2为setup timeout、phase0/request0，报告partitionDrain/restored均true；它不能替代先前独立c轮B2的6phasePASS，两份原结果分别保留。

| 原FAIL场景 | 原始证据 |
|---|---|
| mixed_platform_isolation | TimeoutError；setup未完成，无测量请求 |
| queue_overflow | accountsSummary残留inFlight39/queue8；266open；尾5条queue均8 |
| square_sub2api | 尾5条queue为7,0,0,0,0，触发原判据 |
| spike_with_errors | 尾5条queue为28,0,0,0,0，触发原判据 |

square与spike的最终accountsSummary和unfinished确实均0，但原overload判定明确要求尾5条queue全部0，故保留FAIL。此审计记录该事实，不放宽条件、不重跑会覆写报告的overload-verdict.py。queue_overflow还有独立残留和未完成请求，不能与另两项混为同一证据。

## 调度结果与usage持久化分开判断

usage observer共710条，709条ready/writer成功，最后1条两端URLError；有效样本从`2026-12-05T01:46:25.682719+00:00`至`2026-12-05T03:45:20.838758+00:00`，约10秒采样。成功样本ready均ready，postgres/redis/redisRuntimeEvents检查均true，writer postgres及接受开关打开；可选观测Redis关闭。最后有效dispatch global/queue/pending release均0。

**usage零丢弃门槛未通过。** 首样已丢64项，最后有效`droppedPersistRecords=218599`，采样窗口内增加218535，`backpressuredPersistRecords=216538`。709条有效样本丢弃计数全部大于0，writer queue满采样62次，accepted-finished最大4160。最后accepted=finished=105223且available=capacity=4096，仅证明已接受队列在该采样时排空，不会消除已经丢失的记录。

`droppedPersistRecords`与源码内部`sampled_out_rejection_records`是不同计数，不能把前者全部解释成“已预期采样掉的拒绝请求”；后者没有由此writer DTO暴露。聚合样本不能区分这些丢弃中哪些可计费、哪些不可计费，也不能证明每个成功/账单usage已落库。observer晚于full开始，10秒样本不能给每项丢失精确归因或保证退出瞬间总数。

| Writer字段 | 首样 | 最后有效 | 最小 | 最大 |
|---|---:|---:|---:|---:|
| writerAccepted | 11883 | 105223 | 11883 | 105223 |
| writerFinished | 10375 | 105223 | 10375 | 105223 |
| backpressuredPersistRecords | 0 | 216538 | 0 | 216538 |
| droppedPersistRecords | 64 | 218599 | 64 | 218599 |
| droppedRedisRecords | 0 | 0 | 0 | 0 |
| redisWriterAccepted | 0 | 0 | 0 | 0 |
| redisWriterFinished | 0 | 0 | 0 | 0 |
| writerQueueAvailable | 2652 | 4096 | 0 | 4096 |

ready观测峰值globalInFlight58、queue200、pendingRedisReleases10、coordinatorAdmissionSaturated12、runtimeLag250ms。有1条queuedRequests=null，时间为`2026-12-05T02:52:04.594693+00:00`，按不可用遥测保留，没有转成0。末尾URLError不能单凭本文件区分关闭时序与端点错误。

## 资源与清理

所有38场start/end均alive=true且sampled=true；RSS峰值142.953125MB、FD峰值391，结束FD最高388。各场fdByKind总数核对一致。queue_overflow结束FD387中DB357、other30；square结束387中DB357，spike结束386中DB356。此审计保留分类，不把这些快照独立判成无泄漏或已证实泄漏。

lifecycle六项均true：代理/mock端口释放、独占数据库删除、Redis DB13空、instance目录删除、候选未变。该清理成功不推翻场景结束时的原drain FAIL，也不证明usage无丢失。服务器原日志较大且含凭据，只流式计算大小及SHA，正文不输出也不归档。

## 逐场原verdict与资源

| 场景 | 类别 | 原verdict | RSS峰值MB | FD峰值/结束 |
|---|---|---|---:|---:|
| normal | scheduler | PASS | 78.125 | 59/52 |
| sudden_burst | scheduler | PASS | 73.297 | 150/89 |
| sustained_overload | scheduler | PASS | 77.188 | 150/88 |
| burst_with_errors_recovering | scheduler | PASS | 93.297 | 129/88 |
| burst_with_short_outage | scheduler | PASS | 84.859 | 119/88 |
| burst_with_long_outage | scheduler | PASS | 74.062 | 119/88 |
| single_account_failing | scheduler | PASS | 73.969 | 101/78 |
| connection_resets | scheduler | PASS | 77.266 | 91/61 |
| long_stream_burst | scheduler | PASS | 66.391 | 109/78 |
| mid_stream_resets | scheduler | PASS | 64.469 | 89/61 |
| client_timeouts | scheduler | PASS | 63.453 | 73/54 |
| burst_errors_then_recover | scheduler | PASS | 90.766 | 149/88 |
| burst_errors_never_recover | scheduler | PASS | 85.109 | 149/88 |
| sudden_burst_sustained | scheduler | PASS | 112.828 | 169/88 |
| heterogeneous_accounts | scheduler | PASS | 88.656 | 113/72 |
| accounts_suspended_then_restored | scheduler | PASS | 81.875 | 90/68 |
| long_streams_hold_slots | scheduler | PASS | 90.922 | 139/88 |
| long_stream_sessions | scheduler | PASS | 65.125 | 90/64 |
| mixed_chaos_soak | scheduler | PASS | 84.828 | 130/54 |
| everything_at_once | scheduler | PASS | 69.328 | 130/51 |
| mixed_platform_isolation | scheduler | FAIL | 54.297 | 54/54 |
| steady_ok | overload | PASS | 65.750 | 83/83 |
| spike_sub2api | overload | PASS | 137.188 | 388/387 |
| storm_5xx | overload | PASS | 80.125 | 103/103 |
| storm_429 | overload | PASS | 79.641 | 198/197 |
| queue_overflow | overload | FAIL | 129.547 | 391/387 |
| sustained_sub2api | overload | PASS | 142.953 | 388/387 |
| long_spike | overload | PASS | 76.016 | 195/191 |
| square_sub2api | overload | FAIL | 117.766 | 387/387 |
| storm_reset | overload | PASS | 68.766 | 105/92 |
| storm_midstream | overload | PASS | 61.516 | 106/100 |
| spike_with_errors | overload | FAIL | 110.594 | 388/386 |
| slow_wave | overload | PASS | 93.141 | 265/265 |
| slow_accounts_spike | overload | PASS | 132.188 | 388/388 |
| spike_impatient | overload | PASS | 113.859 | 337/178 |
| long_overload | overload | PASS | 135.484 | 388/388 |
| pool_hang | overload | PASS | 70.984 | 105/79 |
| pool_trickle | overload | PASS | 56.609 | 132/99 |

defaults正在运行，quick随后；二者未完成结果不归档。原B15两项FAIL保留，full本轮FAIL保留，不能据清理成功或其他门禁通过宣称G7全部验收通过。

## 原证据SHA

| 证据 | 字节 | SHA256 |
|---|---:|---|
| `scripts/loadtest/run-acceptance-matrix.sh` | 5665 | `81a3453ee3778f71d95d988a97bad9a631d8465d8fac8d8685d8cf6c03bf2743` |
| `runtime/full-final_20261205_d-results/SUMMARY.md` | 15375 | `ef0ec648e7c8045a03a06787e2d9cef5e000eeb61b8818fa7f23356ee4ce2fc0` |
| `runtime/full-final_20261205_d-results/normal.json` | 7885 | `d71321bbed00dc415d7eba5c5c4d25028c6cfee7b256c1cb4660ef6f342adb73` |
| `runtime/full-final_20261205_d-results/sudden_burst.json` | 21468 | `1a108a320ac8d7d968cc3a3e2eaccc831725e7cfd964ea2a4c57a9bee9c88185` |
| `runtime/full-final_20261205_d-results/sustained_overload.json` | 25457 | `d6348d0843aa3e1008f9f481c13f829de89cd4633972386e81574461b8492eb5` |
| `runtime/full-final_20261205_d-results/burst_with_errors_recovering.json` | 29533 | `9e776daf5879c50fc9419c7d87b29abd7dfc41aec5cb961d116e87dd61d0667b` |
| `runtime/full-final_20261205_d-results/burst_with_short_outage.json` | 25200 | `b49d03eb8042ce37d376b3b18af94fdf27907e5180c9419676891416b5f733f2` |
| `runtime/full-final_20261205_d-results/burst_with_long_outage.json` | 32038 | `cf353dcf4d954863204b621fcc00e863f23a35049878ce99cf66032fb797b8e4` |
| `runtime/full-final_20261205_d-results/single_account_failing.json` | 16289 | `788eb659950fb6beb6c42e2e432c73edecc3f9535c9e2cb8f4c415c799316150` |
| `runtime/full-final_20261205_d-results/connection_resets.json` | 15092 | `51a733ef4068086302c1e38a8b3d65addbc000908f5fd592d8fd6395cc525e74` |
| `runtime/full-final_20261205_d-results/long_stream_burst.json` | 20324 | `61c0036e3e6cae4af5dae7cd7975ac13d8507d765f2af13fb342f063e3411ad0` |
| `runtime/full-final_20261205_d-results/mid_stream_resets.json` | 14893 | `1fae8cfd4855082f21cd6d5610466b7728da45a991478eba1c5aa3480d589f09` |
| `runtime/full-final_20261205_d-results/client_timeouts.json` | 13022 | `e142d6beac5e81d93865a8959362e7f33a5e79157e9f261fd621e4b99cf31bf3` |
| `runtime/full-final_20261205_d-results/burst_errors_then_recover.json` | 42062 | `ae5aeb1176a4c543b1a08d13de35526dc663cfbbddc1c90c78f6c6374867d0e0` |
| `runtime/full-final_20261205_d-results/burst_errors_never_recover.json` | 67378 | `f81fcad75043eb22551ce3595b753ec087d9ef136804c8f1189aaf63fbd0024e` |
| `runtime/full-final_20261205_d-results/sudden_burst_sustained.json` | 48615 | `20afe9dc2d9b99f0165e6a54c4d80dac242572ef76ff1343d0d4dc97d9254f16` |
| `runtime/full-final_20261205_d-results/heterogeneous_accounts.json` | 47044 | `f5c4e591e80b7bf4e6be54363579801f57e77950bb763628fc49e10fe9bcca59` |
| `runtime/full-final_20261205_d-results/accounts_suspended_then_restored.json` | 42292 | `0e4429b3be1e2cbdc4c88f1bd7ecbc28b674c95c2d52b8c2f3101403623f272e` |
| `runtime/full-final_20261205_d-results/long_streams_hold_slots.json` | 36854 | `7fbd426f12a86f96ef03b8093ea4ced637a3b2d4fc739bc5d073ccfe36b44fec` |
| `runtime/full-final_20261205_d-results/long_stream_sessions.json` | 223800 | `1e34b8c4db26eb7787838ba69a12b9eddf4957c539d8649e636395f59c6d5de6` |
| `runtime/full-final_20261205_d-results/mixed_chaos_soak.json` | 286654 | `ad2bc701064f861b57ea564487f68c6c8196f799f12d2902be6995b495fc59f4` |
| `runtime/full-final_20261205_d-results/everything_at_once.json` | 229642 | `aab7654051519d6d596518b915117baec1d999710d687215e39a14be9f2afbc2` |
| `runtime/full-final_20261205_d-results/mixed_platform_isolation.json` | 7451 | `17c7d35c42ead767ebb6ba564f2f73f70cda60dc2c25cc77dc583915405be7ac` |
| `runtime/full-final_20261205_d-results/steady_ok.json` | 84969 | `9189b2e0253b086fa5394a8e041a7b478000300e562099ea1488928b61d32661` |
| `runtime/full-final_20261205_d-results/spike_sub2api.json` | 183263 | `5aa48b121de70fc19ace8428cfa0a9bb0c290e779e7345b6010c68e32a6ae478` |
| `runtime/full-final_20261205_d-results/storm_5xx.json` | 110713 | `5eddc375748df86f16ff45cb7c2b4a009b8d32eb490cf54bc4c89b9cb7c757e0` |
| `runtime/full-final_20261205_d-results/storm_429.json` | 106235 | `ca4d3e9e1875469e54ac3300bc609d8179c77bb1bd9e1f64c202be92c2529e6d` |
| `runtime/full-final_20261205_d-results/queue_overflow.json` | 140111 | `7b08d494c8a1efc48d4fb808306e035fa1c4b5635413f0f73ad52131cc5866f6` |
| `runtime/full-final_20261205_d-results/sustained_sub2api.json` | 287883 | `fccfc1dd39de687609e62be78d9c72bdeb3593b3437fab0cee908f4a859c8a64` |
| `runtime/full-final_20261205_d-results/long_spike.json` | 215018 | `72aec791a536f7f904f31ec0041e3b9b272130f909e39698b2c1b75b4975fd8d` |
| `runtime/full-final_20261205_d-results/square_sub2api.json` | 125664 | `cfc1843dfa5b3a795abfbd15d0346b4dadf717876170016b60533dd3d472284d` |
| `runtime/full-final_20261205_d-results/storm_reset.json` | 65538 | `f0866bcb7261fa613d28a2639ac6b1e49590072730b18eb253be7b8bb0cbba83` |
| `runtime/full-final_20261205_d-results/storm_midstream.json` | 64725 | `55b01a9d7ee40dab8fbbc714a5b5ed79a8db2c235bec345171a200fd7fd70abc` |
| `runtime/full-final_20261205_d-results/spike_with_errors.json` | 74367 | `8c54bedbe028183cc8fce47467cb166920f45efea7a228d63823e6f0e2a27d32` |
| `runtime/full-final_20261205_d-results/slow_wave.json` | 87301 | `5723f62011fe3b112a53f59a40f9cd5468b4f481dacc6e22a6693a2d9df467a0` |
| `runtime/full-final_20261205_d-results/slow_accounts_spike.json` | 73775 | `c325ff43d99d0257388007b5ffd63fa72c3012ee8c99d78d5a6b4db867844cbf` |
| `runtime/full-final_20261205_d-results/spike_impatient.json` | 76856 | `568a5414c583fd60f285d609f3ce118d03b274fc4ff25938179dffc88fdb5998` |
| `runtime/full-final_20261205_d-results/long_overload.json` | 188609 | `085f2ff42d9ecf7d923d2a068c4a010a02fb0044243359081e0dbb2ef0ebcb6a` |
| `runtime/full-final_20261205_d-results/pool_hang.json` | 150282 | `bcdcc90f9b2ea80e0003e327edac20274e49c47bb88cc70e738580f1c98df420` |
| `runtime/full-final_20261205_d-results/pool_trickle.json` | 105978 | `a63682b28419674b13222b94f40bdcfedc6982a6221338878cef18b1be2f5480` |
| `runtime/full-final_20261205_d-results/overload-verdict.log` | 1149 | `3d49fb53f8009957e29d0081e7b42085df5ba2827a51777e7a655c83db71184d` |
| `runtime/full-final_20261205_d-results/usage-observations.jsonl` | 751467 | `8b5839660ab47022b050fa2153071666b1a4972c878c7309aee097cd67816379` |
| `runtime/full-final_20261205_d-results/lifecycle.json` | 714 | `6cb5d5fc95fbebbce9068d7c6d1139fa43d0c9c86f9caefa5c753fc0f3b5db2c` |
| `observe-final-load.py` | 975 | `c3a43ac5d202cb1b560078ba685b616a81ee46729121051564c0ad2c328b4633` |
| `scripts/loadtest/overload-verdict.py` | 7403 | `73c466f3e05cacec8357e097cb22a9da5b31925ca7ff425dcde51009825044e2` |
| `src/usage/recorder.rs` | 87036 | `7ac5876a70077e1f568dab573fcacc71fbaae274da201323a7922225ecca9c56` |
| `runtime/full-final_20261205_d-results/server.log` | 117463949 | `b041ccf516d0a6585ac25c1f2359b8cd17a7af85eb6971c0c1cff899bfb2ff33` |
