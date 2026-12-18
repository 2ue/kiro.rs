-- 旧键在第一次接触时原子转换。稳定状态只执行一次 HMGET。
local function read_quality(key, writable)
    local values = redis.pcall('HMGET', key, unpack(fields))
    if not values.err then return values end
    local raw = redis.pcall('GET', key)
    local ok, legacy = pcall(cjson.decode, raw)
    local ttl = redis.call('PTTL', key)
    local updates = {}
    if ok and type(legacy) == 'table' and ttl ~= -2 then
        for _, name in ipairs(fields) do
            if type(legacy[name]) == 'number' then
                table.insert(updates, name)
                table.insert(updates, tostring(legacy[name]))
            end
        end
    end
    if #updates == 0 then
        if writable then redis.call('DEL', key) end
        return {}
    end
    redis.call('DEL', key)
    redis.call('HSET', key, unpack(updates))
    if ttl > 0 then redis.call('PEXPIRE', key, ttl) end
    return redis.call('HMGET', key, unpack(fields))
end
