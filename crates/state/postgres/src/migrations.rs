use sqlx::PgPool;

use crate::config::PostgresConfig;

/// Run database migrations, creating required tables if they do not exist.
///
/// This creates the state, locks, and `timeout_index` tables in the configured
/// schema with the configured table prefix.
///
/// # Errors
///
/// Returns a [`sqlx::Error`] if any DDL statement fails.
pub async fn run_migrations(pool: &PgPool, config: &PostgresConfig) -> Result<(), sqlx::Error> {
    let state_table = config.state_table();
    let locks_table = config.locks_table();
    let timeout_index_table = config.timeout_index_table();

    let create_state = format!(
        "CREATE TABLE IF NOT EXISTS {state_table} (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL,
            version BIGINT NOT NULL DEFAULT 1,
            expires_at TIMESTAMPTZ
        )"
    );

    // Cross-scope recovery scans select by the key-kind segment, then advance
    // by canonical key. Keep that bounded operation on an ordered index.
    let create_state_kind_key_idx = format!(
        "CREATE INDEX IF NOT EXISTS {} \
         ON {state_table} ((split_part(key, ':', 3)), key)",
        index_name(config, "state_kind_key_idx")
    );
    // Bounded scans use binary canonical-key order independently of the
    // database's locale, with expiry evaluated only after selecting candidates.
    let create_state_binary_idx = format!(
        "CREATE INDEX IF NOT EXISTS {} ON {state_table} (key COLLATE \"C\")",
        index_name(config, "state_binary_key_idx")
    );
    let create_state_kind_binary_idx = format!(
        "CREATE INDEX IF NOT EXISTS {} \
         ON {state_table} ((split_part(key, ':', 3) COLLATE \"C\"), key COLLATE \"C\")",
        index_name(config, "state_kind_binary_key_idx")
    );

    let create_locks = format!(
        "CREATE TABLE IF NOT EXISTS {locks_table} (
            name TEXT PRIMARY KEY,
            owner TEXT NOT NULL,
            expires_at TIMESTAMPTZ NOT NULL
        )"
    );

    // Timeout index table for efficient O(log N) queries on expired timeouts.
    // The index on expires_at allows efficient range queries.
    let create_timeout_index = format!(
        "CREATE TABLE IF NOT EXISTS {timeout_index_table} (
            key TEXT PRIMARY KEY,
            expires_at_ms BIGINT NOT NULL
        )"
    );

    let create_timeout_index_idx = format!(
        "CREATE INDEX IF NOT EXISTS {} ON {timeout_index_table} (expires_at_ms, key COLLATE \"C\")",
        index_name(config, "timeout_due_key_idx")
    );

    // Chain ready index table for efficient O(log N) queries on ready chains.
    let chain_ready_index_table = config.chain_ready_index_table();
    let create_chain_ready_index = format!(
        "CREATE TABLE IF NOT EXISTS {chain_ready_index_table} (
            key TEXT PRIMARY KEY,
            ready_at_ms BIGINT NOT NULL
        )"
    );

    let create_chain_ready_index_idx = format!(
        "CREATE INDEX IF NOT EXISTS {} ON {chain_ready_index_table} (ready_at_ms, key COLLATE \"C\")",
        index_name(config, "chain_ready_due_key_idx")
    );

    sqlx::query(&create_state).execute(pool).await?;
    sqlx::query(&create_state_kind_key_idx)
        .execute(pool)
        .await?;
    sqlx::query(&create_state_binary_idx).execute(pool).await?;
    sqlx::query(&create_state_kind_binary_idx)
        .execute(pool)
        .await?;
    sqlx::query(&create_locks).execute(pool).await?;
    sqlx::query(&create_timeout_index).execute(pool).await?;
    sqlx::query(&create_timeout_index_idx).execute(pool).await?;
    sqlx::query(&create_chain_ready_index).execute(pool).await?;
    sqlx::query(&create_chain_ready_index_idx)
        .execute(pool)
        .await?;

    // Retire only actual indexes on our tables. PostgreSQL truncates names at
    // 63 bytes; an old generated name can resolve to a table or another object.
    for (suffix, table) in [
        ("_expires_at_idx", &timeout_index_table),
        ("chain_ready_at_idx", &chain_ready_index_table),
        ("state_kind_key_idx", &state_table),
        ("state_binary_key_idx", &state_table),
        ("state_kind_binary_key_idx", &state_table),
    ] {
        let legacy = format!("{}{suffix}", config.table_prefix);
        if index_name(config, suffix) == legacy && suffix.starts_with("state_") {
            continue;
        }
        retire_legacy_index(pool, config, &legacy, table).await?;
    }
    Ok(())
}

/// Keep short historical identifiers; use a stable UUID hash for long ones.
pub(crate) fn index_name(config: &PostgresConfig, suffix: &str) -> String {
    let name = format!("{}{suffix}", config.table_prefix);
    if name.len() <= 63 {
        return name;
    }
    let identity = format!(
        "acteon:postgres:index:{}:{}:{suffix}",
        config.schema, config.table_prefix
    );
    let digest = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, identity.as_bytes());
    format!("acteon_{}_idx", digest.simple())
}

async fn retire_legacy_index(
    pool: &PgPool,
    config: &PostgresConfig,
    legacy: &str,
    table: &str,
) -> Result<(), sqlx::Error> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT n.nspname::text, c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_index i ON i.indexrelid = c.oid WHERE n.nspname::text = $1 AND c.relname = $2::name AND i.indrelid = to_regclass($3) AND c.relkind IN ('i', 'I')"
    ).bind(config.schema.to_ascii_lowercase()).bind(legacy.to_ascii_lowercase()).bind(table).fetch_optional(pool).await?;
    if let Some((schema, name)) = row {
        let schema = schema.replace('"', "\"\"");
        let name = name.replace('"', "\"\"");
        sqlx::query(&format!("DROP INDEX IF EXISTS \"{schema}\".\"{name}\""))
            .execute(pool)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_index_names_are_stable_distinct_and_fit_postgres_identifiers() {
        let mut config = PostgresConfig::default();
        assert_eq!(
            index_name(&config, "timeout_due_key_idx"),
            "acteon_timeout_due_key_idx"
        );
        config.table_prefix = "a".repeat(60);
        let names: std::collections::BTreeSet<_> = [
            "state_kind_key_idx",
            "state_binary_key_idx",
            "state_kind_binary_key_idx",
            "timeout_due_key_idx",
            "chain_ready_due_key_idx",
        ]
        .into_iter()
        .map(|suffix| {
            let name = index_name(&config, suffix);
            assert!(name.len() <= 63);
            assert_eq!(name, index_name(&config, suffix));
            name
        })
        .collect();
        assert_eq!(names.len(), 5);
    }
}
