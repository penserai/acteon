/// Lua script for atomic check-and-set (set-if-not-exists).
///
/// KEYS\[1\] = the plain string key
/// KEYS\[2\] = the hash key (`:h` suffix, used by `set`/`compare_and_swap`)
/// KEYS\[3\] = ordered scope/kind index
/// KEYS\[4\] = ordered global kind index
/// ARGV\[1\] = value to set
/// ARGV\[2\] = TTL in milliseconds (0 means no expiry)
/// ARGV\[3\] = canonical key index member
///
/// Returns 1 if the key was newly set, 0 if it already existed in either form.
pub const CHECK_AND_SET: &str = r"
-- Check both plain string key and hash key for existence.
local str_exists = redis.call('EXISTS', KEYS[1])
local hash_exists = redis.call('EXISTS', KEYS[2])
if str_exists == 1 or hash_exists == 1 then
    redis.call('ZADD', KEYS[3], 0, ARGV[3])
    redis.call('ZADD', KEYS[4], 0, ARGV[3])
    return 0
end
redis.call('HSET', KEYS[2], 'v', ARGV[1], 'ver', 1)
redis.call('ZADD', KEYS[3], 0, ARGV[3])
redis.call('ZADD', KEYS[4], 0, ARGV[3])
local ttl = tonumber(ARGV[2])
if ttl > 0 then
    redis.call('PEXPIRE', KEYS[2], ttl)
end
return 1
";

/// Read a versioned entry atomically, promoting legacy strings while preserving
/// their remaining TTL. KEYS: hash, legacy string, scope index, global kind
/// index. ARGV: canonical
/// key index member. Returns [value | false, version].
/// Any shadow legacy value is removed so it cannot reappear after hash expiry.
pub const GET_VERSIONED: &str = r"
local value = redis.call('HGET', KEYS[1], 'v')
if value then
    local version = redis.call('HGET', KEYS[1], 'ver')
    if not version then return redis.error_reply('missing entry version') end
    redis.call('DEL', KEYS[2])
    redis.call('ZADD', KEYS[3], 0, ARGV[1])
    redis.call('ZADD', KEYS[4], 0, ARGV[1])
    return {value, tonumber(version)}
end
local legacy = redis.call('GET', KEYS[2])
if not legacy then return {false, 0} end
local ttl = redis.call('PTTL', KEYS[2])
redis.call('HSET', KEYS[1], 'v', legacy, 'ver', 1)
if ttl >= 0 then redis.call('PEXPIRE', KEYS[1], ttl) end
redis.call('DEL', KEYS[2])
redis.call('ZADD', KEYS[3], 0, ARGV[1])
redis.call('ZADD', KEYS[4], 0, ARGV[1])
return {legacy, 1}
";

/// Atomic CAS over existing values. KEYS: hash, legacy string, scope index,
/// global kind index.
/// ARGV: expected version, replacement value, TTL ms (0 clears expiry),
/// canonical key index member. Conflicts leave the
/// value and TTL unchanged. Missing records always conflict, even at version 0.
pub const COMPARE_AND_SWAP: &str = r"
local current = redis.call('HGET', KEYS[1], 'v')
local version
if current then
    version = tonumber(redis.call('HGET', KEYS[1], 'ver'))
else
    current = redis.call('GET', KEYS[2])
    if not current then return {0, 0, false} end
    version = 1
end
if not version then return redis.error_reply('missing entry version') end
redis.call('ZADD', KEYS[3], 0, ARGV[4])
redis.call('ZADD', KEYS[4], 0, ARGV[4])
local expected = tonumber(ARGV[1])
if version ~= expected then return {0, version, current} end
local next_version = version + 1
redis.call('HSET', KEYS[1], 'v', ARGV[2], 'ver', next_version)
redis.call('DEL', KEYS[2])
local ttl = tonumber(ARGV[3])
if ttl > 0 then
    redis.call('PEXPIRE', KEYS[1], ttl)
else
    redis.call('PERSIST', KEYS[1])
end
return {1, next_version}
";

/// Conditional deletion of a live version, including legacy strings at version 1.
/// KEYS: hash, legacy string, scope index, global kind index. ARGV: expected version, canonical
/// key index member, optional expected raw value. A conflict changes no stored value.
pub const COMPARE_AND_DELETE: &str = r"
local current = redis.call('HGET', KEYS[1], 'v')
local version
if current then
    version = tonumber(redis.call('HGET', KEYS[1], 'ver'))
else
    current = redis.call('GET', KEYS[2])
    if not current then return 0 end
    version = 1
end
if not version then return redis.error_reply('missing entry version') end
redis.call('ZADD', KEYS[3], 0, ARGV[2])
redis.call('ZADD', KEYS[4], 0, ARGV[2])
if version ~= tonumber(ARGV[1]) then return 0 end
if ARGV[3] and current ~= ARGV[3] then return 0 end
redis.call('DEL', KEYS[1], KEYS[2])
redis.call('ZREM', KEYS[3], ARGV[2])
redis.call('ZREM', KEYS[4], ARGV[2])
return 1
";

/// Atomic guarded deletion and create-only durable receipt. KEYS: target
/// hash/string, guard hash/string, receipt hash/string, target scope/kind indexes,
/// receipt scope/kind indexes, fence hash/string (or repeated guard when absent).
/// ARGV: target version/value, guard version/value, receipt value, target
/// canonical key, receipt canonical key, fence version/value.
pub const DELETE_WITH_RECEIPT: &str = r"
local function matches(hash, legacy, version, expected)
    local ht = redis.call('TYPE', hash).ok
    local st = redis.call('TYPE', legacy).ok
    if (ht ~= 'none' and ht ~= 'hash') or (st ~= 'none' and st ~= 'string') then
        error('invalid canonical entry type')
    end
    if ht == 'hash' then
        local value = redis.call('HGET', hash, 'v')
        local current = redis.call('HGET', hash, 'ver')
        return value and value == expected and current == version
    end
    return st == 'string' and version == '1' and redis.call('GET', legacy) == expected
end
if not matches(KEYS[1], KEYS[2], ARGV[1], ARGV[2]) or
   not matches(KEYS[3], KEYS[4], ARGV[3], ARGV[4]) or
   not matches(KEYS[11], KEYS[12], ARGV[8], ARGV[9]) then return 0 end
if redis.call('EXISTS', KEYS[5], KEYS[6]) ~= 0 then return 0 end
-- Lua errors do not roll back earlier writes. Validate index types first.
for i = 7, 10 do
    local typ = redis.call('TYPE', KEYS[i]).ok
    if typ ~= 'none' and typ ~= 'zset' then return redis.error_reply('invalid discovery index type') end
end
redis.call('HSET', KEYS[5], 'v', ARGV[5], 'ver', 1)
redis.call('ZADD', KEYS[9], 0, ARGV[7])
redis.call('ZADD', KEYS[10], 0, ARGV[7])
redis.call('DEL', KEYS[1], KEYS[2])
redis.call('ZREM', KEYS[7], ARGV[6])
redis.call('ZREM', KEYS[8], ARGV[6])
return 1
";

/// Lua script for acquiring a distributed lock (SET NX PX).
///
/// KEYS\[1\] = lock key
/// ARGV\[1\] = owner token
/// ARGV\[2\] = TTL in milliseconds
///
/// Returns 1 if acquired, 0 otherwise.
pub const LOCK_ACQUIRE: &str = r"
local ok = redis.call('SET', KEYS[1], ARGV[1], 'NX', 'PX', ARGV[2])
if ok then
    return 1
end
return 0
";

/// Lua script for releasing a distributed lock.
///
/// KEYS\[1\] = lock key
/// ARGV\[1\] = owner token
///
/// Returns 1 if released, 0 if not held by this owner.
pub const LOCK_RELEASE: &str = r"
local owner = redis.call('GET', KEYS[1])
if owner == ARGV[1] then
    redis.call('DEL', KEYS[1])
    return 1
end
return 0
";

/// Lua script for extending a distributed lock's TTL.
///
/// KEYS\[1\] = lock key
/// ARGV\[1\] = owner token
/// ARGV\[2\] = new TTL in milliseconds
///
/// Returns 1 if extended, 0 if not held by this owner.
pub const LOCK_EXTEND: &str = r"
local owner = redis.call('GET', KEYS[1])
if owner == ARGV[1] then
    redis.call('PEXPIRE', KEYS[1], ARGV[2])
    return 1
end
return 0
";
/// Increment either storage representation without losing integer precision in Lua.
/// KEYS are the string key, hash key, scope index and global kind index; ARGV are delta, TTL ms
/// (-1 preserves TTL), and the canonical key index member.
pub const INCREMENT: &str = r"
local key = KEYS[1]
local value
if redis.call('EXISTS', KEYS[2]) == 1 then
    key = KEYS[2]
    redis.call('HINCRBY', key, 'v', ARGV[1])
    redis.call('HINCRBY', key, 'ver', 1)
    value = redis.call('HGET', key, 'v')
else
    redis.call('INCRBY', key, ARGV[1])
    value = redis.call('GET', key)
end
local ttl = tonumber(ARGV[2])
if ttl >= 0 then
    redis.call('PEXPIRE', key, ttl)
end
redis.call('ZADD', KEYS[3], 0, ARGV[3])
redis.call('ZADD', KEYS[4], 0, ARGV[3])
return value
";
/// Read at most N index candidates. A cursor keeps the first unreturned member
/// as a witness. If it was removed/rescheduled, revisit its deadline bucket;
/// this may duplicate hints but cannot skip the rest of a stable bucket.
/// KEYS: due ZSET. ARGV: horizon, candidate count, witness member, witness score.
pub const READ_DUE_PAGE: &str = r"
local start = '-inf'
if ARGV[3] ~= '' then
    start = ARGV[4]
    local score = redis.call('ZSCORE', KEYS[1], ARGV[3])
    if score and tonumber(score) == tonumber(ARGV[4]) then
        local rank = redis.call('ZRANK', KEYS[1], ARGV[3])
        return redis.call('ZRANGE', KEYS[1], rank, rank + tonumber(ARGV[2]) - 1, 'WITHSCORES')
    end
end
return redis.call('ZRANGEBYSCORE', KEYS[1], start, ARGV[1], 'WITHSCORES', 'LIMIT', 0, ARGV[2])
";
