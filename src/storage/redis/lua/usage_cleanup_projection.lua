local result = {}
for _, key in ipairs(KEYS) do
    local kind = redis.call('TYPE', key).ok
    if kind == 'hash' then
        local fields = redis.call('HMGET', key, '__fingerprint', 'platform', 'createdAt')
        result[#result + 1] = {kind, fields[1], fields[2], fields[3]}
    elseif kind == 'string' then
        result[#result + 1] = {kind, redis.call('GET', key)}
    else
        result[#result + 1] = {kind}
    end
end
return result
