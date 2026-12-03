# Platform architecture

Acteon separates policy, execution, coordination, and persistence into composable
Rust components. The server brings them together behind operational APIs. Workers,
model runtimes, agent engines, and external services connect at explicit boundaries.

## Runtime view

```mermaid
flowchart TB
    Clients[Applications, agents, CLI, and Admin UI] --> API[HTTP APIs and scoped authorization]
    MCP[MCP server] --> API
    API --> Gateway[Action gateway: policy and provider execution]
    API --> Exec[Durable executions and worker queues]
    API --> Bus[Agentic Bus]
    API --> A2A[A2A task services]
    Gateway --> Providers[Providers: integrations, governed models, swarm goals]
    Exec --> Gateway
    Exec <--> Workers[Your task and workflow workers]
    Bus <--> Kafka[Kafka topics and subscriptions]
    Kafka <--> Stages[Your managed stream workers]
    Stages --> Outbox[Checkpointed output delivery]
    Outbox --> Gateway
    Providers --> External[External services and model or agent runtimes]
    Gateway --> State[(State store)]
    Exec --> State
    Bus --> State
    A2A --> State
    Stages --> State
    Outbox --> State
    Gateway -.-> Audit[(Configured audit store)]
```

The diagram shows the main runtime relationships, not a mandatory topology.
In-memory state and a log provider are enough for the quick start. Persistent
state supports recovery across restarts. Agent orchestration and the Kafka bus
are optional build/runtime capabilities.

## Responsibilities and boundaries

| Component | Responsibility |
|---|---|
| **Server and operational interfaces** | Authenticate callers, enforce scoped API access, expose dispatch and lifecycle operations, and serve the Admin UI |
| **Action gateway** | Apply the configured dispatch pipeline: policy, coordination, provider execution, and audit recording |
| **Execution engine** | Track chains and workflows, pinned definitions, steps, waits, worker tasks, and history |
| **Providers** | Translate actions into integration calls, including validated JSON inference and accepted swarm goals |
| **Workers** | Run custom task/workflow code or typed stream processors in your environment |
| **Bus and A2A services** | Support topics, agent identity, conversations, and interoperable task lifecycles through their respective APIs |
| **State backend** | Persist coordination state, execution progress, leases, receipts, and stream checkpoints |
| **Audit backend** | Store configured searchable action evidence independently of execution state |

A provider response, a durable acceptance receipt, a completed workflow, and a
Kafka acknowledgement describe different boundaries. See
[the execution model](execution-model.md) for how they compose and
[governance](governance.md) for where policy applies.

## Crate Organization

All crates live under the `crates/` directory with logical groupings:

### Core Components

| Crate | Package | Description |
|-------|---------|-------------|
| `crates/core` | `acteon-core` | Shared types: `Action`, `ActionOutcome`, newtypes, state machine configs |
| `crates/gateway` | `acteon-gateway` | Central orchestration — lock, rules, execution, grouping, state machines |
| `crates/server` | `acteon-server` | HTTP server (Axum) with Swagger UI and OpenAPI |
| `crates/client` | `acteon-client` | Native Rust HTTP client for the Acteon API |
| `crates/executor` | `acteon-executor` | Action execution with retries, backoff, and concurrency limits |
| `crates/provider` | `acteon-provider` | Provider trait definitions and registry |
| `crates/simulation` | `acteon-simulation` | Testing framework with mock providers and failure injection |

### State Backends

| Crate | Package | Description |
|-------|---------|-------------|
| `crates/state/state` | `acteon-state` | Abstract `StateStore` and `DistributedLock` traits |
| `crates/state/memory` | `acteon-state-memory` | In-memory backend (single-process) |
| `crates/state/redis` | `acteon-state-redis` | Redis backend (distributed) |
| `crates/state/postgres` | `acteon-state-postgres` | PostgreSQL backend (ACID) |
| `crates/state/dynamodb` | `acteon-state-dynamodb` | AWS DynamoDB backend |

### Audit Backends

| Crate | Package | Description |
|-------|---------|-------------|
| `crates/audit/audit` | `acteon-audit` | Abstract `AuditStore` trait |
| `crates/audit/memory` | `acteon-audit-memory` | In-memory audit (testing) |
| `crates/audit/postgres` | `acteon-audit-postgres` | PostgreSQL audit (persistent) |
| `crates/audit/clickhouse` | `acteon-audit-clickhouse` | ClickHouse audit (analytics) |
| `crates/audit/elasticsearch` | `acteon-audit-elasticsearch` | Elasticsearch audit (search) |

### Rules Frontends

| Crate | Package | Description |
|-------|---------|-------------|
| `crates/rules/rules` | `acteon-rules` | Rule engine IR and evaluation |
| `crates/rules/yaml` | `acteon-rules-yaml` | YAML rule file parser |
| `crates/rules/cel` | `acteon-rules-cel` | CEL expression support |

### Integrations

| Crate | Package | Description |
|-------|---------|-------------|
| `crates/integrations/email` | `acteon-email` | Email/SMTP provider via Lettre |
| `crates/integrations/slack` | `acteon-slack` | Slack message provider |
| `crates/integrations/pagerduty` | `acteon-pagerduty` | PagerDuty Events API v2 provider |
| `crates/integrations/twilio` | `acteon-twilio` | Twilio SMS provider |
| `crates/integrations/teams` | `acteon-teams` | Microsoft Teams incoming webhooks |
| `crates/integrations/discord` | `acteon-discord` | Discord webhook provider |
| `crates/integrations/webhook` | `acteon-webhook` | Generic HTTP webhook provider |
| `crates/llm` | `acteon-llm` | LLM-based guardrail evaluation |

## Data Flow

A direct dispatch follows the gateway path below. Durable admission and longer
executions add their own persistence and lifecycle protocols around it. Audit
recording applies when an audit backend is configured:

```mermaid
sequenceDiagram
    participant C as Client
    participant S as Server
    participant G as Gateway
    participant R as Rule Engine
    participant ST as State Store
    participant E as Executor
    participant P as Provider
    participant A as Audit Store

    C->>S: POST /v1/dispatch
    S->>G: gateway.dispatch(action)
    G->>ST: Acquire distributed lock
    G->>R: Evaluate rules
    R-->>G: RuleVerdict (allow/deny/throttle/...)

    alt Suppressed
        G-->>S: ActionOutcome::Suppressed
    else Deduplicated
        G->>ST: check_and_set(dedup_key)
        ST-->>G: Already exists
        G-->>S: ActionOutcome::Deduplicated
    else Allowed
        G->>E: Execute action
        E->>P: provider.execute(action)
        P-->>E: ProviderResponse
        E-->>G: ActionOutcome::Executed
    end

    G->>ST: Release lock
    G->>A: Record audit entry
    G-->>S: ActionOutcome
    S-->>C: HTTP Response
```

## Runtime and policy ownership

The server and background processor share `Arc<Gateway>`. They do not hold an
outer gateway lock while dispatching, checking provider health, accessing storage,
or reconciling work. Provider execution mediation, current grants, and revocation
checks remain live at their existing effect boundaries.

`Gateway` is a compatibility facade over narrower mutable owners. `ChainDomain`
atomically owns live chain definitions, their step indexes, and the bounded cache
of immutable pinned definitions; callers cannot update those maps independently.
The background processor's `ChainRecoveryProgress` owns the canonical audit,
legacy-hint, tenant-scope, per-scope ticket, and ticket-audit cursors as one
coordinated recovery unit. Durable chain state, repair tickets, admission receipts,
CAS transitions, and execution-authority checks remain authoritative across
restart; these process-local owners only coordinate configuration and traversal.

Rule configuration has a separate owner. A dispatch captures one `Arc<RuleEngine>`
before asynchronous policy work and uses it for the verdict, LLM policy metadata,
and named interval references. Playground evaluation likewise retains one engine.
Existing dispatches finish under their snapshot; later dispatches observe a
successful replacement. This does not freeze interval caches or execution
authority: those have their own current-state checks.

File reloads reserve a publication sequence before parsing on Tokio's blocking
pool. They install the complete replacement only if no later successful update
has already published. A superseded file reload returns an error. Failed parses
publish nothing, so an earlier in-progress valid reload may still succeed after
a newer failed attempt. Rule enable/disable operations also advance this sequence.
Dropping a request does not cancel a blocking load already in progress.

The rule owner's short lock protects snapshot acquisition, publication, and
in-memory enable/disable copying. It never covers evaluation, file IO, or external
awaits. Existing registry and cache locks remain scoped to their own in-memory
operations; distributed action locks retain their execution/deduplication role.

With the bus feature, HTTP handlers bind scope and permissions and then call
capability-scoped application operations. `ApprovalOperations` owns only the state
store and bus transport needed for Pending/Approving/Approved/Rejected transitions;
the production reconciler calls the same delivery implementation. Topic/schema
binding validation and canonical agent/conversation loading live under separate
`bus_operations` modules. None receives `AppState`, and validation or transport
failures cannot reach unrelated server registries. The public HTTP routes and the
explicit `run_once` reconciler adapter remain compatible.

Rust embedding migration: construct shared runtime handles with `Arc::new(gateway)`
for `AppState`, static loaders, and `BackgroundProcessorBuilder::gateway`. Call
gateway methods directly. `Gateway::rules()` now returns an owned `Vec<Rule>`;
code that needs borrowed rules across multiple operations should retain
`let snapshot = gateway.rule_snapshot()` and borrow `snapshot.rules()`. Runtime
rule mutation methods accept `&self`; mediator and state-machine installation
remain startup operations requiring `&mut self`. `RuleWatcher::shared` accepts
the shared runtime; its original `new(Arc<RwLock<Gateway>>, ...)` constructor is
retained as an adapter that releases the outer lock before parsing. HTTP and
persisted-record contracts are unchanged.

## Recovery traversal budgets

Bounded state pages limit examined candidates, including expired or missing rows;
they do not promise a full page of live results. An empty page may still have an
opaque continuation token. Memory, PostgreSQL, Redis, and DynamoDB implement the
bounded API; a custom backend that has not implemented it returns an explicit error
rather than falling back to a whole-store scan. Redis index discovery uses resumable
migration pages; its `SCAN COUNT` is a work hint, so consumers also cap page requests
and elapsed time.

Agent service recovery rotates through configured scopes and retains partial pages
when execution slots fill. Host settings under `[execution_authority.agent_driver]`
include `scan_batch_size` (total candidate/admission budget, default 64),
`scan_max_pages` (maximum scope visits and page reads, default 4), and
`scan_time_budget_ms` (discovery/admission deadline, default 500). One scope may use
the remaining page budget to traverse empty migration pages; the next turn starts
after the last attempted scope. The existing `max_parallel` limit bounds execution
jobs separately. Current authority is checked during observation and again at
executor admission.

Normal agent discovery reads maintained acceptance hints immediately. The separate
canonical audit runs a bounded turn every `scan_audit_interval_ms` (default 5000)
to recover missing indexes, with its own retained cursors and tenant rotation.
Both modes use the same per-turn budgets; even if an audit runs past its cadence,
the next turn visits hints. This prevents legacy Redis index bootstrap from
blocking newly accepted work. Neither mode treats discovery as execution authority.
Acceptance traversal still includes retained history; migration to pending-only
agent work remains part of the bounded recovery work.

Bus approval and chain repair recovery retain bounded traversal progress. The
server settings under `[background.recovery]` are `max_records` (default 64),
`max_pages` (2), `page_size` (64), and `max_duration_ms` (2000). Each traversal has
its own budget. Rust embeddings can set `BusReconcilerConfig::scan_budget` or
`BackgroundConfig::recovery_budget` with the same defaults. The server stops
admitting retries on shutdown and lets an admitted delivery finish under the
existing shutdown timeout. Publication uncertainty remains recoverable and still
requires consumer deduplication by call ID.

These traversal cursors are process-local: restart begins another traversal.
Discovery rows are hints; current canonical state and existing CAS/lease/authority
checks decide effects. Deadlines stop new admissions and interrupt page reads;
they do not assert that a started external effect was cancelled. Recovery migration
is incremental: these bounds currently apply to agent service, bus approval,
chain repair, approval notification, task audit, stale-task, scheduled-action,
worker-queue, workflow, retention policy/record discovery, due-index consumers,
recurring reconciliation, pinned-definition collection, and group/configuration
cache rebuilds. Memory-backend expiry uses
`state.memory_sweep_max_records` (default 1000) for both state entries and lock
names. Chain repair shares one canonical traversal across its independent duties
and separately prunes pending hints. Parent-cancellation repair
applies the normal authority fence and transition to just the admitted child. It
does not recursively scan descendants. A stable parent/step admission receipt and
reverse child projection identify each admitted child. Parent cancellation writes
one repair ticket per projected child before releasing its lock; processing a
ticket reloads canonical state and retains the normal authority and transition
fences. The independent bounded canonical audit repairs missing projections and
tickets after interrupted writes or cursor loss. The permanent admission receipt
prevents an arbitrarily delayed retry from creating a second child identity. Nested
history retention uses durable cleanup intents. Newest-first chain/workflow
visibility projections and history pages use bounded opaque-cursor reads and reload
canonical state before returning a result.

History sequence allocation and retention use versioned CAS without TTL and
keep the greatest observed sequence. Replaying an older receipt, racing another
append, or crossing a legacy counter's expiry after observing it cannot
deliberately rewind that counter. Allocation has five read/write attempts;
exhausted contention returns an error under the existing best-effort history
contract. A lost write acknowledgement may leave a sequence gap. One numeric
counter remains per execution after event expiry, preventing stale receipts and
future cleanup intents from addressing reused IDs. Event-retention traversal
itself remains a full scan pending a durable bounded retention protocol. Existing
orphaned histories whose counters already expired before adoption still need
explicit migration handling; this change does not infer their maximum sequence.

Native chain expiry now uses an optional persisted `history_retention` handoff.
A terminal state first commits without TTL. A second CAS commits its observed
history sequence boundary; only then is the independent cleanup intent written.
The applied marker and native TTL commit atomically. Crashes before that last
write leave a canonical recovery anchor, while a lost acknowledgement can be
recognized by reloading the applied marker. Recovery preserves the absolute
deadline. Explicit terminal mutations may extend it through the same handoff,
without changing the terminal receipt identity. Reset clears the marker and
fences an older expiry CAS. Receipt-owned executions remain non-expiring.

Workflow closure uses the same sequence-sealing, intent-publication, and atomic
expiry-commit protocol. It first acknowledges cross-execution close effects on
the exact delivered workflow revision and persists its retention marker without
TTL. Recovery finishes a pending handoff even when `close_pending` is already
false. A failed secondary intent or expiry write preserves the committed close
acknowledgement. The normal workflow persistence method cannot set native TTL;
only the shared handoff applies it. Active workflows and workflows with pending
close effects are ineligible for history cleanup.

Legacy terminal workflows without a marker receive one seven-day period from
adoption, conservatively extending retention because their original native
expiry is unavailable through the state interface. Subsequent repairs preserve
that deadline. The optional marker defaults to absent when reading older stored
workflows. `WorkflowExecutionDto` excludes this internal field from workflow HTTP
responses; SDK response models do not acquire a retention control field.

Public history appends without an explicit TTL allocate their sequence before
resolving native owner retention. If an expiry seal is already applied, the
stored event carries internal owner/intent membership. Reads resolve that
intent's absolute deadline, cached once per intent within the response, and hide
expired members before physical cleanup. Explicit native deadline extensions
therefore also apply to these events. The public event shape omits membership.
A durable `exec_history_owner` identity directory is written before native owner
expiry can be applied; once the owner has disappeared, it prevents a new append
from recreating history. Directory entries grant no execution or deletion
authority. Lookup errors and incomplete handoffs drop best-effort appends.
Receipt-owned chain history ignores public append TTLs.

History expiry no longer rewrites full event lists. Terminal history reloads
current state before proceeding, so an old terminal callback cannot retain or
expire reset history. Cleanup intents are durable independently of canonical
expiry. Their consumer alternates bounded due discovery with one persisted
history page per work turn. It commits pending keys and the opaque cursor before
deleting rows, and retains unfinished keys across failures, cancellation, and
restart. Fresh intent and canonical-owner checks gate each admitted delete;
conditional deletion also checks the observed event revision and value.

An independent bounded intent audit repairs missing due hints. Completed intents
remain durable: a separate history-page audit can reopen one when a delayed
writer recreates a row within its sealed sequence boundary or with matching
explicit intent membership beyond that boundary. Foreign or malformed membership
cannot be overridden by a numeric seal. Cleanup preserves unowned newer
sequences and blocks cleanup while the canonical owner is active or
receipt-owned. Large intents rotate after one page so another due intent can
progress. This is not yet a general tenant-fairness guarantee. Work-turn trace
counts distinguish scan requests from attempted deletes; scan request counts do
not include all point reads and writes.

Public explicit TTL appends publish or extend a stable `explicit:{execution_id}`
intent and tag the newly allocated event. The intent's numeric seal also covers
prior untagged rows. Reads hide that boundary at the absolute deadline, and
bounded cleanup reclaims it even while a canonical owner remains active. A later
ordinary append lies outside the seal. Receipt-owned chains ignore explicit TTLs.

Workflow terminal events are appended without a row TTL before the close handoff,
so its native watermark includes them. Chain terminal receipts may allocate their
event after the native watermark; the event carries exact intent membership and
the receipt remains permanent for recovery. Native owner directories now include
the intent identity, allowing reads to hide pre-seal untagged rows after canonical
expiry. Directories written by the earlier owner-only format are upgraded with a
versioned CAS. Untagged records with an old backend TTL remain readable through
that backend's existing behavior. Legacy orphan migration remains required, and
history reads still load the full log. Completed
intent metadata, owner identity directories, and sequence counters remain
permanent: delayed writers have no maximum lifetime, so retiring their identity
would permit reuse or lose cleanup ownership. Completed intents leave the fast
due queue and participate only in the bounded slow audit. Include this per-execution
metadata in storage planning. The consumer alone does not
make the entire event-retention path bounded.

New chain and workflow records initialize their permanent history counter only
after canonical create succeeds. If an older execution has history but its
pre-migration counter already expired, a one-record bounded prefix probe detects
the orphan. The gateway then stores `i64::MAX` as a permanent quarantine floor:
future history appends fail closed instead of reusing an unseen delayed writer's
ID. A terminal native or policy seal adopts that full legacy range, so bounded
cleanup can reclaim present and delayed old rows. Until a bounded backend index
can prove the prefix empty, the probe returns an incomplete error and a later
recovery/append advances migration. This conservative path can drop future
best-effort history for the affected legacy execution; execution state and
authority are unchanged. Custom state backends must implement bounded scoped
scans to support first-touch legacy detection.

Due-work discovery also has a bounded interface:
`StateStore::scan_due_page_bounded(DueIndex, horizon, cursor, limit)`. It reads
timeout or chain-ready hints, returns indexed deadlines, and examines at most
`limit + 1` candidates per page. Redis and PostgreSQL use one native request per
page; Memory seeks its ordered deadline/key pairs. DynamoDB adds consistent
batched pointer reads and conditional cleanup of superseded rows: at most
`1 + ceil(limit / 100) + limit` logical requests before SDK retries. A clean
page of up to 100 rows normally needs two requests. Cursors bind the backend index
and fixed horizon. Inserts or reschedules behind a cursor are found on the next
traversal. Redis keeps a continuation witness; if that member is removed or
rescheduled, it revisits the deadline bucket and may return duplicate hints.
Canonical state and the existing claim/authority checks still decide admission.
Custom backends must implement this interface; its default reports unsupported.

Scheduled delivery uses these pages and reserves channel capacity before loading
and leasing a due record. Capacity waits share the recovery admission deadline
and respond to shutdown. A full channel leaves unsent rows unclaimed and preserves
discovery progress. Other due workers still use the legacy whole-index methods
pending their migration. DynamoDB replacement/removal uses a per-key pointer and
a transaction, with at most five read/transaction attempts. Legacy cleanup is
charged to bounded due pages. Pointer generations fence concurrent replacement,
removal, and cleanup; removal tombstones persist to suppress legacy duplicates.
See the [DynamoDB upgrade requirements](../backends/dynamodb.md#due-index-upgrades)
before mixing binaries that use different index protocols.

The retention reaper keeps independent policy, chain, and event cursors under
the same recovery budget. Policy pages are staged until a complete validated
traversal finishes; a restart discards staging and begins a new traversal.
Deletion decisions reload the source policy and current versioned record, so
staged configuration and buffered rows do not themselves authorize deletion.
Both chain and event deletion compare the observed version and raw stored value,
protecting updates and recreation with a restarted version. Chain deletion also
checks the exact live policy version/value in the same atomic commit that removes
the chain and creates its durable history-cleanup receipt. A conflicting hold,
reset, or pre-existing receipt leaves both owner and receipt unchanged. An
uncertain commit is recoverable from the receipt even without the chain or due
hint. Aborted deletion attempts cannot publish cleanup authority.

Policy receipts retain the current history sequence boundary and the later of
the deletion time and any recorded native history deadline. Without a native
deadline, policy-triggered cleanup becomes eligible immediately after commit.
The bounded consumer reloads the policy before admitting each history deletion;
a hold, disabled/missing policy, or extended TTL defers that policy's cleanup.
This does not alter independently configured native TTL expiry. Policy deletion
also checks the exact history counter revision/value in its atomic commit. A new
allocation invalidates the candidate seal; the next bounded reaper visit captures
a fresh one. An append delayed until after deletion is therefore included in the
committed sequence boundary. A stable `policy:{execution_id}` receipt identity
lets appends with an absent owner reject recreation after policy deletion, even
after cleanup has completed. The receipt remains durable. Legacy random-ID
policy receipts and orphan histories still require migration; this lookup does
not guess their ownership. All writers sharing a state prefix must use the new
protocol before relying on its append/deletion race guarantees.
Per-record failures do not suppress the remaining records or the other
population. The retention job's subsequent pinned-definition GC is still a full
maintenance sweep; shutdown now skips starting that sweep after cancellation.

Custom state backends used by chain retention must implement
`StateStore::delete_with_receipt` as an atomic operation over three or four distinct
keys: exact live target, guard, and optional additional fence; absent/expired
receipt; delete target; create receipt version 1
without TTL. A live receipt always conflicts, even with the same value, so replay
cannot delete a recreated target. The default reports unsupported. Memory uses
a short exclusive commit barrier while ordinary canonical operations share read
access; Redis uses one Lua execution with index-type validation before writes;
PostgreSQL uses a row-locking transaction; DynamoDB uses up to three consistent
attribute reads followed by one transaction of up to four items. Policy deletion
uses the fourth key to fence its history counter. These operations do not scan the
population or retry without a bound. Due hints remain secondary.

Custom state backends used by event/history retention must also implement
`StateStore::compare_and_delete_value` with an atomic final predicate. The default
reports an unsupported operation; it cannot safely emulate this with a separate
read and version-only delete. Memory, Redis, and PostgreSQL check the value during
their existing conditional deletion. DynamoDB first reads the exact attribute
type, then conditions deletion on that value, version, and expiry (at most two
logical requests, excluding SDK retries).

Approval notification recovery also limits its wait for channel capacity to the
admission deadline. It reserves capacity before consuming a discovery row, then
reloads the current approval before enqueueing. A full channel or shutdown leaves
unsent approvals discoverable. Task audit and scheduled discovery repairs continue
past individual record failures and report the error after the bounded turn.
These sweeps still traverse canonical history; only the chain ticket path below
currently schedules repair work through an active-scope catalog.

Worker-queue cleanup shares one bounded canonical traversal for index repair and
result handoffs, with independent stale pending/leased hint traversals. Workflow
repair reloads under its existing lock, releases it before follow-up delivery, and
acknowledges the exact terminal version. One record failure does not suppress the
other repair duties or populations. Public whole-store maintenance methods remain
available and invoke the same per-record operations.

Chain mutations now also enqueue immutable repair tickets after the canonical
write. `BackgroundJob::PendingRepairs` rotates through scopes with outstanding
tickets; it uses a shared data budget across tenants and a separate bounded scope
catalog scan. Empty scopes are retired with a post-delete check, so concurrent
enqueue and deletion/recreation cannot permanently hide new work. The cadence is
`[background.recovery].interval_ms` (default 5000), or
`BackgroundConfig::repair_interval` for Rust embeddings. These defaults are
provisional pending the M06 scale measurements; the interval does not change the
bus reconciler's cadence.

Tickets convey discovery only. A worker reloads canonical state and uses the
existing transition, authority, lease, and delivery protocols. An unfinished
cancellation handoff retains its ticket. The slower cleanup cycle independently
audits canonical chains and durable tickets, recovering the crash gaps between
canonical write, ticket creation, and scope registration. Ticket acknowledgement
cannot remove another mutation's ticket, even if storage revisions restart after
deletion. Redis uses maintained hint indexes on the fast path; those hints may
omit rows after index loss, so the independent bounded audit is required.

Rust embeddings using full configuration struct literals must supply the new
budget fields (and `repair_interval`) in `BackgroundConfig`, `BusReconcilerConfig`, and
`AgentServiceDriverConfig`, or use `..Default::default()`. Foreground chain task
projection remains best effort; explicit projection repair now reports storage
errors so a failed repair cannot be mistaken for completed work.

## Design Principles

1. **Type Safety** — Strong typing with newtypes (`Namespace`, `TenantId`, `ActionId`, `ProviderId`) prevents field confusion at compile time.

2. **Trait-Based Abstraction** — Every pluggable component (`StateStore`, `AuditStore`, `DynProvider`) is defined as an async trait, enabling backend swapping without code changes.

3. **Zero Unsafe Code** — The workspace forbids `unsafe` code via `#![forbid(unsafe_code)]`.

4. **Pipeline Model** — Actions flow through a linear pipeline (intake → rules → execution → audit), making the system predictable and debuggable.

5. **Backend Independence** — Choose state and audit storage independently to match recovery and evidence requirements.

6. **Hot Reload** — Rules and auth configuration can be reloaded at runtime without server restarts.
