local redis_time = redis.call('TIME')
local now = tonumber(redis_time[1]) * 1000 + math.floor(tonumber(redis_time[2]) / 1000)
local max_age_ms = tonumber(ARGV[1])
local pool_count = tonumber(ARGV[2])
local expected_epoch = ARGV[3 + pool_count]

local stored_epoch = redis.pcall('GET', KEYS[1])
if type(stored_epoch) == 'table' and stored_epoch.err then
    return {2, '', 0}
end
if not stored_epoch or stored_epoch ~= expected_epoch then
    return {2, stored_epoch or '', 0}
end
local recovery_ttl = redis.call('PTTL', KEYS[2])
if recovery_ttl > 0 then
    return {3, stored_epoch, recovery_ttl}
end
if recovery_ttl == -1 then
    return {2, stored_epoch, 0}
end
if max_age_ms > 0 then
    local expired = redis.call('ZRANGEBYSCORE', KEYS[3], '-inf', now - max_age_ms)
    for _, member in ipairs(expired) do
        redis.call('ZREM', KEYS[3], member)
        redis.call('ZREM', KEYS[4], member)
    end
end

local global_count = redis.call('ZCARD', KEYS[3])
local result = {1, stored_epoch, 0}
local key_index = 5
for pool_index = 1, pool_count do
    local cooldown_count = tonumber(ARGV[2 + pool_index])
    if max_age_ms > 0 then
        local expired = redis.call('ZRANGEBYSCORE', KEYS[key_index], '-inf', now - max_age_ms)
        for _, member in ipairs(expired) do
            redis.call('ZREM', KEYS[key_index], member)
            redis.call('ZREM', KEYS[key_index + 1], member)
        end
    end
    table.insert(result, redis.call('ZCARD', KEYS[key_index]))
    table.insert(result, global_count)
    key_index = key_index + 2
    for _ = 1, cooldown_count do
        local cooldown_value = redis.pcall('GET', KEYS[key_index])
        if type(cooldown_value) == 'table' and cooldown_value.err then
            table.insert(result, '__claude_pool_invalid_redis_type__')
        else
            table.insert(result, cooldown_value or '')
        end
        table.insert(result, redis.call('PTTL', KEYS[key_index]))
        key_index = key_index + 1
    end
    local transient_value = redis.pcall('GET', KEYS[key_index])
    if type(transient_value) == 'table' and transient_value.err then
        table.insert(result, '__claude_pool_invalid_redis_type__')
    else
        table.insert(result, transient_value or '')
    end
    table.insert(result, redis.call('PTTL', KEYS[key_index]))
    key_index = key_index + 1
    -- 质量状态与并发/冷却在同一次往返中读取。
    -- 账号选择运行态快照 TTL 只有 100ms，是真正的热路径，
    -- 不允许为质量数据新增第二次 Redis 往返。
    local quality_requested = tonumber(ARGV[3 + pool_count + pool_index])
    if quality_requested == 1 then
        table.insert(result, read_quality(KEYS[key_index], false))
        key_index = key_index + 1
    else
        table.insert(result, {})
    end
end
return result
