local values = read_quality(KEYS[1], true)
local state = {}
for i, field in ipairs(fields) do
    state[field] = tonumber(values[i])
end

local success = tonumber(ARGV[1])
local ttft_ms = tonumber(ARGV[2])
local latency_ms = tonumber(ARGV[3])
local alpha = tonumber(ARGV[4])
local ttl_ms = tonumber(ARGV[5])
local degrade_window_ms = tonumber(ARGV[6]) or 0
-- 采样发生在避让期内时，不得用较短的样本 TTL 抹掉
-- `mark_account_probation` 写入的避让/恢复状态。
local existing_ttl_ms = redis.call('PTTL', KEYS[1])
local redis_time = redis.call('TIME')
local now_ms = tonumber(redis_time[1]) * 1000
    + math.floor(tonumber(redis_time[2]) / 1000)

local error_rate = tonumber(state['recent_error_rate']) or 0.0
local sample = 0.0
if success == 0 then
    sample = 1.0
end
error_rate = error_rate + alpha * (sample - error_rate)
if error_rate < 0 then error_rate = 0 end
if error_rate > 1 then error_rate = 1 end
state['recent_error_rate'] = error_rate

-- 延迟只在成功样本上累计。失败请求的耗时通常是超时或立即拒绝，
-- 把它混进延迟曲线会同时污染"快"和"慢"两个方向的判断。
if success == 1 then
    if ttft_ms >= 0 then
        local prev = tonumber(state['ttft_ewma_ms'])
        if prev then
            state['ttft_ewma_ms'] = prev + alpha * (ttft_ms - prev)
        else
            state['ttft_ewma_ms'] = ttft_ms
        end
    end
    if latency_ms >= 0 then
        local prev = tonumber(state['latency_ewma_ms'])
        if prev then
            state['latency_ewma_ms'] = prev + alpha * (latency_ms - prev)
        else
            state['latency_ewma_ms'] = latency_ms
        end
    end
end

state['sample_count'] = (tonumber(state['sample_count']) or 0) + 1
local window_sample_count = tonumber(state['degrade_window_sample_count']) or 0
local window_failure_count = tonumber(state['degrade_window_failure_count']) or 0
local window_started_at_ms = tonumber(state['degrade_window_started_at_ms'])
-- 使用固定窗口而不是永久累加：持续有流量时也必须淘汰旧失败
-- 证据，否则一次早期故障会在数小时后仍触发避让。
if degrade_window_ms > 0 and window_started_at_ms
    and now_ms >= window_started_at_ms + degrade_window_ms then
    window_sample_count = 0
    window_failure_count = 0
    window_started_at_ms = now_ms
elseif degrade_window_ms > 0 and not window_started_at_ms then
    window_started_at_ms = now_ms
end
window_sample_count = window_sample_count + 1
if success == 0 then
    window_failure_count = window_failure_count + 1
end
state['degrade_window_sample_count'] = window_sample_count
state['degrade_window_failure_count'] = window_failure_count
state['degrade_window_started_at_ms'] = window_started_at_ms
local write_ttl_ms = ttl_ms
if existing_ttl_ms > write_ttl_ms then
    write_ttl_ms = existing_ttl_ms
end
local updates = {
    'recent_error_rate', tostring(error_rate),
    'sample_count', state.sample_count,
    'degrade_window_sample_count', window_sample_count,
    'degrade_window_failure_count', window_failure_count
}
if success == 1 and ttft_ms >= 0 then
    table.insert(updates, 'ttft_ewma_ms')
    table.insert(updates, tostring(state.ttft_ewma_ms))
end
if success == 1 and latency_ms >= 0 then
    table.insert(updates, 'latency_ewma_ms')
    table.insert(updates, tostring(state.latency_ewma_ms))
end
if window_started_at_ms then
    table.insert(updates, 'degrade_window_started_at_ms')
    table.insert(updates, window_started_at_ms)
end
redis.call('HSET', KEYS[1], unpack(updates))
redis.call('PEXPIRE', KEYS[1], write_ttl_ms)
local result = {}
for i, field in ipairs(fields) do
    result[i] = state[field] and tostring(state[field]) or false
end
return result
