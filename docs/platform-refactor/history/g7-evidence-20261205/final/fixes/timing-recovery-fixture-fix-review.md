# 恢复时序夹具同步修正

修正仅在原 `l2_failing_pool_is_probationed_then_recovers_and_regains_traffic` 函数内部。测试源码已冻结，**尚未编译或运行**，交由主线统一复跑精确单项和时序矩阵。

恢复前先等待现有质量/避让后台任务真实结束：在5秒有界等待内取得已有semaphore全部32许可，随后读取双方runtime、queue与pending release直到真实归零。样本数以已接受写入为准，不要求256波的每个命中都有样本，因为生产采样本就允许超32任务丢弃；所有实际hits/failures与样本数都会记录。

保留原降级/探测断言之后，最多追加8个经真实scheduler发出的256请求setup波，直到mock64次失败预算耗尽；立即在原TTL等待之前明确断言64已消耗。不会直连mock绕过调度、不会手写样本、不会清健康键。已知outcome全部返回且取得采样许可、lease真实排空后才进入原TTL轮询。

原80×500毫秒自然TTL等待块逐字保持；原三恢复波×256、末轮双方承流与25%–75%区间保持。每恢复波记录两池前后runtime、mock命中/注入失败累计与实际失败outcome数，新增断言恢复期不再增长注入失败预算。

静态核对：原12个assert宏逐令牌作为子序列完整保留；原函数外所有字节相同。相对新runtime gate的335源码冻结，唯一新增漂移是该测试文件，生产quality/runtime等均保持。rustfmt edition2024与git diff --check通过。未Cargo、未服务、未访问full i资源。

源码SHA `57a5a4b4f3830017f6e8e116fc27d300323a3fd2bf22001989d67bc9c9d65ce5`，结构化范围与边界见[timing-recovery-fixture-fix-freeze.json](timing-recovery-fixture-fix-freeze.json)。若8个真实setup波仍耗不尽64预算，会以明确前提失败停止；若前提成立仍无法公平恢复，则保留新的实际证据继续定位产品，不降低原断言。
