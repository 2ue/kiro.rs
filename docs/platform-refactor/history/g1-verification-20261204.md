# G1 平台枚举与数据层本地验收

G1本地完成，基线`693be254`，实施仅在独立worktree `../2ue_kiro.rs-platform-refactor` 的 `feat/platform-refactor`。没有推送、tag、发布或现网操作。G2及后续仍按序推进；本阶段能保存Gemini数据，未注册完整Gemini协议适配器，不宣称真实Gemini生成已可用。

## 实现与接受边界

- 新增Gemini平台/入口协议和三种账号认证组合；创建缺认证按平台默认、显式bearer保留、null拒绝；创建/更新/批量逐条/导入/复制/配置包六写路径统一校验，平台创建后不可修改。
- 目录/价格内存及SQL按(platform,model)分区，Claude旧API保留；Gemini未注册时不借Claude目录/探测。模型提升和两目录只读GET按平台，app重启加载双平台。
- 四个可空分档字段，严格input+read>阈值才切高档价，缺高档项逐项回基础；无阈值旧计费顺序保留。Gemini写价为0，非法单价与阈值拒绝。
- 新版本化迁移`platform-gemini-catalog-v1`，旧SQL/checksum原字节不变；启动严格校验新增列类型/default/nullability、复合PK与CHECK。历史usage平台约束NOT VALID，既有JSON/rollup不回写。
- 管理配置包v2及v1兼容补Claude计数；两平台同名目录/价格可共存，非法Gemini非规范/空ID及同平台重复原子拒绝。Claude既有自然键边界保留。跨平台复制重置auth/header/beta/models/mapping。

## 最终源码与门禁

272个Rust/SQL/Cargo文件冻结，候选SHA256 `acdbf5cc54437980a204bf49cd2aeb74858c4a9c3579c005cd4edb19dae10205`，源码零漂移。Rust1.92/jobs1复用共享target，全程串行Cargo；没有重跑R9三小时负载。

| 门禁 | 实际结果 |
|---|---|
| 默认完整 | 1406通过/0失败/13忽略，测试858.46s |
| 无默认完整 | 1406通过/0失败/13忽略，测试797.98s |
| 独立时序 | 8通过/0失败，62.15s |
| Clippy更新 | 561≤598；新增主要为G1显式平台API尚待G4/G5使用的dead_code |
| 无默认生产check、fmt、候选debug构建 | 全部通过 |
| 模块依赖、协议字面量强制 | 0/0，检查脚本不扩allow |
| UI | 179通过/0失败，生产构建通过；保留既有chunk大小提示 |
| 原资产/断言审计 | 74项旧golden/快照/SQL/CI资产字节同（Clippy基线按门禁更新除外）；48golden完整矩阵内执行；无未知旧test丢失/ignore变化 |

两个旧阶段测试按G1契约重命名升级：导出format1→2、忽略platform→严格平台默认/拒绝。其他旧assert差异仅Gemini枚举接受/未知值反例及ModelPricing expected补四None；价格数字、usage/golden算法断言未弱化。完整静态差异见[证据](g1-evidence-20261204/static/stage-assertion-review.json)。

## 真实本地PG与HTTP

使用本任务专用PG35432、Redis36379/13，随机owned DB/namespace，固定服务19392/拒网代理19393；没有真实账号或远程上游调用。最终[summary](g1-evidence-20261204/runtime/summary.json) **123项检查全部通过**，six cleanup全部通过。

完整副本来自R9`693be254`的18表与合成数据。正式maintenance两次成功；17业务表行数/canonical SHA完全同，历史usage JSON（缺字段/Claude/旧字符串/null）与rollup不变；旧marker/checksum/applied_at保，仅新增G1；第二次结构/数据/marker完全幂等。双平台同名模型/价格复合键与migrateOnStart=false实际启动通过。合成数据不代表生产规模耗时。

HTTP证明Gemini三认证与缺省/显式值、非法组合400、update平台不可改、同平台copy保留和跨平台reset、未注册test/discover外连前拒绝且假上游0请求；Gemini入口未挂载404。v1补齐4实体计数准确；v2含账号/场景/请求密钥/双平台同名目录价格完整往返相等，再preview无变化；16类非法包同时携合法修改仍整体400且完整导出不变；脱敏包可preview不可apply；重启后目录/价格双平台字段保留，Gemini内存目录不串Claude。3次定价外连被本地拒网代理拦截，真实上游0。

## 原失败与修正

S1默认完整1400/1/13原失败保留：新增DB组合CHECK阻止故意坏auth夹具写入。仅该测试独占schema绕过CHECK，原五轮十三种严格decode隔离断言保留，单独1/0回归与S2完整均过。

动态首轮完整迁移已过但后启动沿数据库旧监听端口失败；工具加既有CLAUDE_POOL_HOST/PORT部署覆盖固定owned端口。HTTP第一次完整包差异唯一为场景缺id后生成1，夹具明确id=1；再重启差异唯一为Claude既有manual价格sourceUrl规范成manual，夹具采用其规范值。未忽略比较字段、未改生产代码。端口清理用SO_REUSEADDR处理TIME_WAIT且仍核listener。全部原失败/诊断摘要保留于[intermediate](g1-evidence-20261204/README.md)，含合成密钥的诊断raw已删除。

工具的复制夹具最初用了from/to未知字段、账号test漏必填model，动态前经独立DTO审阅修正并加源非空强断言；最终运行使用真实字段。静态自检96项通过，不能替代上述动态结果。

## 证据与回滚

[证据入口](g1-evidence-20261204/README.md)包含冻结、原日志可逆gzip、动态摘要、对照快照、独立审阅和执行工具。应用迁移后的旧版回滚须完整数据库快照；仅删Gemini模型行不能恢复旧约束/主键。本轮只清自己随机DB/schema/namespace，保留专用容器与共享target供后续。
