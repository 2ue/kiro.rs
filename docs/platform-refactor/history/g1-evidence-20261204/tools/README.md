# G1 隔离 HTTP 与完整 R9 迁移验证工具（仅准备，未动态执行）

当前产物只完成工具与纯静态自检，**没有启动候选、服务、数据库/Redis连接、HTTP或Cargo**。`run` 子命令由主代理在冻结候选后显式执行；本目录不代表任何动态门禁通过。R6原工具与报告均未改写。

`g1_runtime.py` 有三个独立命令：`prepare` 只读git/源码生成R9完整schema与合成fixture；`selfcheck`只读；`run`执行隔离门禁且绝不编译。独立mock自检见 `selfcheck_runner.py` 与 `static-selfcheck-v7.json`：95项通过，覆盖18表来源、旧迁移字节、SHA、正向比较、11种篡改拒绝与不保留原行数据。

## 已准备的来源与基线

`prepared-r9-final/` 从 **R9提交693be254** 提取schema.rs、`include_str`展开后的完整schema、全部SQL常量及其SHA。默认启动的5个版本迁移含已有`platform-columns-v1`，连同inline-schema、overview-backfill真实checksum和固定applied_at建出完整18表。额外usage backfill/压缩SQL全部提取，但不执行、不伪造已执行marker。该授权是新G1验证，不沿用R6执行授权或结论。

合成数据复用R6工具的三个纯函数（AST只选literal/insert/fixture_sql，不导入或执行R6主程序、DB/lifecycle逻辑）；账号名称换为G1前缀。17业务表均非空，包含历史usage JSON的platform缺失、显式Claude、旧字符串及null，以及rollup、quality、cleanup、audit、route、sync状态。所有输入都是合成数据，不读取现网库、真实账号或凭据。

## 动态资源与清理契约

- 只连接`127.0.0.1:35432`专用PG与`127.0.0.1:36379`专用Redis DB13。
- 新数据库使用`claude_pool_g1_{copy,http}_时间_随机`；创建前不存在才创建，不删除/复用已有同名库。
- 主服务固定owned端口19392，拒网代理/假上游固定19393；启动前两个端口都必须空。
- Redis13启动前必须DBSIZE=0，只删除本次随机namespace前缀，绝不FLUSHDB；末DBSIZE非零判清理失败。
- 候选必须显式绝对路径+64位SHA，可执行且首尾哈希一致；没有查target、自动重建或Cargo路径。
- 密码仅从显式环境变量读，PG连接变量先清再设；DSN仅在owned raw/config文件0600中，绝不进入argv或summary。主代理从自己已授权的专用测试凭据来源设置环境，本工具不另找密码文件。
- 候选服务环境强制HTTP(S)/ALL_PROXY指向本地拒网代理，NO_PROXY仅loopback。startup定价源的CONNECT只得到本地503，无隧道转发；HTTP工具自身禁用环境代理且只打loopback。另用`/synthetic-upstream`记录是否误打Claude探针，要求零次。
- finally（包括SIGINT/SIGTERM）执行六项：自身进程退出、19392/19393空、所有自身库不存在、自身Redis键清净且DB13空、raw目录删除、候选SHA不变。任何清理失败则整体失败。
- 生存期内含合成密钥的package只在内存，raw配置/候选日志只在0700子目录，finally自动删除；持久产物只有计数、check、canonical SHA、schema元数据与cleanup。不会保留完整响应/DSN。

## 完整副本断言

1. 全量R9结构和合成18表建立后，以可重复读快照记录每表行数和canonical SHA256。浮点用Decimal保精度，不保留原行。
2. 正式候选`maintenance migrate`第一次执行；17业务表除模型新增platform/tier列外行数据完全不变，包括accounts平台原值、历史usage JSON/rollups。旧marker/checksum/applied_at（含inline-schema）全部原样，仅新增G1marker且checksum匹配当前新SQL。
3. 序列、非G1索引/约束不变；两个模型表复合主键存在、仅新增精确6列、平台默认Claude/non-null、tier nullable/default null。
4. 第二次同一正式maintenance执行后快照完全相等，包括marker时间。
5. 向两个模型表加入与Claude同名的Gemini行，两行同时存在；再`migrateOnStart=false`真实启动。启动放在不可变迁移快照之后，避免正常后台派生任务被混入迁移不变断言。

## HTTP断言

- Gemini省略认证默认x_goog_api_key、显式bearer保持、三认证合法；x_api_key/Anthropic header/beta非法400。
- update改平台400且原平台不变；复制源使用真实`ModelMappingRule`字段`source/target/enabled/kind/note`，先断言源`supportedModels`和`modelMappingRules`非空且全部值精确，再证明同平台保留、跨平台清空models/mapping并重置auth/header/beta。
- Gemini未注册平台的account test/discover明确拒绝且本地假上游零调用；test请求显式提供DTO必填`model`，避免空对象在反序列化阶段短路；未挂载Gemini入口404。
- v1删除账号/模型/价格platform后补Claude，preview与apply补齐计数精确等于缺字段实体数。
- v2账号、路由场景、请求密钥、两平台同名价格和手工模型完整包apply/export规范比较相等、再次preview变化为空，平台→模型排序稳定。
- 分档阈值/可空高档字段往返，Gemini写价零；共16个非法包逐个400后完整导出摘要不变。除原账号/阈值/写价/平台4例外，目录与价格各增加单个`models/Foo`、` FOO `、空ID3例，以及同平台`foo`+`models/Foo`、`foo`+` FOO `、`foo`+`foo`3例；两个集合互不混用，Claude行保持原样。每个非法包同时携带原本合法的runtime修改以验证原子拒绝。
- 脱敏包只preview，apply拒绝。
- 停止再以`migrateOnStart=false`启动，双平台持久化模型/价格仍在且字段不串。另严格调用Gemini目录GET查询核对内存目录。

## 集成前置静态状态

主代理已补齐并经本工具源码复核：

1. `discover_account_supported_model_ids`按保存账号或显式平台选择registered adapter，在构造URL与出站之前对未注册平台拒绝；默认认证也按平台选择。runner继续保留明确拒绝与零误打上游硬断言。
2. 两个目录GET已接`ModelPlatformQuery`，缺省Claude；service读取`status_for_platform(platform)`。runner继续严格核验Gemini内存目录重启后不丢、不串。仅此最小只读观测已落，不表示G5其余接口完成。

`proxy-source-audit.json`保存17项源码证据与对应SHA：Cargo.lock为reqwest0.12.28/hyper-util0.1.19，两个价格/模型源fetch入口都用`get_or_init(reqwest::Client::new)`，没有禁用代理；默认builder启用auto_sys_proxy，system matcher从环境读取HTTPS_PROXY/ALL_PROXY。mac系统配置仅在环境值为空时补值。NO_PROXY只排除loopback。额外发现hyper的CGI分支会因继承REQUEST_METHOD而禁用代理，runner已从候选环境剔除此变量，并用纯环境自检覆盖。

本结论是源码和环境构造静态证据，运行时仍必须实际观察owned拒网代理的CONNECT/请求并通过严格断言。没有更改任何生产同步开关或timeout，没有执行候选/网络试验。

## 待主执行的命令

以下仅是可审阅调用说明，本次没有执行。`G1_FROZEN_BINARY_SHA`必须来自主构建冻结结果，`G1_TEST_PG_PASSWORD`使用已授权的专用PG测试密码。

```bash
python3 /tmp/platform-refactor-g1-runtime-prep/g1_runtime.py run \
  --binary "$G1_FROZEN_BINARY" \
  --sha256 "$G1_FROZEN_BINARY_SHA" \
  --prepared /tmp/platform-refactor-g1-runtime-prep/prepared-r9-final \
  --output /tmp/platform-refactor-g1-runtime-results-唯一新目录 \
  --mode all \
  --pg-user claude_pool \
  --pg-password-env G1_TEST_PG_PASSWORD
```

宿主可使用已有psql；自动找PATH或`/opt/homebrew/opt/libpq/bin/psql`，可显式`--psql /absolute/path/psql`。若宿主无客户端，已备好`--psql /tmp/platform-refactor-g1-runtime-prep/psql-owned`：只执行`docker exec -i platform-refactor-test-pg`，容器内固定PGHOST=127.0.0.1/PGPORT=5432，PGDATABASE/PGUSER/PGPASSWORD通过`--env`变量名传递，不把密码或DSN放argv。宿主和容器内清除无关PG环境，只接受runner固定参数及随机G1库或postgres维护库，拒绝额外host/port参数。包装器仅做过mock/静态自检及无外连的--help，未运行docker。工具不安装依赖。可用`--mode copy`/`http`分开执行，仍各自随机DB且finally清理。不要与其它使用Redis13/同端口的门禁并发。


## 请求字段独立审阅

`audit_request_fields.py`读取真实Rust DTO并解析runner AST，逐一核验账号创建、复制、ModelMappingRule、ModelCapabilityItem、ModelPricing、runtime/PG/Redis配置、路由场景/content与AccountTestRequest字段。19项全部通过，证据`request-field-audit.json`含源码SHA；没有用runner自己声明的字段集合冒认真实API契约。此次纠正的两处错误为映射`from/to`→`source/target`以及test空对象→携带必填model。新增响应前置断言确保复制场景不再由空列表“通过”。


## 主代理动态诊断后的夹具修正

首次完整副本正式迁移与17表摘要、marker/幂等均通过，后续启动因数据库runtime_config沿用旧监听端口而退出。运行环境现显式固定CLAUDE_POOL_HOST=127.0.0.1/CLAUDE_POOL_PORT=19392（生产已有支持），不修改旧快照数据。HTTP比较另发现新场景缺id导入生成1，因此明确夹具id=1，保完整包相等断言。重启时Claude既有save_pricing_status会将manual来源URL规范成manual；价格夹具初值采用其规范值manual，保留严格重启字段相等，不忽略sourceUrl。端口空闲bind设置SO_REUSEADDR以容许TIME_WAIT，同时仍拒绝实际listener；六清理硬断言保留。

这些修正仅影响验证工具/合成输入，候选源码及哈希未改；所有早期失败报告保留。主代理动态门禁结果另附，不把这些静态描述当作PASS。
