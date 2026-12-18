-- 只搜索支持 q 的三个长文本。旧快照按 JSON 字符串编码，新快照使用字符串。
local function matches(value)
    if not value then return false end
    local text = string.sub(value, 3)
    if string.sub(value, 1, 2) == 'j:' then
        local ok, decoded = pcall(cjson.decode, text)
        if not ok or type(decoded) ~= 'string' then return false end
        text = decoded
    end
    return string.find(string.lower(text), ARGV[1], 1, true) ~= nil
end

local hits = {}
for i, key in ipairs(KEYS) do
    local fields = redis.call('HMGET', key, 'errorMessage', 'errorDetail', 'modelResolutionNote')
    hits[i] = (matches(fields[1]) or matches(fields[2]) or matches(fields[3])) and 1 or 0
end
return hits
