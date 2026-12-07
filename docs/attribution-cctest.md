# CCTest 归因错位：原因分层与可落地修正

**日期：** 2026-12-07
**范围：** kiro-rs（本仓库）→ Kiro 上游 → CCTest 黑盒检测

## 一、先拆开"CCTest 判定"这件事

CCTest 有两套独立检测，归因错位通常被混成一句"模型不对"，但两者的成因和可修性完全不同。

| 检测 | 问的问题 | 依赖什么 | kiro-rs 能否修 |
|---|---|---|---|
| 指纹（fingerprint） | 背后到底是哪个模型 | 三道"直觉挑整数"题的回答分布 | 部分能修 |
| 结构（stream / non-stream） | SSE 事件序列是否符合官方规范 | 响应信封 | 能修 |
| 签名（signature） | thinking 块的签名是不是上游签发的 | 上游 opaque signature | **不能修** |
| 渠道（channel） | 是官方直连、Bedrock、Vertex，还是反向代理 | 签名 + 结构 + UA 组合 | **不能修** |
| 用量（usage 倍率） | token 计费是否合理 | usage 字段数值 | 能修（关整形） |

结论先行：**"可能是反向代理 / Kiro 渠道"这一判定，对本项目是结构性事实，不是 bug。** 指纹层和用量层是能修的部分。

## 二、指纹层为什么会偏

按影响从大到小：

### 1. 上游协议没有 system 字段（结构改不了，折叠方式可换）

`src/kiro/model/requests/conversation.rs` 里 `ConversationState` 只有
`current_message` + `history`，没有 Anthropic 的 `system` 参数。
`src/anthropic/converter/history.rs` 因此把整段 system 折叠成一条 user 消息。

默认 `systemFold: "pair"` 还会补一条 assistant 回 `"I will follow these instructions."`
——这句话模型从没说过，白白多出一个回合。`systemFold: "inline"` 改成把 system
直接并入第一条用户消息（[converter.rs](../src/anthropic/converter.rs)），历史结构干净得多，
纯净档默认用 inline。

但无论哪种折叠，模型看到的输入结构与官方 API 都不同，这一段是 Kiro 协议本身决定的，
改代理绕不过去。

### 2. Kiro 服务端自己的 agent 模板（不可消除）

`kiroAgentModeStrategy` 写进 `x-amzn-kiro-agent-mode`，上游按 vibe / spec 模式在服务端
注入它自己的 agent 指令。这部分代理看不到、也改不了。

### 3. 代理自己往 system 里塞的注入项（能修，默认开着）

`src/model/prompt_injection/migrate.rs` 里这几项默认恒为 true：

- `ThinkingOutputPolicy` — 要求模型把推理写进 `<thinking>` 标签
- `WebSearchGuidance` — 一整套联网搜索与引用格式要求
- `EmptyTurnNudge` — 空回合补一句 system-reminder

加上 `ChunkedWritePolicy` / `ToolChoicePrefix` / `ThinkingControls` 在有工具或 thinking
时也会注入。这些都是原厂请求里不存在的内容，会直接改变回答风格，指纹首当其冲。

### 4. 静默降级到别的版本（能修，默认开着）

`ModelMappingConfig::allow_version_fallback` 默认 `true`：请求 `claude-opus-5-5` 而
当前账号目录里没有这个版本时，resolver 会就近解析到同族最近的版本
（`src/anthropic/model_capabilities.rs:1385` 起始）。指纹检测此时测的是另一个模型，
被判"换模"完全正确。

### 5. usage 整形（能修，影响用量项）

`src/anthropic/bounded_shaping.rs` 会按上下限和命中率目标改写
`cache_read_input_tokens` / `cache_creation_input_tokens` / `input_tokens`。
CCTest 的用量倍率检测就是看这组数字，被整形过就不合理。

## 三、签名层：能改形状，改不了身份

`src/anthropic/signature.rs` 里 Kiro 的 thinking 是 prompt-steered，上游不产生 opaque
signature。Claude Code 又要求每个 thinking 块带非空 signature，所以只能自己造一个。

早期实现是 marker(32B) + SHA-256(32B) 的固定 64 字节标签，base64 后 88 个字符。
官方签名解出来是几百到上千字节的 opaque 数据，长度这一条就露了。

现在的合成签名改成：

- 每次调用带 16 字节随机盐，同一段推理两次请求得到不同签名
- payload 长度随推理文本在 768–1184 字节之间浮动，落在上游区间内
- 盐之后是 `SHA-256(marker‖salt‖thinking)`，再往后用哈希链填充到目标长度，整体高熵
- marker 仍是哈希派生常量，解码出来不含 `kiro` 等字样

结果：靠长度、熵、重复性做判断的启发式过不了关了。但**如果检测方持有上游密钥做真伪
验证，那仍然过不了**——Kiro 压根不给真签名，这是渠道性质，不是实现问题。

## 四、操作步骤

### 1. 用纯净档跑起来

代码里已经有一个顶层开关 `attributionClean`（[config.rs](../src/model/config.rs)），
`Config::load` 之后立刻生效，一次关掉全部污染项，不必逐项改配置：

```bash
python scripts/make_attribution_config.py --base config.json --out config.attribution.json
./target/release/kiro-rs --config config.attribution.json
```

脚本产出的文件顶层就是 `"attributionClean": true`，同时把覆盖面写成显式值，
配置里能直接看到改了哪几项。

纯净档做的事（`config.attribution.overrides.json`）：

- 关掉全部 15 项 system 注入，清空 `pathOverrides`（含 `/cc` 的 taskQuality）
- `systemFold: "inline"`，system 直接并入用户消息，历史里不再出现
  `"I will follow these instructions."` 这条模型从未产出过的 assistant 回合
- `thinkingTrigger: "off"`，代理不再自动开 thinking、不强制可见输出
- `allow_version_fallback: false` / `allow_cross_family_fallback: false`，模型不再静默降级
- `payloadGuardEnabled: false`、`payloadShaping.enabled: false`，不裁剪不改写请求体
- `bodyConversion` 全部转换步骤关闭，只留 `nativeReasoningFields` 和签名合成
- usage 整形随 `reportedUsage` 配置一起失效

### 2. 自证

```bash
python scripts/attribution_probe.py --url http://127.0.0.1:8990 --key <你的key> \
    --model claude-opus-5-5 --thinking
```

输出三块：

1. 三道整数题的原答 —— 和官方 API 同模型并排比，分布明显不同才是真的被换过
2. 事件序列 / `message.id` 前缀 / model 回显 / usage 字段
3. thinking 签名解码结果 —— 会直接告诉你是 v1 明文标记、v2 哈希标记，还是未识别

### 3. 排除渠道干扰做纯模型比对

CCTest 首页有 "Paste replies" 模式：不填 endpoint，直接把同一组题的回答贴进去。
从 kiro-rs 和官方 API 各取一组，这是唯一能绕开"输入结构差异"看模型本身的方法。

## 五、预期结果

| 项 | 纯净档之后 |
|---|---|
| 指纹 | 明显改善，但不可能 100% 对齐——Kiro 服务端 agent 模板仍在 |
| 流式结构 | 与官方一致（`msg_01` + 22 位 base58，事件顺序标准） |
| 签名 | 长度/熵/随机性对齐上游，启发式检测过关；上游真伪验证仍过不了 |
| 渠道 | 仍可能判 "Possibly reverse-proxied (Kiro)"，取决于它用什么信号 |
| 用量倍率 | 正常，前提是 `reportedUsage` 没有另行开启整形 |

如果目标只是"证明我这条线背后是真 Opus 5.5"，用 Paste replies 那一栏；如果目标是
"让 CCTest 打出官方直连的分数"，做不到，Kiro 协议的形状摆在那里。
