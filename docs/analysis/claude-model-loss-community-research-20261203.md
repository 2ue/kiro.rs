# Claude 从账号目录消失与空回：社区证据调查

日期：2026-12-03。研究含上游 hank9999/kiro.rs、三个活跃或有相关修复的 fork，以及 Kiro 官方问题区、kiro-gateway 和 Magpie 插件。结论仅覆盖列出的源码与公开记录，不代表遍历所有 fork，也未用账号复现社区方案。

## 判断

**已找到“代理目录缺 Claude、IDE 仍可用”的具体修复候选；未找到能可靠恢复“IDE/Web 也缺 Claude且无法调用”账号权限的公开自助办法。** 后者确有多个独立付费账号报告。目录缺失可以由服务端 entitlement、查询来源、端点或本地缓存造成；单凭 `INVALID_MODEL_ID` 无法区分。

请求筛查可以减少某类请求进入本地账号的暴露，并可转交其他上游；没有证据证明这些关键词直接导致上游撤权，也不能承诺筛查会防止掉模型。空回是另一条链路，不能把空回、拒答和模型撤权混为一个错误。

## 有价值的社区记录

| 现象与来源 | 具体处理 | 证据强度与适用范围 |
| --- | --- | --- |
| [magpie-community/plugins PR 1799](https://github.com/magpie-community/plugins/pull/1799)：同一 social OAuth 账号在 IDE 有 Claude，插件 CLI 目录没有，显式调用报 INVALID_MODEL_ID | 为 social OAuth 补查 `origin=AI_EDITOR` 的 IDE 目录，处理分页；Claude 改走 IDE GenerateAssistantResponse 端点；API Key、IdC 和非Claude保持原链路 | PR 尚未合并，head `0df6b514234c23f50dea4d162ac03e123d2a9163`。提交者报告 Windows 同账号 Opus/Sonnet 5.5 HTTP 200、254测试通过。评审又指出当前 IDE 包使用 `*.kiro.dev`，建议目录补全后保留runtime生成路径；端点选择仍有分歧，不可直接照搬PR当定论 |
| [jwadow/kiro-gateway PR 293](https://github.com/jwadow/kiro-gateway/pull/293)：迁移runtime后动态目录失效，总是展示静态兜底模型 | 模型目录独立走 `q.{region}.amazonaws.com/ListAvailableModels`，生成继续runtime；刷新失败保留最后成功目录 | PR尚未合并，head `eb6794287f2ea18e21430d0733ea8e302999e420`。提交者报告IdC us-east-1实际从静态13项变成账号真实10项，1697测试通过；修复目录来源，不能恢复被组织禁用的模型。未验证其他region |
| [Kiro #12612](https://github.com/kirodotdev/Kiro/issues/12612)、[#12074](https://github.com/kirodotdev/Kiro/issues/12074)、[#12155](https://github.com/kirodotdev/Kiro/issues/12155)、[#11772](https://github.com/kirodotdev/Kiro/issues/11772) | 多位 Pro/Pro+/Power 用户报告 IDE/Web 同时无Claude而其他模型存在；有评论将其归为entitlement或目录问题，要求关联支持case | 与本次“掉模型”描述接近。没有找到可复现的自行恢复步骤；issue被机器人标记重复/关闭，不代表已修复。entitlement解释来自评论，不能据此认定每个账号的封控原因 |
| [上游 #103](https://github.com/hank9999/kiro.rs/issues/103)、[#55](https://github.com/hank9999/kiro.rs/issues/55) | 讨论IDE预使用、环境/IP/账号来源、换号 | 经验判断，没有对照实验或恢复同一账号Claude权限的代码；不作为“防封成功”证据 |
| [BenedictKing fork PR 2](https://github.com/BenedictKing/kiro.rs/pull/2)、[PR 3](https://github.com/BenedictKing/kiro.rs/pull/3) | 粘连、端点选择、导入冒烟、健康状态、INVALID_MODEL_ID错误归因 | 两个PR均 closed、未合并。属于诊断与调度改进，不是撤权恢复 |
| [AIClient2API #395](https://github.com/justlovemaki/AIClient2API/issues/395) | 社区报告同账号在不同反代/代理条件表现不同；400参数、429、403 token/profile问题混杂 | 可用作对照排查线索。降低频率、换代理或换账号的建议没有证明恢复“IDE/Web目录均消失”的同账号权限 |

## 源码复核范围

按查询时远程 `master` 固定 SHA 下载 `src/kiro/provider.rs` 与 `src/anthropic/handlers.rs`，只读核对：

| 仓库 | SHA | 观察 |
| --- | --- | --- |
| [hank9999/kiro.rs](https://github.com/hank9999/kiro.rs/tree/3c9723fc8968c2aa1c4a5eb131bf2bcd45358117) | `3c9723fc8968c2aa1c4a5eb131bf2bcd45358117` | HTTP错误重试、凭据切换；未在这两个文件找到账号模型撤权恢复实现 |
| [freebattle/kiro.rs](https://github.com/freebattle/kiro.rs/tree/989bfc85833459ce92ca2e2d91c83b00ca06ed5d) | `989bfc85833459ce92ca2e2d91c83b00ca06ed5d` | 类似HTTP级重试；未在检查范围找到撤权恢复 |
| [ykn1002/kiro.rs](https://github.com/ykn1002/kiro.rs/tree/7a1d90383231064ab8a96d4b97539a0ad13b6e8d) | `7a1d90383231064ab8a96d4b97539a0ad13b6e8d` | Retry-After及错误映射；未在检查范围找到撤权恢复 |
| [BenedictKing/kiro.rs](https://github.com/BenedictKing/kiro.rs/tree/87a735c6b7242d9de41fbd8f595511e8476ed53d) | `87a735c6b7242d9de41fbd8f595511e8476ed53d` | 429冷却、trace、凭据调度；未在检查范围找到撤权恢复 |

这些结论不外推到未读文件、未合并分支或私有社区方案。

## 空回处理：可借鉴，但本仓已覆盖主要原则

[viptommyshang/kiro-gateway PR 1](https://github.com/viptommyshang/kiro-gateway/pull/1)提供较完整候选：解析 AWS EventStream prelude/CRC/headers，识别 HTTP 200 内的 exception/error 帧；首个文本/工具输出前暂存响应；空流、限流、容量错误变为可重试的错误并换号；已输出后发协议错误事件；按账号并发限制，网络初始化移出全局锁。该PR尚未合并，head `0f4d36986fb2f0d5e3e0281c1b02cc74d7168c59`。提交者报告1856测试通过，同时明确缺少生产原始流，部分exception类型按规范推断。不能把测试计数当本项目验证结果。

本仓已有 EventStream 帧解析、首输出前恢复、请求总发送预算、按空回场景配置、用量/计费保护、外部池救援及账号能力复核。应逐个真实样本核对分类和恢复缺口，避免再叠一层“所有空回都重试”的循环。内容拒答不适合无上限换账号；只有usage也不能直接伪造为成功答案。

## 对本仓的实际意义

- `src/kiro/endpoint/ide.rs` 与 `compat.rs` 已按 `origin=AI_EDITOR` 查询真实目录；compat实现已明确runtime不支持该目录操作。因此 Magpie/kiro-gateway 的目录修复不能直接宣称是本仓遗漏。
- CLI是独立来源 `KIRO_CLI`。账号若只在CLI缺Claude，应比较同一账号、同一region/profile下两种来源的目录和一次最小正常调用；不能混用不同账号的结果。
- IDE/Web目录也缺且最小正常调用失败时，保留原始错误类别、刷新真实目录、暂停该账号相应模型调度，避免重试消耗；需要其他健康账号或外部池维持服务。这是隔离故障，不是恢复原账号权限。
- 本轮新增 `external_only` 用于请求命中后隔离本地账号，外部不可用直接拒绝。记录上下文帮助检验规则误伤；不能拿相关性替代上游封控原因证据。

## 社区优点吸收（2026-12-03）

实施合同与验收：[同账号模型目录对比诊断](../plantree/plans/rust-runtime-scheduler-stabilization/topics/model-access-diagnostics.md)。

| 参考做法 | 本仓处理 |
| --- | --- |
| magpie PR1799 的 IDE / CLI 目录来源差异 | 账号诊断增加同一身份、同 Region / profile / 客户端版本的两来源完整查询；显式展示仅某来源出现 Claude。CLI OAuth 仅诊断目录，不改变生产推理认证与端点选择 |
| jwadow PR293 的失败保留 last good | 每来源保存最近成功目录及时间和环境签名；本次失败仍为 unknown，历史目录单独展示，配置 revision 改变后提示重新查询 |
| 社区分页、完整性校验 | 复用本仓严格模型列表解析与分页环检测；对照查询不使用端点 / Region fallback，两来源各最多 10 次发送，共享 20 次上限 |
| viptommyshang PR1 的 CRC / 异常帧 / 空回有限恢复 | 本仓已有对应实现，继续复用统一空回分类、首输出前恢复与总发送预算；不再叠加一层独立重试 |

目录对比只提供可见性证据，不验证模型实际可调用，也不据此自动禁用、启用账号或覆盖模型白黑名单。上游 IDE / Web 全部撤权的可靠恢复步骤仍未找到。
