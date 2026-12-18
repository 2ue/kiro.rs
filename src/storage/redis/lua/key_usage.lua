-- One receipt per limited request, shared across keys and periods. The counter
-- reset watermark excludes both the old debit and a replay of that debit.
local receipt = KEYS[1]
local sequence, created = tonumber(ARGV[1]), tonumber(ARGV[2])
local fields = {'cost_usd', 'credits', 'tokens'}
local previous = redis.call('HMGET', receipt, 'sequence', 'created_us',
    'cost_usd', 'credits', 'tokens', 'window1', 'window2', 'window3')
if previous[1] and tonumber(previous[1]) >= sequence then return 0 end

local windows = {}
local function window(key)
    if not windows[key] then
        assert(string.sub(key, 1, #ARGV[4]) == ARGV[4], 'invalid counter prefix')
        local reset = redis.call('HGET', key, '_reset_us')
        windows[key] = {reset = tonumber(reset) or 0}
    end
    return windows[key]
end

for i = 6, 8 do
    local key = previous[i]
    if key and key ~= '' and redis.call('EXISTS', key) == 1 then
        local entry = window(key)
        entry.remove = tonumber(previous[2]) > entry.reset
    end
end
local nonzero = ARGV[5] ~= '0' or ARGV[6] ~= '0' or ARGV[7] ~= '0'
for i = 2, #KEYS do
    local entry = window(KEYS[i])
    entry.add = nonzero and created > entry.reset
    entry.ttl = tonumber(ARGV[6+i])
end

for key, entry in pairs(windows) do
    for i, field in ipairs(fields) do
        local old = entry.remove and previous[2+i] or '0'
        local new = entry.add and ARGV[4+i] or '0'
        if old ~= new then
            if old ~= '0' then redis.call('HINCRBYFLOAT', key, field, '-' .. old) end
            if new ~= '0' then redis.call('HINCRBYFLOAT', key, field, new) end
        end
    end
    if entry.add then
        redis.call('HSETNX', key, '_counted', 1)
        if entry.ttl > 0 and redis.call('TTL', key) < 0 then
            redis.call('EXPIRE', key, entry.ttl)
        end
    end
end
redis.call('HSET', receipt, 'sequence', ARGV[1], 'created_us', ARGV[2],
    'cost_usd', ARGV[5], 'credits', ARGV[6], 'tokens', ARGV[7],
    'window1', KEYS[2] or '', 'window2', KEYS[3] or '', 'window3', KEYS[4] or '')
redis.call('EXPIRE', receipt, ARGV[3])
return 1
