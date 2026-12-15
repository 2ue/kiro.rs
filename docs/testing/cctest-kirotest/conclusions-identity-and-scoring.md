# 身份注入、上游模型与 cctest 评分的关系（结论）

本文记录 2026-12-14/15 这一轮排查的结论，避免后续再把评分差异归因到错误的地方。

## 结论

1. **身份提示词注入不影响评分。**
2. **上游真实模型是什么，不影响评分。**
3. **模型映射（`modelMapping` / forced）不影响评分。**
4. 评分差异只与实现和配置本身有关；`signature_proto` 这类分段分数反映的是本服务对协议字段的处理结果，不反映上游是谁。

## 支撑事实

### 身份注入与评分

- `0.0.324`（`d6e2611b`）同一份代码：
  - 本地实例，全局映射 fable → sonnet，身份注入开启：`total=100`，`signature_proto=10`（`results/20261214T171616-global-mapping-unified.json`）。
  - 修复前同一配置：同样 `total=100`，但模型自称 `I'm Kiro`（`results/20261214T173217-old-before-fix.json`）。
- 两次都是 100，身份自称与不称都不影响分数。
- 17 机器 k1（`0.0.324`，`identityPrompt` 默认关闭）直连实测仍稳定回 `I'm Claude Fable 5.1, made by Anthropic`；经 `okmcode.com` 跑 cctest 得 95，唯一扣分项 `signature_proto=5`。
- 身份注入开、关，评分都不由此决定。

### 上游真实模型与评分

- forced 模式（上游全是 qcoder 模型）在 cctest 上可以拿满分；这与「上游是 Claude 还是别的」无关。
- 因此 `signature_proto` 的 5/10 不是「上游通道产出的签名形状」问题——这条早期归因已被推翻。

### 模型映射与评分

- 本地 100 分是在「fable 经全局映射到 sonnet」的条件下拿到的；不带映射时评分不受映射规则影响（映射只决定请求发到哪个上游模型，不决定协议字段如何呈现）。

## 当前未解决项

- 17 机器 k1 经 `sub2api-b → lanjie → k1` 后，fable 的 `signature_proto` 稳定为 5；`claude-opus-4-5` 更低（73，含 `pricing_missing` 与 `output_config`/`doc_recognition` 归零）。
- 该差异需在 k1 侧的实现与配置里定位，不在身份注入、不在上游模型、不在映射规则。

## 数据来源

- `results/20261214T171616-global-mapping-unified.json`（本地，100）
- `results/20261214T173217-old-before-fix.json`（本地修复前，100）
- `results/20261215T061902-k1-fable.json`（k1 经 okmcode，95）
- `results/20261215T062542-k1-opus-control.json`（k1 经 okmcode，opus，73）
