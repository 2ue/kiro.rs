# 实施进度

更新：2026-12-07。**跨机器继续工作从[继续工作指南](继续工作指南.md)开始**：已完成、距离完整目标的六个任务包、新机器命令、验收及证据格式均可按索引执行。

当前分支`feat/platform-refactor`，已按明确指令快进合入记录分支并push到`origin/feat/platform-refactor@5035c328`；后续本指南为文档补充。原产品最后实现`3e9066da`、进度`d09f10c7`，源自`claude-main@4865c657`（1.0.21）；尚未合入claude-main、未发版、未升级生产。旧历史中“不推送/原分支停在d09f10c7”只描述当时，当前以本段为准。

记录补充：首次记录提交`8f344383`后，按最新要求追加原始/整理后需求、方案、34项决策取舍、运行与验证策略、39项现象及处置、资料来源/快照；产品状态与原835条源会话范围保持，入口见上方完整记录。

2026-12-07交接补充：跨机器指南、W0–W5任务卡、A/B完整验收表、专用Compose、仓库级核验与SDK恢复工具；按明确要求提交[58项本地测试产物](history/handoff-artifacts-20261207/README.md)，约3.8MB。不同目录/空HOME离线恢复已验证，未重跑产品/真实上游测试。

## 目标与边界

按 R2→R9→G1→G7 完成平台重构、Gemini账号、前后端平台区分及usage整形。Gemini `has_cache_creation=false`，缓存写入恒为0并回input，成本下限只补input/cacheRead；Claude既有行为及48golden保持。

每步全部门禁通过后中文提交（含Co-Authored-By）；当前特性分支提交/push已明确授权，不打tag、不发版、不修改main或现网，claude-main整合另计。2026-12-04继续实施决定：R9本地验收/提交后推进本地G1–G7，实际发布单独待授权与真实结果；G3两个真实Gemini账号/录制样本与G7发布均需真实结果。2026-12-06已授权使用新提供的一组账号低频真实测试，未授权真实压测或发布。接口权威为[已接受契约](R2-接口契约修正建议.md)与[完整步骤](05-第一期实施步骤.md)，第二期见[09](09-第二期实施步骤.md)。

## 当前阶段

| 步骤 | 状态 | 证据 / 下一目标 |
|---|---|---|
| R0 | 完成 `3946a228` | 基线Clippy598，golden/快照与检查脚本 |
| R1 | 完成 `5b25ec5f` | 骨架与无依赖模块搬移 |
| R2 | 完成 `9474a323` | [模型/计费/骨架验收](history/r2-verification-20261202.md) |
| R3 | 完成 `68602649` | [usage整形验收](history/r3-verification-20261202.md) |
| R4 | 完成 `19a7770d` | [最终验收](history/r4-verification-20261202.md) |
| R5 | 完成 `c0f1d437` | [请求侧/gateway/dispatch验收](history/r5-verification-20261203.md) |
| R6 | 完成 `3df1cdca` | [数据层验收](history/r6-verification-20261203.md)：完整旧结构真实迁移/幂等、HTTP配置包往返通过 |
| R7 | 完成 `bab232ef` | [调度平台分区验收](history/r7-verification-20261203.md)，双矩阵1373/0/13、quick21/defaults8及资源补证PASS |
| R8 | 完成 `7f7a712d` | [清壳验收](history/r8-verification-20261203.md)，双矩阵1373/0/13、时序8/0、Clippy551≤598、依赖0 |
| R9 | 本地实施/验证完成 `46bfd70c`；发布未完成 | [最终本地验收记录](history/r9-verification-20261203.md)：S3常规门禁、A12共66场/209阶段、A13两版完整六场全部通过；比较字段一致，219行本地核销完成 |
| G1 | 本地完成 `b2f57c80` | [平台数据层验收](history/g1-verification-20261204.md)：双完整1406/0/13、时序8/0、Clippy561、HTTP/完整迁移123检查与六清理通过 |
| G2 | 本地完成 `e48455e4` | [路由平台/容量验收](history/g2-verification-20261204.md)：双完整1449/0/13、时序8/0、Clippy573、HTTP378项与六清理通过 |
| G3 | synthetic样本已接入；真实录制待验 | [样本边界](history/g3-synthetic-fixtures-20261204.md)，52case供G4本地mock实施 |
| G4 | 本地提交 `b8446807`；真实目录待验 | [验收](history/g4-verification-20261204.md)：默认1620/0/13，无默认先1612/8/13后同binary完整1620/0/13；时序8/8；最终Gemini167/167、G4定向67/67、48golden、Clippy558及check/build通过；全套后夹具与lint变化边界保留 |
| G5 | 本地完成 `d3fa2602` | [验收](history/g5-verification-20261205.md)：最终33+11+8与48golden通过，Clippy549/check/build/fmt与两checker通过；HTTP254项及真实worker重启34项/全部清理通过；原失败保留 |
| G6 | 本地完成 `03e7f716` | [验收](history/g6-verification-20261205.md)：Node219/219、tsc+Vite、13面与四编辑入口；最终隐藏模型/清理scope及布局/history409三场1280截图通过 |
| G7 | 本地实施/验证提交 `3e9066da`；完整验收未完成 | [最终组合验收](history/g7-verification-20261205.md)：5804候选双完整1686/0/13、runtime6/6、最终时序8/8、Clippy549；full38、defaults8、quick21与独立B2全部PASS/清理通过；Claude六场及原语义比较一致。B15完整42/44PASS、CLI2FAIL；真实录制/官方seed/发布仍待验。[证据](history/g7-evidence-20261205/README.md) |

## 最近验证

2026-12-05最终候选5804…：双完整1686/0/13、runtime6/6、Clippy549；双完整后仅ignored恢复测试setup变更，后跑精确1/1+timing8/8与Clippy/fmt/static，生产字节保持。full38/38、defaults8/8、quick21/21及独立B2通过，各六清理；B15 Python/官方JS各16/16，CLI10/12，清理11/11；Claude六场、等长工具输入下原比较器全部一致。full持久化drop273338保留，不声称usage零丢失。最终335文件冻结与原失败见[G7](history/g7-verification-20261205.md)。

G2最终双完整1449/0/13、时序8/0、Clippy573≤598、生产check/fmt/build、UI184/0+构建与两checker0/0通过；270源码冻结零漂移。真实本地PG/Redis的378项HTTP检查及六清理全部通过，详见[G2](history/g2-verification-20261204.md)。无真实Gemini上游调用。

G1最终双完整1406/0/13、时序8/0、Clippy561≤598、无默认生产check/fmt、UI179/0+构建与两checker0/0通过；272源码冻结零漂移。完整R9合成副本真实正式迁移、配置包HTTP、复制/重启共123检查与六清理全部通过，详见[G1](history/g1-verification-20261204.md)。未真实调用Gemini。

R9 S3最终默认/无默认完整均1373/0/13（823.99s/948.48s），独立时序8/0（78.00s）、Clippy549≤598、A7/fmt、UI179/0+构建均通过；260源码/SQL冻结零漂移。普通debug候选`/tmp/platform-refactor-r9-candidate/claude-pool` SHA `fa53dfd70b00f621c1d3df1886fd8483aaa98d576e83cce9eb5a33cf8294d7b4`。全部旧tests/断言/保护资产保持，扩展语义审计尾项已收口。

A12 quick21/defaults8/full37共66场景/209阶段全部原PASS，每组六清理通过，105审计产物和66原报告hash复核一致；22开环原verdict副本重放及8个100秒资源硬判通过，见[最终审计](history/r9-evidence-20261203/load-final/README.md)。三个进程late末累计dropped分别59832/3618/253898，backlog3246/3671/0，不能称全部落盘。历史基线仅旧14章通过记录与九runner原字节可追溯，不冒认同输入性能A/B。

A13当前与1.0.19各完整六场PASS、逐场usage关联完整、各组六清理通过；同native CLI2.1.280与同mock、同策略串行执行，比较器全部字段一致，见[最终对照](history/r9-evidence-20261203/cli-final/README.md)。原HTTP400、normal数组漏采、usage串场失败保留。219行完成本地核销（206阶段/定点、12R9、1项R212延期G1）。无生产源码漂移，无重复Cargo。

R8默认/无默认完整均1373/0/13（545.78s/614.11s），独立时序8/0（58.01s），Clippy551≤598、UI179/0+生产构建、fmt/diff通过；252源码冻结零漂移。旧1408tests、6682测试断言（6810全源码断言）保持，新增22SSE固定fixture断言后为6704/6832；54旧资产原字节。模块依赖24→0，协议字面量13待R9。旧SSE独立导出两份原字节同后退役；详细失败/修正及验收见[R8](history/r8-verification-20261203.md)。

R7已提交`bab232ef`，quick21/defaults8及独立资源补证PASS，原时序失败及证据边界保留；详见[R7](history/r7-verification-20261203.md)。R6`3df1cdca`的完整旧结构合成迁移及真实配置HTTP往返见[R6](history/r6-verification-20261203.md)。

## 活跃TODO

1. W0：按[新机器准备](handoff/新机器准备与命令.md)完成仓库级核验、隔离环境与本机候选；旧SDK/CLI固定路径工具需要迁移，不依赖原会话/旧target。
2. W1/W2：一组账号已给但未测试，原双账号真实录制和官方目录仍待验；新机器从持有人安全配置key，允许低频真实测试，压测仅mock。详[任务卡](handoff/剩余工作与完成标准.md)。
3. W3：原版GeminiCLI v1/v1beta posterror静默成功；用实际修复客户端或已修官方版完成原B15，不改503/oracle。
4. W4：逐请求对账解释usage drop273338，区分本地拒绝采样和应落账请求；当前不能宣称零损失或生产账本已验收。
5. W5：特性分支已push；claude-main整合、最终远程CI、tag/镜像发布尚未执行，发布授权另计。原目标不缩减、不虚报complete，验收见[清单](handoff/验收与证据清单.md)。

## 资源与后续检索

专用PG `platform-refactor-test-pg`（35432）、Redis `platform-refactor-test-redis`（36379）保留复用；只清本轮隔离schema/随机DB及专用Redis。负载三组及本轮CLI均已结束并清理；负载使用19381/39181，CLI使用19391/39191，两者共享Redis13并严格串行；不操作`kiro-rs-*-local`。全部目标完成后移除本轮容器，共享target不删。

更早历史见[归档](history/progress-through-r2-20261202.md)。Gemini草稿 `feat/gemini-protocol-draft@5ecf87ae` 仅供G4参考，不代表真实验收。R5旧预研 `/tmp/platform-refactor-r5-readonly-plan-20261202/README.md` 中permit入cache建议已被新候选纠正：保持原generate立即释放与count_tokens函数末释放，不缓存permit。
