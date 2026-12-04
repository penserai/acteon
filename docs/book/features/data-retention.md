# Data Retention Policies

Data retention policies give you per-tenant control over how long audit records, completed chain state, and resolved event records are kept before automatic cleanup. This is essential for:

- **Regulatory compliance** -- GDPR, SOC2, and HIPAA require organizations to define and enforce data retention schedules
- **Cost management** -- audit and state records accumulate indefinitely without retention policies, increasing storage costs
- **Privacy by design** -- automatically purge tenant data after the business-required retention period
- **Compliance hold** -- preserve audit records indefinitely for tenants under legal or regulatory hold

## How It Works

Retention policies operate at two levels:

1. **Audit TTL resolution** -- During every dispatch, the gateway computes the effective audit TTL for the action's tenant using a three-level resolution:
   - If the tenant has a retention policy with `compliance_hold = true`, the effective TTL is `None` (records never expire)
   - If the tenant has a retention policy with `audit_ttl_seconds` set, that value is used
   - Otherwise, the gateway-wide `audit_ttl_seconds` default applies

2. **Background reaper** -- A periodic background task scans for expired state entries (completed chains, resolved events) and deletes them according to the tenant's `state_ttl_seconds` and `event_ttl_seconds`. Tenants with `compliance_hold` are skipped entirely.

```
Audit TTL Resolution Order (most specific wins):

  1. compliance_hold = true   →  None (never expires)
  2. policy.audit_ttl_seconds →  per-tenant TTL
  3. gateway.audit_ttl_seconds →  global default
```

Each retention policy defines:

- A **tenant** and **namespace** scope
- Optional **audit TTL** (seconds) overriding the gateway default
- Optional **state TTL** (seconds) for completed/failed chain records
- Optional **event TTL** (seconds) for resolved event records
- A **compliance hold** flag that prevents any expiry

## Configuration

### Via the Gateway Builder (Rust)

```rust
use acteon_core::RetentionPolicy;
use acteon_gateway::GatewayBuilder;

let gateway = GatewayBuilder::new()
    .state(state)
    .lock(lock)
    .audit_ttl_seconds(86_400) // Global default: 24 hours
    .retention_policy(RetentionPolicy {
        id: "ret-001".into(),
        namespace: "notifications".into(),
        tenant: "acme".into(),
        enabled: true,
        audit_ttl_seconds: Some(2_592_000),  // 30 days
        state_ttl_seconds: Some(604_800),     // 7 days
        event_ttl_seconds: Some(259_200),     // 3 days
        timeline_ttl_seconds: None,
        cdc_ledger_ttl_seconds: None,
        cdc_archive_ttl_seconds: None,
        compliance_hold: false,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        description: Some("Acme: 30-day audit retention".into()),
        labels: Default::default(),
    })
    .build()?;
```

### Via the REST API

Create, read, update, and delete retention policies through the `/v1/retention` endpoints. See the [API Reference](#api-reference) below.

Persisted policies, their namespace/tenant pointer, and scoped discovery entry
commit atomically. Concurrent creates for the same scope return one success and
one `409 Conflict`; a failed commit cannot leave an unindexed new policy. Updates
and deletes check the exact record read during authorization. A conflicting
mutation reloads and reauthorizes before retrying, up to eight attempts, then
returns `409` if contention continues.

Legacy records remain readable. Updating an orphan repairs a missing scope
pointer. If the pointer belongs to another policy, the update returns `409` so
operators can inspect and reconcile the duplicate. Deleting that orphan preserves
the surviving policy's pointer. New namespaces and tenants must
be nonempty and cannot contain `:` or control characters; existing legacy scopes
remain editable through their observed records. All replicas must use the atomic
writers before relying on these guarantees.

A storage error after commit can mean the response was lost even though the
mutation succeeded. Read the policy or list the scope before retrying creation.

Audit expiry uses bounded, revision-fenced reads of persisted scope authority.
The revision survives deletion/recreation, and legacy canonical orphans are
included through scoped discovery. Requests do not install persisted records in
a local cache, so a delayed response or lost write acknowledgement cannot restore
an old policy, and another replica's completed changes are visible on its next
authority read. These decisions apply to newly written audit records; changing a
policy does not rewrite expiry timestamps already persisted on older records.

A scope lookup makes at most two attempts, each with at most two pages of 32
candidates plus native lookahead, under a two-second overall deadline. Redis index migration
retains its documented SCAN work-hint semantics. Migration progress is durable
across requests, including internal lookups without a client cursor. Incomplete
migration, duplicate policies, malformed discovered records, timeouts, or storage failures
leave the new audit record **without expiry**, rather than choosing a shorter
fallback. Subsequent reads retry as migration progresses or the store recovers.

`GatewayBuilder::retention_policy` and `Gateway::set_retention_policy` define
explicit embedded overrides. They take precedence over durable policies and
survive remote mutations. `Gateway::retention_policies()` lists those definitions,
not a cached copy of REST-managed policies. Removing an embedded override reveals
the durable policy again. Local configuration changes also fence an in-flight
durable lookup. Upgrade every replica to revisioned writers before relying on
cross-replica fencing.


### Via TOML Configuration

```toml
[background]
enable_retention_reaper = true
retention_check_interval_seconds = 3600
```

The retention reaper runs on the configured interval and advances bounded pages
of policies, chain records, and event records. Each traversal uses the limits in
`[background.recovery]`: `max_records`, `max_pages`, `page_size`, and
`max_duration_ms`. Large populations continue across ticks. Policy pages are
staged until a complete validated traversal is available, and each deletion
decision reloads its current policy and record. Concurrent changes to a record
prevent its conditional deletion. A restart begins new traversals.

## Compliance Hold

When `compliance_hold` is set to `true` on a retention policy, the following effects apply:

- **Audit records** never expire, regardless of `audit_ttl_seconds` or the gateway default
- **Background reaper** skips this tenant entirely (no state or event cleanup)
- The `retention_skipped_compliance` metric is incremented for each skipped entry

This is designed for regulated environments where audit records must be preserved indefinitely:

```json
{
  "namespace": "notifications",
  "tenant": "healthcare-corp",
  "compliance_hold": true,
  "description": "HIPAA compliance hold - audit records preserved indefinitely"
}
```

To release a compliance hold, update the policy:

```bash
curl -X PUT "http://localhost:8080/v1/retention/{id}" \
  -H "Content-Type: application/json" \
  -d '{"compliance_hold": false, "audit_ttl_seconds": 7776000}'
```

## API Reference

All endpoints live under `/v1/retention`.

### `POST /v1/retention` -- Create

Create a new retention policy. Only one policy per namespace:tenant pair is allowed.

**Request body:**

```json
{
  "audit_ttl_seconds": 2592000,
  "state_ttl_seconds": 604800,
  "event_ttl_seconds": 259200,
  "compliance_hold": false,
  "description": "Acme 30-day retention",
  "labels": {
    "tier": "premium"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `audit_ttl_seconds` | integer | No | Override for the global audit TTL (seconds) |
| `state_ttl_seconds` | integer | No | TTL for completed chain state records (seconds) |
| `event_ttl_seconds` | integer | No | TTL for resolved event records (seconds) |
| `compliance_hold` | bool | No | When `true`, audit records never expire (default: `false`) |
| `description` | string | No | Human-readable description |
| `labels` | object | No | Arbitrary key-value labels |

**Response (201):**

```json
{
  "id": "ret-019462a1-...",
  "namespace": "notifications",
  "tenant": "acme",
  "enabled": true,
  "audit_ttl_seconds": 2592000,
  "state_ttl_seconds": 604800,
  "event_ttl_seconds": 259200,
  "compliance_hold": false,
  "created_at": "2026-02-14T12:00:00Z",
  "updated_at": "2026-02-14T12:00:00Z",
  "description": "Acme 30-day retention",
  "labels": {"tier": "premium"}
}
```

**Response (409):** A retention policy already exists for this namespace:tenant pair.

### `GET /v1/retention` -- List

Read one bounded page of policies in the authenticated credential context.
Follow `next_cursor` even when the page is empty.

**Query parameters:**

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `limit` | integer | No | Maximum candidates per page, 1..=100 (default: 100) |
| `offset` | integer | No | Results to skip across pages (default: 0); keep unchanged with cursor |
| `cursor` | string | No | Opaque continuation; keep limit and offset unchanged |

**Response (200):**

```json
{
  "policies": [
    {
      "id": "ret-019462a1-...",
      "namespace": "notifications",
      "tenant": "acme",
      "enabled": true,
      "audit_ttl_seconds": 2592000,
      "compliance_hold": false,
      "created_at": "2026-02-14T12:00:00Z",
      "updated_at": "2026-02-14T12:00:00Z"
    }
  ],
  "count": 1,
  "next_cursor": null,
  "examined": 1,
  "index_migration": false
}
```

#### Pagination and consumers

`GET /v1/retention` returns one candidate page within the authenticated
credential's exact namespace and tenant. `limit` must be between 1 and 100
(default 100). `count` is the number of policies returned on this page, not a
global total. The response also includes:

- `next_cursor`: opaque continuation; null ends the traversal.
- `examined`: candidates examined by this request, including discarded records
  and migration work. Native lookahead can examine one extra candidate.
- `index_migration`: discovery is rebuilding an index. Redis SCAN uses its
  candidate count as a work hint during migration; `examined` reports actual work.

Always follow a non-null cursor, **even when `policies` is empty**. Legacy index
migration and offset skipping can both produce empty continuation pages. Each
request performs one bounded discovery page under a two-second storage deadline;
it never scans all policies to satisfy an offset. Migration may read a bounded
page from the legacy global catalog to establish scoped hints, but responses
contain only records owned by the authenticated context.

Keep `limit` and `offset` unchanged when sending a cursor. The original offset
(default zero) is consumed across pages and its remaining value travels in the
cursor. Changing the query, caller, scope, role or grants invalidates continuation
with HTTP 400. Current authorization is checked on every request. Discovery
failures return HTTP 503, rather than an apparently complete empty list.
Cursors are continuation data, not authorization tokens or snapshots. Deleting
a previously returned row does not invalidate continuation; newly inserted rows
before that position require a fresh traversal.

```bash
curl -H "Authorization: Bearer $ACTEON_API_KEY" \
  'http://localhost:8080/v1/retention?limit=25&offset=0'
# Set CURSOR to the exact next_cursor from the response, then continue:
curl -G -H "Authorization: Bearer $ACTEON_API_KEY" \
  --data-urlencode 'limit=25' --data-urlencode 'offset=0' \
  --data-urlencode "cursor=$CURSOR" 'http://localhost:8080/v1/retention'
```

The SDKs expose continuation explicitly: Rust `list_retention_page(RetentionQuery)`,
Python `list_retention(..., cursor=...)`, Node `listRetention(limit, offset, cursor)`,
Go `ListRetentionPage(ctx, limit, offset, cursor)`, and Java's three-argument
`listRetention` overload. Existing first-page methods remain available, but
consumers must inspect the returned cursor. Missing pagination metadata on older
servers defaults to a completed legacy response.

The CLI accepts `retention list --limit ... --offset ... --cursor ...` and prints
continuation in both text and JSON output. Both MCP retention list entry points
accept these fields. The admin UI offers previous/next pages and restart, and
keeps continuation available on empty pages. Upgraded servers require upgraded
consumers to discover all policies; older consumers that ignore `next_cursor`
will only see the first bounded page.


Run `cargo run -p acteon-simulation --example retention_pagination` against a
running server (`ACTEON_URL` and optional `ACTEON_API_KEY`). The example follows
empty pages, limits itself to 100 requests, and reports a continuation if that
budget is exhausted.

Optional audit/state/event TTL fields are preserved as absent values in every
SDK. Python now decodes omitted fields as `None`; Node declares them optional;
Go uses `*int64` on `RetentionPolicy` to distinguish absence from an explicit zero.
Go callers accessing these response fields must check for nil before dereferencing.

### `GET /v1/retention/{id}` -- Get Detail

Retrieve the full definition of a retention policy.

**Response (200):** Full `RetentionPolicy` object.

**Response (404):** `{"error": "retention policy not found: {id}"}`

### `PUT /v1/retention/{id}` -- Update

Update an existing retention policy. Only provided fields are changed.

**Request body (partial):**

```json
{
  "audit_ttl_seconds": 7776000,
  "compliance_hold": true,
  "description": "Upgraded to compliance hold"
}
```

Updatable fields: `enabled`, `audit_ttl_seconds`, `state_ttl_seconds`, `event_ttl_seconds`, `timeline_ttl_seconds`, `cdc_ledger_ttl_seconds`, `cdc_archive_ttl_seconds`, `compliance_hold`, `description`, `labels`.

**Response (200):** Updated `RetentionPolicy` object.

### `DELETE /v1/retention/{id}` -- Delete

Permanently delete a retention policy. Deleting the indexed policy removes its
scope pointer; deleting a legacy duplicate preserves the surviving pointer.

**Response (204):** No content.

## Usage Examples

### Create a retention policy

```bash
curl -X POST http://localhost:8080/v1/retention \
  -H "Content-Type: application/json" \
  -d '{
  "audit_ttl_seconds": 2592000,
  "state_ttl_seconds": 604800,
  "event_ttl_seconds": 259200,
  "description": "Acme 30-day audit retention"
}'
```

### Set compliance hold

```bash
curl -X POST http://localhost:8080/v1/retention \
  -H "Content-Type: application/json" \
  -d '{
  "compliance_hold": true,
  "description": "HIPAA compliance hold"
}'
```

### Update TTL (extend retention)

```bash
curl -X PUT "http://localhost:8080/v1/retention/ret-001" \
  -H "Content-Type: application/json" \
  -d '{"audit_ttl_seconds": 7776000}'
```

### Disable a policy temporarily

```bash
curl -X PUT "http://localhost:8080/v1/retention/ret-001" \
  -H "Content-Type: application/json" \
  -d '{"enabled": false}'
```

### Delete a retention policy

```bash
curl -X DELETE "http://localhost:8080/v1/retention/ret-001"
```

## Background Reaper

The background reaper is a periodic task that runs on a configurable interval (default: 3600 seconds / 1 hour). On each cycle it:

1. Reloads retention policies from the state store (hot-reload across instances)
2. For each enabled policy with `compliance_hold = false`:
   - Scans for completed/failed/cancelled chains older than `state_ttl_seconds` and deletes them
   - Scans for resolved events older than `event_ttl_seconds` and deletes them
3. For policies with `compliance_hold = true`, skips the tenant entirely
4. Records metrics for deleted entries, skipped entries, and errors

Enable the reaper in the server configuration:

```toml
[background]
enable_retention_reaper = true
retention_check_interval_seconds = 3600
```

The reaper operates independently of the audit TTL mechanism. Audit TTLs are enforced at write time (the audit store backend handles expiry), while the reaper handles state-store cleanup for chains and events.

Chain removal and its history-cleanup receipt commit atomically, conditional on
the chain, policy, and history sequence counter still matching their observed versions and contents.
A hold or reset that wins this race prevents the deletion and receipt together.
The receipt survives a crash or lost acknowledgement, allowing bounded history
cleanup after the chain itself is gone. Cleanup preserves any later recorded
native history deadline; otherwise the policy makes the sealed history eligible
at deletion. An intervening sequence allocation aborts that deletion attempt, so
the next reaper visit captures it. Appends with no canonical owner check the
stable policy receipt and cannot recreate deleted history. Delayed writes whose
sequences were already allocated remain covered by the committed boundary.

Before admitting each policy-triggered history deletion, cleanup reloads the
policy. Holds, disabled or missing policies, and increased TTLs defer that work.
An already admitted conditional delete may finish. Independently configured
native TTL expiry continues to follow its existing contract. Completed cleanup
receipts currently remain durable to detect delayed writes; their metadata is
not automatically purged.

For native chain/workflow expiry, public history appends without an explicit TTL
join an already applied retention intent. These events become invisible at that
intent's deadline and are reclaimed by bounded cleanup, even if a delayed write
lands after the first cleanup pass. A durable owner identity directory prevents
appends after canonical expiry from recreating history. Directory metadata also
remains durable. This does not change the public event response shape or the
backend TTL behavior of older, untagged events. Explicit TTLs now publish a
stable cleanup intent instead of rewriting event rows; its boundary covers prior
untagged rows and becomes read-invisible at the deadline. Workflow and chain
terminal events use the same native intent lifecycle, including events allocated
after a chain seal through explicit membership. Legacy orphan histories still
require migration. History reads remain a full-log operation pending the indexed
query migration.

Executions created by current writers initialize a permanent sequence counter
after their canonical record commits. For an older execution whose counter has
already expired, the first append or terminal seal performs a bounded one-record
history-prefix probe. Existing history permanently exhausts that counter at
`i64::MAX`, preventing ID reuse by an unseen delayed writer. Terminal cleanup
adopts the full quarantined range. Further best-effort history appends for that
legacy execution are dropped; its execution state is unaffected. Empty-prefix
proof may require several bounded backend index-migration visits. Upgrade all
writers before relying on permanent counter identity.

Upgrade all writers sharing a state prefix before relying on the policy
sequence fence. Older policy receipts with random identities remain eligible
for their existing bounded cleanup, but do not yet provide the stable absent-owner
lookup; their migration remains pending.

## Monitoring

### Prometheus Metrics

| Metric | Type | Description |
|--------|------|-------------|
| `retention_deleted_state` | Counter | State entries deleted by the retention reaper |
| `retention_skipped_compliance` | Counter | Entries skipped due to compliance hold |
| `retention_errors` | Counter | Errors encountered during retention reaper cycles |

### Structured Logging

| Event | Level | Description |
|-------|-------|-------------|
| Reaper cycle complete | info | `retention reaper cycle complete` with counts of deleted, skipped, errors |
| Chain reap error | error | `retention reaper: error reaping chains` with namespace, tenant, error |
| Event reap error | error | `retention reaper: error reaping events` with namespace, tenant, error |

## Best Practices

- **Start without compliance hold**: Use explicit `audit_ttl_seconds` values initially. Enable `compliance_hold` only for tenants with a genuine regulatory requirement.
- **Set all three TTLs**: Configure `audit_ttl_seconds`, `state_ttl_seconds`, and `event_ttl_seconds` together for consistent data lifecycle management.
- **Use labels for organization**: Labels like `tier: enterprise` or `compliance: hipaa` make it easy to audit and bulk-manage policies.
- **Test with disabled policies**: Before enforcing a new retention schedule, create the policy in a disabled state and verify the effective TTL via the API.
- **Monitor the reaper metrics**: A rising `retention_errors` count may indicate state-store connectivity issues.
- **Disable before deleting**: Disable a policy first to verify there are no unintended effects before permanently removing it.
- **Align with legal requirements**: Work with your compliance team to determine appropriate TTLs. GDPR typically requires data minimization, while HIPAA and SOC2 require long retention.

## Limitations

- **Single policy per namespace:tenant**: Each tenant can have at most one retention policy per namespace. Multiple overlapping policies for the same scope are not supported.
- **Audit TTL is write-time**: The effective audit TTL is determined when the audit record is written. Changing a retention policy does not retroactively update the TTL of existing records.
- **Reaper granularity**: The background reaper checks on a configurable interval (default: 1 hour). Data may persist slightly beyond the configured TTL until the next reaper cycle.
- **No per-action-type retention**: Retention policies apply to all action types within a namespace:tenant scope. Use labels and separate namespaces if different action types need different retention.
- **State backend dependency**: The reaper relies on the state backend's `scan_keys_by_kind` capability. Backends that do not support key scanning may have limited reaper functionality.

## Related Features

- **[Compliance Mode](compliance-mode.md)**: When `immutable_audit = true`, audit records cannot be deleted even by the retention reaper. Combined with `compliance_hold`, records are fully protected from both manual deletion and automated cleanup.
- **[Audit Trail](audit-trail.md)**: Retention policies control the `expires_at` field on audit records and the background cleanup of expired records.
