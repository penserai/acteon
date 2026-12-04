# Tenant Usage Quotas

Tenant usage quotas let you enforce per-tenant limits on the number of actions dispatched within a rolling time window. This is useful for:

- **Billing enforcement** -- cap actions per tenant to match their subscription tier
- **Abuse prevention** -- block runaway automation that floods the pipeline
- **Fair usage** -- ensure no single tenant monopolizes shared infrastructure
- **Cost control** -- degrade to a cheaper provider when a tenant exceeds their budget

## How It Works

Quota checks run in the gateway dispatch pipeline **after** the distributed lock is acquired but **before** rule evaluation. This means quotas take precedence over all rules -- an action that exceeds its tenant's quota is rejected (or warned/degraded) regardless of which rules would have matched.

```
Dispatch Pipeline:
  1. Acquire distributed lock
  2. *** Quota check ***  <-- here
  3. Rule evaluation
  4. LLM guardrail
  5. Execute / suppress / reroute / ...
```

Each quota policy defines:

- A **tenant** and **namespace** scope
- An optional **provider** scope (`None` = generic catch-all, `Some("slack")` = per-provider)
- An optional **principal** scope (`None` = every caller, `Some("svc-billing")` = per-caller)
- A **maximum number of actions** per **time window**
- An **overage behavior** that determines what happens when the limit is exceeded

Usage counters are stored in the state backend with epoch-aligned windows, so all gateway instances agree on window boundaries without coordination.

### Generic vs. per-provider policies

A single `(namespace, tenant)` pair can hold **one generic catch-all
policy plus any number of per-provider policies**. This lets
operators stack a tenant-wide daily cap with per-provider burst
caps — e.g. "10,000 actions/day overall **and** 50 Slack
messages/minute." Every dispatch evaluates all policies whose
scope matches the outgoing provider, and the **strictest**
applicable outcome wins (Block > Degrade > Warn > Notify). Each
policy also maintains its own counter bucket, so a burst on one
provider cannot consume another provider's budget.

| Policy (`provider` field) | Matches dispatches to | Counter bucket |
|---|---|---|
| `None` (generic) | Any provider for the tenant | `{ns}:{tenant}:*:*:{window}:{idx}` |
| `Some("slack")` | Only `slack` | `{ns}:{tenant}:*:slack:{window}:{idx}` |
| `Some("email")` | Only `email` | `{ns}:{tenant}:*:email:{window}:{idx}` |

When any applicable policy blocks a dispatch, every counter
incremented during that call is rolled back — the blocked
request does not consume budget on sibling policies.

### Per-principal policies

In addition to the `provider` dimension, policies may scope to a
specific **caller** (API key name or JWT subject) via the
`principal` field. This is useful for carving out per-API-key
budgets on top of a tenant-wide cap — e.g. "the `svc-billing`
service account gets 100 actions/hour, on top of the tenant's
10,000/day overall budget." A dispatch with no authenticated
caller (background jobs, chain steps, scheduled re-dispatches)
never matches a principal-scoped policy.

For the common "every user gets X/day" case, set
`per_principal: true` instead of creating one policy per caller.
A single record then maintains a separate counter per
authenticated caller. The flag is ignored when `principal` is
also set (the pinned scope wins). Unauthenticated dispatches
never match a `per_principal` policy.

| Policy scope | Matches | Counter bucket |
|---|---|---|
| `principal: None`, `provider: None`, `per_principal: false` | Every dispatch (shared bucket) | `{ns}:{tenant}:*:*:{window}:{idx}` |
| `principal: None`, `provider: None`, `per_principal: true` | Any authenticated caller (one bucket each) | `{ns}:{tenant}:{caller_id}:*:{window}:{idx}` |
| `principal: Some("alice")`, `provider: None` | Only dispatches by `alice` | `{ns}:{tenant}:alice:*:{window}:{idx}` |
| `principal: Some("alice")`, `provider: Some("slack")` | Only `alice` → `slack` | `{ns}:{tenant}:alice:slack:{window}:{idx}` |

## Configuration

### Via the Gateway Builder (Rust)

```rust
use acteon_core::{QuotaPolicy, QuotaWindow, OverageBehavior};
use acteon_gateway::GatewayBuilder;

let gateway = GatewayBuilder::new()
    .state(state)
    .lock(lock)
    // Generic tenant-wide daily cap.
    .quota_policy(QuotaPolicy {
        id: "q-001".into(),
        namespace: "notifications".into(),
        tenant: "acme".into(),
        provider: None, // generic: counts every dispatch
        max_actions: 1000,
        window: QuotaWindow::Daily,
        overage_behavior: OverageBehavior::Block,
        enabled: true,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        description: Some("Acme daily limit".into()),
        labels: Default::default(),
    })
    // Per-provider burst cap on Slack — stacks with the daily cap.
    .quota_policy(QuotaPolicy {
        id: "q-002".into(),
        namespace: "notifications".into(),
        tenant: "acme".into(),
        provider: Some("slack".into()),
        max_actions: 50,
        window: QuotaWindow::Custom { seconds: 60 },
        overage_behavior: OverageBehavior::Block,
        enabled: true,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        description: Some("Acme Slack burst cap".into()),
        labels: Default::default(),
    })
    .build()?;
```

### Via the REST API

Create, read, update, and delete quota policies through the `/v1/quotas` endpoints. See the [API Reference](#api-reference) below.

### Via static TOML file (with hot reload)

Point the server config at a quotas file:

```toml
# in your server config TOML
[quotas]
enabled = true
policies_file = "/etc/acteon/quotas.toml"
watch = true                # default; set to false to disable file watching
```

Then in `/etc/acteon/quotas.toml`:

```toml
[[quotas]]
namespace = "notifications"
tenant = "acme"
# provider omitted → generic tenant-wide policy
max_actions = 1000
window = "daily"
overage_behavior = "block"
description = "Acme daily limit"

[[quotas]]
namespace = "notifications"
tenant = "acme"
provider = "slack"
max_actions = 50
window = 60                  # custom: integer seconds
overage_behavior = "block"
description = "Acme Slack burst cap"

[[quotas]]
namespace = "messaging"
tenant = "acme"
per_principal = true         # separate counter per authenticated caller
max_actions = 100
window = "hourly"
overage_behavior = { degrade = { fallback_provider = "log" } }
```

**Reconciliation**: each entry gets a deterministic UUIDv5 ID derived from `(namespace, tenant, provider, principal, per_principal)`, and is tagged with the reserved label `_source = "toml"`. On reload the loader upserts the desired set and deletes only TOML-tagged records that disappeared from the file — API-managed quotas are never touched. Static reload and REST mutations share the same bounded, version-fenced persistence and tenant-index operations. If a manifest entry duplicates an API-managed enforcement scope, the reload fails without leaving an unindexed policy row; resolve the conflict explicitly instead of relying on load order.

**Hot reload triggers**:
- **File watcher** (default when `watch = true`) — debounced 500ms; mirrors the auth-config watcher.
- **`POST /v1/quotas/reload`** — explicit, cluster-friendly. Each instance must be called individually; counters live in the shared state store so usage is consistent immediately. Other instances pick up state-store-persisted changes via the 60-second in-memory cache TTL even without an explicit reload.

Responses include counts:

```json
{ "upserted": 3, "deleted": 0, "skipped": 0 }
```

## Quota Windows

| Window | Duration | Description |
|--------|----------|-------------|
| `hourly` | 1 hour | Rolling 3,600-second window |
| `daily` | 24 hours | Rolling 86,400-second window |
| `weekly` | 7 days | Rolling 604,800-second window |
| `monthly` | 30 days | Rolling 2,592,000-second window |
| `custom` | N seconds | Arbitrary window duration |

All windows are **epoch-aligned**, meaning the window start is computed as `floor(unix_timestamp / window_seconds) * window_seconds`. This ensures that all gateway instances agree on when a window starts and ends without any coordination.

### Custom Windows

For API creation or update, send custom window seconds as a string:

```json
{
  "window": "7200"
}
```

This creates an epoch-aligned 2-hour window. The response represents it as
`{"window":{"custom":{"seconds":7200}}}`.

## Overage Behaviors

When a tenant's usage reaches the configured `max_actions` limit, the `overage_behavior` determines what happens next.

### Block

The action is rejected immediately. The gateway returns `ActionOutcome::QuotaExceeded` and the counter is **not** incremented (the rejected action does not count toward usage).

```json
{
  "overage_behavior": "block"
}
```

**Outcome:** `QuotaExceeded { tenant, limit, used, overage_behavior: "block" }`

### Warn

The action is allowed to proceed. The counter is incremented past the limit. The gateway emits a warning log and increments the `quota_warned` metric.

```json
{
  "overage_behavior": "warn"
}
```

This is useful for soft limits where you want visibility into overages without disrupting tenants.

### Degrade

The action's target provider is swapped to the configured `fallback_provider` and the gateway re-enters its dispatch pipeline through that provider. The caller sees a normal `Executed` outcome if the fallback succeeds — there is no separate "degraded" success state.

```json
{
  "overage_behavior": {"degrade": {"fallback_provider": "log"}}
}
```

**Fallback re-check semantics:** after the provider swap, the gateway re-evaluates only **provider-scoped** policies targeting the new provider. The generic (tenant-wide) policy that triggered the initial degrade is *not* double-charged, but any per-provider cap on the fallback *is* enforced. This closes the "degrade-to-bypass" hole where a fallback provider's rate limit would otherwise be silently ignored.

A misconfigured chain of degrade policies (A → B → C → …) is bounded at 3 hops per dispatch; past that limit the gateway returns `QuotaExceeded` instead of cascading further.

### Notify

The action is allowed to proceed. The gateway increments the counter and sends a notification to the configured target (e.g., an email address or webhook URL).

```json
{
  "overage_behavior": {"notify": {"target": "admin@example.com"}}
}
```

## API Reference

All endpoints live under `/v1/quotas`. Namespace and tenant are provided as query parameters.

### `POST /v1/quotas` -- Create

Create a new quota policy. An explicit `enabled: false` creates a disabled policy;
omitting `enabled` preserves enabled-by-default behavior.

**Request body:**

```json
{
  "max_actions": 1000,
  "window": "daily",
  "overage_behavior": "block",
  "enabled": true,
  "description": "Acme daily limit",
  "labels": {
    "tier": "premium"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `max_actions` | integer | Yes | Maximum actions per window |
| `window` | string | Yes | `"hourly"`, `"daily"`, `"weekly"`, `"monthly"`, or seconds such as `"120"` |
| `overage_behavior` | string/object | Yes | `"block"`, `"warn"`, `{"degrade": {"fallback_provider": "..."}}`, or `{"notify": {"target": "..."}}` |
| `enabled` | bool | No | Whether the policy is active (default: `true`) |
| `provider` | string | No | Immutable provider scope |
| `principal` | string | No | Immutable caller scope |
| `per_principal` | bool | No | Separate counters per authenticated caller (default: `false`) |
| `description` | string | No | Human-readable description |
| `labels` | object | No | Arbitrary key-value labels |

**Response (201):**

```json
{
  "id": "q-019462a1-...",
  "namespace": "notifications",
  "tenant": "acme",
  "max_actions": 1000,
  "window": "daily",
  "overage_behavior": "block",
  "enabled": true,
  "created_at": "2026-02-10T12:00:00Z",
  "updated_at": "2026-02-10T12:00:00Z"
}
```

### `GET /v1/quotas` -- List

List one bounded candidate page in the authenticated namespace and tenant.
`count` is the number of matching policies on this page, not a global total.

| Parameter | Description |
| --- | --- |
| `provider` | Exact provider, or `generic` for policies without a provider scope |
| `principal` | Exact caller, or `any` for policies without a fixed principal scope |
| `limit` | Maximum candidates per page, 1..=100 (default 100) |
| `offset` | Matching rows to skip across pages (default 0) |
| `cursor` | Opaque continuation; keep filters, limit and offset unchanged |

Follow `next_cursor` even when `quotas` is empty. Migration, sparse filters,
missing canonical records and offset skipping can all produce empty pages.
`examined` reports candidate work and `index_migration` reports index rebuilding.
Each request reads one bounded catalog page under a two-second storage deadline;
filters and offsets never trigger a full scan or an internal refill loop. Native
lookahead may examine one additional row. Redis migration uses SCAN's work hint
and reports actual examined work. Bounded migration can read the legacy global
catalog to build scoped discovery; returned records still match the credential
context exactly.

Cursor reuse with changed filters, limits or authenticated context returns 400;
missing grants return 403 and unavailable discovery returns 503. Continuation
never supplies authorization. Deleted cursor rows do not break traversal, but
new rows inserted before the cursor require a fresh traversal. Oversized legacy
scopes remain listable: the enforcement cap of 32 policies does not truncate
administrative discovery.

Rust exposes `list_quotas_page(QuotaQuery)`; Python's sync/async `list_quotas`
accept keyword `limit`, `offset`, `cursor`; Node's `listQuotas` accepts a third
page-options argument; Go exposes `ListQuotasPage(ctx, QuotaQuery)`; Java adds
`listQuotas(provider, principal, limit, offset, cursor)`. Existing first-page
methods remain available and older-server metadata defaults are supported.
Clients must consume continuation when talking to the upgraded server; an old
caller that ignores it sees only the first bounded page.

CLI `quotas list` and both MCP quota list entry points accept limit/offset/cursor
alongside provider/principal. The admin UI offers previous/next/restart, handles
repeated migration cursors, and resets pagination when either filter or the
credential changes. `cargo run -p acteon-simulation --example quota_pagination`
demonstrates bounded traversal against `ACTEON_URL`, with optional
`ACTEON_API_KEY`, `ACTEON_QUOTA_PROVIDER` and `ACTEON_QUOTA_PRINCIPAL`. It limits
itself to 100 requests and reports `ACTEON_QUOTA_CURSOR` for continuation.

**Response (200):**

```json
{
  "quotas": [
    {
      "id": "q-019462a1-...",
      "namespace": "notifications",
      "tenant": "acme",
      "max_actions": 1000,
      "window": "daily",
      "overage_behavior": "block",
      "enabled": true,
      "per_principal": false,
      "description": "Acme daily limit",
      "created_at": "2026-02-10T12:00:00Z",
      "updated_at": "2026-02-10T12:00:00Z",
      "labels": {"tier": "premium"}
    }
  ],
  "count": 1,
  "next_cursor": null,
  "examined": 1,
  "index_migration": false
}
```

### `GET /v1/quotas/{id}` -- Get Detail

Retrieve the full definition of a quota policy.

Namespace and tenant are derived from the authenticated credential. Do not supply
caller-selected scope fields.

**Response (200):** Full `QuotaPolicy` object.

**Response (404):** `{"error": "quota policy not found"}`

### `PUT /v1/quotas/{id}` -- Update

Update an existing quota policy. Only provided fields are changed.

Namespace and tenant are derived from the authenticated credential. Do not supply
caller-selected scope fields.

**Request body (partial):**

```json
{
  "max_actions": 2000,
  "description": "Upgraded to premium tier"
}
```

Updatable fields: `max_actions`, `window`, `overage_behavior`, `enabled`,
`per_principal`, `description`, `labels`. Omitted fields remain unchanged;
`labels: {}` replaces the label set with an empty set, and `description: ""`
clears the displayed description. `max_actions` must remain greater than zero,
and changing `per_principal` is rejected if it would duplicate another policy's
enforcement scope. Scope fields (`provider`, `principal`,
namespace, and tenant) and the policy ID are immutable. Unknown or immutable
create or update fields return HTTP 422 rather than reporting a successful
ignored value.

Create, update, and delete mutations use bounded optimistic-concurrency retries.
Independent concurrent updates are reapplied to the latest policy version, and
tenant index changes cannot overwrite a concurrent create or delete. A request
returns HTTP 409 when contention remains beyond the bounded retry window.

Each individual policy mutation commits the canonical record and its tenant
index atomically, using both the observed version and raw value as a fence.
Empty indexes retain their version. A lost response can leave the complete
operation committed; inspect the policy before retrying.

Static files are validated in full before reconciliation starts. Invalid windows,
duplicate IDs/scopes, too many policies in a bucket, and unknown TOML fields reject
the complete file; entries are never silently skipped. Use `quotas = []` to
explicitly remove the file-managed set. The legacy `skipped` report field remains
present for compatibility and is zero for successful reloads.

A static reload publishes its entire replacement in one transaction, including
canonical policies, affected tenant indexes, scoped discovery hints and a shared
catalog revision.
Concurrent API changes and competing reloads invalidate the observed revision
and retry the plan. API-managed policies remain in the resulting indexes.
Unchanged static records preserve their timestamps, so retrying a lost reload
response is safe. Upgrade all replicas to publication-aware writers before
relying on complete static-set replacement during concurrent reloads.

The portable transaction budget is **64 keys**: changed/deleted policy records,
affected enforcement indexes, one scoped discovery hint per changed/deleted
policy, and one publication revision. A replacement exceeding this
budget fails before any writes. This limits the size of a single change, not the
total catalog: large existing catalogs still support small edits. For a large
replacement, publish successive complete files, each retaining policies that
are not being changed or removed in that step. For example, adding 21 policies
in distinct new tenant scopes needs 64 keys; adding 22 needs 67 and is rejected.

The `_source` label is reserved. API creation cannot assign it, and label updates
preserve an existing static policy's source. Ordinary labels remain editable.

The background cleanup worker performs bounded repair of legacy canonical rows
left outside their indexes by older writers. Repairs survive restart because the
canonical records remain durable. Upgrade every replica to atomic writers and
keep background cleanup enabled while this migration converges. If a legacy
bucket exceeds the 32-policy enforcement budget, repair persists a blocked
marker. Delete excess policies through the API; only a complete, version-fenced
audit clears the marker. Repair never disables an authoritative policy to fit
the budget. Peer caches retain their existing 60-second TTL.

Cold reads verify the index revision again after loading policies and reject
foreign-scope references or invalid/blocked indexes. These configuration errors
fail closed. Transient storage lookup failures retain the existing fail-open
availability behavior. Redis atomic mutation support requires Redis 7 or newer.

The server warms quota buckets lazily, including after startup. Successful API
mutations invalidate the complete local bucket and fence older reads already in
flight; adding one policy cannot hide another policy this replica has not yet
loaded. Cache publication and local edits share a generation check. Peers still
discover changes through the 60-second TTL. The embedded gateway's explicit
`set_quota_policy` method remains an in-process configuration operation; durable
writers use `invalidate_quota_scope` after committing their complete mutation.

Policies supplied through the Rust builder or `set_quota_policy` are authoritative
local definitions. They survive the 60-second cache TTL and distributed cache
invalidation. They override persisted policies with the same ID and immutable
scope; other persisted policies remain enforced. Conflicting identities,
duplicate scopes, and a combined bucket exceeding 32 policies fail closed.
Storage lookup failures retain local policy enforcement while preserving the
existing fail-open behavior for unavailable distributed policies. Remove local
definitions explicitly with `remove_quota_policy_by_id`; durable records require
the mutation API.

The distributed observation cache holds at most 1,024 buckets, including empty
results. It evicts expired observations first, then the oldest observation.
Eviction triggers a complete durable reload on the next access and never evicts
local definitions.

**Response (200):** Updated `QuotaPolicy` object.

### `DELETE /v1/quotas/{id}` -- Delete

Permanently delete a quota policy and its index membership. Shared usage counters
remain until their window TTL expires.

Namespace and tenant are derived from the authenticated credential. Do not supply
caller-selected scope fields.

**Response (204):** No content.

### `GET /v1/quotas/{id}/usage` -- Get Usage

Retrieve the current usage for a quota policy within the active window.

Namespace and tenant are derived from the authenticated credential. Do not supply
caller-selected scope fields.

**Response (200):**

```json
{
  "tenant": "acme",
  "namespace": "notifications",
  "used": 742,
  "limit": 1000,
  "remaining": 258,
  "window": "daily",
  "resets_at": "2026-02-11T00:00:00Z",
  "overage_behavior": "block"
}
```

## Usage Examples

### Create a quota policy

```bash
curl -X POST http://localhost:8080/v1/quotas \
  -H "Content-Type: application/json" \
  -d '{
  "max_actions": 1000,
  "window": "daily",
  "overage_behavior": "block",
  "description": "Acme daily notification limit"
}'
```

### Check current usage

```bash
curl "http://localhost:8080/v1/quotas/q-001/usage"
```

### Update limit (upgrade tier)

```bash
curl -X PUT "http://localhost:8080/v1/quotas/q-001" \
  -H "Content-Type: application/json" \
  -d '{"max_actions": 5000}'
```

### Disable a quota temporarily

```bash
curl -X PUT "http://localhost:8080/v1/quotas/q-001" \
  -H "Content-Type: application/json" \
  -d '{"enabled": false}'
```

### Delete a quota

```bash
curl -X DELETE "http://localhost:8080/v1/quotas/q-001"
```

## Monitoring

### Prometheus Metrics

| Metric | Type | Description |
|--------|------|-------------|
| `quota_exceeded` | Counter | Actions blocked by quota (Block behavior) |
| `quota_warned` | Counter | Actions that exceeded quota but were allowed (Warn behavior) |
| `quota_degraded` | Counter | Actions degraded to a fallback provider (Degrade behavior) |

### Structured Logging

| Event | Level | Description |
|-------|-------|-------------|
| Quota exceeded (block) | info | `quota exceeded — blocking action` with tenant, limit, used |
| Quota exceeded (warn) | warn | `quota exceeded — warning, allowing action` with tenant, limit, used |
| Quota exceeded (degrade) | info | `quota exceeded — degrading to fallback provider` with tenant, fallback |
| Quota exceeded (notify) | info | `quota exceeded — notifying target` with tenant, target |

## Best Practices

- **Start with Warn**: Use Warn behavior initially to understand usage patterns before switching to Block.
- **Set meaningful descriptions**: Always include a `description` so quota policies are easy to identify in the UI and logs.
- **Use labels for tier management**: Labels like `tier: premium` or `plan: enterprise` make it easy to filter and bulk-update policies.
- **Monitor the `quota_warned` metric**: A rising warning count may indicate a tenant needs an upgrade or that limits need adjustment.
- **Prefer daily or hourly windows**: These align with natural billing cycles and are easier to reason about than custom windows.
- **Disable before deleting**: Disable a policy first to verify there are no unintended side effects before permanently removing it.

## Limitations

- **Per-bucket policy cap**: Each `(namespace, tenant)` bucket may hold at most 32 policies (one generic + up to 31 per-provider caps). Creation attempts past that cap return `409 Conflict`.
- **Identifier character set**: `namespace`, `tenant`, and `provider` identifiers must not contain `:` (the state-key separator) or ASCII control characters, and must be ≤128 bytes. This prevents cross-tenant counter-key collisions.
- **Counter updates**: Each counter increment is atomic in the state backend. Multi-policy rollback uses best-effort compensating decrements, as described below.
- **Hot-key contention on the generic counter**: Every dispatch for a tenant hits the single `*` (generic) counter key. In very high-throughput scenarios this can become a bottleneck in the state backend. Sharded counters are a planned follow-up — open an issue if you hit this limit in practice.
- **Ghost consumption on rollback failure**: When a Block outcome fires, the gateway rolls back every counter it just incremented using best-effort compensating decrements. If a decrement fails (state store blip), the counter stays slightly inflated — the tenant may be blocked marginally earlier than their actual usage warrants. Reconciliation is handled implicitly by window expiry.
- **No per-action-type quotas**: Quotas apply to all action types within a namespace:tenant scope. Use rules for action-type-level control.
- **Window granularity**: The minimum effective window is determined by the state backend's TTL precision (typically 1 second).


### Native SDK representations

The Rust, Python, Node.js, Go, and Java clients retain their existing string
window and behavior fields. Use `"120"` for a custom 120-second window,
`"degrade:log"` for a fallback provider, and `"notify:ops@example.com"` for a
notification target. Request serialization converts parameterized behaviors to
the structured JSON shown above; response decoding preserves their target in
those same strings and returns custom windows as decimal seconds. The HTTP API
continues to use structured behavior objects and structured custom-window responses.

Set the create request's optional enabled field to false to create an inactive
quota. For updates, send an explicit false for `per_principal` to disable separate
caller counters. Empty replacement label maps clear labels; in Go, pass a pointer
to the empty map so it differs from an omitted update. The browser supports the
same custom windows, fallback providers, and notification targets.
