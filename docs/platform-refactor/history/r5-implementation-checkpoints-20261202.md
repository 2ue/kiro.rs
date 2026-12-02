# R5 实施检查点（未验收）

2026-12-02，基于R4 `19a7770d`，独立worktree/feat分支不变。当前阶段见[PROGRESS](../PROGRESS.md)。本文件不代表R5门禁通过。

## 接口与归属决定

执行上下文权威dispatch，gateway构造；budget实现common，不进contracts。补丁纯记录common/contracts、JSON pointer算法common，Claude builder保允许列表和单model字节快路。ProtocolAccountView用小认证/profile枚举由caller一对一映射，不含完整账号、override或运行态。

路由feature/count为对象安全Send Future，保持generate多模态permit立即释放、count到响应末释放，不缓存permit；目录锁不跨await。模型上限由gateway经models算纯值。上游按prepare_body→url→headers→caller通用override→finalize(beta/session)→caller content-type，保原顺序，避免把override通用规则塞适配器。

## 已集成（尚未最终门禁）

- Claude types/probe整迁，旧桥；types原890行不变，probe只路径+fmt。中立50MiB body常量单源。
- 预算9461字节原文入common；原3测试/assert随迁。
- body_patch纯值/算法/builder三层拆，5旧测试保持。
- 5feature（image/payload/prompt）整迁，56测试只路径+fmt，旧桥。
- AppState/capture/route middleware入gateway，旧auth/CORS暂保；准入/key limits入gateway，过渡envelope待接。
- upstream4方法/最小view/common URL算法已接，prepare caller经trait；旧helper重复与旧request字段尚待清理。

首轮fmt check仅mod/import排序未过，未运行Cargo；format后S1 check完成（2m00s），194编译告警为中间数，不代表最终Clippy。该检查期间有新gateway未冻结变化，只作结构接线反馈，不作最终验收。后续各批冻结后主串行验证，不并发Cargo。

## 下一批

入口/功能真实trait、DispatchRequest与ctx.adapter传递、account拆dispatch内部簇、统一gateway/router/admin、本地端点与请求诊断，删除anthropic生产目录。所有原断言/快照保持，最终完整双矩阵/时序/Clippy≤598/UI仍需全跑。

只读候选：`/tmp/platform-refactor-r5-contract-candidate/`、`/tmp/platform-refactor-r5-upstream-candidate/`。迁移静态证据：`/tmp/platform-refactor-r5-{types-probe-migration,feature-migration,budget-migration,middleware-migration}/`。未编译候选不算通过。

S2默认cargo check通过（1m03s，208编译告警为临时桥/重复helper中间数，未当最终Clippy验收），`/tmp/platform-refactor-r5-s2-check.log`。此轮开始后源码保持冻结；随后继续runtime/entry/dispatch集成。

S3 cargo check通过（32.74s，197编译告警为中间数），`/tmp/platform-refactor-r5-s3-check.log`。第一次test --no-run失败：拆reasoning测试少import `deserialize_messages_request_with_probe`，仅补测试import，原assert不变；33838串行重编测试binary，`/tmp/platform-refactor-r5-s3-test-build-retry.log`。本批新增runtime/thinking/reasoning/body/apply拆分，原stage/错误/permit等价审计见`/tmp/platform-refactor-r5-{runtime-config-migration,thinking-migration,probe-split,apply-migration}/`。


S3测试二进制重编通过（4m57s）；同binary定向251 passed / 0 failed / 0 ignored，231.08s，`/tmp/platform-refactor-r5-s3-targeted.log`。该结果仅覆盖S3冻结源码，后续迁移未借用为验收。

S4物理迁移已完成：account调度实现及7个route模块、tests/golden移dispatch，旧account显式桥；9迁入文件原字节哈希与4既有dispatch文件原字节保持。迁移28项静态校验通过，审计`/tmp/platform-refactor-r5-dispatch-migration-plan/migration-result.json`。入口router/handler/auth/body/envelope物理移gateway，保原断言；旧pricing/cache/builder/tracker兼容测试移新领域测试模块，尚待新binary验证。RequestContext/DispatchServices契约已建立，缓存/入口trait正在接线；未运行新Cargo。

共享target保留；截至本批磁盘可用约4.2GiB，未清理其他分支incremental或服务。计划在本批全部源码停止写入后合并一次串行check/test编译。`goal`已核对active，不代替阶段门禁。旧会话R9真实发布和G3真实凭据仍为事实依赖，尚未进入，未伪造通过。


S4后半：dispatch按03拆出15簇，脚本匹配469/472项，3漂移函数留根；迁移时378个函数/方法体原字节一致。随后RequestContext/DispatchServices落route_request，DispatchRequest成为真实定义，旧AccountRouteRequest仅过渡alias。去重复id/endpoint/budget/服务引用；started_at保持从原budget单源读取。测试30处预算替换用test-only构造保留旧请求起点，共享case仍保持同Arc；不引入生产第二时钟。13个跨簇推断私有类型升pub(super)，不改控制流。

入口收敛2 handler与registry路由循环，模型展示/计数/JsonRejection/permit在真实ingress/local trait。body_features承接retry trim与nonstream污染清理，core不引用Claude类型；保raw/provided/plain-serde深度。旧anthropic桥及原测试已迁新领域并删除目录，未删除旧断言；1386旧测试静态一对一、7新增cache测试，414入口断言/25路由映射保持。注入预览迁admin但平台依赖后续候选仍待处理。

S4首次检查误调用Homebrew Cargo/Rust1.98，未命中缓存；明确终止exit143，不算有效验证。已纠正为PATH rustup shim +显式RUSTC1.92.0，沿用.cargo共享target/jobs1。正确工具链首轮check失败18错均来自admin import将目录normalize(String)错接common normalize(Option)，只恢复models/catalog公开兼容函数，无算法/断言改动。重试日志`/tmp/platform-refactor-r5-s4-check-retry.log`；源码冻结中。当前未最终门禁、未提交R5。


S4重试check通过40.96s（256中间编译告警，非最终Clippy），`/tmp/platform-refactor-r5-s4-check-retry.log`。随后已应用S5 usage/stream六文件adapter补丁，事件解析调用数不增；未再编译。`ExternalStreamProcessingPlan`保存平台枚举、capture保存平台，raw/usage/debug/zero repair复用同一个adapter。旧默认Claude函数仅cfgtest桥。错误/transport链、preview/envelope及入口AppState适配器绑定继续处理中；不得把S4检查套用到新源码。

静态测试审计1386旧测试一对一，零缺失/重复/ignore变更，7新cache测试；旧assert字面量/比较符/数量保持。测试预算30处更换已修为保起点，含1共享外部Arc case；原2280个dispatch断言token保持。独立证据`/tmp/platform-refactor-r5-test-invariants-audit/`。配置验证函数原文移config，账号override不再反依admin；尚待下一check。


S5错误/发送链已落：显式ctx.adapter用于classify/error type/质量/URL/header/finalize/early终错，原错误优先级及cooldown键语义保持；公共header处理走renderer。入口AppState绑定registry适配器，auth/probe/features/local/dispatch使用同state，count extractor保Axum真实Json错误。preview/admin请求struct/default/Serde保持原文，算法归Claude feature；共享preview结果用中立字符串id，不反依config。envelope随机ID/retry/SSE由renderer实现。count结果采集使用caller提供同步回调，不使适配器依diagnostics，纯CaptureRequestId归common契约。

S5 check首轮2错为preview结果改字符串后item_statuses仍旧枚举slice，已修签名，无断言变更。随后合入test --no-run验证，`/tmp/platform-refactor-r5-s5-test-build.log`，源码冻结。S4两批完整检查已过不替代本次运行门禁；R5仍进行中。检查脚本当前35依赖/13字面量为R5–R9过渡，尚未零化；不能宣称架构最终门禁通过。


S5 test编译首轮失败4项：迁入gateway测试缺Json import、数字命名v1_route两处endpoint漏ctx、测试post_inner需facts而非probe；仅导入/构造访问修复。重试再失败1项为同test缺IntoResponse trait，补import。静态预审未发现不替代真实编译；全部日志保留，未更改assert或忽略测试。最终测试编译`/tmp/platform-refactor-r5-s5-test-build-final.log`运行中，源码保持冻结。


S5最终测试编译通过4m15s（72临时编译告警，非Clippy门禁）；同binary定向187 passed / 0 failed / 0 ignored，37.77s，`/tmp/platform-refactor-r5-s5-targeted.log`。包含缓存7新测试、golden、gateway/目录/预览/快照；未跑全量。随后继续S6最终归属：O10额度迁common纯值+usage运行态；supported能力实际用于响应model开关，feature返回body/facts成对，原effective probe从gateway移动到adapter返回前一次；47流职责item无漂移迁stream_runtime，57函数方法body原字节保持；共享入口纯值及IngressBody正名完成。上述S6源码尚待统一编译，不能借用S5通过。


S6归属及实体收敛完成：生成/构造权威gateway/entry，原预处理request_entry作为其子模块；models/count在根local_endpoints，拒绝记录根rejection，defined-cache解析route_context。请求resolution三Option与features四配置值成唯一组合，client_model独立，tests原direct mutation语义保持。O10与stream纯搬移、supported/FeatureOutcome均已实际接线。正确Rust1.92 S6check通过44.57s（243临时编译告警，非Clippy门禁）；test --no-run6179串行运行，`/tmp/platform-refactor-r5-s6-test-build.log`。未做R5最终验收/提交。


S6测试首编失败2项均golden跨模块调用返回SseUsageProcessingResult私有；只提升pub(super)，原返回值/断言不动。重编41921，`/tmp/platform-refactor-r5-s6-test-build-retry.log`。03/04补真实最终签名和每职责簇归属，保旧桥清理归R8。源码hash`/tmp/platform-refactor-r5-s6-source-hashes.json`；仍未宣称R5完成。


S6测试重编通过4m23s（72临时warning，未最终Clippy）；最后26项行为静态核对GO进入最终门禁，无新最小源码缺口。默认完整矩阵用同binary直接运行、单测试线程、强制真实PG35432/Redis36379，`/tmp/platform-refactor-r5-default-full.log`，session82681。源码冻结；当前不是最终通过。


2026-12-03：S6默认完整矩阵结束：1354 passed / 1 failed / 13 ignored，1608.69s，exit101。唯一失败`storage::postgres::tests::postgres_usage_pool_isolated_from_exhausted_main_pool_for_three_rounds`，`src/storage/postgres/mod.rs:1081`，round0 usage独立连接池写入超过原1秒timeout；原assert与timeout未改。失败日志`/tmp/platform-refactor-r5-default-full.log`保留。同binary定点复测1 passed / 0 failed，8.62s，`/tmp/platform-refactor-r5-pool-isolation-recheck.log`；该结果不替代完整矩阵，也不足以宣称flaky。继续只读调查PG路径、专用容器与同机资源，未提交R5。goal复核active，worktree/feat分支保持。


S6当前冻结源码复核241个Rust文件hash一致；默认完整同binary复测`/tmp/platform-refactor-r5-default-full-retry.log`，session99548，真实PG/Redis、单线程。UI179/0（2.334s），生产构建成功（Vite58.95s）；Rust1.92 rustfmt递归check、git diff check通过，167文档链接0失效。架构报告32依赖/13字面量，报告模式退出0不是零违规验收；逐项R5必要项与R8/R9归属继续只读复核。无新源码写入、无新编译。


补充架构审查确认真实R5缺口：accounts→storage借AccountQualityState造成环；usage/recorder与key_limits直接借PG/Redis且storage反依usage记录类型造成环；usage→diagnostics与diagnostics→common违背02允许表。此前行为26项GO仅证明行为接线，不证明O10完成。主代理中断默认复测99548，exit130，没有完整test result、不计通过；同步只读PG观察32492已自动结束。原首轮1354/1/13失败与定点复测继续保留。决定采用usage定义持久化/额度端口、storage实现、caller注入observer及质量纯值回领域层；不修改允许表或将IO挪common，候选审查后再统一编译。


池隔离只读调查完成：`/tmp/platform-refactor-r5-pool-isolation-investigation/README.md`。失败schema堆页准确匹配`isolated-usage-pool-0`/会话id/18:10:08.901598UTC，事务65133=aborted；已写detail1+totals8+timebucket7+cache_read_total1，证明取得独立usage连接并进入SQL，不是始终等待main池。13相关函数和usage_write/cleanup/schema等字节同R4；1秒约束覆盖整事务。checkpoint同窗但故障时无慢SQL/IO/wait_event观测，延迟来源未证实，无证据支持修改生产SQL或原timeout。默认复测后来因独立架构缺口中断，未完成；观察日志`/tmp/platform-refactor-r5-default-retry-pg-observation.jsonl`保留。


R5依赖尾部审计`/tmp/platform-refactor-r5-dependency-tail-audit/README.md`：已最小修四处生产边——migration验证直config；config/prompt_injection导入直config；PG mapping规则直接models::mapping（保target大小写，不能替换config::normalized）；PG目录normalize直接common::model_id（保Option空跳过）。后两处原通过account桥穿入dispatch再委托，现断隐性反依；SQL、算法和断言不变。其余旧account/model桥仅领域/配置/模型纯值及校验，统一R8清理。新增usage端口/quality/诊断边仍未集成或验证。


S7 O10补丁已集成：quality/capture候选SHA`7ef80843f48a0f80274a90cb6a9c9d25e111d6022bf9087170a95e4c8079079f`；usage ports候选SHA`036ebb521172ef1dd42469ce74b88626c18b51a25c189f92ff6507a5c6cc0474`，8候选文件落地后逐字一致。quality struct/impl原文保持；四组存储端口31完整委托，无默认空实现/新重试/SQL改动，observer由app注入并保持原lazy采集顺序。新增1个observer边界测试覆盖规范化后、水位拒绝前观察，以及shutdown拒绝不观察；旧测试断言未改。固定rustfmt及diff check通过，S7冻结244文件`/tmp/platform-refactor-r5-s7-source-hashes.json`。依赖报告现24项全为R8旧account/model路径桥；未称最终脚本0或R5运行通过。准备独立review后一次Clippy兼编译检查，再重新测试二进制及门禁。


S7 Clippy1.92 all-targets/all-features编译成功1m19s，但692 warnings/180buckets > R0 598，不算门禁通过。`--update`生成的692只作迁移诊断，禁止接受提高上限。原输出`/tmp/platform-refactor-r5-s7-clippy.log`；同Cargo fresh replay保存完整JSONL`...-clippy-diagnostics.jsonl`及解析warnings.json（不重复实际编译）。实际unused70、dead249，相对R4 7/221。已按真实diagnostic集成17文件纯import/cfg(use)清理候选（614旧断言token、算法token保持），预计减少62，未宣称实际数；新增语义map/shard/callback/测试fixture type alias不改变底层类型。新ports复杂tuple别名与确属测试入口的cfg限定继续审查后合批复验，不为过线box大错误或放宽allow。


S7 lint批次：导入候选实际已apply（17文件，保8条旧桥导入不提前R8）；usage/ports与storage返回值五语义DTO aliases已apply，展开后类型/委托完全保持；四个真实仅测试入口加cfg(test)（sse立即flush、route_context retry检查、ErrorResponse request-id builder、count注入typed wrapper），函数体/旧断言不改。保按值UpstreamFailure，不为large_err变Box或加allow。进一步核查payload typed旧管线：runtime模块当前全仓零caller，但编译时保了typed repair大闭包；拟将已退出生产的legacy typed runtime及其独占helpers限cfg(test)，raw生产roots共享helpers继续生产。该变动须完整caller闭包证据与新Cargo确认，不将预估减警当验收。


S8最后lint批已集成旧typed payload独占闭包：runtime当前全仓零caller，限测试编译，payload_guard仅54个独占typed item/impl/const加cfgtest、原算法与23测试保留；五生产raw root及55名共享helper保持生产。候选`/tmp/platform-refactor-r5-payload-guard-test-candidate/payload-test-only.patch`，主git apply check/apply、固定fmt/diff通过。没有整文件屏蔽payload_guard，无新增allow、没有删除测试/算法。S8源码冻结244文件`/tmp/platform-refactor-r5-s8-source-hashes.json`，真实Clippy76802统一复验中，结果未出不预估通过。


S8 Clippy1.92 all-targets/all-features最终553 warnings/158 buckets ≤ R0 598，通过56.13s，基线按新路径更新；不是沿用S7的692。日志`/tmp/platform-refactor-r5-s8-clippy.log`，244源码hash复核零漂移。当前同冻结源码test --no-run48725，`/tmp/platform-refactor-r5-s8-test-build.log`；测试编译和运行未完成，不提前宣称R5通过。


S8测试编译通过2m34s（58普通测试warnings，不替代真实Clippy553），244源码hash零漂移；默认完整矩阵19125用新同binary、真实PG/Redis、强制存储、单线程，`/tmp/platform-refactor-r5-s8-default-full.log`。原S6测试二进制已被正确重编，S6失败日志保留；本轮未借旧运行通过。


S8 lint增量不变量独立核验：244文件冻结全一致，S7→S8仅26文件；205既有测试属性/ignore/assert保持，1000断言宏token与603既有函数body token保持，无测试增删。48golden+4快照+2检查脚本54资产原字节；payload五真实root/50生产函数字节不变、54命名生产依赖闭包无gated item，DTO与活跃feature仍生产。报告`/tmp/platform-refactor-r5-gate-readiness-audit/s8-lint-invariants-audit.json`，SHA`1401b5a8c57ffffdfc82958fa62dd828fb46e19ccde294a1d080c9e3b752c1cf`。此仅静态GO最终门禁，默认19125运行中，未算R5通过。


已将小型脱敏静态证据归档至[r5-evidence-20261203/checkpoint-hashes.json](r5-evidence-20261203/checkpoint-hashes.json)：S8不变量、31委托、usage调用时序及失败池路径源码对比。完整日志仅本地保留；归档不是最终验收。


S8默认完整矩阵通过1356 passed / 0 failed / 13 ignored，715.67s，exit0；含48golden/快照/迁移及原1秒pool isolation三轮。`/tmp/platform-refactor-r5-s8-default-full.log`；原S6失败完整保留，不将本次通过追认为其失败根因已解决。只读PG采样39227已退出，`/tmp/platform-refactor-r5-s8-default-pg-observation.jsonl`。随后串行无默认特性82404经权威run-tests脚本接真实PG/Redis，`/tmp/platform-refactor-r5-s8-nodefault-full.log`。


S8无默认完整矩阵通过1356/0/13，810.13s，exit0；特性测试编译2m49s，日志`/tmp/platform-refactor-r5-s8-nodefault-full.log`。同1秒池隔离三轮通过；PG观察90370已退出。随后串行cargo fmt --all -- --check与权威时序脚本61164，`/tmp/platform-refactor-r5-s8-timing.log`，不并行Cargo，源码保持244hash。


R5最终时序集合8/0，67.84s，exit0；cargo fmt正式命令、diff/174文档链接通过。双矩阵均1356/0/13，Clippy553≤598，UI179/0及构建通过；244源码hash零漂移。R5本地门禁完成，中文提交准备中，未推送/发布；下一步R6。完整最终证据见[R5验收](r5-verification-20261203.md)。
