# G5管理接口与平台统计本地验收

基线G4 `b8446807`。模型/价格、账号状态/复制、审计、records/raw原文、统计与清理接口已接入显式平台。None沿用旧接口路径、Redis键与缓存；Some统计以PG平台leaf为权威，历史不足返回409，不回全局结果。

## 实现与一致性

五类双平台leaf共10表、七个union/detail view与coverage/generation形成平台统计；正式双写保留旧40列算法及R6显式platform来源。平台清理使用持久scope、max(global,target)水位、同事务coverage重验和精确Redis snapshot CAS。保留明细不能重建全历史时诚实拒绝；conversation prune后重放不复活已裁剪key。

统计用独立连接export REPEATABLE READ snapshot、每store单闸门与有界等待，避免占业务pool造成pool=1死锁。实际HTTP发现完整Dashboard反复导入同一快照读取coverage形成放大，修为本次immutable snapshot内一次coverage缓存；普通live scope不缓存，实际每数据事务仍读取并重验coverage。SQL表标识符替换保raw/reported列别名，单体overview也走平台查询并返回coverage。

rawUpstreamUsage保存最后真实上游JSON对象，attempt隔离，超大最后对象整体省略，不回退成陈旧对象；投影/repair不污染原文。模型写默认Claude、读默认两平台；同名模型隔离，Gemini写价恒0，分档显式零保留。审计在账号删除后仍按持久平台查询。

## 验证

| 门禁 | 最终结果 |
|---|---|
| G5定向 | 33/33，包含3项PG交错和2项完整Dashboard/coverage复用测试 |
| 平台统计 | 首次10/1，定点1/1后整组11/11；原busy失败保留 |
| 平台清理PG/Redis | 8/8 |
| scope/审计与旧None路径 | 前轮10项全部通过，算法后续仅snapshot读优化与lint清理 |
| golden | 两项测试通过，覆盖48固定用例 |
| Clippy | 549≤573当前基线且≤598 R0上限，未改基线 |
| 无默认生产check、默认debug build、fmt | 通过 |
| 两项强制checker | 模块依赖0、协议字面量0 |
| HTTP/真实PG/Redis | 254检查无失败，fixture及停服后全部清理通过 |
| 真实worker重启 | 34检查无失败，同binary/config、新PID恢复同job/platform/progress，再resume完成，全部清理通过 |

完整Dashboard在pool1/2/3各执行Claude2条/Gemini3条的真实双写数据，原20秒deadline内核计数、排行与hourly，pool1实际coverage读取有界；256次clone重复预检不增加PG coverage SELECT，实际query事务仍读取，live generation变更始终可见。PG锁交错证明取消后exporter关闭/gate恢复/writer继续、Overview旧快照与后续新快照、清理水位等待后覆盖失效拒绝且不删除。

HTTP成功轮 `e25c8adc9cda` 的AccountRisk真实非空None4/Some2，raw/reported计数同样4/2；records先filter再分页、同名模型、零价分档、审计删除后平台与cleanup pause/resume均通过。该轮直接SQL明细fixture没有维护rollup，因此overview只核形状与coverage；含数据overview由真实PG测试和G7实际dispatch双写补证。

worker成功轮 `55fdc0f0dfd1`：PID13613→15169，暂停processed1/batch1，重启后同job及Gemini范围，PG未删除目标仍1条；真实resume完成processed2/batch2，PG未删0。Claude完整PG行/Redis item哈希与索引分数全过程一致；配置与binary SHA不变，gateway/namespace/schema/业务Redis清理全通过。

冻结生产候选SHA `e722705551f4de1a8930735aed61ca7481afd6d7c6764ec1cb1e1f8d40ae2981`，最终Rust源码与记录freeze零漂移。最终默认/无默认全套与客户端/负载统一在G7执行，本步不冒称已完成。

## 原失败与边界

首次编译缺导入/泛型和测试私有Config字段，修正后通过。工具曾有RESP bytes编码、PG短时区解析、fixture遗漏account路由事实及假设不存在remainingRows等缺陷，全部保留原失败，按真实DTO/数据修工具，未给产品加字段或放宽断言。两轮同Gemini Dashboard20秒超时推动上述生产优化，修后按原deadline通过。并发Summary曾snapshot gate5秒busy，定点及整组复核通过，未证明首次唯一根因，未改5/10秒门限。

证据入口：[G5](g5-evidence-20261205/README.md)，过程见[检查点](g5-implementation-checkpoints-20261204.md)。不涉及真实上游或发布；G3录制与官方目录仍待来源。
