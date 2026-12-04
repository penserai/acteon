use acteon_state::{BatchChange, BatchCondition, ConditionalMutation, StateError};
use redis::Script;

use super::RedisStateStore;

// Four keys per mutation: canonical hash/string and scope/kind indexes.
// Seven arguments: condition, expected version/value, operation, next version,
// replacement value, canonical index member. Versions never pass through Lua's
// floating-point numbers. Validate all types and predicates before any write.
const COMMIT: &str = r"
if not redis.acl_check_cmd then
    return redis.error_reply('conditional batches require Redis 7 or newer')
end
for i = 1, #KEYS, 4 do
    local a = ((i - 1) / 4) * 7 + 1
    local ht = redis.call('TYPE', KEYS[i]).ok
    local st = redis.call('TYPE', KEYS[i+1]).ok
    if (ht ~= 'none' and ht ~= 'hash') or (st ~= 'none' and st ~= 'string') then
        return redis.error_reply('invalid canonical entry type')
    end
    if ARGV[a] == 'absent' then
        if ht ~= 'none' or st ~= 'none' then return 0 end
    else
        local value, version
        if ht == 'hash' then
            value = redis.call('HGET', KEYS[i], 'v')
            version = redis.call('HGET', KEYS[i], 'ver')
        elseif st == 'string' then
            value = redis.call('GET', KEYS[i+1])
            version = '1'
        end
        if not value or version ~= ARGV[a+1] or value ~= ARGV[a+2] then return 0 end
    end
    if ARGV[a+3] ~= 'keep' then
        for j = i+2, i+3 do
            local typ = redis.call('TYPE', KEYS[j]).ok
            if typ ~= 'none' and typ ~= 'zset' then
                return redis.error_reply('invalid discovery index type')
            end
        end
        if not redis.acl_check_cmd('DEL', KEYS[i], KEYS[i+1]) then
            return redis.error_reply('conditional batch deletion permission denied')
        end
        if ARGV[a+3] == 'put' then
            if not redis.acl_check_cmd('HSET', KEYS[i], 'v', ARGV[a+5], 'ver', ARGV[a+4]) or
               not redis.acl_check_cmd('PERSIST', KEYS[i]) or
               not redis.acl_check_cmd('ZADD', KEYS[i+2], 0, ARGV[a+6]) or
               not redis.acl_check_cmd('ZADD', KEYS[i+3], 0, ARGV[a+6]) then
                return redis.error_reply('conditional batch write permission denied')
            end
        elseif not redis.acl_check_cmd('ZREM', KEYS[i+2], ARGV[a+6]) or
               not redis.acl_check_cmd('ZREM', KEYS[i+3], ARGV[a+6]) then
            return redis.error_reply('conditional batch index permission denied')
        end
    end
end
for i = 1, #KEYS, 4 do
    local a = ((i - 1) / 4) * 7 + 1
    if ARGV[a+3] == 'put' then
        redis.call('HSET', KEYS[i], 'v', ARGV[a+5], 'ver', ARGV[a+4])
        redis.call('PERSIST', KEYS[i])
        redis.call('DEL', KEYS[i+1])
        redis.call('ZADD', KEYS[i+2], 0, ARGV[a+6])
        redis.call('ZADD', KEYS[i+3], 0, ARGV[a+6])
    elseif ARGV[a+3] == 'delete' then
        redis.call('DEL', KEYS[i], KEYS[i+1])
        redis.call('ZREM', KEYS[i+2], ARGV[a+6])
        redis.call('ZREM', KEYS[i+3], ARGV[a+6])
    end
end
return 1
";

impl RedisStateStore {
    pub(super) async fn commit_batch(
        &self,
        batch: &[ConditionalMutation<'_>],
    ) -> Result<bool, StateError> {
        acteon_state::batch::validate_batch(batch)?;
        let mut data_keys = std::collections::HashSet::new();
        for mutation in batch {
            if !data_keys.insert(self.hash_key(mutation.key))
                || !data_keys.insert(self.string_key(mutation.key))
            {
                return Err(StateError::Backend(
                    "conditional batch storage keys overlap".into(),
                ));
            }
        }
        for mutation in batch {
            if data_keys.contains(&self.ordered_index_key(mutation.key))
                || data_keys.contains(&self.ordered_kind_index_key(mutation.key))
            {
                return Err(StateError::Backend(
                    "conditional batch storage/index keys overlap".into(),
                ));
            }
        }
        let script = Script::new(COMMIT);
        let mut invocation = script.prepare_invoke();
        for mutation in batch {
            invocation
                .key(self.hash_key(mutation.key))
                .key(self.string_key(mutation.key))
                .key(self.ordered_index_key(mutation.key))
                .key(self.ordered_kind_index_key(mutation.key));
            let version = match mutation.condition {
                BatchCondition::Absent => {
                    invocation.arg("absent").arg(0).arg("");
                    0
                }
                BatchCondition::Matches { version, value } => {
                    invocation
                        .arg("matches")
                        .arg(version.to_string())
                        .arg(value);
                    version
                }
            };
            match mutation.change {
                BatchChange::Keep => {
                    invocation.arg("keep").arg("").arg("");
                }
                BatchChange::Delete => {
                    invocation.arg("delete").arg("").arg("");
                }
                BatchChange::Put(value) => {
                    invocation
                        .arg("put")
                        .arg((version + 1).to_string())
                        .arg(value);
                }
            }
            invocation.arg(mutation.key.canonical());
        }
        let mut conn = self.conn().await?;
        let applied: i64 = invocation
            .invoke_async(&mut conn)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;
        Ok(applied == 1)
    }
}

#[cfg(all(test, feature = "integration"))]
mod tests {
    use super::*;
    use crate::RedisConfig;
    use acteon_state::{KeyKind, StateKey, StateStore};

    #[tokio::test]
    async fn denied_index_permission_cannot_partially_commit_a_batch() {
        let config = RedisConfig {
            url: std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into()),
            prefix: format!("batch-acl-{}", uuid::Uuid::new_v4()),
            ..RedisConfig::default()
        };
        let store = RedisStateStore::new(&config).unwrap();
        let mut admin = store.conn().await.unwrap();
        let username = format!("batch-{}", uuid::Uuid::new_v4());
        redis::cmd("ACL")
            .arg("SETUSER")
            .arg(&username)
            .arg("reset")
            .arg("on")
            .arg(">batch-test-only")
            .arg(format!("~{}:*", config.prefix))
            .arg("+eval")
            .arg("+evalsha")
            .arg("+script|load")
            .arg("+type")
            .arg("+hget")
            .arg("+get")
            .arg("+hset")
            .arg("+del")
            .arg("+persist")
            .arg("+zrem")
            .query_async::<()>(&mut admin)
            .await
            .unwrap();
        let mut restricted = redis::Client::open(config.url.as_str())
            .unwrap()
            .get_multiplexed_async_connection()
            .await
            .unwrap();
        redis::cmd("AUTH")
            .arg(&username)
            .arg("batch-test-only")
            .query_async::<()>(&mut restricted)
            .await
            .unwrap();
        let key = StateKey::new("ns", "tenant", KeyKind::Quota, "policy");
        let script = Script::new(COMMIT);
        let mut invocation = script.prepare_invoke();
        invocation
            .key(store.hash_key(&key))
            .key(store.string_key(&key))
            .key(store.ordered_index_key(&key))
            .key(store.ordered_kind_index_key(&key))
            .arg("absent")
            .arg("0")
            .arg("")
            .arg("put")
            .arg("1")
            .arg("value")
            .arg(key.canonical());
        let denied = invocation.invoke_async::<i64>(&mut restricted).await;
        let before_grant = store.get(&key).await.unwrap();
        redis::cmd("ACL")
            .arg("SETUSER")
            .arg(&username)
            .arg("+zadd")
            .query_async::<()>(&mut admin)
            .await
            .unwrap();
        let allowed = invocation.invoke_async::<i64>(&mut restricted).await;
        redis::cmd("ACL")
            .arg("DELUSER")
            .arg(&username)
            .query_async::<i64>(&mut admin)
            .await
            .unwrap();
        let after_grant = store.get(&key).await.unwrap();
        store.delete(&key).await.unwrap();
        assert!(denied.is_err());
        assert!(
            before_grant.is_none(),
            "ACL failure must precede all writes"
        );
        assert_eq!(allowed.unwrap(), 1);
        assert_eq!(after_grant.as_deref(), Some("value"));
    }
}
