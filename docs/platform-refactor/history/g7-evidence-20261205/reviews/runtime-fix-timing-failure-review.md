# runtime修复后恢复时序测试连续失败审查

**两次失败的直接证据是恢复过程中软失败连击重新建立，恢复前提尚未被夹具证明；现有材料不足以判为runtime修复回归，也不足以判为单纯主机噪声。原时序门禁继续FAIL。**

本轮仅只读源码与日志并写报告，没有修改src/断言，没有Cargo、服务、数据库、HTTP或full i资源操作。

## 原失败事实与调度解释

第一次timing为7PASS/1FAIL，76.49秒；精确重查0PASS/1FAIL，36.64秒。恢复三轮分别[4,48,0]与[22,59,0]，末轮恢复池0、健康池256。第一次最终transient streak=1、TTL27.504秒；重查streak=8、TTL27.02秒，均无pool cooldown。质量EWMA失败率已经很小，latency EWMA分别822.86ms与706.10ms。

测试在进入三轮恢复前已经assert轮询见到streak0、probation不再active。Redis `incr_with_ttl` 仅当INCR结果1时设置30秒EXPIRE，因此最终剩27秒的非零连击代表**观察清零后又出现新软失败计数/迟到写入**，而非原失败窗口还没自然过期。不能仅以延迟高或随机分流解释末轮0。

选择器的有效优先级为base+streak×penalty，正常流量只在最优有效层选择；跨层探测要求仍在active probation。新连击会把恢复池再次挤出同base健康池所在层；probation过期后探测资格消失，即可在第三轮得到确定性0流量。这说明当前实现对“仍有新失败的池”如何降权，不证明已经健康的池存在永久恢复饥饿。

## 夹具的阶段边界缺口

mock `FailFirst` 根据hit<=64返回502，之后才恢复。64预算“在阶段一内必定耗尽”只是注释假设：质量调度可在样本落盘后尽早将其降层，实际击中数取决于并发与detached采样节奏。测试没有在阶段二或等待TTL前读取mock failures确认64已耗尽；这条断言位于末轮公平性断言**之后**，本次panic前根本未执行。

等待连击过期的最多40秒里只有sleep和Redis快照读取，**没有持续发探测请求**，与注释“30秒里探测流量持续压低EWMA”不符。若fail_first仍留预算，等待期间其预算也不会前进；第一次恢复波会继续触发真实502和新软失败。重查计数有强吻合：最终quality samples137减恢复22+59=56，64−56=8，正好对应窗口失败8/连击8；但采样可能延迟/丢弃、窗口可重置，首轮简单反推也不吻合，故不能把这个吻合当逐请求证明。

另有两个实际合同与注释不同：`wait_for_quality_samples(min3)`只检查累计样本门槛，已有样本后立即返回，不是每轮detached写入完成的fence。`retry_max_attempts=0`在failover中表示按可用池自适应attempt数，不是禁止跨池重试；same_pool_retry_count0只关同池重试，所以恢复波256个成功outcome仍可能包含先在flaky失败、再健康池成功，不能证明上游始终成功。

## latency EWMA与真正恢复饥饿的边界

成功latency样本在record_external_success中从route.ctx.started_at计时，包含调度、等待和可能前序attempt，不是只测mock处理时间。最终822/706ms不自动意味着mock比健康池慢；缺健康池同时快照和逐请求attempt数据，也不能保证两池质量分中性。

真正需要分叉判断：若明确预算耗尽、无在途/迟到写、双方健康且streak0之后，仍出现0流量，才沿质量权重/Top-K/缓存路径定位健康池恢复饥饿。若新streak复现，则先查具体错误是残余fixture502、网络、协议还是迟到写，而不是直接改probation或清健康键。

## 旧通过与源码身份

旧335文件冻结与新gate冻结只有 `src/config/runtime.rs` 不同；当前测试夹具、quality、selection、health、Redis快照/INCR等热路径哈希均一致。测试构造直接用PostgresStore+RedisStore+DispatchManager，接收显式AccountsConfig，没有RuntimeConfigStore更新/热重载调用路径。该证据可排除“本次直接改了质量算法”，不能当成受控runtime性能A/B。

已核g7 `timing-final.log` 为8PASS、97.29秒，SHA238e5d37…；两个归档timing.log.gz解压后SHA与其相同，是同一次运行副本，**不能算两次独立同source通过**。另有g4 `timing-final-confirmed.log` 8PASS、88.55秒，但测试人口不同，不冒认same-final-source。历史g4也曾出现[2,50,0]与[33,50,0]，早于本次runtime修复，现有文档已明确保留，不把先前偶然通过作为关闭当前故障依据。

## 最小可证修复方向

1. 保留两份原FAIL及原末轮双方承流、25%–75%公平区间断言，不降低门槛、不清生产健康状态。
2. 将“失败注入结束→恢复”变为可观察的夹具边界：经真实scheduler发有界阶段流量直到mock failures==64，并在边界直接断言预算耗尽；到界仍未耗尽就以夹具阶段错误失败，不进入伪恢复测量。也可后续改为明确可切换的失败/成功fixture，但需保持原降级/探测合同。
3. 在TTL等待前等待当前wave与detached质量/释放效应收敛，以池级计数、明确sample进度或任务静止证据作fence；min3累计值不能充当fence。等自然TTL过期，保留原三波256与公平性断言。
4. 给每波记录mock hits/failures、双方runtime、各软失败reason/PTTL、probation进度和attempt status/error。恢复开始后新增失败必须能归属。只在该前提已稳定而公平性仍失败时，再提产品修复。

当前full i继续运行，不动其输入或资源。最小下一次验证应是资源空闲后一次带阶段证据的精确单项；不以盲重跑整套或降断言换通过。详细数值、日志SHA和源码对照见[结构化报告](runtime-fix-timing-failure-review.json)。
