# Claude 分支型号身份统一

2026-12-05，基线 `034dc46a`，独立移植，没有合并 main/forced。

- Claude 点号输入归一为中划线；非 Claude 和供应商前缀保留版本语法。
- 账号名单、批量操作、映射规则保存、测试选项和价格别名使用同一身份契约。
- usage 内存、Redis 及 PG 精确查询兼容历史型号；账号计费查询的三个字段也使用精确别名，不扩大日期/型号匹配。
- raw passthrough 的请求体保持原处理语义；只在启用映射时按身份匹配 source。
- Rust 定向：identity 2、capability 36、support 12、processing 6，全部通过。UI 179 项和生产构建通过。
- 仍需完整发布门和真实存储回归；不以 main 或 forced 结果代替本分支验证。
