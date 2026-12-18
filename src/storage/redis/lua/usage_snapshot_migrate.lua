if redis.call('TYPE', KEYS[1]).ok ~= 'string' then
    return 0
end
local current = redis.call('GET', KEYS[1])
if current ~= ARGV[1] then
    return 0
end
local ttl = redis.call('PTTL', KEYS[1])
if ttl == 0 or ttl == -2 then return 0 end
local fields = cjson.decode(ARGV[2])
redis.call('DEL', KEYS[1])
redis.call('HSET', KEYS[1], unpack(fields))
if ttl > 0 then redis.call('PEXPIRE', KEYS[1], ttl) end
redis.call('ZADD', KEYS[2], ARGV[4], ARGV[3])
redis.call('EXPIRE', KEYS[2], ARGV[5])
return 1
