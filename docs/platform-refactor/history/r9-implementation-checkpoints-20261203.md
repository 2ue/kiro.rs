# R9 实施检查点

2026-12-03，基于R8 `7f7a712d`，仅在`feat/platform-refactor`独立worktree实施；不推送、不打tag、不发版、不碰main或现网。继续execute-ready模式，完整目标未完成。

## S1 归属决策

原13项字面量报告分为普通日志名词1项、下游秘密头阻断2项、测试helper1项、中立清理任务持久列同名9项。密钥头阻断归common/auth的共享认证规则，由dispatch转发过滤和accounts override校验共同复用，保留原全部阻断。测试helper从Claude适配器取得canonical ignored keys。

`usage_cleanup_jobs.stop_reason`本来就是中立任务持久列，不是Claude协议耦合。选择将完整schema与cleanup任务SQL按storage资源归属外置，保持原字节、bind顺序、数据库列及旧迁移checksum；本地FromRow中间行保留原负数钳为0的转换，保持原as usize行为，不新增溢出策略。此项是存储资源整理与同名词法冲突收口，不声称从SQL删除了协议字段。两检查脚本不加allow、不扩ignore、不改扫描规则。

R9本轮仍须原完整门禁；A12 full与A13客户端补证先准备具体可执行输入。远程完整CI与真实发布未执行，不以本地结果冒认，也不越过第一期发布前置进入G阶段。

## S2 共享认证归属

`RequestApiKeyStore`、`RequestApiKeyIdentity`、digest与常量时间比较继续归common/auth：app、gateway、admin与usage同时使用，把实现移gateway会迫使usage/admin反依赖入口层。gateway/auth拥有平台入口认证编排，密钥提取已委托adapter.ingress；common的旧extract_api_key仅服务管理端两种既有认证方式，不参与平台入口选择。公共秘密头阻断同时服务accounts与dispatch。按现有单向依赖保留此真实共享职责，修正文档的“common/auth文件删除”目标，不增加wrapper或扩大common/contracts。

已机械核对账号override黑名单30项、转发过滤15项前后集合完全相同，证据`/tmp/platform-refactor-r9-header-preservation.json`。

## S3 最终迁移缺口与SQL原空白

逐行迁移审计发现gateway/key_limits.rs仍为3行旧转发桥，实际算法已归usage；已删除此桥并将4处caller直接指向usage。零caller的AccountHeaderProfile::uses_anthropic_header_policy删除，Claude适配器保实际画像规则。

common/upstream_usage的raw/raw-cost来源选择及带TTL证据失效的累计仍未按原迁移表落到dispatch，不能以纯重导出例外核销。收口为codec纯读response UsagePatch、dispatch更新累计，保持原slot顺序/锁次数/解析次数与原6tests；纯枚举parse/as_str归契约。最终候选与门禁待本步归档。

九个cleanup SQL原raw字符串末行保留12空格，原字节迁出后会触发Git尾空白及EOF空白告警。CI check-diff要求零退出，选择仅对九个完整资源路径的.gitattributes关闭blank-at-eol与blank-at-eof，保留其它文件与其它空白规则；不使用目录通配或-whitespace。10份SQL原字节hash继续作为独立保护，schema迁移checksum不变。此限定属性作用于各完整文件，不仅原末行，后续修改需以SQL差异审阅把关。

## S4 单平台组合边界

第一期Platform只有Claude，创建/复制写Claude，更新不接受改platform，配置包及严格读取拒未知平台，PG CHECK限定Claude；auth两值×header三值×beta布尔的原12种组合全部允许。集中accounts/platform_rules在G1新增并接六写入口（原09已有此任务），本期不添加无实际策略的全放行validator，不提前缩窄旧组合。03/04已明确该阶段取舍，未假称目标文件已建立。

S1源码260文件冻结后启动真实PG/Redis定向回归；UI179/0和生产构建3.83s通过。

## S5 首轮编译修正

S1定向测试编译E0603：主新增测试helper错误引用私有platform::registry模块；改用已有公开platform::adapter重导出，未扩大可见性。失败原日志保留为/tmp/platform-refactor-r9-s1-targeted.log，修正后S2重新冻结并运行同一集合。

## S6 独立静态审计

相对R8全部1408测试保名、6704测试断言与6832全仓断言逐令牌保持，58保护资产及171fixture原字节同。schema与九SQL资源直接对git基线原raw字节一致；两强制检查0且脚本不变。usage五迁移方法与三个原始字段读取函数保持；JSON解码次数、单次capture锁及raw-before-repair顺序保持。旧首个有效slot曾在candidate和真实累计各读一次patch，新纯codec只读一次，不能声称字段读取次数逐次相同。

## S7 定点测试归属

原terminal_event_tests的sse helper与3项测试仍物理位于dispatch/mod.rs的cfg(test)模块，4个body原样。它们同时覆盖通用SSE多事件chunk边界与adapter终态判定，接受保留dispatch根集成hub和原private scope；原表platform/claude/tests/stream物理目标在本组不采用。03/04据实标明，不用其它12leaf迁移证据冒认本组已物理迁平台。

## S8 扩展定点扫描发现

原D2检查器强制0仍不足以覆盖全部协议细节。对14组定点审阅与去cfg(test)的全核心字符串扫描，发现核心标准流ping生成/提前提交ping名称、非流候选顶层usage判断、估算fallback顶层usage取值及两处debug payload type读取仍需移适配器；管理预览endpoint继续核实际路由归属。保留原检查器规则，不以0报告代替语义审计。S2默认1373/0/13、时序8/0及Clippy549/A7通过记中间证据；仅暂停串行runner父进程，现无默认测试子进程继续运行，不杀其它任务。最终S3收口后重新冻结并运行完成门禁，S2不冒认最终源码验收。

S8 flow四处已按真实接口收口：普通流帧取同请求keepalive_event；精确事件名判定归EarlyCommitProtocol；候选顶层镜像写回条件归UsageCodec::write_candidate_body_usage；fallback只取顶层usage归body_usage_mut。四处完整委托内联后原token一致，ping原字节同、classifier先行与短路顺序同，未改旧tests或assert。两个诊断payload type/请求id与两管理端Generate路径候选仍在最终复核，全部完成后才S3冻结。

## S9 最终S3冻结

四处flow与两处payload type、上游request-id优先链、两管理Generate端点已全部归适配器职责。诊断legacy字段名和时机保持，头选择仍先request-id再x-request-id再anthropic-request-id，先选再decode，无效首头不回退；路径从Claude真实Generate声明取得，preview保/v1根别名，scenario不新增归一。

S2无默认完整1373/0/13、911.64s通过；其Python父进程在子测试结束后恢复，只记录结果后按预期源码漂移退出，未继续fmt或candidate build，退出1不是测试失败。S2全部结果作为中间证据保留。S3重新冻结260文件，清单SHA3cb1f3c073fef37af790b831072015a2fe011a0dac62ec930dd917eda552257d；先定向earlycommit/nonstream/zero/debug/preview/scenario/SSE/golden，之后串行完成门禁。

S3独立增量审计全通过：12文件反还原S2与冻结hash逐个同；准确规则委托内联后flow7/debug3整文件token同，admin2按唯一真实Generate声明还原同。全旧tests/断言/资产保持，已知8尾项闭合。扩展词表剩219命中分类中立持久列、自有DTO、SSE线格式、历史账单endpoint归组/过滤及隔离demo样本，不把这些误称协议耦合。证据见[r9-evidence](r9-evidence-20261203/s3-static-audit.md)。

## S10 运行工具首轮事实

S3完整默认1373/0/13（823.99s）、无默认1373/0/13（948.48s）、时序8/0（78.00s）、Clippy549≤598、A7/fmt全过；普通debug候选一次构建86.62s，SHA fa53dfd70b00f621c1d3df1886fd8483aaa98d576e83cce9eb5a33cf8294d7b4。

真实CLI owned首轮在六case前HTTP400；原report实际已有两账号和applied_accounts_policy，路由保存前失败，proxy日志有运行配置持久化5001ms timeout，尚需HTTP method/path/body补证，不能盲归payload错误。proxy正常退出；原port_free用bind受TIME_WAIT影响导致cleanup一项false，实际lsof两端口均无LISTEN、DB已drop、Redis13空。原失败report和5/6清理结果保留，工具改listener检查另记复核，不覆盖原报告。

负载wrapper首轮在source start-env时Python3.9无hashlib.file_digest而失败，无数据库/服务/场景启动；明确PATH选现有Python3.12后新批次开始，原代码/runner/checker/候选不变。quick normal已实际PASS，后续运行中。

## S11 quick早期usage故障证据

已完成调度case/phase仍PASS，原scheduler不检查usage dropped/backlog。07:24:55.998518Z原server日志明确64条usage三次5秒写入超时后放弃，本轮已保原三次行与日志前缀hash。07:27:46左右一次只读PG快照13连接均idle ClientRead、ready queue/inflight0，仅说明采样当时无等待，不倒推早前timeout根因。R4/R7也有非零drop，不能把本轮直接认定回归或环境导致；不以调度PASS称零损失。最终负载报告须保累计掉落/积压及资源真实口径。

## S12 已完成矩阵与限定证据

quick16调度/45phase、5开环/18phase全部原PASS，各组六项清理通过、源码零漂移；同进程末采样dropped59832、backlog3438，峰backlog4160。原日志18批最终timeout的record_count合计1133，仅为应用放弃的批内记录下限，不是累计损失总量。defaults8/22phase全部原PASS、六清理通过；关闭前晚样本writerAccepted21681/Finished18010、dropped3618，不能用此前中途零drop冒认全组零损失。

full20调度/62phase全部原PASS，独立复核逐项phase声明相同。long_stream_sessions20×30=600全200，实际906973ms；mixed10phase含9chaos与恢复全部齐，恢复959全200；everything storm95.6%、恢复1019全200。defaults/full共7个100秒资源硬判case按原规则重算全过。terminal结论来自原分类聚合，未保存逐响应bytes，不冒认字节重放。full17开环仍运行，整组尚未通过或完成清理。

## S13 最终文档与usage关联审计

最终03/05/09/旧11按生产trait签名收口，测试兼容方法明确cfg(test)，目录复合索引保G1规划；README与保活说明对齐Claude原ping字节，未修改生产帧。784本地文件链接存在性核验零失效，不含远程URL或锚点。文档增量不触发重新Cargo，260源码/SQL仍零漂移。

只读关联审计确认18完整文件、11连接/guard/INSERT函数体保持R8，schema资源展开整文件原字节同；platform写入/汇总成本已来自R6。没有找到R9修改热写/锁/池/配置持久化的具体机制，但未做同输入性能A/B，不能保证所有间接影响为零。5秒是整批事务future上限，不是服务端单SQL耗时。dropped表示应用记为放弃，COMMIT响应附近取消缺逐ID服务端核对时，物理是否写入仍不确定。原writer/队列/timeout保持，不盲扩修复范围。证据见[R9验收](r9-verification-20261203.md)。

## S14 A12最终与A13采集修正

A12三组66场景/209阶段全部原PASS、每组六清理通过。最终离线审计105产物及66原报告/副本hash一致、22开环原verdict副本重放通过、8个100秒资源硬判通过；紧凑材料原字节归档load-final。late末三进程dropped59832/3618/253898与backlog3246/3671/0独立报告，不跨组累计、不称全部落盘。

A13原S2 normal FAIL保留：真实2.1.280内嵌实现证明json+verbose输出事件数组，旧逐行object解析漏采。冻结v2仅修解析/诊断并补native CLI来源与前后hash，原verdict及inspect_output AST、mock字节保持。当前复跑normal/stream/tools/long_stream/disconnect PASS，failover上游500→200跨两账号且CLI成功，但工具取到前一tools场延迟出现的usage，单请求attempts补证FAIL，不能把该场判为通过。原报告`/tmp/platform-refactor-r9-cli-evidence-glaebcz8/report.json` SHA242ceea7337287662e83390a875ef7824f682d594295bab556f1488b764b8ffe，六清理通过。继续修逐场证据关联，不改生产源码/冻结候选或原timeout。

## S15 最终A13与本地核销

v3按本场capture marker→入口requestID全集→逐ID精确usage查询修正采集，原判定/mock/单请求500→200断言保持。当前及1.0.19两组六场全部PASS、逐场关联完整、两组六清理通过；同native2.1.280、同mock和配置、串行同资源，比较字段全同。tools3条、disconnect2条完整，failover同usage含两账号500/200。原S1/S2/v2失败完整保留，不跨轮拼六场。当前100秒末RSS36.36MiB/FD36，上游0、queue/inflight/pendingRelease0。冻结工具、来源、报告/hash及比较已归档cli-final。

219行最终本地核销：206既有阶段/定点、12R9新修复、1项R212已接受延期G1。A1–A16按已约定合成数据/受控上游与历史基线证据边界完成本地验证；不宣称真账号、全部性能等价、远程CI或发布已完成。源码冻结零漂移，文档和证据收口不触发重编。最后diff/链接/原检查器后中文本地提交。第一期真实发布仍为G前置，未自行越过。
