# forced-main 计费与协议合并适配

最新forced基线：26e29b92 / forced-v0.0.280。合入main计费与协议修复b5847a28，独立worktree，未操作旧forced工作区。

## 差异审查与处理

- Cargo冲突保留forced版本0.0.280，单独版本提交递增0.0.281，不跟随main0.0.274。依赖版本不变。
- record()冲突保留forced pricing_model()（按客户模型计价）并引入Delivery结算；不能用main实际上游model定价覆盖forced原口径。raw费用沿用forced已有pricing_model规则，本补丁不重定义其展示含义。
- 流式Delivery.observe在identity guard、omitted thinking、interleaved text转thinking、structured输出、stop sequence全部过滤之后。隐藏的中间文本不构成交付，updates保留thinking才计费。新增专用回归验证两种模式。
- 非流式Delivery同样在forced身份替换、隐藏thinking、interleaved转换、结构化输出、stop sequence之后观测。
- forced summary是内部辅助请求成本，不接入客户Delivery；too-long合成解释仍经既有失败路径不按上游整轮usage收费，本轮没有将其变为新计费输出。
- 协议history.rs/signature.rs与main修前基线相同，直接合入最小修复；converter.rs的forced模型、文档上下文、工具能力和context_management生产分支保留。
- Key积分raw/billable分离和PG调整维度不依赖forced选择规则，完整带入。

## 验证边界

main真实PG/Redis专项及模块、HTTP/CLI已完成，见计费hotfix文档。forced本地Cargo预留被磁盘门禁拒绝后自动清理；按最新资源约束不再启动完整本地编译，改由GitHub full Quality Gate验证forced合并。推forced-main后手动触发profile=full，通过后发布forced-v0.0.281；镜像发布仍有full quality门禁。未运行forced真实上游，不将静态审查记作运行验证。
