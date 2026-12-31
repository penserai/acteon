# Changelog

## 0.2.0 — 2026-12-30

### Event Timeline
- **Simplified REST Event Timeline Append**: Added `POST /v1/timeline/events` and `POST /v1/timeline/events/batch` (`AppendTimelineEvent`, `AppendEventReceipt`, `DEFAULT_APPEND_SOURCE = "api"`, `TimelineService::append`) so REST clients can append timeline events directly without Kafka or CDC envelope boilerplate, with optional stable `eventId` + `occurredAt` idempotent retry deduplication. Regenerated all five client SDK catalogs and added typed `append_timeline_event(s)` / `appendTimelineEvent(s)` helpers across Rust, Python, Node.js, Go, and Java. (#662)
- **PostgreSQL Timeline Projections Backend**: Added `PostgresTimelineStore` and `PostgresTimelineConfig` behind `acteon-timeline/postgres` (wired into `acteon-server`'s `postgres` feature). Uses fixed-schema nanosecond Unix timestamps (`BIGINT`), `COLLATE "C"` byte-order tie-breaking, 7 partial B-tree and GIN indexes, atomic version-fenced upserts, fully parameterized CEL predicate pushdown, `backend = "audit"` PostgreSQL inheritance (URL + SSL/mTLS), and `acteon-server migrate` table/index provisioning. (#665)

### Infrastructure & Packaging
- **GitHub Actions CI**: Migrated Acteon CI/client/container/docs/security workflows to `ubuntu-latest` runners and updated the pinned `tla2tools.jar` `v1.8.0` SHA-256 digest. (#663, #665)

## 0.1.0 — 2026-12-30

- Initial public release of all 51 Acteon workspace crates to crates.io (`v0.1.0`). (#661)

## Unreleased — rehabilitation

- Add source-scoped exact-agent A2A `ListTasks`. The runtime scans governed
  acceptances through the configured state backend, verifies exact agent and
  source ownership per Task, rechecks authentication after the scan, returns
  required exact totals in last-update-descending cursor order, and preserves
  per-job isolation for agent principals. Rust, Python, TypeScript, Go, Java,
  and the browser expose schema-validated pages. Tenant A2A listing now uses the
  same specification-required ordering.

- Add truthful governed `CancelTask` to exact-agent A2A services. Cancellation
  commits the execution-subtree fence first, projects `Canceled` only for a
  proven local non-start or qualified provider no-effect receipt, and exposes
  pending finality through `metadata.acteonCancellation`. Native stop receipts
  now include `cancellation_confirmed`; all five SDKs expose official cancel
  helpers and validate the new acknowledgement.

- Add an exact-agent A2A 1.0 JSON-RPC endpoint that sends new work through the
  governed agent-service runtime, preserves private parent authority, binds
  observation and continuation to authenticated source provenance, and keeps
  internal execution metadata off the protocol wire. Regenerate the operation
  catalogs for all five client SDKs and register every public and protected A2A
  route in the fail-closed permission inventory.

- Add official exact-agent `SendStreamingMessage` and `SubscribeToTask` SSE
  responses. Streaming is gated by the exact durable card, shares tenant
  connection quotas, revalidates authenticated source provenance for every
  emitted update, returns the admission receipt out of band, and strips private
  execution bindings from recovery snapshots.

- Add native official A2A streaming invocations to the Rust, Python,
  TypeScript, Go, and Java SDKs. Each client validates protocol version, media
  type, JSON-RPC identity, source provenance, and bounded SSE frames while
  keeping long-lived streams outside finite-call timeouts.

- Derive recurring-action claim leases from the polling interval with two full
  intervals plus a recovery margin. Document pre-dispatch re-arming so delayed
  consumers cannot cause the same due occurrence to be dispatched again.

- Upgrade the shared UI data-table adapter and every table column definition to
  TanStack React Table 9. Preserve sortable, filterable, paginated table
  behavior through explicit v9 features and typed column helpers.

- Upgrade the Redis client to 1.x and its connection pool to the matching
  Deadpool release. Record the Boost Software License 1.0 allowance required
  by Redis's `xxhash-rust` dependency in the dependency-security policy.

- Recover chain worker and sub-chain admission after an interrupted parent
  write. Existing task/child primary rows are adopted instead of duplicated,
  and cancellation re-discovers children missing from the parent's cached link.

- Persist cancellation-notification delivery identity, lease, and acknowledgement
  with the terminal chain state. Retry interrupted or failed notifications from
  background cleanup using the same action ID, including after a lost final
  acknowledgement write.

- Reconcile interrupted terminal chain-to-A2A-task projections from authoritative
  retained chain state during background cleanup.

- Recover terminal chain audit records after audit-store outages using a stable,
  chain-derived audit receipt during background cleanup.

- Persist terminal execution-history receipts and replay interrupted chain
  terminal events without allocating duplicates during background cleanup.

- Preserve explicit terminal-chain outcomes with the authoritative state so
  recovered audit records retain definition-change failures precisely.

- Exercise terminal chain-history receipt recovery against memory, Redis, and
  PostgreSQL scenario backends after a lost acknowledgement, including a
  mutation gate that proves the replay is required.

- Exercise terminal chain-audit outage recovery against memory, Redis, and
  PostgreSQL state backends, with the PostgreSQL run persisting its receipt in
  a real PostgreSQL audit store. Include a mutation gate that proves the
  authoritative terminal state is replayed.

- Rebuild chain pending/ready discovery from authoritative state after interrupted
  creates and buffered signal delivery, and prune terminal orphans without letting
  delayed cleanup erase a reset. Add real-backend replay and mutation coverage on
  memory, Redis, and PostgreSQL under grader `portfolio-v8`.

- Fence chain state updates across advancement, parallel/wait steps, cancellation,
  reset, and metadata changes. Add atomic conditional deletion on all four state
  stores so chain retention cannot delete a concurrent reset. Extend replay with
  real-backend stale-writer and retention races under grader `portfolio-v8`.

- Persist terminal worker-result handoffs with the result, lease and retry their
  independent destinations, and retain unfinished work without expiry. Repair
  workflow continuation/timer and chain ready discovery; deduplicate internal
  child-result signals and retain unfinished workflow close effects. Fence
  workflow writes and worker-result chain writes against expired execution locks.
  Add all-backend handoff replay and controlled acknowledgement/cancellation races.

- Keep worker tasks discoverable through leases and retries; reconcile interrupted
  enqueue writes and stale indexes. Reject duplicate IDs and mismatched queue
  scope, and encrypt persisted queue payloads/results. Promote legacy Redis
  strings atomically and remove shadow values before they can reappear after
  hash expiry. Reject DynamoDB CAS on expired rows awaiting TTL cleanup and make
  create-only replacement of expired rows atomic. Add
  write-fault injection, controlled queue races, and replayable
  recovery trials on memory, Redis, and PostgreSQL.

- Make one-shot scheduled delivery recoverable through durable CAS leases,
  renewal, outcome persistence, and discovery reconciliation. Clear old memory/Redis
  TTLs on CAS updates with no expiry, with shared backend conformance coverage. Execute due actions
  without re-scheduling; retain active records and encrypt all delivery state.
  Reject expired queue owners before reaping and replace caller-controlled quota
  exemptions with trusted dispatch origins. Add explicit queue/workflow clocks
  and replayable deployment/scheduling recovery with persistence-fault mutations.

- Extend shared clocks to background polling, worker decisions, and task
  mutations. Add explicit worker ticks, skip missed polls, and publish stale-task
  transitions to subscribers. Wire gateway-dependent workers independently of
  template sync. Add a replayable worker lifecycle evaluation with clock-failure
  mutations and exact boundary tests.

- Add shared gateway/executor/memory clocks, cancel-safe virtual timers, and a
  bounded deterministic scheduler with a replayable deadline safety suite.
  Reject approvals at exact expiry and memory lock acquisition after its wait
  deadline; prevent TTL eviction from deleting a replacement. Rule `now()` uses
  the evaluation time snapshot. Existing constructors keep production clocks.
- Add version 2 scenario evaluations with repeated seeded trials, weighted
  diagnostic scorecards, mandatory safety gates, exact runner fingerprints, and
  replay validation. Exercise incident approval/deduplication, refund ACK loss,
  and prompt-injection policy with scripted actors on memory/Redis/PostgreSQL.
  Mutation tests reject removed approval, downstream idempotency, and tool policy.
- Reject absent, malformed, ambiguous, nonfinite, and out-of-range evaluator
  evidence. Nonzero exit status and failing hard gates always fail acceptance.
  Challenge resolution requires independent, challenge-specific checks.
- Replace generated evaluation shell with reviewed program/argument plans.
  Add `acteon-swarm eval generate` and `eval run`; remove `generate_eval_script`.
- Recover in isolated Git worktrees, preserving existing changes, index, and
  stashes. Refuse promotion if the original workspace changed concurrently.
  Bound subprocess output and terminate owned Unix process groups on timeout or
  cancellation. Failed swarm runs now return a failing CLI status.
- Generate parser-compatible, tenant-scoped policies; require installation,
  reload verification, a notification provider, and an effective suppression
  probe before agents start. Hooks decode actual wire outcomes and fail closed.
- Instantiate real Redis/PostgreSQL state and locks in simulation; add injected
  providers, reproducible manifests, hard invariants, traces, JUnit, and replay.
  Honor isolated memory configuration and share approval signing keys across nodes.
- Make Redis counters honor set/CAS values and apply increments plus TTL atomically.
  Reject memory/DynamoDB counter overflow without changing the stored value.
  DynamoDB uses bounded conditional retries for counters, including legacy values.
  Extend shared conformance to cover invalid counters and value preservation.
- Make `DeadLetterSink::push` return `Result`. Encryption failures never store
  plaintext; unreadable ciphertext is retained and excluded from redelivery.
  Export `acteon_dlq_failures_total`. Rate-limit state errors fail closed.
- Introduce guarded webhook/A2A HTTP clients with connection-time destination
  checks, no proxy bypass, and constrained redirects. Custom webhook clients now
  use `GuardedClient`. Private/HTTP destinations require exact host exceptions.
- Require authentication or explicit development acknowledgement for nonlocal
  server binds. CORS defaults to same-origin. Compose uses a real configuration
  and publishes development ports on loopback.
- Fix metadata wire shape across Python, Node, Go, and Java using a shared Rust
  fixture; correct Python UTC serialization and typing. Restore clean Node
  installs/linting, package smoke checks, and Python wheel/type checks.
- Refresh vulnerable dependencies, migrate MCP/Azure SDK APIs, and move Wasmtime
  to its patched 36 LTS line with reduced compiled features. Add immutable CI
  action references, SDK/browser/backend/security checks, dependency inventory,
  Dependabot, and contribution/security documentation.

Read [rehabilitation verification](docs/rehabilitation.md),
[scenario limits](scenarios/README.md), and
[dependency decisions](docs/security-dependencies.md) before interpreting these
changes as deployment or correctness guarantees.
