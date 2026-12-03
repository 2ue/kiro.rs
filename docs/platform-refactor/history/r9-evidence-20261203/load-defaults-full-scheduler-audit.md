# R9 defaults与full scheduler单次独立复核

结论：**defaults8case/22phase、full20case/62phase原判定全部PASS，phase名称/并发/expect全部同原声明，未发现具体FAIL或漏阶段。** 本次只读28份固定scheduler JSON与原脚本，不读增长server日志，不读/轮询overload进度，不运行Cargo、服务、HTTP或SQL，不改原报告。

defaults共25107次请求，full共62554次请求；两组所有ready timeline样本200。defaults有5个require_terminal phase，full有10个；均无stream_cut或违反required-terminal的stream_error。原sendOne对200流检查message_stop、错误envelope另分类；报告保聚合status/原verdict，不保每条原response bytes，不能冒称逐条terminal字节重放。

## 重点长流/混合场景

full long_stream_sessions：20并发、每会话30轮，rounds数组20项全30，sum600==total600，600条均200，ok100%、stall0、p9530577ms。实际phase906973ms（约15.12分钟），不能将声明duration600000ms误写为只跑10分钟；原rounds循环完成30轮是结束约束。

full mixed_chaos_soak：chaos_1至chaos_9及recovered共10phase齐。chaos_4含578次stream_error、ok71.3%，原expect允许api/overloaded/rate_limit错误且ok_rate_min0，原PASS；没有stream_cut。recovered959/959200、ok100%、required_terminal=true、stall0、p95502ms。不能把中途故障流全部表述成正常终止成功。

full everything_at_once：baseline109/109200；storm2297次中2197成功、19次502、81次stream_error，ok95.6%≥原85%阈值，required_terminal=false、allowed_errors原样；recovered1019/1019成功100%、require_terminal=true、p95419ms。全部stall0。

## 原100秒资源硬判复核

仅下表场景执行原RSS/FD hard rule及client Agent.destroy后的100秒末采样。原RSS条件是≤峰值80%或≤开始+150MiB，原FD按种类上限判；不改成必须回初值，不改变阈值。

|mode|case|RSS MiB 开始/峰/末|FD 开始/峰/末|末downstream/upstream/DB类/other|原规则重算|
|---|---|---|---|---|---|
|defaults|heterogeneous_accounts|55.70/69.42/35.86|88/113/72|1/24/17/30|PASS|
|defaults|long_streams_hold_slots|35.86/76.39/39.45|72/139/88|1/40/17/30|PASS|
|full|heterogeneous_accounts|57.06/79.64/32.72|88/113/72|1/24/17/30|PASS|
|full|long_streams_hold_slots|42.23/76.28/30.06|68/140/88|1/40/17/30|PASS|
|full|long_stream_sessions|30.00/57.41/32.34|88/90/67|1/20/16/30|PASS|
|full|mixed_chaos_soak|32.34/67.94/32.23|67/130/54|1/6/17/30|PASS|
|full|everything_at_once|32.23/61.84/32.25|54/130/50|1/6/13/30|PASS|

DB类包含PG及Redis等剩余TCP，不能当精确PG连接数。峰RSS/峰FD各取最大，不保证同一时刻。long_sessions末upstream20、defaults hold末upstream40在原cap40内；100秒不证明sqlx10分钟idle过期，也不要求所有连接为0。

## 证据范围

完整28case/84phase的status、原expect、rounds、可重算检查和资源保在summary.json；28原报告逐字副本按defaults/full目录保存，每份SHA/bytes列入summary。没有原report写入。

原恢复10秒窗口的每请求elapsed/errorType没有完整保留，本次只能保原verdict，不能凭聚合字段重造。scheduler不采usage dropped/backlog，因此本次不更新usage丢失、accepted-only drain或成功持久化结论；原已知掉落仍成立。full17overload与full清理尚未在本任务审阅，不据scheduler全绿冒称整批全通过。
