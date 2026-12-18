local prior = read_quality(KEYS[1], true)
local until_ms = tonumber(ARGV[1])
local level = tonumber(ARGV[2])
local current = tonumber(prior[5]) or 0
local current_level = tonumber(prior[6]) or 0
if until_ms > current then
    if ARGV[4] ~= '1' then level = math.max(level, current_level) end
    redis.call('HSET', KEYS[1], 'probation_until_ms', until_ms,
        'probation_cleared_at_ms', until_ms, 'probation_level', level)
elseif level > current_level then
    redis.call('HSET', KEYS[1], 'probation_level', level)
end
local ttl = math.max(tonumber(ARGV[3]), redis.call('PTTL', KEYS[1]))
redis.call('PEXPIRE', KEYS[1], ttl)
return 1
