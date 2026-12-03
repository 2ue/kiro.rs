# R7 实施检查点

2026-12-03，基于R6 `3df1cdca`，独立worktree与feat分支，execute-ready。R6完整旧结构合成迁移及实际HTTP往返通过后才开始本步。Goal工具旧blocked无恢复接口，实际持续推进完整目标；不推送、不发布、不碰main或现网。

范围：05 R7/08 2.1–2.3/06 O9 O13。快照同代发布平台桶，单Claude复用Arc；请求/预检/模型/场景预览显式平台防线；queue/lease/heartbeat/释放携平台；Claude key不改，Lua不改；容量信号平台表、状态广播、释放单平台credits；降级全局semaphore按(Platform,max)，可靠存储任务限流仍共享；config空override省略保默认快照，Some(0)保持原语义。当前仍只有Claude，不虚称双平台隔离实测。

分工：主集成mod/selection/failover/入口/场景及测试caller；子代理分别仅写config+snapshot、Redis协调、lease+capacity+health，统一串行Cargo；不并行编译。后续源码冻结后定向与完整门禁、quick/defaults负载矩阵，记录失败与修正，不改旧assert或快照。


S1统一test no-run编译exit101：仅tests.rs:9504的10k lease释放测试手工AccountLease literal漏platform，补显式Claude字段，不改旧assert。编译前依赖fingerprint读取受主机资源压力延迟，采样显示open系统调用；非代码死锁或缓存锁结论，不重启其它任务。S1日志保留/tmp/platform-refactor-r7-s1-compile.log，修正后S2复用共享target/jobs1。


S2 test no-run通过，4m23s；新增真实PG/Redis的degraded override/drop回归1/0通过3.93s，覆盖上限覆盖生效、Drop后runtime cache失效/epoch/唤醒/重取、Some(0)无限语义。随后默认完整矩阵串行运行/tmp/platform-refactor-r7-default-full.log（46511），单线程/强制专用PG Redis。依赖/字面量报告仍24/13，旧桥待R8/R9；54资产与431旧测试/2310旧断言保护已核。S2源码245冻结/tmp/platform-refactor-r7-s2-source-hashes.json，不边跑边改。


UI回归179/0通过（2.225s），Vite生产构建12.99s成功；默认完整矩阵仍运行，无新源码改动。S2源码245冻结0漂移；新增测试均未改旧golden/快照。负载runner只读准备完成：9runner与R0原字节同、无自动Cargo，显式BIN冻结、专用PG35432/Redis36379 DB13、独立DB/端口19381与39181；预计quick约30–40分钟、defaults至少12分钟，不缩时冒充验收。现可检索动态对照仅R4 quick21PASS，未找到R0/defaults历史动态报告，不伪称已有。


默认完整矩阵运行中出现account_dispatch_fence_coalesces_only_in_flight_c32_c128_for_five_rounds FAILED；该旧测试本轮未改，待末尾panic定位与同binary定点复核，不以主机压力猜测根因，也不改timeout/assert。其余已完heartbeat恢复、静态SWR/失效/过期回归通过。原日志保留。


S2默认完整矩阵1371/2/13结束1557.97s，exit1，失败均非known：fence在tests.rs:5649顺序query得到PostgresTimeout而非Current；early_commit thinking事件前出现ping，events[1]不为content_block_start。保留原日志与panic，不改assert/timeouts/已知清单，不推断根因。当前同一binary依次定点复核/tmp/platform-refactor-r7-fence-targeted.log与early-commit-targeted.log（96735），源码不动。


两失败同binary定点均通过：fence1/0 2.93s，early-commit1/0 5.67s，没有源码/断言/timeout改动。定点通过不抵整矩阵失败；当前同配置/同binary默认完整矩阵重新验证，日志/tmp/platform-refactor-r7-default-full-rerun.log（9861），原失败保留，必须拿完整通过才推进。


S2默认完整重跑1373/0/13通过1530.54s，exit0，同源码/同binary，首轮失败与两定点复核保留。接着串行无默认矩阵56921，日志/tmp/platform-refactor-r7-nodefault-full.log，强制真实专用PG Redis/单线程。未完成R7、未提交，后续时序/Clippy/fmt/负载仍待。


S2无默认首次1372/1/13结束1578.64s，唯一失败PG watermark lock wait1.003326834s超原契约（storage/postgres/mod.rs:3647），本轮该文件及实现原字节未改；同binary定点1/0通过16.90s，不改assert/timeouts。重新完整无默认矩阵，日志/tmp/platform-refactor-r7-nodefault-full-rerun.log，原失败保留，必须完整通过不以定点替代。


S2无默认完整重跑1373/0/13通过991.76s，exit0，原失败水位锁等待在本轮通过，所有源码/断言不变。默认及无默认完整门禁现均通过，各首轮失败与定点结果保留。随后串行独立时序集合/tmp/platform-refactor-r7-timing.log，实际执行中。


独立timing首轮7/1失败66.30s：质量恢复末轮份额0.066（三轮[23,49,17]）低于原25–75%区间。当前同binary复核2个quality用例，后续仍须正式8项完整集合；首次手动过滤名录有6个不匹配，仅实际2项，不能称完整集合。子代理只读审质量/R7广播可达性，不改统计断言或生产算法。


正式timing第二轮仍7/1失败71.35s（末份额0.016，[20,56,4]），两项quality定点曾2/0通过41.71s；停止盲重跑，先诊断。只读采集专用Redis15质量数值，未改源码：可见失败阶段对应候选保留64窗口失败而总样本117（成功53），窗口失败率仍0.547，probation时间在后续恢复波次重写；另一候选窗口失败0、样本1243。旧测试只等streak/probation到期，无持续probe，未保证旧窗口失败占比/采样drain中性，现有7/8结论不算完整timing门禁。源码对照19函数及25967字节质量算法原样，广播不直接写质量。主机load18.71/19.83/27.64作为运行环境观测，非单凭负载归因。先串行Clippy独立门禁，保留时序未闭合，不提交R7。


Clippy正式更新553≤598，160buckets，66s通过；格式check日志空且exit0。串行普通candidate build94688，用于冻结负载binary，未新编测试。quality时序仍未闭合；旁路原始Redis快照含多轮测试namespace，缺显式test映射，不可把单组状态当因果证明。报告小型来源/前提证据已归档，不改旧统计断言。


普通candidate构建2m10s通过，冻结SHA d9b0df61287a5db5f3365fbd8f71c9ac305aa42f6b85f69b6d28c49421d5989f，源码245零漂移。质量单用例在本轮初始空Redis14运行带外部只读observer1/0通过36.81s，60份质量状态，不能用通过反推先前根因；当前同binary/原8名单/原assert完整时序在Redis14跑，日志/tmp/platform-refactor-r7-timing-isolated-complete.log。Redis15两轮失败与全部状态证据保留，不声称环境切换已解决根因。


Redis14同binary原8项完整timing8/0通过71.41s，旧两轮失败保留。单用例observer1namespace明确等待期状态冻结约28s，恢复请求后样本才增长；只证明旧注释假设不成立，不证明失败根因；Redis15多namespace无法唯一对应失败测试。随后正式quick负载50155，冻结candidate、专用PG/Redis13、独立DB及19381/39181；原runner/完整时长与判定不变，结果待。


只读复核纠正：此前从多namespace快照“64/117=54.7%”推断足以重入避让不成立。生产走相对中位数判定，与健康候选0比较时差值约27.35%小于测试threshold50%；而且缺运行→namespace映射。该绝对窗口占比不能解释此处relative probation，原观察保留但撤回因果推断。新Redis14通过轨迹只证明等待约27.8s无样本增长、恢复请求后成功样本增长与最终窗口失败仍64，不证明空DB消除根因。最终8/0及旧7/1都如实记录。


quick原完整矩阵21/21 PASS（16scheduler+5overload），runnerexit0；19381/39181无监听、本轮DB不存在、Redis13空、instance目录删、候选SHA不变6项清理复核全true。结果/tmp/platform-refactor-r7-load-results-20261203_033706_quick_40920；未以TCP总数称PG连接。接着defaults59766，同冻结binary、专用资源新独立DB，日志/tmp/platform-refactor-r7-load-defaults.log，8完整场景不缩时。


defaults8/8 PASS，runnerexit0，六项清理独立核验全true。两矩阵原runner与R0字节同、R4quick动态对照口径保持。quick独立审计揭示usage峰值掉落与积压，原调度verdict不覆盖零损失，不伪称0loss；原overload的TCP分类不当PG计数。按R4同口径补单次queue_overflow后0/10/30/100秒资源/已接受writer排空，74874执行中，冻结candidate无新Cargo；结果/tmp/platform-refactor-r7-resource-settle-results。


R7最终门禁齐：quick21/defaults8 PASS、双矩阵重跑1373/0/13、最终完整timing8/0、Clippy553≤598、fmt/UI通过。独立queue_overflow补证PASS：100秒已接受8588全完成、backlog0、queue/inflight0、RSS37.13MB，PG9/Redis4/upstream40有界；dropped65641非零保留。三本轮负载实例6项清理均true，源码245hash保持。最终文档/链接/diff核验后中文本地提交，再进入R8；不把旧时序根因称已解决。
