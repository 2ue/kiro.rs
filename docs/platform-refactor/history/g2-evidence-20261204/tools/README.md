# G2 独立 HTTP 验证工具（准备完成，尚未动态执行）

`g2_runtime.py run` 接收主代理冻结的可执行文件绝对路径和完整 SHA256，执行 G2 路由、鉴权、配置持久化和场景覆盖检查。它不编译、不搜索 target、不调用 Claude CLI、不连接真实账号。当前只完成 Python 语法检查、104 项离线/static/mock 自检；不能将这些结果当作真实 HTTP/PG/Redis 门禁通过。

## 权威与固定资源

生命周期来自已提交 `b2f57c8033c704b3541b4f2a685fb2adda26c413` 的 `docs/platform-refactor/history/g1-evidence-20261204/tools/g1_runtime.py`，原 SHA256 为 `9a92d8e84ed62ab39b70a0e818047098cac19610805523a5ef1ba03f6e0c209f`。本地 `owned_lifecycle.py` 只做 `authority.json` 声明的五处固定 G1→G2 前缀替换；自检从该提交取原文逐字比较。不使用 `/tmp` 的 G1 后续版本。psql wrapper 同样取已提交版本，仅把 owned DB allowlist 换成 G2 固定前缀。

- 候选服务：`127.0.0.1:19392`；拒网代理与合成上游：`127.0.0.1:19393`。
- PostgreSQL：宿主 `127.0.0.1:35432`，新建随机 `claude_pool_g2_http_*` 数据库，拒绝已有同名库。默认 wrapper 只进入已有 `platform-refactor-test-pg` 容器内的 loopback5432，role/password 仅通过命名环境传递，不在 argv。
- Redis：`127.0.0.1:36379`，DB13，随机 `platform-refactor-g2-*` namespace。起前要求 DB13 为空；清理只删自己的前缀，再验证 DB13 为空，不调用 FLUSHDB。
- 服务环境固定 `CLAUDE_POOL_HOST=127.0.0.1`、`CLAUDE_POOL_PORT=19392`，清除继承 PG/CLAUDE_POOL/KIRO/proxy/REQUEST_METHOD，再设置所有代理到 owned拒网19393，NO_PROXY仅loopback。
- HTTP 客户端使用 `ProxyHandler({})`，不继承任何代理。
- 输出必须是 `/tmp` 的直接子目录 `platform-refactor-g2-{name}`，且此前不存在；目录0700，临时配置/日志0600；raw目录最后删除。

## 主代理一次显式运行

冻结二进制与SHA由主代理提供，以下变量只表示已冻结值；PG密码预先放入 `G2_TEST_PG_PASSWORD` 环境变量，不把实际密码写入命令或报告。

```bash
python3 /tmp/platform-refactor-g2-runtime-prep/g2_runtime.py \
  --repo /Users/yuanfeijie/Desktop/procode/2ue_kiro.rs-platform-refactor \
  run \
  --binary "$G2_FROZEN_BINARY" \
  --sha256 "$G2_FROZEN_SHA256" \
  --output /tmp/platform-refactor-g2-http-20261204 \
  --pg-user claude_pool \
  --pg-password-env G2_TEST_PG_PASSWORD
```

默认使用本目录 `psql-owned`。若明确使用已有宿主 psql，可传 `--psql /absolute/existing/psql`。不安装依赖，不启动/重启已有PG或Redis容器。

`run` 前校验二进制SHA/可执行权限、生命周期SHA、wrapperSHA、输出边界、显式role/password env。异常终止和SIGINT/SIGTERM都会进入 owned finally；清理期间屏蔽第二个中断，避免中断清理。服务正常终止20秒，超时kill；只处理本runner创建的进程。finally六项为：owned processes reaped、两端口释放、owned DB absent、owned Redis前缀移除且DB13 empty、raw目录删除、冻结二进制SHA不变。

结果仅保留 `summary.json`，字段只含固定 label/status/hash/count 及这些结构的嵌套，不保留秘钥、URL原文、账号名字、数据库名字或错误原始正文。单项业务断言使用 FixedCheckFailure 保留固定label，底层普通异常仅类名，不保留其message。原生命周期在清理后先写临时summary，再由外层收敛为上述字段；原summary初始化已删除资源字段，原检查只保留count/hash，过程同样不写秘钥/URL。失败也退出非0，任何一项清理失败将总状态设为failed。

## 真实执行将检查的内容

1. 保存一个未带platforms的自定义路由，确认真实存在且默认Gemini关闭；五种前缀 × 两版本 × 生成/模型list默认均404。Bearer-only共享模型GET必须200并符合Claude空目录结构：服务没有账号，因此data精确为空，不用宽泛200/404掩盖错误分派。
2. `PUT /api/admin/routes` 开启root/cc/custom；Gemini modelRule trim、小写、去models/、去重排序；原共享规则不被改写；`GET /routes/effective?prefix=...` 检查两平台enabled与继承/覆盖。
3. 三个POST动作、两版本、list/get均在正确鉴权后503 UNAVAILABLE；x-goog/query标记选Gemini；空高优先header/Bearer和首个空/非法重复query返回401，不能fallback；限制到cc的同密钥在root/custom403、cc503；关闭/不存在route404。
4. 非法wildcard、内含空白或斜杠的Gemini模型规则返回400，附带的其它有效字段写入必须完全不生效；共享总开关关闭覆盖两个平台，并恢复。
5. 仅创建合成loopback上游的enabled账号，不调用账号test/discover或生成上游。先只有Claude账号时，scenario preview中Claude覆盖不能覆盖Gemini；再创建Gemini账号可覆盖；对Gemini单独场景路由deny后只缺Gemini的cc。总关闭场景不产生任何平台覆盖要求。旧uncoveredExternalRoutes保持Claude规则覆盖含义；临时将唯一Claude账号停用后，旧字段仍覆盖，新byPlatform.claude精确提示所有启用Claude路由未覆盖，然后恢复账号enabled并再次核对。
6. 场景POST/GET列表/PUT保留platforms；配置包导出包含runtime与scenario平台规则；先把二者改成不同有效值，再dry-run确实报告runtimeConfig/routeScenario两种差异，apply恢复原值，二次preview无变化。另逐个用场景Gemini规则foo*bar、tunedModels/foo、bad model构造非法包，夹带一个合法runtime变更，dry-run和apply均要求400，并对完整六集合及runtime业务内容计算SHA确认原子不变；合法models/Foo*+foo*包导入必须规范去重为foo*，重新导出验证其它业务内容完全不变，然后恢复原包继续严格往返。不是只向未变化状态导入来制造成功。
7. 重新启动同一owned服务（migrateOnStart=false），HTTP读取routes/scenarios业务内容一致；已启用Gemini仍503，preview平台覆盖仍正确。最后synthetic上游请求计数精确0，启动外部目录同步必须实际打到本地拒网proxy。

本工具不证明真实Gemini生成/usage/配额、流式分帧、出站URL和性能；它面向G2未注册完整adapter的入口闭合与持久化。

## 仅离线复查（不会启动服务或连接存储）

```bash
python3 -m py_compile /tmp/platform-refactor-g2-runtime-prep/g2_runtime.py \
  /tmp/platform-refactor-g2-runtime-prep/owned_lifecycle.py \
  /tmp/platform-refactor-g2-runtime-prep/selfcheck.py \
  /tmp/platform-refactor-g2-runtime-prep/psql-owned
python3 /tmp/platform-refactor-g2-runtime-prep/selfcheck.py
```

自检使用惰性假HTTP/存储对象完整执行gate流程、惰性文件测试二进制SHA篡改拒绝、固定输出/role边界、生命周期/wrapper篡改拒绝；生产cleanup在正常/PG和Redis同时失败两种mock情形下仍输出六检查并删除raw；三个故障mock分别故意接受非法场景写入、漏做场景规范化、将旧覆盖字段改用available账号，均必须被新增断言拒绝；固定业务失败label保留、底层异常原始密钥/URL文本丢弃也有自检。静态验证不建立网络socket、不启动候选/psql/docker，也不执行Cargo。Git只读取冻结提交的权威源码。
