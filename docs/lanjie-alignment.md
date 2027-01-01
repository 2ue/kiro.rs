# Lanjie 消息规则迁移与离线验收

本文覆盖 Anthropic Messages 上的本地消息规则、网关身份传递和明确审核拒绝的重试控制。K1 既有的账号池选择、会话保护和费用结算仍由原有流程负责。整个离线流程不会向线上写配置，也不会重放请求到上游。

## 文件和动作

迁移脚本读取两个规则数组。请使用私有目录保存规则、样本和结果，不要把真实配置或请求正文加进版本库。

| 文件 | 用途 |
| --- | --- |
| `l.json`、`k.json` | 分别来自 Lanjie 本地规则和 K1 的 `requestScreening.rules` |
| `reference.json` | 与原引擎比对的规则，保留 Lanjie 原始动作，仅供离线回放 |
| `candidate.json` | K1 规则数组，面向管理端的规则导入，不包含账号池、转池总开关、审核渠道等全局设置 |
| `decisions.json` | 逐条列出原动作、候选动作、处理方式、发生变化的字段和范围 |

新规则必须启用且动作必须为 `block`。Lanjie 的拦截规则遇到 K1 同 ID 的 `external_only` 时保留该动作。显式全局池策略下，两种动作都阻止原受检侧继续发送。旧版无全局池策略时，`external_only` 仍只选用外部池。只在 Lanjie 中出现的观察信号留在对照文件。同名观察规则沿用 K1 原有动作和条件，局部修正见决策记录。

同 ID 的拦截规则按 Lanjie 的消息条件和范围重新匹配，保留 K1 的路由、Key 豁免、分组、结构条件和转池覆盖。原先的关键词、正则和有序证据可能发生变化。导入前应使用当时的两份规则重新生成，按 ID 核对变动和期间新增的规则，避免用旧快照覆盖新配置。回滚时恢复原规则数组，单纯合并旧规则不会删除新增规则。

## 边界和转池

- 双指纹要求系统原文和当前真实用户原文同时匹配。文本块略过纯空白块，用换行连接，保留其余空白和大小写。不会把解码内容、工具回传或助手回答当作原文。
- 指定 `latest_user_history_only` 的规则仅检查当前任务前一轮真实用户消息，并要求当前任务也命中。纯工具回传不会推进轮次，独立媒体任务会截断更早的历史。普通条件按来源逐条检查，支持当前导出的 `regex`、`exact`、窗口、否定条件和局部例外。
- 对共用一条大正则的续写分支，只将依赖历史的分支交给历史条件处理。防御语句的例外仅覆盖匹配区间。原生规则的 `plainUserExceptions` 仅对无系统提示、无工具、无历史的单条纯文本做全文匹配，其他规则照常执行。
- 匹配结果交给 K1 现有审核流程处理。单侧受检、风险转池开启、目标路由可用且响应尚未提交、允许安全重放时，才可能转入另一侧。规则级 `transferOverride` 控制本地命中能否转池，多条命中时禁止优先。两侧都受检时没有免检目标。转池后不会重复审核或回到原侧。
- 规则导入不会切换 `observeOnly`、全局池策略或审核失败策略。匹配上限或输入歧义可能触发 K1 的评估失败处理。管理端试测只看本地命中，实际是否终拒还要经过转池决策。

## 网关配置约定

仅对 Anthropic API Key 类型出站账号生效，模式由管理员配置，未配置时维持原路径。

| 位置 | 设置方式 |
| --- | --- |
| B 发往 Lanjie 或直接发往 K1 | 出站账号 `extra.kiro_moderation_mode` 设为 `origin`。取认证 API Key 所属用户 ID 和分组 ID，覆盖客户端同名头 |
| Lanjie 发往 K1 | 出站账号模式设为 `relay`。将 `extra.kiro_moderation_ingress_key_id` 设为 B 专用入站 Key ID 的十进制字符串。其他入站 Key 不传递该身份 |
| K1 | 仅在专用可信网关 Key 下配置 `downstreamGroups`。例如 `{"gateway-key-id":[7,9]}` 表示对该 Key 的分组 7 和 9 执行该规则。未绑定的 Key、缺失或无效分组保留完整检查。全分组策略可省略此字段 |

网关使用 `X-Kiro-User-Id`、`X-Kiro-Group-Id` 传递唯一正整数对。K1 按认证 Key 匹配分组，用户 ID 沿用原会话保护逻辑，外发会过滤两个头。专用 Key 不应发给终端用户。管理端试测支持同时指定 `keyId` 与 `downstreamGroupId`。

在指定的网关账号上，最终 HTTP 400 或 403 必须同时带唯一的 `X-Should-Retry: false` 和认可的 `X-Error-Source`、`X-Error-Code` 组合，才会停止同账号重试、参数修正和跨账号切换。两个网关仅向下传递允许的错误信息。已开始发送的流无法补写 HTTP 头。普通 429、503 的重试策略保持不变。

K1 的首次本地拦截标记沿用现有显式设置 `sessionProtection.nonRetryableLocalInterception`。需要网关据此终止时须在 K1 管理配置中启用它，字段名采用 JSON 的 camelCase 形式。若关闭该设置，K1 的普通本地拦截仍可返回 403，但不保证携带终止标记。转池在 K1 内部按单侧受检策略独立判定。

## 复现离线回放

准备上述两份规则导出和 `cases.jsonl`。每行 JSON 含 `kind` 和 `body`，正例另有目标规则 `rid`。以下命令使用所在机器上的私有目录，`LANJIE_BACKEND` 指向包含原引擎和回放测试的 backend 目录。从 K1 源码根目录运行。

```sh
set -eu
umask 077
export KIRO_ALIGNMENT_DIR="${HOME}/analysis/k1-replay"
d="$KIRO_ALIGNMENT_DIR"
python3 scripts/lanjie_rules.py "$d/l.json" "$d/k.json" "$d" --decode-base64
(
  cd "$LANJIE_BACKEND"
  go test -tags unit ./internal/service -run '^TestKiroAlignmentReplay$' -count=1
)
cargo test --locked --offline --bin kiro-rs lanjie_exported_digest_matrix -- --ignored --nocapture
cargo test --locked --offline --bin kiro-rs replay_lanjie -- --ignored
python3 scripts/verify_lanjie_replay.py "$d" > "$d/verification.json"
```

Go 原引擎使用启用的 Base64 检查和 262144 字节上限。K1 在 `/v1/messages` 上以预览方式分别运行原规则、对照规则和候选规则。验收脚本逐条比较对照命中的规则 ID 和动作，检查候选正例的目标规则、对照项新增强制命中、原有转池配置和新规则动作。摘要组合测试覆盖交叉配对和缺失项。它不能证明所有指纹都完成了历史原文回放。

验证范围不含整套旧版关键词库、独立外部审核服务及其封禁、计费和运营策略。移除 Lanjie 前仍需分别核对这些能力，并评估 B 直连的容量、重试上限和线上延迟。
