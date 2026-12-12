//! Resumable index discovery and bounded reads. Legacy completion markers stay
//! absent until discovery finishes; ordinary readers cannot accept a partial index.
use acteon_state::{BoundedStateScanPage, KeyKind, StateError};
use serde::{Deserialize, Serialize};

use super::RedisStateStore;

const SENTINEL: &str = "__acteon_state_index_sentinel__";

const PROBE: &str = r"
local intact = redis.call('ZSCORE', KEYS[1], '__acteon_state_index_sentinel__')
if intact and redis.call('EXISTS', KEYS[2]) == 1 then
    return {'ready', ''}
end
local generation = redis.call('GET', KEYS[3])
if generation and intact then
    return {'building', generation}
end
redis.call('DEL', KEYS[2])
redis.call('ZADD', KEYS[1], 0, '__acteon_state_index_sentinel__')
redis.call('SET', KEYS[3], ARGV[1])
return {'building', ARGV[1]}
";

const APPLY_DISCOVERY: &str = r"
if redis.call('GET', KEYS[3]) ~= ARGV[1] or
   not redis.call('ZSCORE', KEYS[1], '__acteon_state_index_sentinel__') then
    return 0
end
for i = 6, #ARGV do
    local physical = ARGV[i]
    local typ = redis.call('TYPE', physical).ok
    local canonical = false
    if string.sub(physical, 1, #ARGV[2]) == ARGV[2] then
        if typ == 'hash' and string.sub(physical, -2) == ':h' then
            canonical = string.sub(physical, #ARGV[2] + 1, -3)
        elseif typ == 'string' then
            canonical = string.sub(physical, #ARGV[2] + 1)
        end
    end
    if canonical then
        local matches = false
        if ARGV[4] ~= '' then
            matches = string.sub(canonical, 1, #ARGV[4]) == ARGV[4]
        else
            matches = string.match(canonical, '^[^:]*:[^:]*:([^:]*):') == ARGV[3]
        end
        if matches then redis.call('ZADD', KEYS[1], 0, canonical) end
    end
end
if ARGV[5] == '1' then
    redis.call('SET', KEYS[2], '1')
    redis.call('DEL', KEYS[3])
end
return 1
";

const READ_PAGE: &str = r"
if redis.call('EXISTS', KEYS[1]) == 0 or
   (ARGV[5] ~= '1' and (redis.call('EXISTS', KEYS[2]) == 0 or
    not redis.call('ZSCORE', KEYS[1], '__acteon_state_index_sentinel__'))) then
    return {{}, 0, 0}
end
local limit = tonumber(ARGV[2])
local members = redis.call('ZRANGEBYLEX', KEYS[1], ARGV[1], '+', 'LIMIT', 0, limit + 1)
local rows = {}
for i, canonical in ipairs(members) do
    if ARGV[4] ~= '' and string.sub(canonical, 1, #ARGV[4]) ~= ARGV[4] then break end
    local value = false
    if i <= limit and canonical ~= '__acteon_state_index_sentinel__' then
        local physical = ARGV[3] .. canonical
        if redis.call('TYPE', physical .. ':h').ok == 'hash' then
            value = redis.call('HGET', physical .. ':h', 'v')
        end
        if not value and redis.call('TYPE', physical).ok == 'string' then
            value = redis.call('GET', physical)
        end
        -- Absence and pruning share this atomic script. A concurrent renewal
        -- can never lose the hint written by its own mutation.
        if not value then redis.call('ZREM', KEYS[1], canonical) end
    end
    table.insert(rows, {canonical, value})
end
return {rows, #members, 1}
";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    context: String,
    phase: Phase,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Phase {
    Rows {
        after: Option<String>,
    },
    Building {
        generation: String,
        scan: u64,
        resume_after: Option<String>,
    },
}

impl Phase {
    fn resume_after(&self) -> Option<&str> {
        match self {
            Self::Rows { after } => after.as_deref(),
            Self::Building { resume_after, .. } => resume_after.as_deref(),
        }
    }
}

fn encode(context: String, phase: Phase) -> Result<String, StateError> {
    serde_json::to_string(&Cursor { context, phase })
        .map_err(|e| StateError::Serialization(e.to_string()))
}

pub(super) fn glob_literal(value: &str) -> String {
    let mut pattern = String::new();
    for character in value.chars() {
        if matches!(character, '*' | '?' | '[' | ']' | '\\') {
            pattern.push('\\');
        }
        pattern.push(character);
    }
    pattern
}

struct ScanTarget {
    index: String,
    marker: String,
    building: String,
    scope_base: String,
    row_prefix: String,
    pattern: String,
}

impl RedisStateStore {
    fn resolve_scan_target(
        &self,
        scope: Option<(&str, &str, Option<&str>)>,
        kind: &KeyKind,
    ) -> ScanTarget {
        let (index, marker, scope_base, row_prefix, pattern) =
            if let Some((namespace, tenant, prefix)) = scope {
                let base = format!("{namespace}:{tenant}:{kind}:");
                (
                    self.ordered_index_for_scope(namespace, tenant, kind),
                    self.ordered_index_marker(namespace, tenant, kind),
                    base.clone(),
                    format!("{base}{}", prefix.unwrap_or_default()),
                    format!("{}:{}*", glob_literal(&self.prefix), glob_literal(&base)),
                )
            } else {
                (
                    self.ordered_kind_index(kind),
                    self.ordered_kind_index_marker(kind),
                    String::new(),
                    String::new(),
                    format!(
                        "{}:*:*:{}:*",
                        glob_literal(&self.prefix),
                        glob_literal(&kind.to_string())
                    ),
                )
            };
        let building = format!("{marker}:building");
        ScanTarget {
            index,
            marker,
            building,
            scope_base,
            row_prefix,
            pattern,
        }
    }

    fn decode_and_validate_cursor(
        &self,
        scope: Option<(&str, &str, Option<&str>)>,
        kind: &KeyKind,
        after: Option<&str>,
        indexed_hints: bool,
        row_prefix: &str,
    ) -> Result<(String, Phase), StateError> {
        let mut context = serde_json::to_string(&(1, &self.prefix, kind.to_string(), scope))
            .map_err(|e| StateError::Serialization(e.to_string()))?;
        if indexed_hints {
            context.insert_str(0, "hints:");
        }
        let phase = if let Some(after) = after {
            let cursor: Cursor = serde_json::from_str(after)
                .map_err(|_| StateError::Backend("invalid bounded Redis scan cursor".into()))?;
            if cursor.context != context {
                return Err(StateError::Backend(
                    "invalid bounded Redis scan scope".into(),
                ));
            }
            cursor.phase
        } else {
            Phase::Rows { after: None }
        };
        if phase.resume_after().is_some_and(|key| {
            if scope.is_some() {
                !key.starts_with(row_prefix)
            } else {
                key != SENTINEL && !key.contains(&format!(":{kind}:"))
            }
        }) {
            return Err(StateError::Backend(
                "invalid bounded Redis row cursor".into(),
            ));
        }
        Ok((context, phase))
    }

    async fn read_indexed_page(
        &self,
        conn: &mut deadpool_redis::Connection,
        target: &ScanTarget,
        context: String,
        phase: &Phase,
        limit: usize,
        indexed_hints: bool,
    ) -> Result<BoundedStateScanPage, StateError> {
        let minimum = phase.resume_after().map_or_else(
            || {
                if target.row_prefix.is_empty() {
                    "-".into()
                } else {
                    format!("[{}", target.row_prefix)
                }
            },
            |key| format!("({key}"),
        );
        let (mut rows, examined, ready): (Vec<(String, Option<String>)>, usize, i64) =
            redis::cmd("EVAL")
                .arg(READ_PAGE)
                .arg(2)
                .arg(&target.index)
                .arg(&target.marker)
                .arg(minimum)
                .arg(limit)
                .arg(format!("{}:", self.prefix))
                .arg(&target.row_prefix)
                .arg(i32::from(indexed_hints))
                .query_async(conn)
                .await
                .map_err(|e| StateError::Backend(e.to_string()))?;
        if ready == 0 {
            if indexed_hints {
                return Ok(BoundedStateScanPage {
                    entries: Vec::new(),
                    next_cursor: None,
                    examined: 0,
                    backend_requests: 1,
                    index_migration: false,
                });
            }
            return Ok(BoundedStateScanPage {
                entries: Vec::new(),
                next_cursor: Some(encode(
                    context,
                    Phase::Building {
                        generation: String::new(),
                        scan: 0,
                        resume_after: phase.resume_after().map(str::to_owned),
                    },
                )?),
                examined: 0,
                backend_requests: 2,
                index_migration: true,
            });
        }
        let has_more = rows.len() > limit;
        rows.truncate(limit);
        let next_cursor = if has_more {
            Some(encode(
                context,
                Phase::Rows {
                    after: rows.last().map(|row| row.0.clone()),
                },
            )?)
        } else {
            None
        };
        let entries = rows
            .into_iter()
            .filter_map(|(key, value)| value.map(|value| (key, value)))
            .collect();
        Ok(BoundedStateScanPage {
            entries,
            next_cursor,
            examined,
            backend_requests: if indexed_hints { 1 } else { 2 },
            index_migration: false,
        })
    }

    async fn advance_discovery_scan(
        &self,
        conn: &mut deadpool_redis::Connection,
        target: &ScanTarget,
        kind: &KeyKind,
        (context, phase): (String, Phase),
        generation: String,
        limit: usize,
    ) -> Result<BoundedStateScanPage, StateError> {
        let resume_after = phase.resume_after().map(str::to_owned);
        let scan_from = match phase {
            Phase::Building {
                generation: previous,
                scan,
                ..
            } if previous == generation => scan,
            _ => 0,
        };
        // One SCAN only. COUNT is a Redis work hint, not a strict row bound;
        // this is reported as migration, separately from native indexed pages.
        let (scan_next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
            .arg(scan_from)
            .arg("MATCH")
            .arg(&target.pattern)
            .arg("COUNT")
            .arg(limit)
            .query_async(conn)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let applied: i64 = redis::cmd("EVAL")
            .arg(APPLY_DISCOVERY)
            .arg(3)
            .arg(&target.index)
            .arg(&target.marker)
            .arg(&target.building)
            .arg(&generation)
            .arg(format!("{}:", self.prefix))
            .arg(kind.to_string())
            .arg(&target.scope_base)
            .arg(i32::from(scan_next == 0))
            .arg(&keys)
            .query_async(conn)
            .await
            .map_err(|e| StateError::Backend(e.to_string()))?;
        let phase = if applied == 1 && scan_next == 0 {
            Phase::Rows {
                after: resume_after,
            }
        } else {
            Phase::Building {
                generation,
                scan: if applied == 1 { scan_next } else { 0 },
                resume_after,
            }
        };
        Ok(BoundedStateScanPage {
            entries: Vec::new(),
            next_cursor: Some(encode(context, phase)?),
            examined: keys.len(),
            backend_requests: 3,
            index_migration: true,
        })
    }

    pub(super) async fn bounded_scan(
        &self,
        scope: Option<(&str, &str, Option<&str>)>,
        kind: &KeyKind,
        after: Option<&str>,
        limit: usize,
        indexed_hints: bool,
    ) -> Result<BoundedStateScanPage, StateError> {
        if !(1..=1_000).contains(&limit) {
            return Err(StateError::Backend("invalid state scan page limit".into()));
        }
        let target = self.resolve_scan_target(scope, kind);
        let (context, phase) =
            self.decode_and_validate_cursor(scope, kind, after, indexed_hints, &target.row_prefix)?;
        let mut conn = self.conn().await?;
        let (status, generation): (String, String) = if indexed_hints {
            ("ready".into(), String::new())
        } else {
            redis::cmd("EVAL")
                .arg(PROBE)
                .arg(3)
                .arg(&target.index)
                .arg(&target.marker)
                .arg(&target.building)
                .arg(uuid::Uuid::new_v4().to_string())
                .query_async(&mut conn)
                .await
                .map_err(|e| StateError::Backend(e.to_string()))?
        };
        if status == "ready" {
            return self
                .read_indexed_page(&mut conn, &target, context, &phase, limit, indexed_hints)
                .await;
        }
        self.advance_discovery_scan(
            &mut conn,
            &target,
            kind,
            (context, phase),
            generation,
            limit,
        )
        .await
    }
}
