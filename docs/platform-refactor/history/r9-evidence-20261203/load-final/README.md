# R9三组负载最终离线审计

原矩阵的调度与过载门禁全部通过：quick、defaults、full 共 **66 case / 209 phase**。22 份 overload JSON 仅在审计目录副本按未经修改的原 `overload-verdict.py` 重放，全部 PASS；scheduler 的 phase 名、并发和 expect 与原声明逐项一致，所有已记录 ready 为 200，缺失报告、invalid 与具体失败均为零。原报告最终重核哈希全部原样。

本审计只读现成文件和仓库源码，只写 `/tmp`。没有 HTTP、SQL、DB、Docker、Cargo、服务/进程控制或负载调用。原工具唯一离线子进程为原 verdict 副本重放。

| mode | scheduler case/phase | overload case/phase | runner | 秒 | cleanup |
|---|---:|---:|---:|---:|---|
| quick | 16/45 | 5/18 | exit 0 / PASS | 2087.0 | 6/6 true |
| defaults | 8/22 | 0/0 | exit 0 / PASS | 772.7 | 6/6 true |
| full | 20/62 | 17/62 | exit 0 / PASS | 8502.2 | 6/6 true |

Batch：2026-12-03T07:21:29.531315+00:00 至 2026-12-03T10:37:35.482286+00:00，原结果 status=passed / exit_code=0。

六项 cleanup 为 runner 已记录证据，本审计未再次查询当前服务：19381 LISTEN 空、39181 LISTEN 空、本组隔离数据库不存在、Redis13 空、本组实例目录不存在、candidate SHA 原样。每组 before/after source 与 input 均零漂移；当前重新读取260个冻结源文件（src249rs、tests1rs、10sql）及全部冻结输入、二进制，哈希仍一致。

- Candidate SHA256：`fa53dfd70b00f621c1d3df1886fd8483aaa98d576e83cce9eb5a33cf8294d7b4`
- S3 freeze SHA256：`3cb1f3c073fef37af790b831072015a2fe011a0dac62ec930dd917eda552257d`
- Batch SHA256：`26f0f69a4c42628e42ac69cd54bceaf9bfe672f8bf3ed10a1185b7e6788e477e`

## Usage：调度门禁与持久化分别判读

`usageDropped` 是每个服务进程的累计计数。三个 mode 是独立进程，不能跨 mode 相加，也不能将各 case 的累计值相加。原 scheduler 不采 usage；原 overload 只保存 accepted-finished 差值。

| mode | 原overload首→末累计dropped | 原overload峰/末backlog | late末accepted/finished | late末backlog | late末dropped |
|---|---:|---:|---:|---:|---:|
| quick | 2791→59832 | 4160 / 3438 | 41718 / 38472 | 3246 | 59832 |
| defaults | 未采样 | 未采样 | 21681 / 18010 | 3671 | 3618 |
| full | 3268→253898 | 4160 / 0 | 121292 / 121292 | 0 | 253898 |

现成 late observer 共1839行：quick8行（7有效/1错误）、defaults153行（150有效/3错误）、full1678行（1676有效/2错误）。快照和全部错误原样保留；没有新采样。最后有效样本：

- quick：2026-12-03T07:56:08.493284+00:00；queue=0、inFlight=0、pendingRelease=0、progressing=True、runtimeLag=4ms，secsSinceLastDispatch=11.451793292。
- defaults：2026-12-03T08:09:00.050160+00:00；queue=0、inFlight=0、pendingRelease=0、progressing=True、runtimeLag=11ms，secsSinceLastDispatch=5.079547334。
- full：2026-12-03T10:37:26.024587+00:00；queue=0、inFlight=0、pendingRelease=0、progressing=True、runtimeLag=18ms，secsSinceLastDispatch=19.723150209。

full最后三次有效样本（10:37:15.907125Z、10:37:20.998153Z、10:37:26.024587Z）accepted=finished=121292、backlog0、dropped253898均稳定，可证明当时已接受工作终结。quick/defaults最后backlog仍非零，未获得终结排空证据。样本没有准确client退出锚点，不能称精确退出后100秒或shutdown最终状态。

`usage_writer_loop` 在 retry 返回后无条件 `mark_finished`；最终超时或放弃也会终结。accepted==finished 不证明全部成功落盘。应用 dropped 表示应用放弃；若取消发生在 COMMIT 响应附近，未经逐 id 服务端核验，不能断言每条物理绝对未写入。三组都不支持 usage 零损失结论。

| mode | 明确最终timeout批 | 明确record_count下限 | 日志最大累计dropped | stats末累计dropped |
|---|---:|---:|---:|---:|
| quick | 18 | 1133 | 33901 | 59832 |
| defaults | 3 | 192 | 2240 | 3618 |
| full | 20 | 1280 | 195840 | 253898 |

日志背压按幂次抽样，上表 record_count 只是明确最终超时批的下限；不能从日志条数或最大日志counter推导全部损失。没有把历史掉落当作R9豁免，也没有直接将掉落判为R9新增回归。本次不推断环境/数据库/代码根因。

## 原资源门禁

8个scheduler100秒资源硬判（quick1、defaults2、full5）按原条件重算全部PASS。规则保留为RSS end≤peak×0.8或end≤start+150MiB；other≤start+10、downstream≤start+2、upstream≤40、DB类≤24，不要求连接池归零。

| mode/case | RSS MiB start/peak/end | FD start/peak/end | end down/up/db/other |
|---|---|---|---|
| quick/heterogeneous_accounts | 35.234375 / 83.4375 / 34.6875 | 88 / 113 / 48 | 1/0/17/30 |
| defaults/heterogeneous_accounts | 55.703125 / 69.421875 / 35.859375 | 88 / 113 / 72 | 1/24/17/30 |
| defaults/long_streams_hold_slots | 35.859375 / 76.390625 / 39.453125 | 72 / 139 / 88 | 1/40/17/30 |
| full/heterogeneous_accounts | 57.0625 / 79.640625 / 32.71875 | 88 / 113 / 72 | 1/24/17/30 |
| full/long_streams_hold_slots | 42.234375 / 76.28125 / 30.0625 | 68 / 140 / 88 | 1/40/17/30 |
| full/long_stream_sessions | 30 / 57.40625 / 32.34375 | 88 / 90 / 67 | 1/20/16/30 |
| full/mixed_chaos_soak | 32.34375 / 67.9375 / 32.234375 | 67 / 130 / 54 | 1/6/17/30 |
| full/everything_at_once | 32.234375 / 61.84375 / 32.25 | 54 / 130 / 50 | 1/6/13/30 |

峰RSS与峰FD分别取max，不保证同一时刻。其余scheduler场景原等待5秒。原overload `processSample` 未传端口，db列包含全部TCP且末资源采样在 `agent.destroy` 之前，不能称精确PG连接或客户端退出后回收。last late usage也没有资源分类采样，不补造不存在的证据。

## 产物

- `compact-summary.json`：可用于父任务归档的脱敏紧凑结论与边界。
- `summary.json`：原离线工具详报；每mode原JSON快照、verdict副本及原日志只供/tmp复查。
- `freeze-review.json`：三组已记录before/after检查和当前纯文件哈希重核。
- `late-observer-captured.jsonl` / `late-observer-summary.json`：现成晚期样本和按mode独立汇总。
- `resource-hard-gates-rechecked.json`：8个原资源硬判的数值和重算。
- `original-report-hashes.json`：66份原报告与快照对应SHA。
- `artifact-hashes.json`：本目录全部文件SHA（不包含自身），含大日志快照、batch、late、原报告副本与源码冻结引用。

本结论只覆盖A12的原调度/过载门禁与证据边界，不宣布A13真实CLI、远程CI、tag、镜像或发布完成。不要将含大量原日志的目录整体入仓；归档优先使用compact summary与哈希。

入仓的两份verdict重放日志仅移除行尾展示空白；原文件继续留/tmp，原hash与归档hash分别记录于archive-manifest。其余选定产物原字节保留，artifact-hashes仍描述原审计目录。
