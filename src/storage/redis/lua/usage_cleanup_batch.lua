local delete_command = ARGV[1]
local deleted = 0
local retained = 0
for index = 3, #KEYS do
    local cursor = 2 + (index - 3) * 4
    local member = ARGV[cursor]
    local fingerprint = ARGV[cursor + 1]
    local action = ARGV[cursor + 2]
    local score = ARGV[cursor + 3]
    local key = KEYS[index]
    local kind = redis.call('TYPE', key).ok
    local matches = false
    if kind == 'hash' then
        local current = redis.call('HGET', key, '__fingerprint')
        matches = (current or '') == fingerprint
    elseif kind == 'none' then
        matches = fingerprint == ''
    end
    if not matches then
        retained = retained + 1
    elseif action == 'delete' then
        deleted = deleted + redis.call(delete_command, key)
        redis.call('ZREM', KEYS[1], member)
        redis.call('ZREM', KEYS[2], member)
    elseif action == 'unindex' then
        redis.call('ZREM', KEYS[1], member)
        redis.call('ZREM', KEYS[2], member)
    elseif action == 'other_platform' then
        redis.call('ZREM', KEYS[2], member)
        retained = retained + 1
    elseif action == 'retain' then
        redis.call('ZADD', KEYS[1], score, member)
        redis.call('ZADD', KEYS[2], score, member)
        if tonumber(score) <= tonumber(ARGV[#ARGV]) then retained = retained + 1 end
    end
end
return {deleted, retained}
