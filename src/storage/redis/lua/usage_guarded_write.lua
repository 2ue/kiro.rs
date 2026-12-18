local function command_failed(result)
    return type(result) == 'table' and result['err'] ~= nil
end
local function call_succeeded(command, args)
    return not command_failed(redis.pcall(command, unpack(args)))
end
local function invalidate_and_fail(effective_cutoff)
    redis.call('SET', KEYS[2], '1')
    return {-1, effective_cutoff, 0}
end

local record_micros = tonumber(ARGV[1]) or 0
local local_cutoff = tonumber(ARGV[2]) or 0
local seen_ttl = tonumber(ARGV[3]) or 1
local cache_read_bucket = ARGV[4]
local cache_read_bucket_limit = tonumber(ARGV[5]) or 0
local snapshot_ttl = tonumber(ARGV[6]) or 1
local snapshot_member = ARGV[7]
local snapshot_score = tonumber(ARGV[8]) or 0
local snapshot_cutoff_ms = tonumber(ARGV[9]) or 0
local snapshot_max_cached = tonumber(ARGV[10]) or 1
local snapshot_trim_batch = tonumber(ARGV[11]) or 1
local snapshot_item_key_prefix = ARGV[12]
local snapshot_arg_count = tonumber(ARGV[13]) or 0
-- 记录本身可能已自然过期，按调用方传入的平台索引集合清除成员。
local function remove_platform_memberships(member, keep)
    for index = 10, #KEYS do
        if KEYS[index] ~= keep and not call_succeeded('ZREM', {KEYS[index], member}) then
            return false
        end
    end
    return true
end
local function remove_snapshot(member)
    local key = snapshot_item_key_prefix .. member
    return call_succeeded('DEL', {key})
        and call_succeeded('ZREM', {KEYS[7], member})
        and remove_platform_memberships(member)
end

local persisted_cutoff_result = redis.pcall('GET', KEYS[1])
if command_failed(persisted_cutoff_result) then
    return invalidate_and_fail(local_cutoff)
end
local persisted_cutoff = tonumber(persisted_cutoff_result or '0') or 0
local platform_cutoff_result = redis.pcall('GET', KEYS[8])
if command_failed(platform_cutoff_result) then return invalidate_and_fail(local_cutoff) end
local persisted_platform_cutoff = tonumber(platform_cutoff_result or '0') or 0
local platform_cutoff = math.max(persisted_platform_cutoff, tonumber(ARGV[15]) or 0)
if platform_cutoff > persisted_platform_cutoff and not call_succeeded('SET', {KEYS[8], platform_cutoff}) then
    return invalidate_and_fail(math.max(local_cutoff, persisted_cutoff, platform_cutoff))
end
local global_cutoff = math.max(persisted_cutoff, local_cutoff)
local effective_cutoff = math.max(global_cutoff, platform_cutoff)
if local_cutoff > persisted_cutoff then
    if not call_succeeded('SET', {KEYS[1], local_cutoff}) then
        return invalidate_and_fail(effective_cutoff)
    end
    effective_cutoff = math.max(local_cutoff, platform_cutoff)
end
if record_micros < effective_cutoff then
    return {0, global_cutoff, platform_cutoff}
end
if snapshot_score <= snapshot_cutoff_ms then
    return {0, global_cutoff, platform_cutoff}
end
if redis.call('EXISTS', KEYS[2]) == 1 then
    return {0, global_cutoff, platform_cutoff}
end
local seen_fingerprint = redis.call('GET', KEYS[3])
local item_type = redis.call('TYPE', KEYS[6]).ok
local stored_fingerprint = nil
if item_type == 'hash' then
    stored_fingerprint = redis.call('HGET', KEYS[6], '__fingerprint')
end
if seen_fingerprint == ARGV[14] or stored_fingerprint == ARGV[14] then
    return {2, global_cutoff, platform_cutoff}
end
local replacing_record = seen_fingerprint or stored_fingerprint

if cache_read_bucket_limit > 0 then
    for key_index = 4, 5 do
        local key_type_result = redis.call('TYPE', KEYS[key_index])
        local key_type = key_type_result
        if type(key_type_result) == 'table' then
            key_type = key_type_result['ok']
        end
        if key_type ~= 'none' and key_type ~= 'hash' then
            return invalidate_and_fail(effective_cutoff)
        end
        if redis.call('HEXISTS', KEYS[key_index], cache_read_bucket) == 0
            and redis.call('HLEN', KEYS[key_index]) >= cache_read_bucket_limit then
            redis.call('SET', KEYS[2], '1')
            return {0, global_cutoff, platform_cutoff}
        end
    end
end

if item_type == 'hash' or item_type == 'string' then
    redis.call('DEL', KEYS[6])
elseif item_type ~= 'none' then
    return invalidate_and_fail(effective_cutoff)
end
local snapshot_fields = {}
for index = 17, 16 + snapshot_arg_count do
    snapshot_fields[#snapshot_fields + 1] = ARGV[index]
end
snapshot_fields[#snapshot_fields + 1] = '__fingerprint'
snapshot_fields[#snapshot_fields + 1] = ARGV[14]
if not call_succeeded('HSET', {KEYS[6], unpack(snapshot_fields)})
    or not call_succeeded('EXPIRE', {KEYS[6], snapshot_ttl})
    or not call_succeeded('ZADD', {KEYS[7], snapshot_score, snapshot_member})
    or not call_succeeded('ZADD', {KEYS[9], snapshot_score, snapshot_member})
    or not call_succeeded('EXPIRE', {KEYS[7], snapshot_ttl})
    or not call_succeeded('EXPIRE', {KEYS[9], snapshot_ttl}) then
    return invalidate_and_fail(effective_cutoff)
end
if (replacing_record or item_type == 'string')
    and not remove_platform_memberships(snapshot_member, KEYS[9]) then
    return invalidate_and_fail(effective_cutoff)
end

if replacing_record then
    redis.call('SET', KEYS[2], '1')
    return {0, global_cutoff, platform_cutoff}
end

local expired = redis.pcall(
    'ZRANGEBYSCORE', KEYS[7], '-inf', snapshot_cutoff_ms,
    'LIMIT', 0, snapshot_trim_batch
)
if command_failed(expired) then
    return invalidate_and_fail(effective_cutoff)
end
for _, old_member in ipairs(expired) do
    if not remove_snapshot(old_member) then
        return invalidate_and_fail(effective_cutoff)
    end
end

local cached_count = redis.pcall('ZCARD', KEYS[7])
if command_failed(cached_count) then
    return invalidate_and_fail(effective_cutoff)
end
local overflow = (tonumber(cached_count) or 0) - snapshot_max_cached
if overflow > 0 then
    local overflow_limit = math.min(overflow, snapshot_trim_batch)
    local old_members = redis.pcall('ZRANGE', KEYS[7], 0, overflow_limit - 1)
    if command_failed(old_members) then
        return invalidate_and_fail(effective_cutoff)
    end
    for _, old_member in ipairs(old_members) do
        if not remove_snapshot(old_member) then
            return invalidate_and_fail(effective_cutoff)
        end
    end
end

local command_count = tonumber(ARGV[16]) or 0
local cursor = 17 + snapshot_arg_count
for _ = 1, command_count do
    local argc = tonumber(ARGV[cursor]) or 0
    cursor = cursor + 1
    local command = ARGV[cursor]
    cursor = cursor + 1
    local args = {}
    for arg_index = 2, argc do
        args[#args + 1] = ARGV[cursor]
        cursor = cursor + 1
    end
    if command == '__USAGE_DURATION_MAX__' then
        local current_result = redis.pcall('HGET', args[1], 'duration_ms_max')
        if command_failed(current_result) then
            return invalidate_and_fail(effective_cutoff)
        end
        local current = tonumber(current_result or '0') or 0
        local candidate = tonumber(args[2]) or 0
        if candidate > current
            and not call_succeeded('HSET', {args[1], 'duration_ms_max', candidate}) then
            return invalidate_and_fail(effective_cutoff)
        end
        if not call_succeeded('EXPIRE', {args[1], args[3]}) then
            return invalidate_and_fail(effective_cutoff)
        end
    elseif not call_succeeded(command, args) then
        return invalidate_and_fail(effective_cutoff)
    end
end
if not call_succeeded('SET', {KEYS[3], ARGV[14], 'EX', seen_ttl}) then
    return invalidate_and_fail(effective_cutoff)
end
return {1, global_cutoff, platform_cutoff}
