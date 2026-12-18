local rows = {}
for i, key in ipairs(KEYS) do
    local kind = redis.call('TYPE', key).ok
    if kind == 'hash' then
        rows[i] = redis.call('HMGET', key, unpack(ARGV))
    elseif kind == 'string' then
        rows[i] = {'legacy', redis.call('GET', key)}
    else
        rows[i] = {}
    end
end
return rows
