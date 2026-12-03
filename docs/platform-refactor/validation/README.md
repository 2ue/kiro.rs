# R6 数据副本对照工具

对照工具：[r6_copy_snapshot.py](r6_copy_snapshot.py)。仅使用 Python 3.9+ 标准库；`--help`、`compare` 不需要 PostgreSQL/Docker/Python 第三方依赖。`capture` 需要本地 `psql`，或指定已有容器内的 `psql`。

工具的范围是迁移前后数据与 schema 对照。它不执行迁移、不寻找凭据、不自动运行 Cargo、不保证来源真实性，也不替代配置包往返及完整 R6 验收。工具已在本轮专用PostgreSQL的合成schema完成正反例自检，临时schema已清理；未连接现网。详细结果见[真实合成PG自检](../history/r6-evidence-20261203/copy-tool-pg-selfcheck.json)。

## 调用方式

先由操作者把隔离数据库副本的连接写入已有环境变量。以下命令只引用变量名称，工具不打印其值，也不把连接放入客户端 argv。

```bash
python3 docs/platform-refactor/validation/r6_copy_snapshot.py capture \
  --dsn-env R6_COPY_DSN \
  --source-id copy-20261203 \
  --schema public \
  --output /tmp/r6-copy-before.json
```

需要借用已有容器内的 psql 时加上：

```bash
python3 docs/platform-refactor/validation/r6_copy_snapshot.py capture \
  --dsn-env R6_COPY_DSN \
  --docker-container platform-refactor-test-pg \
  --source-id copy-20261203 \
  --schema public \
  --output /tmp/r6-copy-before.json
```

工具仅接受 `postgres://` 或 `postgresql://` URI，不接受 libpq 关键词连接串。URI 必须明确 host、username 与 database；port 缺省显式设为 5432。username、password、database 与查询值严格 percent/UTF-8 解码，`+` 保留为字面量；IPv6 使用 URI 方括号写法。禁止多 host、fragment、无效编码、控制字符、未知或重复查询选项。

工具将 URI 拆为 `PGHOST`、`PGPORT`、`PGUSER`、`PGPASSWORD`、`PGDATABASE` 等独立环境字段；完整 URI 不会放进 PGDATABASE，也不进入 argv。宿主进程继承的所有 `PG*` 与指定的原始 DSN 源变量先清除，再设置本次字段。本地只向 psql 传递非空的实际连接字段，`PGPASSFILE=/dev/null` 避免另找默认密码文件，`-w` 禁止交互提示。空密码不传入 PGPASSWORD。Docker 使用 `--env PGHOST --env PGUSER ...` 只列名称传递非空字段，不使用带值参数；容器内用固定 `sh` wrapper 对硬编码 libpq 连接变量清单中未设置的字段执行 `unset`，再 `exec psql "$@"`。wrapper 不插入 URI、密码或任何用户字段值。不要把空环境变量视为 unset；上一轮实测已发现 `PGSERVICEFILE=''` 会失败。容器内 host 必须能从该容器解析访问；专用测试容器内地址为 127.0.0.1:5432，不能把宿主映射端口 35432 直接当作容器内端口。

URI 查询白名单为 `sslmode`、`options`、`application_name`、`connect_timeout`、`sslcert`、`sslkey`、`sslrootcert`、`sslcrl`、`sslcrldir`，分别显式映射到 libpq 环境变量。`sslmode` 校验 libpq 六个允许值；connect_timeout 必须为正整数，最终取 URI 值、工具 timeout 与 30 秒的最小值。UTF-8 固定，不能通过 URI 改写。连接失败 stderr 不回显，避免 PostgreSQL/Docker 错误带出连接原文。

工具自身不调用迁移命令。若另行使用项目的 `-c` 配置文件执行维护，必须同时确认或清除 `CLAUDE_POOL_POSTGRES_URL`；`Config::load` 会优先采用该环境变量，不能仅凭配置文件判断数据库目标。

本轮维护命令使用已冻结的二进制与副本配置，以下两个路径变量先设置为实际绝对路径，并记录文件 SHA256。配置内 PostgreSQL 目标也应是该隔离副本；环境变量覆盖值显式取同一目标：

```bash
export R6_FROZEN_BINARY=/absolute/path/to/frozen/claude-pool
export R6_COPY_CONFIG=/absolute/path/to/isolated-copy-config.json
shasum -a 256 "$R6_FROZEN_BINARY" "$R6_COPY_CONFIG"
export CLAUDE_POOL_POSTGRES_URL="$R6_COPY_DSN"
"$R6_FROZEN_BINARY" -c "$R6_COPY_CONFIG" maintenance migrate
```

操作者按本轮迁移步骤完成隔离副本迁移后，用相同的 source-id、数据库和 schema 捕获 after；新报告路径必须不存在。然后比较：

```bash
python3 docs/platform-refactor/validation/r6_copy_snapshot.py compare \
  --before /tmp/r6-copy-before.json \
  --after /tmp/r6-copy-after.json
```

`source-id` 必须是简短非敏感标签，不得填写 URL、DSN 或凭据。它是必填来源标签，限制为 1–128 位字母、数字、`_ . -`。相同标签只是对同一来源的声明，不是来源证明。本次R6按2026-12-03最新意见使用R5提交的完整旧结构＋合成数据；需记录来源提交、提取的SQL/hash、数据覆盖和独立数据库隔离方式。仅有本工具的两表合成自检仍不足以完成R6：必须执行完整旧结构上的候选正式迁移和配置包实际往返。

## 快照口径

每次 capture 只启动一个客户端，所有读取都位于同一个 `REPEATABLE READ READ ONLY` 事务。事务设置 `row_security = off`，若连接角色会被 RLS 过滤则查询失败，避免只对可见子集生成误导摘要；这不会绕过 RLS 放权。工具严格校验 schema 为 1–63 位 ASCII PostgreSQL 标识符，并以双引号设定 search_path；固定 UTC、ISO 日期、postgres interval 格式、UTF-8 与 float 输出精度。

两个表分别执行按 id 排序的 `COPY (SELECT (to_jsonb(r)-'platform')::text ...) TO STDOUT`。工具流式计算 COPY 原始字节（含每条记录分隔换行）的 SHA256 与行数，不保存、输出或反序列化账号/usage 明文。这样会忽略本轮新增的 platform 字段，保留其余列及 JSON 值的差异。COPY text 转义本身也参与摘要；空表摘要为 SHA256 空值。

同事务采集的元数据包括 PostgreSQL 版本、数据库与 schema，两个 platform 列的类型/default/not-null，accounts 已验证且仅允许 Claude 的 CHECK，usage_records 有效、ready、无条件的 btree `(platform, created_at)` 索引，以及两个表非 Claude/NULL 平台行数。before 没有 platform 列时允许列元数据为 null；哈希仍能与 after 对照。

compare 必须同时满足：

- before/after 为先后两次独立捕获，路径不能相同，捕获时间必须为 UTC 且 before 严格早于 after。
- 来源标签、数据库、schema、PostgreSQL 版本完全相同。
- accounts 与 usage_records 的行数、除 platform 外全部行数据 SHA256 均不变。
- after 两列精确为 `TEXT NOT NULL DEFAULT 'claude'::text`。
- after accounts 存在 canonical `CHECK ((platform = 'claude'::text))` 且已验证；SQL 使用 PostgreSQL catalog 格式，而非约束名称猜测。
- after usage_records 存在有效且 ready 的 btree 平台时间索引，无表达式或部分索引谓词。
- after 两表非 Claude 或 NULL 平台行数均为整数 0。

比较失败逐项输出固定字段名称与具体违例，不输出报告数据内容。成功提示仅声明数据/schema 对照通过。

## 报告、超时与错误

报告只含来源标签、时间、摘要和元数据；独占创建、拒绝覆盖已有文件/软链接，权限固定为 0600。只在完整读取并成功提交只读事务后落盘；写入失败清除本次不完整文件。读取 compare 报告限制 1 MiB。

`--timeout` 默认 300 秒，可设 1–86400；限制宿主客户端等待时间，同时限制连接时间和每个 SQL statement。超时终止宿主客户端进程组，不写报告；Docker 客户端退出不保证容器内 psql 同时退出，因此不能把它表述为容器执行的硬总时限。容器内仍可能短暂存在服务端只读语句，受 statement_timeout 限制。客户端启动失败、超时、SQL 错误只输出脱敏固定消息，错误原文不写入报告或日志。

退出码：0 为 capture 成功或 compare 数据/schema 对照通过；1 为比较发现违例；2 为参数、连接、超时、文件或报告格式错误。

## 验证状态

已完成 Python语法、所有层级 `--help`、50项URI解析/客户端环境/摘要/权限检查，详见[自检结果](../history/r6-evidence-20261203/copy-tool-selfcheck.json)。随后真实专用PG合成schema中before/after capture与正向compare通过；修改usage JSON后拒绝、删索引后拒绝、同报告与覆盖拒绝，报告0600，临时schema清理退出0。当前工具SHA256为`388180d8a708059a38c702f50bd9115a7dd892af90a15d4ec1b13a9b21270b51`。

前两版分别发现完整URI不能直接放PGDATABASE、空PGSERVICEFILE不能代替unset，均由真实客户端自检发现并修正，详见[R6实施检查点](../history/r6-implementation-checkpoints-20261203.md)。合成自检仅证明工具行为，不代表完整旧结构迁移、配置包往返或完整R6验收通过。


## 本轮完整结构与HTTP执行

2026-12-03完整旧结构及真实HTTP验证已通过，结果见[R6验收](../history/r6-verification-20261203.md)。保留原执行脚本的字节副本，供审阅和复现：

- [完整R5副本构造/正式迁移脚本](r6_full_copy_validation.py)：`prepare`只从R5 git对象提取SQL并生成合成夹具，`run --candidate ABSOLUTE_PATH`才创建专用数据库并运行候选维护命令；默认结束清自身数据库，`--keep-database`明确登记后续清理责任。本轮脚本固定WORKTREE和/tmp ROOT为实际执行位置，仅针对本仓库专用容器；复现前审查这些常量，使用新的输出目录以免O_EXCL拒绝覆盖。
- [HTTP夹具生成器](r6_generate_http_fixture.py)：`--output /tmp/OWNED_DIR`仅生成合成JSON/SQL，无数据库或HTTP操作。SQL最小默认字段经过首次实际apply会被旧typed路径规范化；先采用[规范化证据](../history/r6-evidence-20261203/http-fixture-normalization-proof.json)中的保存形态，再开始严格往返。首轮失败已保留，没有删改断言。
- [HTTP实际往返脚本](r6_config_roundtrip.py)：仅允许loopback；显式`R6_ADMIN_KEY`，`--base-url http://127.0.0.1:39186 --output /tmp/OWNED_DIR`。必须由调用者准备隔离服务和合法非空五集合，等启动价格同步稳定，最后停止自身服务、清自身DB/Redis前缀；脚本不会代做这些资源动作。

本轮执行用两份隔离数据库：迁移副本覆盖18表合成数据，HTTP副本覆盖实际可导出的配置和历史usage。原中间result保留`database_retained=true`，最终两个数据库和服务/Redis前缀均已清，权威清理结果为[cleanup](../history/r6-evidence-20261203/cleanup.json)。原始含合成密钥包留/tmp0600文件，入仓库仅摘要/hash。脚本无Cargo动作；候选由主统一一次jobs1构建并冻结。
