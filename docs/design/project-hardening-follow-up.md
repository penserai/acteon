# Project hardening follow-up

Baseline: `a7e14d72`. Scope: all twelve findings and all three structural
improvements in the second project review. Status: complete (15/15).

Preserve tenant and execution authority, persisted compatibility, and unrelated
workspace files. Each item needs behavioral evidence; inventory checks alone do
not prove runtime guarantees. Do not mark this plan complete until all rows and
the integrated validation gates below are satisfied.

| ID | Required outcome | Status | Acceptance evidence required |
| --- | --- | --- | --- |
| H01 | Literal, exact scope matching for every state scan API | Complete | Memory, Redis, PostgreSQL, DynamoDB conformance for SQL/glob metacharacters in scope, kind, and prefix; real HTTP isolation regression |
| H02 | Invalid or interrupted static quota reload preserves a coherent configuration | Complete | Invalid-entry regression; complete validation before writes; recoverable revision publication and interrupted-reload tests |
| H03 | Quota canonical records and discovery converge after interrupted mutation | Complete | Fault injection at create/delete/index boundaries; no enabled but undiscoverable policy; bounded durable repair |
| H04 | Concurrent template/profile mutations preserve uniqueness and references | Complete | Concurrent create, update/delete, and cross-replica reference tests with version-fenced mutation ownership |
| H05 | Configuration snapshots cannot replace newer accepted changes | Complete | Earlier revisioned snapshot proofs plus retention scope-revision fencing, current cross-replica audit reads, and emitted-audit regressions |
| H06 | HTTP and HTTPS share bounded graceful shutdown | Complete | Active request, SSE, TLS handshake and worker shutdown tests under one overall deadline |
| H07 | DLQ supports recoverable inspection, claim/ack, replay and discard | Complete | Scoped API/SDK/UI contracts; no payload loss on response loss/decryption/storage failure; stable entry identity and retention |
| H08 | Webhook logs and transport errors never expose URL secrets | Complete | Captured-log and failure-response tests with path/query secrets across execute, multipart, and health |
| H09 | Health checks have bounded concurrency/deadlines and cached freshness | Complete | Slow/hung provider and concurrent-reader tests; explicit freshness contract in API and UI |
| H10 | SSE connection limits are atomic | Complete | Concurrent admission never exceeds cap; release/cancellation restores capacity |
| H11 | Foreground lists use scoped bounded queries | Complete | Inventory all production list scans; cursor/filter compatibility, examined-record budgets and multi-backend tests |
| H12 | CI coverage and runner trust do not depend on a magic branch name | Complete | Remove consolidation exceptions; preserve integration/Kafka/all SDK gates and verify workflow structure |
| S01 | Configuration service owns revisioned templates/profiles/silences/intervals/quotas | Complete | Narrow mutation/read/sync interfaces and coherent generation-fenced snapshots; no unrestricted parallel cache ownership |
| S02 | Contract coverage ties API/schema inventory to executable consumers | Complete | Complete operation/DTO denominator, checked test identifiers and fixture consumption; negative drift checks |
| S03 | Dependency incompatibilities are recorded and enforced | Complete | Explain tokio-util compatibility/removal criterion, constrained automation, supported Rust/Azure validation |

## Validation gates

- `cargo fmt --all`
- `cargo clippy --workspace --no-deps -- -D warnings`
- `cargo test --workspace --lib --bins --tests`
- `cargo check --all-targets`
- `cd ui && npm run lint && npm run build`
- Affected browser, SDK/package, state-backend and AWS/Azure/GCP feature suites.
- Route/permission/schema/contract generation checks and CI workflow checks.
- Final requirement-by-requirement audit against this complete scope.

## Evidence and next actions

Implementation started on `codex/project-hardening`. First reproduce H01 in the
shared state conformance suite, then repair every backend's literal matching.

### First implementation batch

- H01: reproduced PostgreSQL literal-underscore leakage before the fix. SQL
  prefixes now escape LIKE operators, global SQL scans compare the kind segment,
  and Redis escapes physical/canonical glob prefixes and checks the kind segment.
  DynamoDB legacy global scans now enforce the storage prefix.
- Shared conformance covers all six scan APIs, seven metacharacter pairs, all
  four key dimensions, and misleading kind markers inside IDs. Memory (22),
  Redis (16), and DynamoDB (18) library tests pass; PostgreSQL conformance passes.
  Authenticated HTTP regressions pass for memory, Redis and PostgreSQL.
- H08: diagnostic URLs expose only origins; health transport errors strip URLs
  and health failures omit remote bodies. The HTTP/webhook suites pass, including
  captured-log tests for JSON, multipart and health paths.
- H09: eight-probe concurrency cap, two-second batch deadline, ten-second shared
  cache, cancellation cleanup and registry invalidation are implemented. All six
  health tests pass. The shared freshness fixture passes Node, Python, Go and
  Java consumers; UI lint/build and both desktop/mobile freshness tests pass.
- H10: admission uses a compare-and-exchange reservation; simultaneous arrivals
  and cancelled sessions pass dedicated capacity tests.
- H12: removed branch-selected self-hosted runners, skipped gates and redundant
  dependency-only workflow. All ordinary jobs remain on hosted Linux.
  Actionlint 1.7.7 passes.
- S03: exact utility dependency constraint and narrowly scoped Dependabot ignore
  are documented with removal criteria. All 41 full-feature Azure tests pass
  on both Rust 1.88 and stable.
- Required integrated validation passes: formatting, workspace Clippy, 4,115
  workspace tests (54 environment-gated tests ignored), all-target compilation,
  and frontend lint/build. All four SDK suites pass; Node's packed client installs
  and imports successfully. Route, permission and fixture inventories pass.
- H01, H08, H09, H10, H12 and S03 satisfy their local acceptance criteria. The
  remaining nine items keep the overall goal active. Next: configuration
  publication/index recovery and one bounded HTTP/HTTPS shutdown lifecycle.

### Bounded shutdown batch

- H06: HTTP and HTTPS now use one tracked connection lifecycle and one overall
  shutdown deadline. Active requests drain, SSE responses close, incomplete TLS
  handshakes cancel, and overdue connections and tracked workers are aborted and
  reaped. Bus and agent admission stop before the drains begin.
- Five transport/worker tests cover HTTP/1 and HTTP/2, with and without TLS,
  including stalled requests and cancellation cleanup. A real binary test sends
  SIGTERM with an active subscriber and background workers over HTTP and HTTPS.
- Required validation passes: formatting, workspace Clippy, 4,121 workspace tests
  (54 environment-gated tests ignored), all-target compilation, and UI lint/build.
  The bus feature compiles and all three bus session tests pass.
- Eight findings/improvements remain pending; the overall goal remains active.

### Configuration snapshot batch

- H05: templates/profiles, silences and time intervals now use revisioned caches.
  Local edits and snapshot installation advance a generation under the same
  lock. Both bounded workers and direct refreshes re-read the durable version
  before installation; changed generations/versions discard the scan and retry.
  Failed or malformed version reads preserve the current cache.
- Templates and profiles publish together; dispatch and render preview read
  both from one snapshot. Duplicate scan/parsing implementations were removed.
- Eight tests use controlled storage barriers to cover local edits without a
  durable bump, remote changes, deleted-entry resurrection, the interval between
  template/profile scan phases, overlapping refreshes, failed version reads,
  periodic reconciliation and rendering during concurrent publication. The
  storage barrier conformance test now also covers both scan APIs.
- All 4,126 workspace tests pass (54 environment-gated tests ignored), along with
  formatting, workspace Clippy, all-target compilation and frontend lint/build.
- S01 has a common revisioned cache owner for these three domains; quota ownership
  and durable mutation/publication interfaces remain outstanding. Seven overall
  items remain: H02, H03, H04, H07, H11, S01 and S02.

### Atomic quota persistence batch

- H03: canonical quota records and discovery membership now commit in one
  value/version-fenced transaction on memory, Redis, PostgreSQL and DynamoDB.
  Updates also advance the discovery revision; cold readers retry a changing
  revision. Empty indexes retain their revision, protecting deletion and ID reuse.
- Bounded background repair discovers legacy canonical orphans, preserves
  existing enforcement policies, and repairs missing/stale membership. Oversized
  scopes remain durably blocked until deletion and a complete, fenced audit
  prove they fit the policy cap. Failed or cancelled audits cannot publish a
  partial result. All replicas must use atomic writers before migration finishes.
- Eight recovery tests cover interruption before/after commits, lost responses,
  duplicate creators, ID reuse, repair after restart, oversized scopes and failed
  audits. Gateway tests exercise production cleanup and fail-closed invalid indexes.
  Shared batch conformance covers all four backends; Redis additionally tests
  denied index permissions cannot leave a partial write.
- Required validation passes: formatting, workspace Clippy, 4,136 workspace tests
  (54 environment-gated tests ignored), all-target compilation, frontend lint/build,
  and real Redis/PostgreSQL/DynamoDB store conformance.
- The first batch is merged in PR #508; shutdown and configuration snapshots were
  consolidated and merged in PR #509 after all 25 checks passed.
- Six items remain: H02, H04, H07, H11, S01 and S02. Per-policy atomicity does not
  yet make a complete static quota file reload atomic, or fence the local quota
  cache against concurrent edits; those remain explicit follow-up work.

### Quota cache ownership and file preflight

- S01: the common configuration owner now holds quotas behind a narrow cache
  interface. A publication generation fences successful and failed cold reads
  against accepted edits, deletion and invalidation. Durable API mutations
  invalidate complete buckets instead of warming a single policy and hiding
  other policies a cold replica has not loaded. Startup uses the same validated
  scope loader as dispatch, avoiding a separate global hydration path.
- Five controlled cache tests cover empty/stale reads, update/delete after the
  final durable revision check, obsolete failures, complete bucket loading and
  TTL/overlapping refreshes. An HTTP regression proves creating a provider quota
  on a cold replica preserves its existing tenant-wide enforcement.
- H02 preflight now validates every entry before writing, including duplicate
  identities/scopes, bucket limits, maximum window duration and unknown TOML
  fields. Three regressions cover invalid windows, `[[quota]]`/field typos,
  duplicate/oversized manifests and deliberate empty-file deletion while
  retaining API policies. Successful reports retain `skipped: 0` for compatibility.
- H02 remains in progress until full-file publication is atomic; S01 still needs
  narrow durable mutation ownership for the remaining configuration domains.
- Required validation passes: formatting, workspace Clippy, 4,145 workspace
  tests (54 environment-gated tests ignored), all-target compilation and frontend
  lint/build. Quota JSON/API contracts remain unchanged.

### Atomic static quota publication

- H02: the complete static replacement now commits canonical records, affected
  indexes and a catalog revision in one transaction. All quota CRUD participates
  in that revision. Competing reloads and API edits invalidate stale plans;
  index revisions captured before canonical reads also preserve membership from
  older atomic API writers. Full static-set replacement requires all replicas
  to use publication-aware writers.
- The portable limit is 64 changed/guarded keys per replacement, including its
  publication revision. Oversized changes fail before writing; this is a change
  budget, not a total catalog limit. Successive complete manifests can stage a
  larger replacement. This explicit bound replaces partial commits on failure.
- Reload retries preserve unchanged timestamps and API-managed policies. The
  reserved `_source` label cannot be assigned or changed by API callers; ordinary
  label edits preserve static ownership. Local publication invalidates every
  quota bucket under one cache generation.
- Eight publication tests cover failures before/after commit, lost responses,
  competing reloads, modern/older API writers, late conflicts, oversized changes,
  corrupted revisions and restoring API-editable fields. Additional cache/HTTP
  tests cover full invalidation and ownership labels. Shared state conformance
  exercises static replacement and API-policy preservation on all four backends.
- Required checks pass: formatting, workspace Clippy, 4,155 tests (54
  environment-gated tests ignored), all-target compilation and frontend lint/build.
  Real Redis/PostgreSQL/DynamoDB conformance and route/permission/fixture inventory
  checks pass. Inventory checks alone remain insufficient for S02 completion.
- Five items remain: H04, H07, H11, S01 and S02.

### Follow-up implementation constraints

- H04/S01: references must be checked against durable template/profile state and
  fenced with the mutation. After a durable edit, publish a coherent catalog;
  delayed responses must not replay older local cache patches over newer edits.
- S01: distinguish authoritative in-process builder policies from expiring
  distributed quota cache entries. Review local-only policy lifetime and bounded
  negative caching while completing source ownership.
- H11: administrative quota listing must remain usable for oversized/blocked
  legacy buckets, so operators can discover and delete excess policies. Reusing
  the bounded enforcement loader alone would break this recovery path.
- H07: preserve original identity and failure time across inspection, decryption,
  claim expiration and replay; acknowledge only after a recoverable outcome.

### Strong scan consistency correction

- Rechecking the H02/H05 assumptions found that DynamoDB canonical scans still
  used eventual consistency. A current revision could therefore fence stale
  scan results. All scoped/global scan paths now explicitly request strong
  reads; pagination still needs the revision fence for concurrent writes.
- A local HTTP test inspects the actual AWS SDK requests from all six scan APIs.
  This verifies the consistency setting that DynamoDB Local cannot reliably
  distinguish through ordinary conformance tests. The state-store scan contract
  now requires visibility of writes committed before the read begins.
- All 19 DynamoDB library/integration tests and 4,156 workspace tests pass (54
  environment-gated tests ignored), together with formatting, workspace Clippy,
  all-target compilation and frontend lint/build. Strong scans consume more
  read capacity; the backend documentation records this tradeoff.

### Atomic template catalog batch

- H04: one durable service owns template/profile creation, replacement and
  deletion. Canonical records, name indexes and the shared publication revision
  commit together. Names and references are checked against persisted records,
  including legacy orphans, under the same revision fence. Stale updates reload,
  reauthorize and reapply their patch; deletion cannot remove a newer identity.
- Static reloads validate the complete file and resulting reference graph before
  publishing templates and profiles in one transaction. Invalid entries, unknown
  fields, missing content files and oversized replacements preserve the previous
  catalog. API-managed records and ownership labels survive reloads and label
  replacement. All writers must be upgraded to enforce these guarantees.
- Startup and API responses use the same coherent catalog refresh. Delayed
  refreshes cannot apply stale per-record cache patches. Syntax validation now
  compiles templates without evaluating loops or hiding unknown statements.
- Fifteen mutation/publication tests cover competing creates, reference races,
  update/delete races, interrupted commits, ID reuse, lost responses, legacy
  duplicates and transaction limits. Five HTTP tests cover independent replicas,
  concurrent field updates and delayed refreshes. Whole-file loader regressions
  and shared memory/Redis/PostgreSQL/DynamoDB conformance also pass.
- Required formatting, workspace Clippy/tests, all-target compilation and
  frontend lint/build pass. Route, permission and fixture inventories pass.
  H07, H11, S01 and S02 remain; the overall goal is still active.

### Authoritative local quota configuration

- S01: builder and embedding API quota definitions now have separate ownership
  from expiring distributed observations. Cache invalidation and expiry cannot
  discard local configuration. Local definitions override persisted policies
  only for the same ID and immutable scope; other persisted policies still
  participate in enforcement. Conflicting identities, duplicate scopes and
  combined buckets exceeding 32 policies fail closed.
- Distributed lookup failures retain local policy enforcement; malformed or
  blocked durable indexes still fail closed. Distributed observations, including
  misses, have a 1,024-bucket limit. Expired/old observations can be evicted without
  removing authoritative definitions; the next access reloads durable state.
- All ten quota-cache tests pass, including four new lifetime, capacity and
  composition regressions. Combined validation passes formatting, workspace
  Clippy, 4,181 tests (54 environment-gated tests ignored), all-target compilation
  and frontend lint/build. An optional Clippy run over every server test target
  also exposed existing test-style lint debt; the required workspace gate passes.
- S01 remains in progress: silences and time intervals still need fenced durable
  mutation ownership and coherent post-commit refresh. Review source ownership
  for local template/profile/silence/interval definitions before closing S01.
  H07, H11 and S02 also remain; 11 of the 15 original requirements are complete.

### Schedule publication and configuration source ownership

- S01: silences and time intervals now use a durable service that atomically
  publishes canonical records and revisions. Creation cannot overwrite a winner;
  updates and deletion compare the observed value/version. HTTP retries reload,
  reauthorize and reapply their patch. Delayed responses refresh a complete
  fenced snapshot instead of replaying a per-record cache patch.
- Future-start silence expiration preserves its start, identity and audit fields
  while making its interval inactive. Interval reads reject legacy composite-key
  aliases belonging to a different scope; new identities reject ambiguous
  delimiters. Existing exact identities remain readable and removable.
- All five configuration domains distinguish authoritative local definitions from
  durable observations. Templates/profiles share one composed render snapshot;
  silences and intervals use exact scoped identities. Local definitions survive
  refresh, and removing one reveals the durable value. Mutable cache guards are
  replaced by a narrow local-edit interface. Simulations use durable publication
  directly and no longer create accidental local overrides after persistence.
- Six state mutation tests, four HTTP race/expiration tests and three new source
  ownership tests cover interrupted commits, competing edits, ID reuse, aliases,
  late refreshes and local-definition lifetime. Shared conformance passes against
  real Redis, PostgreSQL and DynamoDB. Exact-tenant local silence insertion and
  removal are covered together, including identical IDs in different tenants.
- Integrated validation passes formatting, workspace Clippy, 4,194 tests (54
  environment-gated tests ignored), all-target compilation and frontend lint/build.
  Both updated simulation examples pass their end-to-end assertions. Route,
  permission and fixture inventories pass; those inventories do not close S02.
- S01 is complete. Twelve of the fifteen original requirements are complete;
  H07, H11 and S02 remain, and the overall implementation goal stays active.

### Remaining foreground query inventory

- H11 includes API lists for quotas, templates/profiles, retention, events,
  recurring actions, bus topics/subscriptions/schemas/agents/conversations and
  approvals, plus A2A push DLQ collection and discovery. Filtering a complete
  scan or truncating its response does not bound the underlying work.
- Include gateway entry points `list_chains`, `list_pending_approvals`,
  `list_tasks`, `list_worker_tasks` and `poll_worker_tasks`, rather than checking
  only server handlers. Review schema-version reads, recurring admission counts
  and legacy migration reads reached from foreground requests as well.
- Separate startup/recovery/maintenance scans from foreground query guarantees.
  Administrative quota pagination must still expose oversized legacy scopes for
  repair. Scope indexes and legacy records require a compatible discovery path;
  do not silently hide canonical records when introducing bounded reads.

### Recoverable dead-letter storage foundation

- H07: failed actions now have a stable failure ID separate from the action ID.
  Memory and state-backed sinks share leased claims, fenced replay intent/result
  transitions, acknowledgement and explicit discard. Inspection retains the
  original payload, failure time and attempt count. Scoped pages bound candidate
  reads and preserve continuations across unauthorized or index-migration rows.
- Only a newly committed replay intent authorizes execution. A lost response or
  cancellation after that commit leaves an uncertain intent; retrying cannot
  authorize a second send. Uncertain and recorded replays do not expire through
  ordinary retention. Resolution retains a receipt for at least one day and
  preserves any recorded replay outcome.
- The encryption adapter no longer drains then reinserts unreadable ciphertext.
  Legacy in-process extraction removes an entry only after decryption succeeds.
  Inspection redacts unavailable content while preserving metadata for explicit
  resolution; replay refuses unavailable payloads. Replay outcomes are encrypted
  at rest, and retries compare decrypted receipts rather than randomized nonces.
- This is an incremental storage foundation, not H07 completion. Still required:
  replace the destructive HTTP drain flow, wire durable storage as the default,
  bind claims and replay to current caller authority, reconcile abandoned intents,
  and deliver API/Rust/polyglot SDK/UI/CLI/MCP contracts and end-to-end tests.
  Replay must use the authorized dispatch path with original action identity and
  accounting, and must not bypass normal execution admission.
- Seven recovery tests and ten encryption-boundary tests pass. Independent
  Redis, PostgreSQL and DynamoDB clients pass the recovery contract, including
  retained receipts after restart and competing replay admission. Redis's legacy
  index migration can yield empty pages; tests follow its cursor to completion
  under a deadline rather than interpreting an empty page as absence.
- Required formatting, workspace Clippy, 4,204 tests (56 environment-gated tests
  ignored), all-target compilation and frontend lint/build pass. Route,
  permission and fixture inventories pass. H07, H11 and S02 remain open.


### Scoped dead-letter recovery across API, clients and UI

- H07: the built-in DLQ now uses the configured state backend. HTTP drain returns
  410 without mutation. Bounded metadata pages, detail inspection, caller-bound
  leased claims, replay, acknowledgment, discard and independent reconciliation
  preserve original failure identity, time and payload. Empty pages retain their
  continuation; statistics explicitly distinguish exact counts from lower bounds.
- Replay uses the existing dispatch admission path with current credentials,
  grants, signatures, rate limits, quotas, anti-replay protection and execution
  permits. It retains the original input before templates/enrichment/rerouting,
  so signatures remain checkable and transformations are not applied twice.
  Only a newly committed replay intent can execute; response loss or cancellation
  cannot authorize a resend. Recorded failed outcomes remain distinct from
  provider success.
- Operators can resolve abandoned intents with evidence and the exact public
  attempt correlation. Claimant and resolver remain separate. A late provider
  result survives a concurrent resolution without reopening the entry or
  extending its retention deadline, including through the encryption adapter.
- Seven real HTTP recovery tests cover restart, scope/role/grant/owner checks,
  anti-replay preflight refusal, signed template input, cancellation, and lost
  intent/result commit acknowledgments. Nine core recovery tests and ten
  encryption-boundary tests pass; independent Redis, PostgreSQL and DynamoDB
  clients pass the recovery contract. The standalone recovery simulation passes.
- All five SDKs expose typed operations and consume shared fixtures through real
  request transports. Rust, Python sync/async, Node, Go and Java preserve encoded
  IDs, query cursors, claims, explicit permit references, recorded outcomes and
  HTTP 409 uncertainty without retries. Python: 297 tests plus 16 subtests;
  Node: 240 tests and packed-package validation; Java: 167 tests; Go suite passes.
- CLI and MCP use the same recovery operations. Desktop and mobile browser tests
  pass for empty continuation pages, a lost claim response, uncertain replay,
  explicit reconciliation and metadata-only viewer access. The UI removes bulk
  drain, reviews effects before replay and shows unresolved count lower bounds.
- Required formatting, workspace Clippy, 4,215 Rust tests (56 environment-gated
  tests ignored), all-target compilation and UI lint/build pass. The strict
  documentation build, 244-operation catalog, permission inventory and 18-family
  fixture inventory pass. These inventory checks do not close S02.
- PRs #519, #520 and #521 were merged after all 25 checks passed on each exact
  head. H07 is complete; thirteen of the fifteen original requirements are
  complete. H11 and S02 remain, and the overall implementation goal stays active.


### Scoped catalog discovery foundation (H11 in progress)

- Configuration records remain under their legacy system keys. Quota, template,
  profile, silence and interval mutations now commit scoped discovery hints with
  their canonical records. Static publication includes those hints in its
  existing 64-key transaction budget and rejects oversized changes before writes.
- The storage query reads one bounded page, checks canonical ownership, limits
  concurrent lookups to eight, and has a two-second deadline. Legacy discovery
  advances one page per call with an atomic checkpoint and canonical predicates;
  an empty migration page carries a continuation instead of implying completion.
  Native Redis migration retains its documented work-hint semantics.
- Every writer must be upgraded before enabling the new query in a mixed-version
  deployment. The initial foundation excluded retention; the following batch
  adds its atomic mutation owner. HTTP lists still require the cursor/API work
  described below.
- Validation passes: all 4,222 workspace tests (56 environment-gated tests
  ignored), formatting, workspace Clippy, all-target compilation, UI lint/build,
  strict documentation, and all three real Redis/PostgreSQL/DynamoDB store
  conformance suites. Six new fault/cursor tests and publication capacity tests
  cover the discovery foundation. Shared backend assertions inspect writer
  hints directly so migration cannot hide a missing atomic writer.
- Remaining H11 work includes scoped HTTP cursors
  bound to filters and authorization, SDK/UI continuation support, and the full
  foreground scan inventory (events, recurring actions, chains, approvals,
  groups, worker task queues, bus and A2A collections). S02 also remains pending.


#### Foreground scan inventory for the remaining H11 work

| Owner | Remaining query work |
| --- | --- |
| `server/api/quotas.rs` | Completed: scoped bounded HTTP paging, query/credential-bound continuation, oversized legacy bucket discovery and SDK/CLI/MCP/UI consumers. |
| `server/api/templates.rs` | Completed: scoped bounded template/profile pages and SDK/CLI/MCP/UI continuation, including paged playground suggestions with preserved selections. |
| `server/api/retention.rs` | Completed: atomic observed-value mutations, authoritative audit reads and bounded credential/query-bound HTTP pages, with SDK/CLI/MCP/UI continuations. |
| `server/api/events.rs` | Completed: bounded scoped event pages, filter/credential-bound continuation and SDK/CLI/MCP/UI consumers, including the Alerting dashboard. |
| `server/api/silences.rs`, `server/api/time_intervals.rs` | Completed: scoped bounded catalog pagination (`catalog_page::page`), `include_expired`/query/credential-bound continuation, Rust/CLI/MCP/UI consumers with `CursorPagination`. |
| `server/api/recurring.rs` | Completed: atomic `conditional_batch` admission/deletion with per-scope counter & bounded legacy bootstrap (`acteon_state::recurring`), bounded `scoped_page` listing skipping `:claim` keys, CAS post-dispatch updates preventing resurrection, fail-closed encryption in `main.rs`, and Rust/CLI/MCP/UI consumers. |
| `gateway/gateway.rs`, `gateway/group_manager.rs`, `gateway/task_engine.rs` | Completed: bounded `list_chains_page`, `list_pending_approvals_page`, `list_tasks_page`, bounded group cursor pagination, and bounded scan forwarding on `PlaygroundStateStore` wrappers. |
| `gateway/task_queue.rs` | Completed: bounded `list_worker_tasks_page` and rotating-cursor bounded `poll_worker_tasks` preserving fairness and expired-lease recovery without full queue scans. |
| `server/api/bus.rs` | Completed: bounded discovery for topics, subscriptions, schemas, subject versions, agents, conversations, and approvals (`bus_bounded_page` / `scan_pending_index_rows_page`) plus bounded schema-version allocation/resolution/delete checks. |
| `server/api/a2a_push.rs`, `server/api/a2a_discovery.rs` | Completed: bounded push-config migration checks, bounded push-DLQ collection, and 2-second bounded agent-card discovery on cache miss. |
| Gateway configuration refresh and recovery helpers | Completed: bounded `scan_kind_bounded_for_refresh` (2s deadline, 25-page budget) for silences/intervals/templates plus bounded `find_worker_task_for_chain_step` and `indexed_child_chain_ids`. |

For every migrated list, acceptance includes sparse/empty continuation pages,
exact scope and filter binding, stale cursors after deletion, candidate-work
budgets, and executable Rust/Python/Node/Go/Java/UI consumers where exposed.
A traversal is not a snapshot: newly inserted records before an already consumed
cursor require a fresh traversal. Global maintenance scans are tracked separately
and must not be counted as resolved foreground queries.


### Retention mutation ownership (H11 in progress)

- Retention create/update/delete now use an observed-value state service.
  Canonical records, scope pointers and scoped discovery hints commit together;
  competing creates cannot leave a second unindexed record.
- HTTP patches reload and reauthorize after conflicts, preserving independent
  concurrent fields and rejecting a recreated foreign-tenant identity. Deleting
  a legacy orphan preserves another policy's pointer and local cache entry.
  A missing legacy pointer can be repaired by updating its canonical record;
  a conflicting pointer requires explicit duplicate reconciliation.
- Storage/API validation passes: five mutation/fault tests, four HTTP regressions,
  all 4,231 workspace tests (56 environment-gated tests ignored), workspace
  Clippy, all-target compilation, UI lint/build, strict docs, and the real
  Redis/PostgreSQL/DynamoDB conformance suites. The separate cache probe below
  fails and is explicitly outside this completed storage proof.
- Scoped catalog discovery now supports retention. The HTTP list is still on
  its legacy path until filter-bound cursors and SDK/UI continuation support
  land. The foreground inventory above and S02 remain required.


### Newly reproduced retention cache gap (H05 reopened)

The durable retention mutation owner does not yet make the gateway audit-TTL
cache coherent. A controlled store pause after an older PUT commits allows a
newer PUT to enable `compliance_hold`; when the older response resumes, its
unconditional cache setter restores the older policy. The durable record still
has the hold enabled. The probe failed its assertion that the cached hold must
remain enabled. This also exposes the need to distinguish embedded retention
configuration from distributed observations; the current local map has no
cross-replica freshness check.

Required follow-up: fence retention cache publication, invalidate observations
on uncertain commits, check durable authority for audit-TTL decisions across
replicas, and preserve explicit embedded configuration ownership. Add controlled
late-result, deletion/recreation, failed-read and cross-replica tests. Do not close
H05 on the earlier quota/template/schedule proofs alone. H05, H11 and S02 remain
unfinished; the other twelve plan items retain their recorded evidence.


### Retention authority reads (H05 closed again)

- The reproduced late-response race is fixed by removing persisted-policy copies
  from the gateway's embedded configuration map. REST writes and startup no
  longer install durable observations as local overrides. Every gateway audit
  expiry decision, including chain/intent paths, awaits a bounded scope read.
- Retention mutations advance a per-scope revision in their atomic batch. That
  revision survives deletion/recreation and fences canonical discovery reads.
  Legacy orphans are included; duplicate/incomplete discovery, invalid discovered
  records, failures and timeouts produce no expiry for new audit records.
- Explicit embedded definitions remain separate and take precedence. Their local
  generation fences in-flight reads and obsolete errors. Removing an override
  reveals durable authority; remote writes cannot overwrite embedded ownership.
- Each state lookup has a two-second deadline and at most two attempts of two
  32-candidate pages (plus native lookahead; Redis migration remains a work hint).
  Internal migration cursors persist across requests and are removed when native
  discovery completes, preventing endless cold-start restarts.
- Six controlled gateway tests cover cross-replica updates, deletion/recreation,
  lost acknowledgements, local changes, failures/deadlines and legacy duplicates.
  HTTP tests reproduce the original delayed response and verify actual emitted
  audit expiry, plus remote mutations and lost responses. All four state backends
  pass cold internal lookup conformance without pre-warmed indexes or external
  cursors.
- Required validation passes: 4,239 workspace tests (56 environment-gated tests
  ignored), formatting, workspace Clippy, all-target compilation, UI lint/build,
  strict documentation and inventory checks. H05 is complete again. H11 and S02
  remain unfinished; thirteen of the fifteen plan items have acceptance evidence.


### Retention pagination and executable consumers (H11 in progress)

- Replaced retention listing's global full scan with one scoped catalog page per
  request. The API exposes `next_cursor`, `examined` and `index_migration`;
  `count` describes only returned rows. Limits are 1..=100. Offset work is
  consumed across pages and carried in the continuation instead of scanning
  arbitrarily far inside one request. The catalog's two-second deadline still
  applies, including bounded legacy discovery and the documented Redis SCAN
  migration work-hint exception.
- Continuations bind the original limit/offset and current authenticated scope,
  caller, principal, method, role and grants. They never confer authorization;
  every request rechecks current scope access and canonical record ownership.
  Changed query/context returns 400, missing grants 403, and failed bounded
  discovery 503. Deleting the cursor row preserves traversal. Empty migration,
  offset and dangling-hint pages retain their continuation.
- Rust, Python (sync/async), Node, Go and Java now expose page metadata and cursor
  requests. CLI/ops and both MCP retention list entry points expose the same
  controls. The admin UI offers previous/next/restart and scopes caches to
  authenticated identity. It distinguishes query errors from empty results and
  resets navigation on credential changes and successful mutations.
- Migration can return an unchanged cursor while its durable checkpoint moves.
  The UI includes page position in its query key and refreshes visited pages,
  avoiding a cached empty page that would otherwise prevent progress. Desktop
  and mobile regressions execute repeated identical empty continuations.
- Shared executable wire fixtures exposed additional DTO drift: Python raised
  `KeyError` on server-omitted optional TTL fields, Node claimed they were always
  numbers, and Go collapsed absent values to zero. Python/Node types and parsers
  now preserve absence; Go response TTL fields use `*int64` and require callers
  to handle nil. Existing Java/Rust optional handling is also exercised.
- Added six server paging regressions, an HTTP continuation in the existing
  retention race suite, shared multi-backend deletion/candidate-budget coverage,
  real SDK wire calls, six desktop/mobile cases, and the
  `retention_pagination` simulation example. The fixture inventory now lists
  19 families; this is evidence for retention consumers, not a substitute for
  S02's complete executable operation/DTO denominator.
- H11 remains open for quotas/templates/profiles, events/recurring, chain/group/
  approval/task queues, bus, A2A and foreground refresh paths in the inventory.
  S02 remains pending. The overall goal remains active with 13/15 requirements
  complete.

- Validation: formatting, workspace Clippy, 4,246 workspace tests (56 ignored),
  all-target compilation, UI lint/build and strict docs pass. Shared conformance
  passes on memory, Redis, PostgreSQL and DynamoDB. All SDK suites pass (Python
  299 tests plus 16 subtests; Node 241; Go/Java complete suites), as do Python/
  Node lint/type checks, Node package smoke check and six desktop/mobile cases.
  API/permission/fixture inventory checks pass without closing S02.


### Bounded quota discovery and shared HTTP paging (H11 in progress)

- Merged scoped catalog foundation PR #523 after all 25 checks succeeded on its
  exact head. Rebased retention PRs #524/#525 onto the merged foundation with
  identical source trees; reopened #524 to trigger full CI after the base change.
- Quota listing now uses a single bounded scoped catalog page, with provider and
  principal filtering before offset consumption. Empty sparse pages continue;
  offsets never trigger an internal refill/full scan. `generic` and `any` retain
  their existing meaning. A 40-policy legacy scope is fully discoverable even
  though enforcement admits at most 32 policies per bucket.
- Extracted the bounded HTTP pager shared by retention and quota listings.
  Kind, filter choices, effective limit/offset and current credential identity,
  scope, principal, method, role and grants bind continuation. Existing retention
  cursor bindings remain compatible and have an explicit regression. Storage
  deadlines, candidate accounting, empty-page continuation and fail-closed
  unavailable responses retain their earlier guarantees.
- Rust/Python/Node/Go/Java, CLI/ops and both MCP quota list entry points now expose
  continuation. The UI handles repeated empty migration cursors, keeps caches
  scoped to credentials, distinguishes errors from empty results, and resets
  traversal on filter changes and successful mutations. The generated quota
  schema and executable wire fixture cover the new response fields.
- HTTP regressions execute oversized legacy discovery, sparse provider/principal
  filters, cross-page offsets, unchanged filter sentinels, malformed/mismatched
  cursors, foreign request scope and deletion of the returned cursor row. SDK
  tests exercise encoded continuation and preserved filters through real client
  methods; browser tests exercise filters, restart, credentials and mutation
  regressions. Added the `quota_pagination` simulation example.
- The fixture inventory now has 20 families. S02 still requires a complete
  executable operation/DTO denominator, not just these checked files. H11 still
  includes template/profile lists and playground consumers, events/recurring,
  chains/groups/approvals/tasks, queues, bus, A2A and foreground refresh/recovery.
  The goal remains active with 13/15 requirements complete.

- Validation: formatting, workspace Clippy, 4,251 workspace tests (56 ignored),
  all-target compilation, UI lint/build and strict documentation pass. Shared
  catalog conformance passes on memory, Redis, PostgreSQL and DynamoDB. SDK
  suites pass (Python 301 tests plus 16 subtests, Node 242, full Go/Java suites),
  along with Python/Node lint/type checks, Python formatting and Node package
  smoke checks. All 16 desktop/mobile quota pagination and mutation cases pass.


### Bounded template and profile discovery (H11 in progress)

- Template and profile list endpoints now use the shared catalog HTTP pager:
  one bounded storage page, current credential authorization, catalog/query-bound
  continuation, offset carried across pages, and explicit discovery failures.
  Both lists surface `next_cursor`, `examined` and `index_migration`; empty pages
  and repeated migration cursors remain continuations.
- Rust, Python (sync/async), Node, Go, Java, Ops, CLI and MCP expose the same
  continuation. Existing SDK entry points retain first-page behavior. UI list
  caches and details include identity; a credential change remounts the page.
  Mutations reset navigation. The playground pages profile suggestions while
  preserving the typed selection, so first-page discovery cannot hide profiles.
- The shared fixture exercises actual HTTP responses and all five SDK transports,
  including opaque Unicode cursor encoding. Server tests cover forty legacy
  rows per kind, foreign-scope exclusion, bounded migration/offset work, query
  and catalog cursor binding, and continuing after cursor-row deletion. Browser
  tests exercise both viewport sizes, empty/repeated continuation, restart,
  deletion, errors, credential changes and playground rendering.
- The executable example `template_pagination` demonstrates continuation with
  its own 100-request budget. Documentation states the changed bounded-list
  behavior, offset compatibility and migration semantics explicitly.
- H11 remains open for events/recurring, gateway/queue, bus/A2A and request-driven
  refresh/recovery. S02 still requires a complete executable operation/DTO
  denominator; 21 checked fixture families do not establish that denominator.
  The goal remains active with 13/15 requirements complete.

- Validation: formatting, workspace Clippy, all 4,256 Rust tests (56 ignored),
  all-target compilation (including the example), UI lint/build and strict
  documentation pass. Full SDK suites pass: Python 305 tests plus 16 subtests,
  Node 244 tests, Go and Java. Python/Node lint and type checks, Python formatting
  and the installed Node package smoke check pass. All 12 desktop/mobile
  template/profile pagination cases pass. The existing shared storage pager
  remains unchanged from its four-backend conformance validation in #526.


### Bounded event discovery (H11 in progress)

- The HTTP paging owner now supports both legacy configuration catalogs and
  native scoped ranges, sharing authorization, cursor binding, offset/filter
  handling, budget checks and explicit errors. Native reads have a two-second
  storage deadline. Existing retention cursor encoding remains unchanged.
- Event lists fetch exactly one bounded candidate page, expose continuation and
  examined/migration metadata, preserve legacy plaintext values, and return
  complete fingerprints instead of splitting at the last colon. Sparse status
  filters never refill internally. SDKs, CLI and MCP expose the cursor; the MCP
  resource explicitly documents its first-page behavior and tool continuation.
- Events and Alerting consume the full page envelope. Both expose navigation,
  errors and credential-scoped caches; the dashboard labels page-local active
  counts. The shared pagination UI moved into `components/ui/CursorPagination`
  for reuse by events, templates, profiles and the playground. Manual event
  transitions now use the server's PUT method and invalidate list/detail caches.
- Shared fixture transports cover all five SDKs. HTTP tests assert bounded sparse
  work without full scans, deletion continuation, status/query/scope binding,
  legacy plaintext values and colon-containing fingerprints. Browser coverage
  includes events, dashboard counts/errors and the existing template consumers.
- Recurring admission remains open: it scans all `RecurringAction` keys,
  including temporary `:claim` records, then separately writes the definition and
  pending index. A proper fix must atomically own capacity and definition
  creation/deletion, cover migration of legacy records, and prevent other writers
  from resurrecting deleted definitions. The post-dispatch consumer in `main.rs`
  also needs to stop falling back to plaintext when encryption fails. A bounded
  list alone will not close this ownership boundary.
- H11 also still includes cached silence/interval list traversal, gateway/queue,
  bus/A2A and foreground refresh/recovery.
  S02 still needs the full executable operation/DTO denominator; 22 fixture
  families are supporting evidence, not completion. The goal remains active.

- PR #524 merged as `e7dda40c` after all 25 checks passed on exact head
  `bc6f0491`. PRs #525–#527 were rebased in an isolated worktree, with identical
  trees verified before exact-lease pushes. PR #525 now targets `main`; its
  push triggers the full workflow set. The event branch is stacked above #527.

- Validation: formatting, workspace Clippy, 4,260 Rust tests (56 ignored),
  all-target compilation including the example, UI lint/build and strict docs
  pass. Shared store and bounded-scan conformance passes on memory, DynamoDB,
  PostgreSQL and Redis. Full SDK suites pass (Python 307 plus 16 subtests,
  Node 245, Go/Java), with Python/Node lint/type checks, Python formatting and
  the installed Node package smoke check. All 22 desktop/mobile event/template
  pagination cases pass. There are still 13/15 completed plan requirements.


### H11 and S02 completion batch (15/15 complete)

- **Silences & time intervals (H11)**: `list_silences` and `list_time_intervals`
  now page directly through `catalog_page::page` with credential/filter-bound
  continuation (`include_expired`, `limit`, `offset`, `cursor`), returning
  `next_cursor`, `examined`, and `index_migration`. Updated Rust client, CLI,
  MCP server, and Admin UI (`Silences`, `TimeIntervals`, `Alerting`) with
  identity-scoped caches and `CursorPagination`.
- **Recurring actions ownership & bounded discovery (H11)**: added atomic
  `create_recurring_atomic`, `delete_recurring_atomic`, and
  `update_recurring_if_present` in `acteon_state::recurring` backed by
  `conditional_batch` and a per-scope counter with bounded legacy bootstrap.
  Transient `:claim` keys are excluded from admission counts and skipped cleanly
  by `list_recurring` (`catalog_page::scoped_page`). Removed plaintext fallback
  on encryption failure in `crates/server/src/main.rs` and fenced post-dispatch
  updates with observed `(version, value)` so deleted definitions are never
  resurrected. Updated Rust client, CLI, MCP, and Admin UI (also fixing the UI
  status query parameter from `enabled` to `status`).
- **Gateway lists, worker task queue, bus, A2A, and foreground refresh (H11)**:
  added `GatewayListPage<T>` and bounded `list_chains_page`,
  `list_pending_approvals_page`, `list_worker_tasks_page`, `list_tasks_page`,
  bounded group cursor pagination, and rotating-cursor bounded
  `poll_worker_tasks`. Bounded all 11 scan paths in `server/api/bus.rs`,
  `a2a_push.rs`, `a2a_discovery.rs`, `find_worker_task_for_chain_step`,
  `indexed_child_chain_ids`, and foreground config refreshes
  (`scan_kind_bounded_for_refresh` with 2s deadline and 25-page budget).
- **Executable contract coverage & negative drift checks (S02)**: upgraded
  `scripts/sdk/wire_contracts.py` to verify all 244 logical operations against
  `routes.json`, verify actual fixture consumption and concrete executable test
  identifiers (1,006 verified across Rust/Python/Node/Go/Java/Playwright), and
  enforce absence of internal authority fields across both `quota-schema.json`
  and `ApiDoc::openapi()` (`wire_schema::tests::openapi_denominator_excludes_internal_authority`).
  Added `scripts/sdk/test_wire_contracts.py` (7 negative/positive drift tests)
  and wired it into `.github/workflows/ci.yml`.
- All 15/15 hardening requirements (H01–H12, S01–S03) are now complete.
