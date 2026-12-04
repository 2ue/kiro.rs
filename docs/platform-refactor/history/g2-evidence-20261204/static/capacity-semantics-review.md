# G2 容量隔离测试语义只读审阅

2026-12-04；HEAD b2f57c80，G2集成中；本报告只读现有生产Lua及已应用测试，不改源、不Cargo/Redis/DB/HTTP，不宣称测试已执行。

## 结论

`redis_dual_platform_capacity_and_release_remain_independent_for_identical_ids` 的同pool/lease ID与pending tombstone预期符合实际生产Lua，未发现会使测试必失败的语义错误。random key_prefix隔离，清理限该prefix，不调用FLUSHDB。

## 逐段证据

1. `install_account_coordinator_guard(epoch, ZERO)` 使用该RedisStore前缀的epoch/recovery两key；ZERO删除recovery，返回Ready。测试只安装自己随机prefix，不覆盖其它测试的guard。
2. 队列Lua以传入platform的queue key ZCARD限额；相同member在两个不同zset可独立存在。满Gemini后仍可进入Claude；移除Gemini member不移Claude member；续租仅改目标zset。new Gem waiter不会改变Claude计数。
3. acquire每次显式带platform。KEYS3/4是账号last_seen/acquired，KEYS5/6是对应平台global last_seen/acquired；pool7满1后用pool8触发global满而不是pool满，测试期望GlobalCapacityFull正确。
4. `release_account_leases_batch(pending=true)` 在目标账号released zset写同lease tombstone，随后移除该平台pool/global的4个zset成员；completed/removed为真。其它平台同leaseID不属于相同key，不会误删。
5. `account_coordinator_snapshot(platform,pool7,max_age,[],epoch)`允许空cooldown_keys；它调用batch，仍有transient槽位，不会触发acquire中“requires pool cooldown key”的校验。snapshot统计目标平台global及pool last_seen，测试0/1预期符合。
6. 再次acquire Gemini同lease ID：Lua先读released tombstone，然后才容量检查，返回Released，符合测试。
7. confirmed release Claude：pending=false不加tombstone，移除Claude成员；随后同ID重新acquire可成功。Gemini同IDtombstone不能跨平台阻塞。
8. Gemini新leaseID在Claude occupancy存在时可获取；释放Claude后仍可见Gemini1/Claude0，双方向隔离成立。
9. 函数结尾先保存result，再调用del_pattern("*")，再unwrap result，保证逻辑错误以anyhow::ensure返回时也执行清理；connect失败发生在创建store前，无本测试已写key。del_pattern内部匹配的是store.key("*")，随机前缀下bounded scan，不是全DB删除。

## 当前测试边界

- 证明Redis key选择与acquire/release/queue/snapshot跨平台语义；不证明DispatchManager进程内capacity_signal和degraded semaphore已分区，也不证明混合负载B2。
- 协调epoch仍是该服务实例全局，共享epoch本身是既定协调算法，并非本测试要隔离的容量资源；不把它更改为每平台。
- pool ID相同是故意验证key命名空间，数据库实际账号ID全局唯一不影响这个测试价值；cooldown key不创建，因此不会把同ID冷却误判为平台容量。
- 60秒max_age与无sleep，全部操作为少量Redis往返；若环境暂停超过60秒导致lease过期，应保留实际失败报告，不能删断言冒认通过。
- 缺Redis时按既有integration_test_url策略跳过，主统一门禁须REQUIRE_STORAGE_TESTS=1以防跳过冒认通过。

## key规范

当前已应用helper只在非Claude分支strip global:，使Geminiqueue为account:platform:gemini:queue_leases:v1，global inflight为account:platform:gemini:inflight:{last_seen,acquired,released}，精确符合08第2.3节。Claude旧namespace与Lua原字节保持。账号级key里的inflight:{pool_id}不strip。
