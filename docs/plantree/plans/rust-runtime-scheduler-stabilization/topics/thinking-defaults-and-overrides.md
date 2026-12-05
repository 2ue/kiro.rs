# 推理参数默认值与强制覆盖合同

Role: 针对客户端thinking协议、可配置缺省值、计算与展示强制策略的目标合同

Status: Implemented，2026-12-05；实现已完成，发布验证中；未修改生产运行配置

Authority: 当前明确需求优先于旧的零散默认值与兼容处理；不将现有实现描述成已满足目标

Related: [已发布统一策略](screening-routing-and-thinking-policy.md)；f5 插件与终端对照证据保留在独立诊断工作树，不复制原始会话与凭据

## 目标与优先级

正常情况下遵循用户/Claude Code合法协议参数；字段缺失或不合法时，使用可配置的默认值。系统初始默认来自对应模型与协议版本的官方合同。默认值层还可按维度选择“保持原样”（preserve）：客户端传什么就保留什么，未传就不补值，非法值不在此层修正。计算和展示分别提供“跟随请求 / 强制开启或显示 / 强制关闭或隐藏”三态，不能用bool把跟随与关闭混在一起。

逐字段先判断强制策略；没有强制时，若该维度默认模式为preserve，直接保留原始输入并结束该维度的默认回退；否则按**合法客户端参数 > 配置的默认值 > 官方默认值**处理。preserve是主动选择“不介入”，不是“未配置默认”，不继续落到official。保留的全局forceHideThinking是最高优先的显示禁用；它只影响展示，不代表关闭计算。配置默认不覆盖客户端已给出的合法值。

计算与展示独立解析：display非法不能清掉合法的type/budget；type缺失或非法不能顺手清掉合法display。输入本身不是有效JSON、messages结构损坏等仍按正常协议报错，只对启用默认回退的thinking控制字段实施明确的兼容回退。preserve保留未传、null、未知枚举与错误字段类型的区别；必要的协议/能力校验仍执行，可能明确报错，不以“兼容”为理由悄悄换值。它承诺保留控制语义与原始字段状态，不承诺跨协议转换后JSON字节顺序不变。

## 配置结构

沿用现有thinkingPolicy入口与规则，新增默认值和全局双三态；以下结构已实现：

```json
{
  "thinkingPolicy": {
    "defaults": {
      "computation": "official",
      "display": "official",
      "budgetTokens": "official"
    },
    "overrides": {
      "mode": "follow_user",
      "display": "follow_user"
    },
    "rules": [
      {
        "id": "example-v1-opus",
        "route": "/v1",
        "model": "claude-opus-5-5",
        "defaults": {"display": "summarized"},
        "mode": "follow_user",
        "display": "follow_user"
      }
    ]
  }
}
```

- defaults.computation：preserve / official / enabled / disabled。enabled由目标能力适配成adaptive或带预算的enabled，不把adaptive当成所有模型通用类型。
- defaults.display：preserve / official / summarized / omitted / updates。updates仅在协议能力支持时有效，不把它视为非法或强制改成summarized。
- budgetTokens：preserve / official或合法数值；只在所选计算模式需要固定预算时使用。官方未规定固定默认预算时，不能把本项目20,000之类的兼容值冒充官方默认，需显式配置并标明来源。
- preserve与official是两个明确选项，初始默认仍为official。用户可把全部或部分维度切为preserve；全保持原样的示例为 `defaults: {computation:"preserve", display:"preserve", budgetTokens:"preserve"}`。此时overrides若仍为follow_user，完全不补写这些控制字段；若开启强制，强制策略仅覆盖其负责的维度。
- overrides.mode沿用follow_user / force_on / force_off；overrides.display沿用follow_user / force_show / force_hide。规则内沿用同名字段，避免再造一组含义相同的开关。
- 路由/模型匹配沿用最长路由边界、精确模型、模型前缀长度、配置次序。默认值可从全局继承，计算与展示分别求值；更具体规则的follow_user表示取消该字段的普通强制覆盖、回到客户端/默认路径，不继承一个看不见的全局force_on。
- UI每个维度展示“默认值”和“强制策略”两项。默认值选项明确包含“保持原样（不补值、不修正）”“官方默认”和自定义值。选择默认显示不意味着忽略updates；强制显示才将其改成summarized。

## 正常模式的字段处理

| 输入 | 目标行为 |
| --- | --- |
| 该维度选择preserve且无强制 | 原值保留；未传仍未传；null仍为null；非法值不回退，必要校验失败则明确报错 |
| 合法type=enabled/adaptive/disabled | 保留客户端意图，再按模型能力形成出站请求 |
| 合法display=summarized | 输出上游可公开提供的思考摘要 |
| 合法display=omitted | 隐藏可读思考，保留协议所需结构/签名 |
| 合法display=updates | 保留进度展示语义，不强行变为全部可见 |
| 没有thinking或没有display | 非preserve时，对缺失维度使用已配置默认；未覆盖则使用对应官方默认 |
| type缺失、未知值、字段类型错误 | 非preserve时，只回退计算维度，保留仍合法的display等独立字段；记录规范化原因 |
| display未知、null或字段类型错误 | 非preserve时，只回退展示维度，不因而拒绝整条业务请求 |
| enabled缺预算、预算类型错误/越界/与max_tokens冲突 | 非preserve时使用明确的默认预算和兼容修正规则；preserve时不修正。形成不了合法请求则明确报错，不能不顾约束发给上游 |
| adaptive/disabled夹带不适用预算 | 不将其当新的计算意图；非preserve时规范化移除并记原因，preserve保留并交协议校验 |
| 合法type=disabled但带display | 不为满足显示参数重新启用计算；显示偏好在本次无思考时无输出对象 |

官方默认按协议与模型能力表维护，记录来源、适用模型、核验日期；模型别名归一化后匹配。没有可靠来源的新增模型不能用名字前缀猜测为“官方默认”，外部原生链路可保留省略让上游决定，本地必须物化时采用明确标记的兼容默认。

## 强制计算与强制展示

| 计算策略 | 展示策略 | 目标行为 |
| --- | --- | --- |
| follow_user | follow_user | preserve维度保留原始字段状态；其它维度合法请求优先，缺失/非法用默认 |
| force_on | follow_user | 覆盖客户端disabled，按能力选择合法推理模式；显示仍尊重请求或默认 |
| force_off | follow_user/force_show | 关闭可控推理，不因force_show重新开启；不生成假thinking块 |
| follow_user | force_show | 只覆盖展示，不把原本关闭的计算改为开启 |
| follow_user/force_on | force_hide | 继续可用推理但不下发可读思考；签名/工具续接按协议保留 |

force_on不应无条件抹掉客户端已有合法预算或effort，只修正与开启意图冲突的字段。force_off清除计算触发项：effort、thinking后缀、注入和forced默认不能在后续再次打开；保留output_config.format等无关字段。

force_show只要求上游提供其可公开输出的思考摘要；没有正文不能补造。force_hide不能只改出站display，需要在本地/外部、流式/非流式的下游输出兜底。原始usage、成本及真实交付计费保持各自依据，不能把隐藏等同于没有上游计算成本。

上游模型若不支持关闭内部计算，不能把“隐藏文字”记为“成功关闭推理”。force_off应在适配/发送前判断能力：有明确可用模式则使用；不可满足则返回清楚的能力错误，不擅自换模型或静默开启。同理，不能保证强制显示就一定出现可读内容。

## 统一执行顺序与forced分支

1. 从合法JSON提取原始控制字段，保留absent/null/invalid/valid及原始合法意图，不先在严格类型解析时丢失回退机会，也不让preserve因严格结构重序列化而丢掉未知值。
2. 按客户端请求模型、协议/beta与路由求得默认和强制策略，产出一次ResolvedThinkingPolicy，记录每个字段来源。
3. 主线、forced映射与外部fallback使用同一份意图；目标适配只改变合法传输形式，不改变计算/展示决策。forced模式按对外协议模型解析客户端默认，按真实目标模型验证能否执行，不能把两者混为一张能力表。
4. 计算兼容规范化仅作用于非preserve或显式强制的维度；签名历史修复、模型后缀、提示词注入后，最终检查强制策略未被重开且preserve字段未被补写。不得每个阶段重新从已改写payload推导客户端意图。跨协议能力不足时明确报错，不偷偷为preserve生成一个客户端未传的计算/显示意图。
5. 流式/非流式、raw外部、normalized外部、重试/fallback统一消费结果。display强制隐藏最后仍有输出过滤；原始合法updates在普通模式保持。

不新增与thinkingPolicy平行的控制入口。forcedModelMapping.defaultThinkingEnabled/defaultThinkingDisplay迁入默认层或作为可见的旧值映射，不再独立裁决，preserve时不能用旧forced默认再次补写；已有forceHideThinking保留最高优先语义，并在UI说明冲突。旧配置迁移保留显式意图，不能把现网summarized默认变为强制显示。

## 实施前源码差距（历史记录）

- 已有：计算/显示双三态规则、display宽容解析、隐藏过滤与forced映射后再次apply；它们应复用。
- 未完整具备：全局统一可配置默认、preserve不介入模式、官方默认来源表和逐字段来源可观测性。main ThinkingDisplay::default_for_model与forced默认配置分散；Thinking序列化会丢弃非法display，不能直接当作preserve实现。
- 入站validate_raw_reasoning_protocol在thinking_policy::apply_raw之前；非法type/结构/预算仍可先400。已有预算修正与类型alias不能视为“所有非法参数都按默认”。需把新合同明确覆盖的规范化放到验证前，并保留JSON/业务结构校验。
- 当前force_on可重建thinking并重设预算，需按新合同确认保留合法预算；当前展示force_show在部分“无thinking”条件下会物化计算，要由统一默认解析决定，不让展示动作改变计算意图。
- 当前生产f5 0.0.288没有新thinkingPolicy模块；最新forced-main虽有双三态，也没有完整新默认合同。不能只升级就声称本目标已完成。

## 验收与实施边界

按同一个请求做follow / force_on / force_off × follow / force_show / force_hide矩阵，默认层另覆盖preserve / official / 自定义，检查缺字段、显式null、合法updates、非法type/display、预算冲突、模型后缀、effort、forced真实目标、raw/normalized外部、本地与外部重试接力。检查入站意图、规范化结果、实际出站和下游thinking字符四层证据。

核心断言：preserve不补缺失字段、不将非法值改成合法默认，且不会被forced旧默认或重试阶段再次改写；合法updates不被普通默认覆盖；默认summarized只补缺失/非法；force_show覆盖updates；force_off不被映射重开；force_show不启用已关闭计算；force_hide不漏文字且不误删工具。配置界面与usage显示最终来源（含preserved）和不支持原因，无需保存完整提示词。

客户端showThinkingSummaries=true仅是前一轮的局部验证/临时偏好，不作为系统实施前提。本轮已实现逐字段默认、preserve、独立强制、入口意图恢复与 usage 来源元数据。官方值复用仓库现有模型能力合同；固定预算 1024 明确作为协议兼容下限，不称为官方固定默认。未知模型不猜测计算默认。验证与发布证据另记于本工作树分析报告，生产配置保持不变。
