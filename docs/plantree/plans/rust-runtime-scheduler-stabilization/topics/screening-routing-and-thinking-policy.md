# 请求筛查转移、审计与统一思考策略

状态：已实现、验证并发布，2026-12-03；main `v0.0.278`、forced `forced-v0.0.289`。

## 已接受合同

- 筛查新增 `external_only`。动作优先级 block > external_only > observe。命中仅使用当前路由及模型可用的已启用外部池，无池拒绝；外池失败、超时、流式失败均不得进入本地账号、MCP 或本地救援。
- observe/block/external_only 都在 usage 持久化 `requestScreening` 元数据，包含最终动作、规则ID/名称/类别、匹配来源、关键词和有界上下文。每规则最多8个词，每词80字符，上下文最多240字符，最多16条明细；汇总规则数与截断标志保留。不存完整请求，不在服务日志打印上下文。预览不落库、不增加重复计数。
- 独立“请求筛查记录”页面，服务端分页并按时间、路由、动作查询。汇总必须覆盖筛选范围，不能把当前页当全量。沿用usage保留与清理周期，页面说明记录保留范围。
- 模型及路由共用统一思考配置：计算 follow_user/force_on/force_off；显示 follow_user/force_show/force_hide。规则按最长路由前缀、精确模型优先，配置次序用于最后平局。默认跟随用户。全局强制隐藏显示优先于所有规则。关闭计算必须清除显式effort和thinking后缀触发；隐藏只过滤输出，不冒充关闭计算。
- 原强制隐藏、thinking显示与模型控制集中到“思考与显示策略”。输入思考索取继续由请求筛查配置，可按路由匹配。
- forced-v0.0.288已交由发布子agent完成，默认跟随；主线完成后再合并forced，保留forced版本与专有模型映射，通用强制策略在映射后仍生效。

## 验证与研究

行为测试覆盖外部专用无池、外部错误/流式断开、禁止本地救援，usage标识和片段、真实PG分页/汇总、思考双三态组合、路由和模型优先级、UI构建及浏览器。所有Cargo经scoped wrapper；保留其他会话工作树与19023实例。

社区研究中的“掉模型”已由用户确认：账号模型目录中的Claude消失且不能调用，属于上游账号能力/封控现象；不等同模型映射拼写错误。只读调查上游、fork和同类网关的issue、源码与已合并修复；明确区分可证恢复、缓存刷新、规避故障和无证说法。空回仍另查。不得声称本地配置能恢复上游已撤销权限。

## 社区调查落点

[掉模型与空回社区调查](../../../../analysis/claude-model-loss-community-research-20261203.md)记录上游、三个fork固定SHA、Magpie目录来源修复候选、kiro-gateway目录与空流处理候选，以及本仓已有能力对照。未发现恢复IDE/Web均撤销Claude的可靠自助步骤；代理目录差异与服务端撤权分开处理。

## 完整链路补齐

旧`reasoningExtractionGuard`作为内置block命中进入同一筛查记录链，保留其reasoning_extraction_blocked分类、命中短语与有界上下文；不再出现已拦截却在独立页面缺失。配置检测失败也记录block/evaluationFailed。记录页展示失败类别与消息，区分动作与实际处理结果。预览明确返回externalOnly。所有命中拒绝逐条保留，不沿用入口拒绝采样。


## 发布落地

main 发布提交 `e5f718f6c29c6f21f677bf2b65b81491d6df1eee`、forced 发布提交 `7da6076fad479eb43b6f73519be4e1ba3ae3b82d` 均通过完整质量与镜像发布。旧 `reasoningExtractionGuard` 已合入统一筛查记录，检测失败和逐次拒绝保留标识及失败原因。两种 TLS 下 main 各3290通过，forced各3457通过，均0失败；PG持久化/分页/汇总、外池专用端到端与本地/MCP发送禁止、新legacy guard测试通过。两镜像双架构和latest、OCI版本/代码SHA及无网二进制版本均核实。

[完整发布证据](../../../../../feature/evidence/screening-thinking-release-20261203/README.md)记录准确任务、digest、失败门修复与实测边界。之前两次Linux栈溢出门不计成功；f1–f5旧288的10次配置调用不作为本轮278/289新功能实测。本轮未部署生产。
