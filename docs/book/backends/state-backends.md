# State Backends

State backends provide distributed state management for Acteon. They handle distributed locking, deduplication checks, counters, event state tracking, group management, and chain coordination.

## StateStore Trait

All state backends implement the
[`StateStore` trait](https://github.com/penserai/acteon/blob/main/crates/state/state/src/store.rs).
The trait source defines the exact signatures and atomicity contracts, including
typed `StateKey` arguments, optional TTLs, bounded pages and conditional commits.

`conditional_batch` checks up to 64 distinct canonical keys and atomically keeps,
puts or deletes their values. Conditions match absence or an observed raw value
and version. A conflict changes nothing; a lost acknowledgement can mean the
whole batch committed. New values are permanent, while unchanged guards retain
their expiry. Derived discovery indexes participate in the commit; due hints
remain separate. Custom backends must implement real atomicity: the default
returns an unsupported-operation error, and sequential writes with compensating
rollback do not satisfy the contract. Quota mutations require this capability.

## DistributedLock Trait

```rust
#[async_trait]
pub trait DistributedLock: Send + Sync + 'static {
    async fn try_acquire(&self, name: &str, ttl: Duration) -> Result<Option<Box<dyn LockGuard>>>;
    async fn acquire(&self, name: &str, ttl: Duration, timeout: Duration)
        -> Result<Box<dyn LockGuard>>;
}

#[async_trait]
pub trait LockGuard: Send + Sync {
    async fn extend(&self, duration: Duration) -> Result<()>;
    async fn release(self: Box<Self>) -> Result<()>;
    async fn is_held(&self) -> Result<bool>;
}
```

## Key Operations

| Operation | Purpose | Used By |
|-----------|---------|---------|
| `check_and_set` | Atomic set-if-not-exists | Deduplication |
| `get` / `set` | Key-value read/write | Event state, groups |
| `increment` | Atomic counter | Throttling |
| `compare_and_swap` | Optimistic concurrency | State transitions |
| `conditional_batch` | Atomic record/index mutation with exact-value fences | Quota administration and migration repair |
| `scan_keys` | Key iteration | Event queries |
| `index_timeout` | Schedule timeout | State machine timeouts |
| `index_chain_ready` | Schedule chain step | Chain advancement |

## Lock Consistency Guarantees

| Backend | Mutual Exclusion | Failover Safety | Recommendation |
|---------|-----------------|-----------------|----------------|
| Memory | Perfect | N/A (single process) | Development only |
| Redis (single) | Strong | N/A | Good for most cases |
| Redis (Sentinel) | Strong | Lock may be lost | Accept rare duplicates |
| PostgreSQL | ACID | Locks survive failover | Strong consistency |
| DynamoDB | Strong | Conditional writes | Strong consistency |
