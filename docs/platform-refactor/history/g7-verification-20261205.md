# G7 本地实施与组合验收

状态：本地可执行的实现、验证与证据整理完成并提交 `3e9066da`；G7全部验收尚未满足，不能发布。全部工作在独立worktree `../2ue_kiro.rs-platform-refactor` 的 `feat/platform-refactor`，基线G6 `03e7f716`；不推送、不打tag、不修改main或现网。

最终结论、原文件哈希与身份见[最终总表](g7-evidence-20261205/final/FINAL-REVIEW.md)、[状态](g7-evidence-20261205/final/FINAL-STATE.json)及[证据入口](g7-evidence-20261205/README.md)。下方旧96d8候选记录是历史，不能替代最新5804候选。

## 最终5804候选结果

候选 `target/platform-refactor-validation/g7/runtime-fix-candidate/claude-pool` SHA256 `5804e6ca0c50c8da37243895c7785f055e8351f3fd44e071aeff1aa27e719c87`。Cargo复用既有target、任务内串行、jobs=1。所有新候选、CLI配置与测试产物均在worktree内。

| 验收项 | 最新结果 |
|---|---|
| 默认完整 | 1686通过、0失败、13忽略，1022.26s |
| 无默认完整 | 1686通过、0失败、13忽略，1270.37s |
| runtime定向 | 6/6，含单worker争锁与故障不安装 |
| 最终时序 | 原失败项精确1/1（38.24s）与完整8/8（73.94s） |
| 格式/Clippy/check/build | 通过；549项，仓库基线573、R0上限598，未更新基线 |
| 模块依赖/协议字面量 | 强制模式均0违规 |
| 前端 | Node219/219、tsc+Vite通过；既有大chunk提示保留 |
| 负载工具 | 最终20/20，0失败、0跳过，9.81s |
| 独立B2 h | 双向6阶段、120/120测量成功、六清理通过 |
| full i | 38/38全部PASS，7412.25s、六清理通过 |
| defaults l | 8/8全部PASS，797.80s、六清理通过 |
| quick m | 21/21全部PASS，1895.78s、六清理通过 |
| B15 Python/官方JS | 各16/16，真实客户端访问本地受控上游 |
| B15 Gemini CLI | 10/12，两个posterror严格FAIL，生命周期11项清理通过 |
| B16 Claude CLI | 最新候选六场PASS、清理6/6；原比较器与1.0.19六场全部语义字段一致 |

最终335项source snapshot零漂移。双完整之后仅修改ignored质量恢复测试setup，随后执行该项、完整timing、Clippy/fmt/static；生产字节与候选保持。不声称最终夹具源码已重跑双完整，也不把13项ignored称为全部另跑。

## 配置运行时补修与真实验证

full d/g两次配置保存约5s超时，g明确为runtime PUT500、5013.76ms，服务runtimeLag4992ms；前后usage/dispatch均空。源码确认reload在普通Tokio worker上同步等mutation锁，update则持锁跨PG保存。最小修复在MultiThread获取锁前进入block_in_place，并用原Handle驱动PGfuture，保留原5s、串行、失败不安装及其他runtime原fallback。新增单worker持锁保存/reload争锁时心跳继续、安装有序、无runtime故障不安装及current-thread独立future回归。真实full i负载后同一runtime PUT20.53ms/HTTP200、B2六阶段通过。不将缺少PG wait_event/线程栈的历史证据说成唯一PG锁根因。

质量恢复时序测试原来未在恢复前确认fail_first64耗尽，恢复中重新建立失败连击，出现末轮0/256。仅修目标test setup：最多8真实256波耗尽预算并立即assert，取得全部32采样许可等待已接受后台采样，再核双方inflight/queue/pending0。原TTL80×500ms块、三恢复波256、25%–75%公平区间及原12assert全部保留。修后精确与timing全套通过；成功日志默认捕获诊断输出，不能补造实际每波分配数值。原7/1与精确失败保留。

## 客户端、用量与最终边界

最新B15使用Python1.75.0、官方JS3.7.0与原版Gemini CLI0.36.0，在v1beta/v1分别执行。Python/JS实际在首文本后抛503；CLI两版都收到相同固定Google503却exit0/result success、无结构化error，两个SILENT_STREAM_ERROR保持FAIL。CLI12场均一次网络guard、blocked0、无超时，其余场景通过。官方JS包及41依赖完整性通过，仅worktree准备，未改用户依赖、SDK或oracle。CLI内嵌SDK1.30.0，核查时官方latest core0.72.0仍锁旧版本；不能用独立JS SDK路径冒称替换CLI bundle。

B16首次新current父目录短导致tools本地估算少1/2token，原comparator=false保留；改用与旧baseline等长的隔离目录，真实file_path JSON同205字符、本地估算同76，tools输入[392,487,582]，原比较器全部一致。没有删字段或归一化输出。baseline只作1.0.19参考。

full i observer718行、717有效，最后持久化drop273338，accepted=finished118001。调度38PASS与已接受队列排空不能证明usage零丢失；聚合计数不足以判定具体可计费丢失数量，不把全部drop称为拒绝采样。

尚未满足：B15 CLI两项、G3两个真实账号录制、G4官方seed/真实模型目录来源、远程CI与实际发布。本轮可以本地提交已验证改动，不能标记全部G7完成或可发布。

所有最新runtime矩阵/CLI均已停止并通过清理；本轮端口19381/39181、19391/39191、39488/39487/36380无listener，临时数据库/schema不存在、Redis13为空。专用PG35432/Redis36379保留供未完真实验收复用；不操作其他项目容器，共享target不删。归档排除binary、SDK依赖、编译缓存、配置、rawcapture；服务器日志只保存大小与SHA。

## 修前96d8候选及失败历史

以下记录保留当时身份；其旧候选、双全套和客户端结果不能替代上方5804最终结果。

## 已实现的补修

- B15 真实 Python 客户端不接受注释保活后，按第 10 章既定分支关闭 Gemini 定时保活；Gemini SSE 编码器过滤上游注释，只移除流首 BOM，保留正常字段和数据字节。Claude 保活与默认编码路径保持。
- 最终审查发现无分隔符 EOF 注释残片与公开错误直接拼接会吞掉错误。新增中立 `allows_incomplete_eof_event` 策略，Gemini 丢弃未完成事件，只以完整事件账本判定终态，缺终态时发送固定 Google 503；Claude 默认保持处理残片。回归覆盖两 framing × 四类残片、usage StreamError 与资源释放。
- 首轮完整测试发现共享容量等待把 `deadline-now` 再扣除已等时间，导致提前返回可重试的 `account_wait_timeout`。改用固定队列截止与共享截止的较早者，同刻共享截止优先；Coordinator 分支只修剩余时间，保留错误分类。两项确定性纯测试与原 50ms 集成断言均保留。该缺陷来自 R5 既有路径，修复属于最终组合验收发现的问题。
- 两个旧结构迁移夹具在删除 usage 列前，先在本测试 schema 内退役两个 G5 明细视图和对应迁移标记，再执行原正式迁移重建。只新增 `cfg(test)` setup，不改旧断言或生产迁移 SQL。
- B2 新增真实双向容量隔离场景与受控上游。修正观测 Redis flag 与业务 Redis readiness 的混用，以及 Gemini 请求误用 Claude 鉴权头的问题；原失败、成功率及延迟门槛全部保留。
- README 与旧 Claude 改造文档入口按多平台事实更新。

## 修前候选门禁

候选位于 worktree 的 `target/platform-refactor-validation/g7/candidate/claude-pool`，SHA256 `96d8ac0fc0b53b1fbbf3e4da556fda650556db5cb8a199a0058d1361ee1a46b7`。全部 Cargo 复用既有 target，任务内串行且 `CARGO_BUILD_JOBS=1`，未使用 `/tmp` 或 `/private/tmp` 启动新产物。

| 门禁 | 当前真实结果 |
|---|---|
| 默认完整 | 1683 通过、0 失败、13 忽略，1184.64s |
| 无默认完整 | 1683 通过、0 失败、13 忽略，1635.87s |
| 独立时序 | 8/8，通过，97.29s |
| Gemini 定向 | 178/178，32.82s |
| deadline 新边界 | 2/2，无 DB、无 sleep |
| 首轮 4 项失败的精确复核 | 原 deadline、404 切号、两迁移测试全部通过；未调宽断言 |
| 格式 / Clippy | 通过；549 项，仓库基线 573、R0 上限 598；未更新基线 |
| 无默认生产 check / 候选 build | 通过 |
| 前端 | Node 219/219，tsc+Vite 通过；既有大 chunk 提示保留 |
| 负载工具纯测试 | 最终 20/20，0 失败、0 跳过，9.81s；B2 定向 8/8；生命周期纯检查13项通过 |
| 模块依赖 / 协议字面量 | 最终组合均 0 违规，强制模式通过 |
| B2 | 双向 6 阶段 PASS，全部清理通过 |
| B15 | 完整 44 项，42 PASS、2 FAIL；详见下文 |
| B16 | 当前 / 1.0.19 各六场全部 PASS，语义比较一致，清理全部通过 |
| B17 full 负载 | 完整执行7663.74s，exit1；scheduler20PASS/1FAIL，overload14PASS/3FAIL；六清理全部通过 |
| defaults 负载 | 8场全部PASS，784.77s，六清理全部通过 |
| quick 负载 | 21场全部PASS，1832.78s，六清理全部通过；queue_overflow原参数复核PASS |
| full 观测工具补修后复跑 | 另起独立实例执行中，原失败不覆盖；无需重编译 |

最终完整源码冻结由 `source-hashes-final.json` 记录，Rust门禁结束再次逐文件核对为零漂移。正在运行的负载门禁不得据表内已通过项目推定成功。

## B15 客户端兼容边界

实际使用 Python `google-genai 1.75.0`、官方 JS `@google/genai 3.7.0` 和原版 Gemini CLI `0.36.0`，分别测试 `v1beta` 与 `v1`。JS 官方 tarball 与 41 个依赖的完整性已核验，只在 worktree 内准备依赖，没有修改已安装用户依赖、SDK 源码、服务端固定错误 JSON 或原错误断言。

Python 16/16、JS 16/16、CLI 10/12。三客户端的两版 posterror 原 wire 都先输出 `G7_BEFORE_ERROR`，随后收到固定 Google 503；Python 实际抛 ServerError code503，JS 实际抛 ApiError status503。CLI 两版均 exit0、success、无结构化 error，故严格保留两个 `SILENT_STREAM_ERROR` FAIL。

CLI 12 场均一次网络守卫安装、blocked0、无超时；保活的上游注释真实存在，下游无注释，成功终态有正数 usage。官方 JS 旧 2.27.0 的首败保留，稳定版 2.31.0 起已修复 SSE 解帧后的错误检查。CLI 0.36.0 内嵌 SDK1.30.0；官方 latest CLI/core0.72.0 仍锁1.30.0，不能把盲目升级当作修复，也不能用独立 JS SDK 路径冒称替换了 CLI bundle。

真实 dispatch 管理统计为 Gemini summary43、overview44、Claude0，平台与 exact coverage 正确，缓存写入0。查询时点不同，43/44不声称同步快照一致。生命周期11项清理全部通过。该轮证明真实客户端对本地合成上游的行为，不替代 G3 两个真实账号录制或官方模型目录验收。

## B2 与 B16

B2 以两个真实平台账号、正式管理 API 配置和真实 PG/Redis 观测，对每个平台运行基线20、另一平台满槽+满队列下20、恢复20。两方向共6阶段，成功率均100%，原 p95 比较与连续饱和/归零条件全部满足，cleanup 的 partitionDrain/restored 均true。网关/mock端口、隔离数据库、Redis13、实例目录、候选哈希六项收尾全部通过。

B16 使用真实 native Claude Code2.1.280，当前与冻结1.0.19二进制串行访问同一 mock。普通、流式、两次真实工具调用、跨账号切号、30秒长流与断流共六场，各场入口 requestId 与 usage 精确关联。两版全部 PASS，比较器 `all_compared_semantic_fields_equal=true`，两版各六项清理全部通过。它不外推真实上游、签名 thinking、交互 agents/MCP 或性能结论。

full 的20个既有scheduler均通过，包括20会话各30轮的600/600长会话、混合混沌与组合风暴；内嵌B2在准备阶段配置写入超时，因此本轮full不能判全通过。服务日志对应runtime_config INSERT约4.996s、同步持久化5003ms，工具及服务配置存储均设5s期限；现有日志未标请求path，不能唯一断言routes PUT或runtime PUT。当时usage已接受队列排空，不将其直接归因于积压。B2本轮0测量阶段、三次真实排空和恢复检查通过；独立B2成功记录不拼接改判本轮full。

full过载为14/17原PASS：queue_overflow在原drain期限结束时仍inFlight39、queued8、客户端unfinished266，属于真实未排空，不能称快照噪声。square_sub2api与spike_with_errors最终accounts/open为0，但原checker的最后5条timeline仍含负载阶段queued>0样本，按原规则FAIL；不追溯改判。该轮实际结束后19381/39181无listener、隔离数据库移除、Redis13空、实例目录删除、候选哈希未变，六项全部通过。

full额外usage观测710行，709条成功、最终1条URLError。最后有效采样accepted=finished=105223、queueAvailable4096，累计droppedPersistRecords=218599、backpressuredPersistRecords=216538。观测在scheduler后段开始，首样dropped64，不声称从进程启动完整采样；accepted=finished只证明已接受工作终结，不能证明成功落盘或零丢失。

defaults8场与quick21场全部通过，各六清理通过；quick的queue_overflow同原profile/阈值下实际排空，unfinished/inflight/queue0，确认此轮未复现full残留，不倒推原full成功。原约5.3s稳态p95符合mock的header800–2299ms、70%stream另30×100ms，不能直接与scheduler的300ms非流基线比较来指称退化。

在原失败完整归档后，仅补工具生命周期：overload在原90s内采足五个连续真实post-drain空样本，样本请求开始与完成都在窗口内，ready/mock成功且客户端/queue/global/pending/upstream全0；未满足时设置原判定器可见的abortedReason，截止后join/final读取不得洗掉失败。B2 setup/restore管理请求30s并记录phase/step/method/path/duration/status/outcome，不保存body/key、不盲重试POST；measurement/drain仍5s、业务15s、饱和10s与p95政策保持。恢复对称检查原/现active账号ID及enabled。13项纯Node工具测试通过；全工具测试最初暴露旧ready mock缺global/pending字段，补齐两个0字段后20/20通过、旧断言保持。测试临时目录显式在worktree内，原失败日志保留。原生产源码/候选、场景profile、原verdict不变。新full另录完整结果。

## 原失败与待完成项

首轮默认完整1675/4/13及全部 panic 保留；4项中共享deadline是实质生产缺陷、两迁移为旧schema夹具依赖缺陷，404原外层3s超时在最终精确复核通过且完整默认通过，未改断言、不将原失败删除。新增测试模块位置曾触发 Clippy `items_after_test_module`，仅将原模块移到文件末尾，原告警日志保留。

B2首轮准备失败（0阶段）及第二轮鉴权401失败（仅Claude基线）保留；最终第三轮严格通过。B15首轮28/44 PASS、16 FAIL与清理失败保留；最终42/44 PASS和全清理通过不追溯改判首轮。

该历史节点当时尚需观测工具补修后的完整full复跑结果；最新结果见本文顶部。原版CLI两个流中错误门禁仍未满足；G3真实双账号录制、官方目录来源、远程CI与实际发布也没有完成。最终证据归档及本地提交在本轮收尾时更新，不将本记录称为全部G7通过。
