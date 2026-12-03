# R6 实施检查点

基于R5 `c0f1d437`，独立worktree与feat分支保持，goal active；不推送、不发布、不碰main或现网。范围为05 R6与08数据层，第一期枚举仍只有Claude，不提前R7/G。

账号/eligibility加Platform，JSON缺省Claude；PG权威/资格读取严格解析，未知值fail closed。创建SQL固定Claude，update不开放改平台，管理请求结构继续忽略platform。usage字段取ctx或挂载adapter，入口拒绝也不从model推平台。

配置包保持formatVersion1；导出与比较时缺平台补Claude，导入缺省Claude，显式未知平台值拒绝。配置包字段校验与Create/Update管理请求忽略未知字段分开。两条独立配置替换SQL固定写Claude，legacy迁移补缺省，不改UI。

历史rollup不回填：旧JSON缺platform时，减旧delta不能扣入尚不存在的platform桶。原字段存在性仅作解码时的瞬态来源；旧减量、清理、离线重建跳过新platform维度，新写记录全维度。不新增隐藏Serde来源字段、不重写历史JSON。补真实PG回归覆盖混合新旧记录更新、清理与离线重建。

完成标准要求现网结构副本。当前专用DB用于结构与算法回归，不能冒称实际现网副本；已询问本地导出路径或隔离地址环境变量名，未收到前保留此验收未完成，不连接现网。

候选目录：`/tmp/platform-refactor-r6-pg-candidate/`（schema/usage SQL及历史来源）、`/tmp/platform-refactor-r6-accounts-candidate/`（账号类型/SQL）、`/tmp/platform-refactor-r6-usage-candidate/`（usage字段/来源）。子代理只产候选、不直接写源码/DB/Cargo；主集成配置包及跨文件构造后统一串行验证。


S1候选已集成：账号patch4513a3f4、PG patch1ab762bd（schema/usage/write/query/cleanup）、usage字段及入口来源、两处PG测试literal。主补配置包三入口严格已知平台/缺省Claude，legacy账户字段白名单接platform并缺省补齐；管理Create/Update仍忽略该未知字段。两配置替换SQL固定Claude且conflict不改平台；probe与测试pool literal补值。新增配置包往返/旧迁移包兼容测试，原断言保持。独立集成前审查GO，完整文本constraint匹配待真实PG确认。

固定rustfmt/diff通过；冻结244 src +1外部迁移测试文件`/tmp/platform-refactor-r6-s1-source-hashes.json`。S1 Clippy48362兼编译/告警门禁串行运行，日志`/tmp/platform-refactor-r6-s1-clippy.log`，共享target/Rust1.92/jobs1。没有新的真实副本来源或R6最终验收，未提交R6。


S1 Clippy编译通过，553≤598，159buckets，51.90s，`/tmp/platform-refactor-r6-s1-clippy.log`。随后同共享target/jobs1启动`cargo test ... platform -- --test-threads=1`，含新增账号/usage/package与真实PG迁移回归；`/tmp/platform-refactor-r6-s1-platform-tests.log`。仅编译通过不算迁移或R6验收，副本来源仍未提供。


S1定向平台集合191/0通过107.69s，测试编译2m01s；含两真实PG新回归，已实际确认本PG环境CHECK canonical文本、重复迁移、列/索引、行数与旧JSON保持、混合旧新记录update/reset/rebuild/soft-hard cleanup不误扣平台桶。此是专用随机schema回归，仍不替代现网结构副本。随后同冻结binary默认完整矩阵`/tmp/platform-refactor-r6-default-full.log`串行运行，强制真实PG/Redis，源码不动。


UI回归179/0（1.023s），生产构建成功（Vite3.81s），源码未改。默认完整33426运行中，当前无新失败；完整日志`/tmp/platform-refactor-r6-default-full.log`。175本地链接核验通过；08补历史记录归属与新物化平台桶范围的区别，后续平台统计必须兼容历史，不能以新桶代表全历史。


S1默认完整矩阵1365/0/13通过634.88s，exit0，含新平台迁移/历史汇总回归和原pool isolation；日志`/tmp/platform-refactor-r6-default-full.log`。接着串行无默认矩阵`/tmp/platform-refactor-r6-nodefault-full.log`，真实专用PG/Redis、强制存储、单线程。未把现网结构副本项标通过，仍未提交R6。


S1最终只读审查：245冻结文件0漂移，20Rust增量文件中559旧test/3218旧assert全按原顺序保留，另增1平台assert、9新增测试，54验收资产原字节。11完整literal都含平台、7PG读取严格SQL列权威、6历史presence传递完整；maintenance/索引/旧8SQL版本机制无漏。源码GO剩余门禁，no-default40614仍跑，真实副本来源仍缺不伪造。小型证据归档[r6-evidence-20261203](r6-evidence-20261203/checkpoint-hashes.json)，详细本地报告`/tmp/platform-refactor-r6-final-readonly-audit/README.md`。


S1无默认完整矩阵1365/0/13通过753.80s，exit0，编译2m17s；日志`/tmp/platform-refactor-r6-nodefault-full.log`，含平台两PG回归和原pool isolation。随后正式cargo fmt及独立时序集合串行运行，`/tmp/platform-refactor-r6-timing.log`。真实结构副本source仍未提供，阶段仍未最终完成或提交。


S1独立时序8/0通过70.39s；正式cargo fmt、diff与181链接通过，245源码无漂移。全部本地代码门禁完成，但真实现网结构副本source未给，R6保未完成/未提交、不跨R7；[验收记录](r6-verification-20261203.md)。没有运行中Cargo/测试，保留专用PG/Redis供后续副本验证复用，未操作其它服务。


副本来源仍未提供；补一份只读对照工具候选以准备实际副本验收，不执行迁移或Cargo。扩大本地检索只发现另一套kiro表的旧诊断查询，并非claude-pool副本，未采用。工具首版31项模拟检查通过，但专用PG合成schema真实capture失败exit2：PGDATABASE中的完整URI未被libpq展开，客户端仍采用默认role/socket。已明确作为工具缺陷修正为URI分字段PG环境传递，候选未集成，不能把模拟通过当真实可用。自检资源仅`/tmp/platform-refactor-r6-copy-tool-selfcheck/owned-resource.json`登记的本轮随机schema，绝非现网副本；Rust245冻结清单无变化。


副本工具第二版URI拆PG环境后真实合成PG自检仍失败exit2：libpq把空PGSERVICEFILE解释为服务文件路径，空值不等于unset。继续改为宿主仅非空实际连接字段、Docker固定wrapper移除硬编码未设连接变量，不将秘密插入shell/argv；首两版模拟自检不能代替libpq真实连接。工具仍只在/tmp，业务Rust源码和已通过门禁不变。


副本只读对照工具最终SHA`388180d8a708059a38c702f50bd9115a7dd892af90a15d4ec1b13a9b21270b51`通过真实专用PG工具自检：迁移前后capture/compare0；内容变化SHA拒绝、缺索引拒绝、同报告/覆盖拒绝；4报告0600；临时schema已drop、cleanup0。URI独立env与Docker未设字段unset修正后连接成功，前两轮失败保留。工具已入[validation](../validation/README.md)，单RR只读COPY摘要，不存明文，不执行迁移/编译。50项模拟及真实合成PG证据归档；严格不作为现网结构副本验收。Rust245冻结文件无漂移，不重复Cargo；目前仍缺实际副本source，R6未完成/未提交、不进入R7。


第三轮副本来源阻塞核验：上一轮完成只读对照工具及真实合成PG自检，属于实际进展；本轮重核仍无提供的副本路径/隔离地址环境变量，245Rust冻结0漂移、全部本地门禁保持、无运行任务，自检schema已清理。原05约束R6验收后才可R7，当前没有可独立推进的必要工作。goal按连续三轮同一真实依赖规则标记blocked，完整R2→R9→G1→G7目标不改、不标complete；R6未提交，不重复Cargo或以合成副本冒充现网结构来源。


2026-12-03 最新决定：按“不能mock么”将R6副本口径改为R5完整旧结构＋合成数据，在专用真实PG隔离数据库执行候选正式迁移；不再要求生产导出。此前把来源约束解释过严，原阻塞历史保留，当前恢复执行。更新05/A14及活跃进度，不扩大取消Gemini真实账号或发布门禁。245Rust源码冻结零漂移，复用所有已通过代码检查，只补一次jobs1普通binary构建供maintenance/HTTP使用。Goal工具仍显示旧blocked且没有恢复接口，完整目标不改，实际工作持续推进。


本轮最终执行完成：完整R5结构18表/20旧机制索引/6可达marker，6账号12usage所有表有夹具。冻结候选正式maintenance两次exit0（2.956s/1.701s），17业务表摘要、旧marker时间/checksum、sequence与JSON来源保持，after1=after2，copy compare双0。首轮HTTP严格比较失败定位为SQL最小夹具非正常保存固定点；R5/R6原规范化源码一致，原真实apply规范化后不改比较重跑10项通过。配置真实apply、legacy缺platform与非法平台拒绝均通过；2旧usage摘要保持。两本轮DB/HTTP/Redis namespace已清，源码245项冻结零漂移，R6本地完成待提交；详见最终验收及证据。
