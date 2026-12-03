# Acteon Structural Improvement Master Plan

Acteon will address the correctness defects, scaling risks, and duplicated
behavior identified in the structural review through ten independently
reviewable increments. Fix rule reload and approval recovery first, then
strengthen browser contracts, isolate runtime components, bound storage work,
and consolidate provider and API implementations.

**Status:** Complete locally. M01–M10 and all required qualification gates passed.

**Follow-up:** The subsequent project review is tracked in
[Project hardening follow-up](project-hardening-follow-up.md). That active goal
covers H01–H12 and S01–S03; completion of the original increments below does not
imply that the follow-up work is complete.

**Created:** December 2, 2026.

**Review baseline:** `09271f2a7a64788c7d63fc293e94b13dd798aa89`.

**Goal:** Complete M01 through M10, including regression coverage, compatibility
checks, documentation, and final validation. This file is the execution tracker
and handoff point for the goal.

**Current next actions:** None within this local goal. Publishing, merging, and
deployment remain intentionally outside scope. Environment-declared live-service
tests remain CI/operational checks rather than locally claimed passes; the changed
four-backend contracts were qualified separately during M06.

## Scope and evidence

The review covered the 51-crate workspace structure and representative dispatch,
configuration, recovery, storage, provider, API, SDK, and browser paths. The
correctness findings below were traced through source; their reproductions are
the first implementation tasks. Capacity concerns require measurement before
claiming a latency or throughput improvement.

| Finding | Evidence at the review baseline | Delivery |
| --- | --- | --- |
| Failed rule reload can discard active policy | [`Gateway::load_rules_from_directory`](../../crates/gateway/src/gateway.rs) clears the engine before [`RuleEngine::load_directory`](../../crates/rules/rules/src/engine/executor.rs) parses and appends rules. The watcher claims that failures retain the old rules. | M01 |
| Approval retry omits schema validation | [`api/bus.rs`](../../crates/server/src/api/bus.rs) claims an approval before validating the current topic schema; [`bus_reconciler.rs`](../../crates/server/src/bus_reconciler.rs) publishes without that validation. | M02 |
| Gateway locking couples unrelated work | [`dispatch.rs`](../../crates/server/src/api/dispatch.rs) holds a gateway read guard across execution; [`rules.rs`](../../crates/server/src/api/rules.rs) takes a write guard across rule loading. | M05 |
| Recovery and listing costs grow with retained history | [`approval_retry.rs`](../../crates/gateway/src/background/workers/approval_retry.rs) invokes multiple full chain scans; [`execution.rs`](../../crates/gateway/src/execution.rs) scans, filters, and sorts before applying the list limit. | M06 |
| Orchestration ownership is too broad | [`Gateway`](../../crates/gateway/src/gateway.rs) has 47 crate-visible fields at the baseline; [`api/bus.rs`](../../crates/server/src/api/bus.rs) combines HTTP, persistence, validation, and delivery behavior. | M02, M05, M07 |
| Webhook behavior has two implementations | [`acteon-provider`](../../crates/provider/src/webhook.rs) and [`acteon-webhook`](../../crates/integrations/webhook/src/provider.rs) implement different response, authentication, attachment, and tracing behavior. The server uses the former. | M08 |
| API declarations and client models can drift | [`Quotas.tsx`](../../ui/src/pages/Quotas.tsx) submits a create-time enabled selection, while [`quotas.rs`](../../crates/server/src/api/quotas.rs) always creates enabled policies. [`platform_catalog.py`](../../scripts/sdk/platform_catalog.py) extracts paths and methods from Rust source with regexes. | M03, M09, M10 |
| Browser coverage is not fully enforced | [`ci.yml`](../../.github/workflows/ci.yml) selects navigation and agent-service specs from 21 browser spec files at the baseline. | M04 |

## Delivery rules

- Keep provider execution mediation, credential-derived tenant context, grant
  checks, cancellation fences, and current authority checks intact.
- Preserve persisted records and public wire contracts unless a milestone
  explicitly introduces an additive contract or a documented migration.
- Give foreground and recovery paths the same domain operations. Keep transport
  authentication and HTTP response mapping at the transport boundary.
- Introduce a regression test before fixing a demonstrated defect. For structural
  changes, test observable invariants and concurrency behavior rather than private
  method arrangements or line counts.
- Extract state ownership and narrow interfaces. Moving methods into another
  file while retaining unrestricted access to the same aggregate is insufficient.
- Use existing conformance suites, contract fixtures, and injectable clocks.
- Keep each increment independently reviewable. Do not combine unrelated
  formatting, dependency upgrades, or product features with it.
- Preserve unrelated workspace changes, including the existing untracked
  `acteon-federation-export-authority.bundle`.
- Completion means implemented and validated locally with evidence recorded.
  Publishing, merging, deploying, or creating external tracking items is outside
  this goal unless separately requested.

## Milestone tracker

Statuses are `Pending`, `In progress`, `Blocked`, and `Complete`. Record a concrete
blocker and the work still possible when an increment is blocked. Milestone status
does not automatically change the conversation goal status.

| ID | Increment | Priority | Prerequisites | Status |
| --- | --- | --- | --- | --- |
| M01 | Transactional rule reload | High | None | Complete |
| M02 | Shared approval delivery and recovery | High | None | Complete |
| M03 | Quota UI and API contract repair | Medium | None | Complete |
| M04 | Functional browser CI gate | Medium | M03 for quota regression coverage | Complete |
| M05 | Gateway concurrency isolation | High | M01 | Complete |
| M06 | Bounded reconciliation and execution queries | High | M05 for shared runtime integration | Complete |
| M07 | Domain ownership extraction | Medium | M02, M05, M06 | Complete |
| M08 | Webhook implementation consolidation | Medium | Existing provider qualification tests identified | Complete |
| M09 | Canonical route and permission metadata | Medium | None; required before distributing route declarations | Complete |
| M10 | Canonical wire contracts and generated models | Medium | M03, M09 | Complete |

Use the listed order by default. M09 may move ahead of M07 if router decomposition
would otherwise break the existing source parser. Dependencies describe code
ordering; they do not require parallel agents.

## M01 Transactional rule reload

Build a complete replacement rule engine before installing it. Both manual reload
and the file watcher must use the same replacement operation. Preserve priority
sorting, rule metadata, enablement semantics, and existing error responses.

Acceptance criteria:

- [x] A malformed file leaves the previous rule set and dispatch verdicts intact.
- [x] Failure after parsing a valid file cannot install a partial replacement.
- [x] Missing or unreadable directories preserve the active engine.
- [x] A successful reload replaces the complete rule set in priority order.
- [x] Empty-directory behavior is explicit and covered, preserving the existing
  intended contract rather than silently inventing a new policy.
- [x] Watcher logs accurately describe whether a replacement was installed.

M01 can retain the existing gateway lock temporarily. Moving parsing out of that
lock and isolating the rule snapshot belong to M05.

## M02 Shared approval delivery and recovery

Extract one service for delivering an approved bus envelope. It must resolve the
conversation and topic binding, validate the payload, construct headers, publish,
and reconcile the publication receipt. HTTP and background recovery call this
service through domain results rather than exchanging Axum responses.

Define separate handling for permanent validation refusal, transient storage or
transport failure, and publication with uncertain finalization. Select a durable
representation compatible with existing approval records before adding statuses.
Schema lookup failures must not silently permit publication through the new path.

Acceptance criteria:

- [x] A schema-invalid approval cannot be published by either the HTTP request or
  a later recovery pass, including when its row already says `Approving`.
- [x] Schema binding changes while an approval is parked are enforced consistently.
- [x] Validation refusal remains visible and has an explicit recovery or operator
  resolution path; it does not become a silently retrying delivery.
- [x] Transient failures remain recoverable across restart.
- [x] Publication followed by a failed CAS retains the existing deduplication and
  uncertainty guarantees. Do not claim exactly-once delivery from a CAS alone.
- [x] Concurrent manual and background attempts preserve decision identity and
  receipt semantics, with barrier-controlled tests.
- [x] Both paths produce equivalent envelope headers and validation results.
- [x] Existing serialized approval records still load and recover correctly.

## M03 Quota UI and API contract repair

Make quota creation honor the UI's explicit enabled selection. Add an optional
create-time `enabled` field with a default of `true` so existing clients retain
their behavior. Align the server, UI, Rust client, and Python, TypeScript, Go, and
Java helpers. Audit quota updates at the same time: principal-related options and
labels must not be displayed as editable and then dropped by request mapping.

Acceptance criteria:

- [x] Creating a disabled quota returns and persists a disabled policy.
- [x] Omitting `enabled` preserves enabled-by-default behavior.
- [x] Every supported editable field survives create or update and readback.
- [x] Immutable fields are represented consistently and cannot appear to save
  successfully when ignored.
- [x] A language-neutral quota fixture is consumed by the server, five SDKs,
  and browser contract coverage.
- [x] API reference and client examples describe the same defaults and fields.

## M04 Functional browser CI gate

Inventory every current browser spec as functional, visual capture, or requiring
an integration environment. Add an explicit functional test command and execute
it in pull-request CI. Retain fast navigation smoke coverage as a useful subset.

Acceptance criteria:

- [x] CI includes dispatch, approvals, credential context, quota behavior, and
  existing agent-service contracts on desktop and mobile where applicable.
- [x] Every functional spec is selected; exclusions have a concrete reason and
  a documented execution path. Fix stale expectations rather than deleting tests
  merely to obtain a passing suite.
- [x] Screenshot capture scripts do not accidentally enter the functional gate.
- [x] Mocked browser tests check requests and responses; changed server behavior
  also has an HTTP contract test against the real router.
- [x] Failure artifacts include traces and screenshots, and the local command
  matches the CI selection.

## M05 Gateway concurrency isolation

Separate runtime service handles from replaceable configuration. Capture an
immutable rule snapshot for each dispatch and swap snapshots after parsing and
validation. File IO and compilation must run outside shared runtime locks and use
an appropriate blocking boundary. Serialize or version concurrent configuration
updates so a slow reload cannot overwrite a newer accepted update accidentally.

Audit dispatch, batch dispatch, approval execution, background workers, and
management handlers for gateway guards retained across external awaits.

Acceptance criteria:

- [x] A blocked provider does not prevent a rule replacement or an unrelated read.
- [x] A dispatch sees one consistent rule snapshot; later dispatches see the newly
  installed snapshot after a successful replacement.
- [x] Failed and concurrent reloads preserve the specified publication ordering.
- [x] Long storage, provider, and worker operations do not retain the outer
  gateway lock. Any remaining lock has a documented bounded responsibility.
- [x] Tests use explicit barriers rather than timing-dependent sleeps.
- [x] Record before-and-after latency measurements for slow-provider plus reload
  contention under the same workload, including p95 and p99 where meaningful.
- [x] Permission and revocation checks still occur at the required effect boundary;
  a configuration snapshot must not freeze execution authority.

## M06 Bounded reconciliation and execution queries

Inventory production scans and classify them as foreground query, recurring
repair, startup migration, or operator maintenance. Start with chain discovery,
cancellation handoffs, task projection, terminal audits/history, worker recovery,
approval retry, and stale tasks. Include scheduled and recurring recovery in the
inventory so their scans do not escape the same budget rules.

Use durable pending-work indexes or receipts for normal repairs, cursor-based
pages for traversal, and a slower bounded sweep to repair missing indexes. Keep
canonical records authoritative. Index writes must be recoverable across partial
failure. List executions using indexes that preserve filters and newest-first
ordering; adding a page-size argument to a full scan is insufficient.

Acceptance criteria:

- [x] Each periodic repair has configurable record/page and time budgets, cursor
  progress, and cancellation support. A complete traversal need not fit one tick.
- [x] Normal repair cost follows outstanding work rather than terminal history.
- [x] Tenant scheduling prevents one large tenant from starving others.
- [x] Repeated scans of the same chain population are replaced by targeted work
  or a coordinated bounded sweep, without coupling failure between repair types.
- [x] Execution queries bound storage work and memory while preserving ordering,
  filtering, pagination, and compatibility for existing callers.
- [x] Cursor behavior under insertion, deletion, expiry, and restart is explicit.
- [x] Missing or stale indexes recover without losing required work or replaying
  an external effect without its existing admission and deduplication checks.
- [x] Memory, Redis, PostgreSQL, and DynamoDB contracts cover the changed behavior.
  Distinguish native paging from the full-scan default in `StateStore`.
- [x] Instrument records examined, repairs attempted, backlog/lag, tick duration,
  and budget exhaustion. Measure at least 1k, 10k, and 100k retained records with
  a fixed repair backlog and page size; retain backend request and memory evidence.

Choose and document operational defaults from these measurements. Do not invent
an absolute latency SLA without a deployment workload.

## M07 Domain ownership extraction

Build on M02, M05, and M06 to make `Gateway` a composition facade. Extract cohesive
owners for chain execution/recovery and approval delivery, and separate dispatch
policy configuration from registry/cache management. Split bus application
operations by topic/schema, agent/conversation, and approval responsibility.

Prefer modules within existing crates until dependency direction or independent
reuse justifies another crate. Keep route declarations discoverable by the current
catalog until M09 replaces its parser.

Acceptance criteria:

- [x] Extracted components own the mutable state required for their invariants.
  They do not receive unrestricted `Gateway` or `AppState` references.
- [x] HTTP handlers bind/authenticate requests, invoke domain operations, and map
  results. CAS loops, envelope construction, and recovery logic have domain owners.
- [x] Foreground and recovery paths invoke the same transition implementations.
- [x] Existing public facade methods remain compatible or have explicit adapters.
- [x] Builder/startup wiring exposes component dependencies without duplicating
  business logic or creating a general-purpose service locator.
- [x] Existing chain, workflow, cancellation, audit, and authority tests pass after
  each extraction. Update architecture documentation with the ownership boundaries.

## M08 Webhook implementation consolidation

Document a compatibility matrix for the two webhook implementations: payload
shape, methods, authentication, trace headers, attachments, timeouts, redirects,
SSRF policy, response bounds, error classification, and HTTP 429 behavior.

Create one implementation of common transport/response behavior in a dependency
layer that both adapters can use without a cycle. Preserve distinct public
adapters or explicit modes where existing semantics differ. The provider trait
crate must not acquire a dependency on its integration implementation.

Acceptance criteria:

- [x] Shared behavior has one implementation and common tests.
- [x] Existing imports and configuration retain compatible behavior through
  wrappers or a documented deprecation path.
- [x] The server's static webhook binding continues to describe the exact provider
  instance and immutable transport inputs used for execution.
- [x] Consolidation cannot silently enable retries, redirects, proxies, or new
  destinations for an already qualified provider.
- [x] Both adapters pass common response-bound, timeout, SSRF, and error tests;
  intentional differences have explicit contract tests.
- [x] Actual qualification-contract changes receive an explicit version/migration
  treatment rather than reusing old qualification evidence.

## M09 Canonical route and permission metadata

Replace regex extraction from `api/mod.rs` with a structured Rust-owned route
declaration or registration mechanism. Derive router registration and exported
operation metadata from the same source. Permission assignments remain explicit
and reviewed; generation must never infer authority from handler names.

Acceptance criteria:

- [x] Runtime route registration, permission inventory, and SDK operation catalogs
  agree across supported feature configurations.
- [x] Nested routers, shared protocol routes, logical operation variants, and
  streaming endpoints have defined representations.
- [x] Adding an unclassified protected route fails validation and remains denied
  at runtime, including to an administrator.
- [x] Public route classification and HEAD behavior preserve existing contracts.
- [x] CI detects missing, extra, duplicate, or stale operation declarations without
  parsing Rust formatting or relying on one monolithic router file.
- [x] Existing catalog identities and client methods remain compatible.

## M10 Canonical wire contracts and generated models

Inventory duplicated request/response families across server, Rust client, UI,
Python, TypeScript, Go, and Java. Make the inventory the migration denominator.
Use Rust-owned API DTOs/schema as the canonical wire definition, with domain models
and trusted runtime identities kept separate. Start with quotas, then migrate the
remaining duplicated wire families in bounded slices.

Generate models and serializers where language tooling permits; retain ergonomic
helpers and streaming/workflow runtime logic as handwritten code. Cover deliberate
language-specific mappings with generated schemas and shared fixtures. M09 supplies
route identities but does not replace payload schemas.

Persisted additions to track during the inventory: `ChainState.history_retention`
and `WorkflowExecution.history_retention` share the optional `HistoryRetention`
marker. Older records default to absent. Workflow HTTP start/get/list/cancel
responses use `WorkflowExecutionDto`, which deliberately excludes the marker;
do not generate this internal lifecycle field into those SDK response models or
request authority. Keep persisted schemas and HTTP DTO schemas distinct. Other
wire families and exposure paths remain part of the full M10 inventory.

Acceptance criteria:

- [x] Every inventoried duplicated wire family has a canonical definition and
  checked consumers; unconverted families remain explicit outstanding work.
- [x] Generation is reproducible and CI rejects stale generated output.
- [x] Fixtures cover field defaults, optional versus nullable fields, enum variants,
  timestamps/durations, large integers, error envelopes, and unknown data policy.
- [x] Serde unit/tuple/struct enum shapes and SDK naming conventions remain stable.
- [x] The browser consumes the same relevant contracts as native SDKs.
- [x] Internal authority objects and credential-derived fields cannot become
  client-supplied authority through generated DTOs.
- [x] Existing native SDK suites and package checks pass for all five SDKs.
- [x] Documentation explains generation, handwritten extension points, and how to
  add an API field or operation without duplicating its wire definition.

## Validation gates

Run targeted regression tests during each increment. Before committing, run the
checks required by [AGENTS.md](../../AGENTS.md) from the repository root:

```bash
cargo fmt --all
cargo clippy --workspace --no-deps -- -D warnings
cargo test --workspace --lib --bins --tests
cargo check --all-targets
(cd ui && npm run lint && npm run build)
```

Also run the existing catalog and permission checks until M09 replaces them with
equivalent or stronger checks:

```bash
python3 scripts/sdk/platform_catalog.py --check
python3 scripts/ci/route_permissions.py
```

Default server features do not include the bus. Changes to bus handlers or
recovery require explicit bus-feature tests and compilation. Backend, SDK, and
provider changes require the corresponding CI feature combinations and integration
contracts. Include `cargo test -p acteon-aws --features full --lib --tests` for the
documented AWS parity check at final qualification, and any other affected provider
feature gates. Use `--lib --bins --tests` for ordinary Rust tests; reserve doctests
for CI or release validation as instructed by the repository.

For each increment, record exact commands, outcomes, backend prerequisites, and
remaining failures. An unavailable environment is an outstanding validation item,
not a passed test. Re-run broader checks after meaningful changes, not repeatedly
against an unchanged tree.

## Progress and handoff

Update the milestone tracker and this section whenever an increment changes
status. Record the implementation reference, tests, compatibility decisions, and
next concrete action. Keep baseline observations separate from implementation
evidence.

| Date | Increment | Evidence and next action |
| --- | --- | --- |
| 2026-12-02 | Planning | Structural review complete. Existing SDK catalog check passed with 237 logical operations; permission inventory check passed with 235 operations and 6 public contracts. First implementation action: reproduce failed reload preserving neither the old rules nor verdicts, then implement M01. |

### M01 validation evidence

The initial `cargo test -p acteon-gateway --test rule_reload` run reproduced four
failures: malformed YAML, a second-file parse failure, a missing/non-directory
path, and an unreadable directory discarded all or part of the original policy.
The successful replacement and empty-directory cases already passed.

The gateway now builds a replacement engine locally and installs it only after
loading succeeds. Manual HTTP reload and the watcher retain their shared gateway
method. The public rule guide documents failure retention and intentional empty
reload behavior.

Validation on December 2, 2026:

- `cargo test -p acteon-gateway --test rule_reload`: all 6 tests passed after the fix.
- `cargo test -p acteon-gateway --lib`: passed, including the new watcher failure test.
- `cargo test -p acteon-server --test api_tests rule_reload`: the HTTP failure/dispatch
  regression passed. The macOS linker emitted an unwind-table size warning.
- `cargo clippy -p acteon-gateway --lib --test rule_reload --no-deps -- -D warnings`:
  passed after removing unnecessary raw-string delimiters from the test fixture.
- `cargo fmt --all -- --check` and `git diff --check`: passed.

No commit has been created. The full workspace, frontend, and backend qualification
remain final goal gates; the checks above establish M01's local acceptance criteria.

### M02 validation evidence

Recovery initially advanced broker watermarks despite a rejecting schema. A second
HTTP regression reproduced the missing operator-visible failure reason. Both
paths now call `bus_delivery::deliver_approval` for current binding validation,
envelope construction, publication, and receipt CAS. The operation re-reads the
approval, fences stale preparation, and preserves the first durable receipt and
original decision metadata.

Permanent refusals persist as optional `delivery_error`; automatic recovery skips
blocked records until an explicit, freshly validated retry. Legacy rows deserialize
without that field. Transient failures remain recoverable. Publication with an
uncertain finalization returns HTTP 202 with the real receipt and last observed
Approving snapshot, instead of inventing an Approved record. Consumers must still
deduplicate by call ID. UI and all five SDKs expose the additive field and share
`clients/contract-fixtures/bus-approvals.json`. Java retains the previous view
constructor. Operational guidance documents 202, retry, and deduplication semantics.

Validation on December 2, 2026:

- `cargo test -p acteon-server --features bus --lib bus_ -- --quiet`: 14 passed,
  including controlled concurrent attempts, stale validation/preparation, transport
  failure, and before/after finalization-write failures.
- `cargo test -p acteon-server --features bus --test api_tests schema_rejected_bus_approval_cannot_escape_through_recovery`:
  passed; binding repair alone does not resume a blocked row, and explicit retry
  preserves the first operator identity.
- `cargo test -p acteon-server --features bus --test api_tests approval_http_reports_publication_without_inventing_finalization`:
  passed; actual HTTP 202 and receipt semantics verified for failed writes and
  lost acknowledgements.
- `cargo test -p acteon-server --features bus --lib --tests`: passed (347 library
  tests plus integration suites); 16 existing environment-dependent tests were
  ignored by their declarations. Those are not counted as passed qualification.
- `cargo clippy -p acteon-server --features bus --lib --no-deps -- -D warnings`:
  passed. `cargo check --all-targets` and
  `cargo check -p acteon-simulation --all-targets --features bus`: passed.
- `cargo test -p acteon-client --lib approval_delivery_contract`: passed.
- In `clients/python`, `/tmp/acteon-structural-python/bin/python -m pytest tests/test_bus.py -q`:
  46 passed. System Python 3.9 was too old; validation uses an isolated Python 3.11
  environment with the project's declared development dependencies.
- In `clients/nodejs`, `npm test -- src/bus.test.ts` and `npm run typecheck`:
  45 tests passed and type checking passed.
- In `clients/go`, `/opt/homebrew/bin/go test ./acteon -run 'Bus|ApprovalFixture'`:
  passed. Go was installed locally with Homebrew because no Go toolchain was present;
  changed Go files were formatted with `gofmt`.
- In `clients/java`, `JAVA_HOME=/opt/homebrew/opt/openjdk/libexec/openjdk.jdk/Contents/Home gradle test --tests com.acteon.client.BusTest --console=plain`:
  passed.
- In `ui`, `npm run lint`, `npm run build`, and
  `ACTEON_UI_TEST_PORT=5181 npx playwright test bus-approvals.spec.ts --project=chromium --project=mobile-chrome --reporter=line`:
  passed; both browser projects verify blocked delivery and 202 uncertainty.
- Catalog and permission checks still pass (237 logical operations, 235 routes,
  6 public contracts). Formatting and diff whitespace checks passed.

### M03 validation evidence

The real-router regression first failed because a create request with
`enabled: false` returned `enabled: true`. Creation now honors the optional field
and defaults to true when omitted. SDK create helpers and CLI/MCP adapters forward
it. Update models in every SDK include per-principal counters and label
replacement; explicit false and empty collections survive serialization. Unknown
or immutable update fields return 422 instead of silently succeeding.

The browser edit form now remounts with the selected policy, submits empty
label/description replacements, and forwards editable counter settings. It also
supports the actual custom-window and parameterized Degrade/Notify JSON shapes.
All five SDKs retain existing string accessors with codecs for `degrade:PROVIDER`,
`notify:TARGET`, and decimal custom-window seconds. This preserves native source
usage while repairing the wire shape. The quota guide, API reference, and client
examples describe the same defaults and representations.

Validation on December 2, 2026:

- `cargo test -p acteon-server --test api_tests quota_`: all 5 selected tests passed,
  including shared-fixture create/update/readback, custom-window/behavior cases,
  huge-window refusal, and credential-derived scope checks.
- `cargo test -p acteon-client --lib`: all 118 tests passed, including quota fixture
  codecs and the M02 approval fixture. `cargo test -p acteon-server --lib quota`:
  all 5 selected loader tests passed.
- `cargo clippy -p acteon-client -p acteon-server --lib --no-deps -- -D warnings`:
  passed. `cargo check --all-targets` and targeted CLI/MCP all-target checks passed.
- Full SDK suites passed: Node `npm test` (237 tests), Python
  `/tmp/acteon-structural-python/bin/python -m pytest -q` (293 tests and 16 subtests),
  Go `/opt/homebrew/bin/go test ./...`, and Java
  `JAVA_HOME=/opt/homebrew/opt/openjdk/libexec/openjdk.jdk/Contents/Home gradle test --console=plain`.
  Node `npm run typecheck` passed. Initial Java fixture equality needed comparison
  after JSON serialization to normalize IntNode versus LongNode, not a model change.
- UI `npm run lint` and `npm run build` passed.
  `ACTEON_UI_TEST_PORT=5181 npx playwright test quota-contract.spec.ts --project=chromium --project=mobile-chrome --reporter=line`:
  all 6 tests passed. Initial ambiguous text selectors were narrowed to the table.
- The server, Rust/Python/Node/Go/Java SDKs, and browser consume
  `clients/contract-fixtures/quotas.json`. Catalog/permission checks remain green.

A focused M03 refinement pass closed additional validation, schema, UI lifecycle,
and concurrency boundary gaps.
Updates can no longer persist a zero action limit or change `per_principal` into
an already occupied enforcement scope, and create requests reject misspelled or
unknown fields instead of silently accepting them. The canonical schema now marks
create requests as closed objects and advertises the real minimum of one for
`max_actions`. Tenant index admission and removal now use bounded versioned CAS
retries, so concurrent create/delete operations cannot overwrite another policy
ID or bypass duplicate and capacity checks. Policy updates also reapply against
the latest CAS version, preserving independent concurrent field changes. Canceling
quota creation unmounts the form, so reopening starts from defaults rather than
retaining abandoned values.

The follow-up persistence pass extracted canonical quota create, static upsert,
value-fenced delete, and tenant-index repair into one server-owned operation
module. Static reload and REST creation can now race without losing an index
entry. A duplicate static/API enforcement scope fails closed and removes the
tentative canonical row, while static deletion requires the reserved TOML
ownership label and REST deletion rechecks the caller's authority scope against
the exact row it atomically deletes.

The first three real-router regressions failed with HTTP 200/200/201 and now pass
with 400/409/422 respectively; concurrency regressions verify one winner among 16
duplicate creates, merged independent updates, and preservation of a new index
entry across deletion. All 13 selected quota tests pass
(`/tmp/acteon-m03-shared-quota-operations.log`), including concurrent static
reload/API creation and orphan-free conflict rejection. Schema freshness and
server Clippy pass (`/tmp/acteon-m03-refinement-schema.log` and
`/tmp/acteon-m03-shared-quota-clippy.log`). UI lint/build and all 8 quota browser
cases pass on desktop and mobile, including the new cancel/reopen regression
(`/tmp/acteon-m03-refinement-ui.log`). The 16-family wire inventory and whitespace
checks remain green. The shared-operation follow-up also passed all 332 server
library tests and the server all-target check
(`/tmp/acteon-m03-shared-quota-server-lib.log` and
`/tmp/acteon-m03-shared-quota-all-targets.log`). No further M03 implementation
action remains; future quota persistence changes should extend the shared
operation module rather than writing canonical rows or tenant indexes directly.

### M04 validation evidence

All 18 functional specs now run through `npm run test:functional`, on desktop and
mobile, in CI and locally. Shared deterministic API fixtures refuse unregistered
requests and page errors. Five screenshot capture scripts use a separate visual
configuration; `ui/e2e/README.md` documents the inventory and execution paths.
Request assertions now cover approval decisions, dispatch, circuit controls, and
rule reload. Existing quota and bus contracts remain part of the same gate.

The stronger tests reproduced a missing request body in the Rules UI: reload now
sends the configured directory and explains missing configuration locally. Stale
mobile skips and conditional data assertions were repaired. The only remaining
skip is the desktop sidebar collapse control on the mobile project.

Validation on December 2, 2026:

- UI `npm run lint` and `npm run build`: passed.
- `CI=1 ACTEON_UI_TEST_PORT=5184 npm run test:functional -- --reporter=line`:
  261 passed, 1 documented skip, in 3.6 minutes. This is the CI selection and worker
  configuration. Earlier runs exposed stale selectors and the missing reload body;
  the final run includes their fixes and added provider-control regressions.
- `npm run test:visual -- --list`: 31 capture tests across 5 scripts, selected only
  by the visual configuration. Captures were not executed or published.
- CI retains screenshots, traces, and the report on failure. Fixtures cannot send
  test mutations to an accidentally running local backend.

### M05 validation evidence

The pre-change HTTP barrier test failed because a paused provider prevented rule
management from completing. The server, static loaders, and background processor
now share `Arc<Gateway>` without an outer runtime lock. The separate rule owner
publishes immutable engines with ordered generations; directory IO/parsing runs
on the blocking pool. An older load cannot overwrite a newer successful reload or
toggle. A failed newer request publishes nothing. Dispatch and playground rule
lookups use the same retained snapshot, including LLM metadata and interval names.

Architecture documentation describes lock responsibilities, publication ordering,
and the Rust embedding migration (`Arc<Gateway>`, owned `rules()`, and retained
`rule_snapshot()`). The legacy `RuleWatcher::new` constructor remains an adapter;
it releases its outer lock before loading. Shared-runtime callers use `shared`.
HTTP payloads, persisted records, execution mediators, and current authority checks
are unchanged.

Validation on December 2, 2026:

- `cargo test -p acteon-server --features bus --test api_tests blocked_provider_does_not_block_rule_update_or_read`:
  passed, including actual HTTP file reload, toggle, and list while a provider is
  held at a barrier. The initial pre-change regression timed out.
- `cargo test -p acteon-gateway --test rule_concurrency -- --include-ignored --nocapture`:
  all 3 passed. Barriers cover concurrent file reload/toggle/failure ordering and
  in-flight LLM metadata/interval consistency. The explicitly requested measurement
  test passed separately from the ordinary suite.
- `cargo test -p acteon-gateway -p acteon-server --features acteon-server/bus --lib --bins --tests`:
  1,284 passed across 42 suites, 24 declared ignored. One ignored test is the
  measurement run above; environment-dependent tests remain final qualification
  items. Existing cancellation, credential revocation, execution mediation,
  recovery, qualification, and bus regressions passed.
- `cargo clippy -p acteon-gateway -p acteon-server --features acteon-server/bus --no-deps -- -D warnings`:
  passed. Targeted Clippy for `--test rule_concurrency` passed. An exploratory
  `--all-targets` Clippy run also enables pre-existing test-only lints and failed
  on unrelated legacy tests; it is not the repository's required Clippy command.
- `cargo check --all-targets`: passed, including migrated simulation callers.
  `cargo check -p acteon-simulation --all-targets --features bus` also passed.
  Formatting, diff whitespace, catalog (237), and permission inventory (235 plus
  6 public contracts) checks passed. The macOS linker still emits its pre-existing
  unwind-table size warning during server linking.

Reproducible synthetic contention measurement: 100 reloads per mode with a provider
held for 20 ms after its entry barrier. The legacy arm reconstructs the prior
outer read/write lock around the same runtime; the new arm uses the shared runtime
and asynchronous directory loader. Both parse the same empty YAML rule set. These
are local debug-build contention measurements, not a deployment latency SLA.

| Reload latency | Legacy outer lock | Shared runtime |
| --- | ---: | ---: |
| p50 | 22.192 ms | 0.195 ms |
| p95 | 22.520 ms | 0.345 ms |
| p99 | 23.628 ms | 2.082 ms |

### Current M06 work

Initial scan inventory confirms the following work families. This is an initial
implementation map, not yet a claim that all production scans are converted:

| Family | Current population / classification | Next boundary |
| --- | --- | --- |
| Chain discovery, cancellation, task projection, terminal audit/history | Repeated full Chain scans; periodic repair and startup | Shared bounded traversal plus durable outstanding-work discovery |
| Pending-chain pruning and definition GC | PendingChains, pinned definitions, and all chains; periodic maintenance | Bounded cursor progress with independent duties |
| Worker task indexes and handoffs | Task/workflow discovery; periodic repair | Pending work plus bounded missing-index repair |
| Workflow discovery and timers | Workflow records and due indexes; periodic repair/execution | Preserve due-time and cancellation checks while bounding discovery |
| Scheduled and recurring recovery | ScheduledAction / PendingRecurring; periodic repair or startup | Separate bounded migration from due-work processing |
| Approval notifications and bus delivery | Approval / BusApproval retained rows; periodic repair | Pending retry hints with bounded repair of missing hints |
| Stale tasks and retention | A2aTask, Chain, EventState; periodic maintenance | Record/page/time budgets, cancellation, and tenant fairness |
| Memory state/lock garbage collection | `state_factory` invokes full memory sweeps periodically | Incremental expiry traversal; count work even for live retained records |
| Execution listing | Tenant Chain full scan, filter, sort, then limit; foreground query | Ordered query index plus bounded filtered pagination |
| Cache synchronization and startup loaders | Templates, silences, intervals, quota/retention configuration | Classify startup versus recurring scans and enforce recurring budgets |

The existing `StateStore` page defaults sort a full scan. Memory inherited
those defaults at the start of M06. Redis/PostgreSQL/DynamoDB override paging, but returned-page size
alone does not establish a work bound: Redis/DynamoDB loops can skip arbitrary
expired entries, and index bootstrapping needs a separate bounded migration path.
The first implementation slice establishes explicit examined-record/cursor
contracts and backend conformance before wiring bounded recovery scheduling and
query indexes.

Initial M06 implementation evidence: a new expiry-run regression failed against
Memory's inherited full-scan page method. Memory now maintains per-kind ordered
key indexes under mutation guards, preserving concurrent live point reads. Pages
inspect at most the requested candidate count plus one index lookahead; expired
candidates consume the page and advance its cursor. Scope filters, deletion of a
cursor key, insertions before/after the cursor, CAS, counters, and compare/delete
are covered. `cargo test -p acteon-state-memory --lib` passes all 18 tests. The
backend and worker migration is still outstanding; this does not complete M06.
Docker was started for isolated qualification services. Owned, disposable containers:
`acteon-structural-redis` (127.0.0.1:16379), `acteon-structural-postgres`
(127.0.0.1:15432; local test database/user/password `acteon`), and
`acteon-structural-dynamodb` (127.0.0.1:18000; in-memory local database). Stop only
these task-owned containers after backend qualification; unrelated Docker data
must remain untouched.

The additive `scan_keys_page_bounded` / `scan_keys_by_kind_page_bounded` APIs return
examined-candidate and logical backend-request counts. Their default explicitly
refuses unsupported stores; it cannot silently invoke the full-scan default.
`FaultStore` forwards both ordinary and bounded paging. Memory implements the
bounded contract with zero backend requests. PostgreSQL uses binary key indexes
and candidate limits before expiry filtering. DynamoDB uses one limited Query or
Scan per bounded call, preserving its opaque cross-scope continuation. Its legacy
scoped method retains fill-to-limit behavior through a compatibility loop.

- Memory: `cargo test -p acteon-state-memory --lib`, 18 passed, including shared
  bounded conformance. Targeted state/memory Clippy passed before the later backend
  additions; the combined backend lint is being rerun.
- PostgreSQL: `DATABASE_URL=postgres://acteon:acteon@127.0.0.1:15432/acteon cargo test -p acteon-state-postgres --features integration --lib`,
  6 passed against the isolated live service, including bounded conformance and
  retained expired rows. Added binary-order indexes are additive migrations.
- DynamoDB: `AWS_ACCESS_KEY_ID=local AWS_SECRET_ACCESS_KEY=local AWS_REGION=us-east-1 DYNAMODB_ENDPOINT=http://127.0.0.1:18000 cargo test -p acteon-state-dynamodb --features integration --lib`,
  11 passed against the isolated local service, including bounded conformance,
  TTL work accounting, and existing lock/CAS contracts. Credentials are dummy local
  test values.

Redis now advances one discovery scan per migration page, fences build generations,
and publishes the legacy completion marker only after discovery ends. Native reads
check index readiness again and prune absent hints atomically with value reads.
A lost partial index restarts discovery; a concurrent legacy reader can complete
its own backfill without causing a partial index to be accepted. Native pages use
at most the candidate limit plus lookahead and two backend API operations.
Migration pages are empty, resumable, and separately identified: Redis `SCAN COUNT`
is a work hint, so migration candidate count is reported rather than falsely
claimed to be a strict limit. See [Redis SCAN semantics](https://redis.io/docs/latest/commands/scan/).
Recovery must bound page count and time as well as charge actual examined work.

The combined live backend run passed all 48 tests (memory 18, PostgreSQL 6, Redis
13, DynamoDB 11), with no ignored tests:

```bash
DATABASE_URL=postgres://acteon:acteon@127.0.0.1:15432/acteon \
REDIS_URL=redis://127.0.0.1:16379 \
AWS_ACCESS_KEY_ID=local AWS_SECRET_ACCESS_KEY=local AWS_REGION=us-east-1 \
DYNAMODB_ENDPOINT=http://127.0.0.1:18000 \
cargo test -p acteon-state-memory -p acteon-state-postgres \
  -p acteon-state-redis -p acteon-state-dynamodb \
  --features acteon-state-postgres/integration,acteon-state-redis/integration,acteon-state-dynamodb/integration --lib
```

`cargo clippy -p acteon-state -p acteon-state-memory -p acteon-state-postgres -p acteon-state-redis -p acteon-state-dynamodb --no-deps -- -D warnings`
also passed. The new backend contracts cover scope/prefix isolation, cursor progress,
missing indexes, legacy compatibility, expired candidates, and work counters.

Next: implement fair recovery budgets/checkpoints and durable pending-work/query
indexes. `Gateway::persist_chain_state` is the central chain persistence boundary;
new hint writes must tolerate partial failure and stale acknowledgements, with a
bounded canonical sweep repairing omissions. Factor each existing repair duty into
an operation for one canonical record so one scan can serve independent repairs.
Keep persisted execution/cancellation/authority fences authoritative. Full-scale
1k/10k/100k measurement remains outstanding.

### M06 first consumer migration (in progress)

`acteon_state::scan` now owns cooperative traversal budgets. `ScanProgress` retains
opaque continuation tokens and unprocessed page rows across ticks. `ScanTick`
bounds admitted records, examined candidates, page requests, and elapsed discovery
time. Empty nonterminal pages continue within those budgets; Redis migration
overshoot is charged rather than hidden. Cancellation or timeout during a page read
leaves the previous cursor intact. Restart explicitly begins a new traversal.
Callers treat buffered rows as hints and revalidate current canonical state before
effects. An admission deadline does not abort an already admitted delivery.

- Five traversal tests pass: partial-page continuation, empty migration pages,
  migration overshoot, cancelled/failed/stalled reads, and a smaller subsequent
  record budget retaining unprocessed rows.
- Bus periodic recovery uses `BusApprovalReconciler::tick`; the explicit whole-store
  `run_once` maintenance facade remains compatible. The server supplies a shutdown
  token, drains an admitted delivery, and retains uncertain work if its existing
  shutdown timeout expires. Eleven bus tests pass, including bounded traversal of
  retained history, cancellation during delivery, retained page continuation,
  canonical identity checks, and the M02 schema/CAS/receipt regressions.
- Agent recovery uses scoped bounded reads and a bounded rotation through configured
  tenants. Scope rotation advances on failure as well as success. It retains partial
  pages when execution slots fill and checks current authority before scheduling;
  executor admission remains authoritative. New host settings are `scan_max_pages`
  and `scan_time_budget_ms`; `scan_batch_size` now caps total per-tick candidate work
  across scopes. Defaults are provisional pending the required scale measurements.
- The real-binary agent HTTP suite passed 20 tests, including a new multi-page
  retained-acceptance test; ten Redis cases were initially ignored by that command.
  An explicit live Redis run passed nine and exposed a startup-delay failure in the
  uncertain-delivery test. A focused rerun reproduced it: only one of four allowed
  pages was used per tick during empty migration traversal. The scheduler now shares
  the full page budget across scopes. The focused uncertainty test then passed
  within its original timeout, and the combined real-binary run passed **all 30
  tests, zero ignored**, including all ten live Redis cases:
  `ACTEON_GOVERNANCE_REDIS_URL=redis://127.0.0.1:16379 cargo test -p acteon-server --features bus --test agent_services_http -- --include-ignored`.
  Evidence: `/tmp/acteon-m06-agent-all.log`. Tenant-rotation unit coverage also passed.

This slice does **not** satisfy all M06 criteria. Bus discovery still traverses
canonical history and needs a fair pending-work index. Agent discovery also needs
an outstanding-work index. Other periodic families, coordinated chain repair,
bounded query indexes, durable repair hints, operational metrics/measurements,
and final backend qualification remain open. Targeted state/server Clippy with
the bus feature passed after the page-budget adjustment. Rust format and diff
whitespace checks passed. Evidence: `/tmp/acteon-m06-consumers-clippy.log`,
`/tmp/acteon-m06-scan-tests.log`, `/tmp/acteon-m06-bus-recovery.log`.

### M06 coordinated chain repair (in progress)

`execution/recovery.rs` now defines the shared canonical record operations for
discovery, parent cancellation, cancellation handoff, task projection, terminal
audit, and terminal history. Existing public maintenance sweep methods call those
same operations. Periodic cleanup uses one bounded canonical traversal for all six
duties and a separate bounded pending-hint pruning traversal. Each duty reloads
current state and retains the existing distributed lock, lease, CAS, receipt, and
execution authority behavior. A failed duty does not suppress another duty on
the same record or processing of the rest of the page.

Task projection now has a checked internal operation. Foreground chain writes
retain their best-effort wrapper; repair callers receive projection errors instead
of confusing an error with an unchanged projection. The public maintenance sweep
keeps its Rust signature but can now return that previously swallowed error.
This distinction is required before acknowledging durable repair hints.

Background shutdown now signals cooperative scans while allowing an admitted
repair to finish. The main server retains and drains the processor task under its
existing shutdown timeout. `[background.recovery]` configures record/page/page-size
and time budgets for chain repair and bus approval discovery; defaults remain
provisional until scale measurement. Rust embeddings adding explicit full literals
for `BackgroundConfig`, `BusReconcilerConfig`, or `AgentServiceDriverConfig` must
provide the new budget fields or use `..Default::default()`.

Validation so far:

- Gateway regression run: **693 passed, 8 ignored, 25 suites** using
  `cargo test -p acteon-gateway --lib --bins --tests`. Ignored cases are not counted
  as validated by this command. Evidence: `/tmp/acteon-m06-gateway-regressions.log`.
- Latest focused chain-recovery run: **6 passed**, including bounded multi-tick
  discovery, continued progress after a record failure, same-record history repair
  despite a broken task projection, and shutdown while a record is paused.
  Evidence: `/tmp/acteon-m06-chain-final-tests.log`.
- `cargo check --all-targets` and targeted state/gateway/server Clippy with bus
  passed. Evidence: `/tmp/acteon-m06-all-targets.log` and
  `/tmp/acteon-m06-consumers-clippy.log`.
- Bus-enabled server regression run: **598 passed, 16 ignored, 17 suites**, using
  `cargo test -p acteon-server --features bus --lib --bins --tests`. The ten Redis
  agent HTTP cases had already passed explicitly in the combined 30-test run;
  the other ignored cases remain outside this slice's evidence. Evidence:
  `/tmp/acteon-m06-server-regressions.log`.

Remaining constraints: the coordinated traversal still visits retained canonical
history. The ticket fast path below now supplies tenant rotation; the slower
bounded canonical sweep remains necessary to recover ticket/index write gaps.
Nested child discovery, terminal history TTL
updates, pinned-definition GC, other periodic families, and execution queries still
contain full scans. No M06 acceptance checkbox is marked complete by this slice.

### M06 durable repair ticket primitive (in progress)

`acteon_state::repair::RepairQueue` provides immutable UUID tickets scoped to a
canonical record and its observed revision. Each mutation gets a new identity;
acknowledgement uses the loaded ticket's storage revision and cannot remove a
later generation even if a deleted key's revision would restart at one. Workers
must reload canonical state and use existing authority/transition protocols.
Ticket creation follows the canonical write; canonical repair remains necessary
for the crash gap. The caller supplies the clock timestamp for backlog lag.

A dedicated scope catalog supports scoped native queries and tenant rotation,
including DynamoDB Query rather than whole-table Scan on the normal path. Catalog
registration deterministically repairs a corrupt value. Empty scopes can be
retired: producers register after ticket creation, and retirement checks again
after deleting the catalog record. Fault-controlled tests cover concurrent
enqueue on both sides of the deletion, including catalog deletion/recreation ABA.
A bounded ticket audit restores lost scope records and refreshes ticket indexes
through a same-value CAS; stale acknowledgements are fenced by that revision.

Shared backend conformance now checks ticket generation/acknowledgement isolation,
cross-scope refusal, stale revisions, corrupt ticket refusal, catalog repair, and
empty-scope retirement/re-registration. Memory fault injection covers a ticket
write whose acknowledgement is lost, an acknowledgement whose response is lost,
and a newer ticket surviving replay of the old acknowledgement. The prior combined
live backend run passed **52 library tests, zero ignored** (memory 19,
PostgreSQL 6, Redis 16, DynamoDB 11). The latest retirement extension passed
**57 tests, zero ignored**: 53 library tests (memory 20, PostgreSQL 6, Redis 16,
DynamoDB 11), plus four existing memory barrier/lock integration tests. Evidence:
`/tmp/acteon-m06-repair-backends-final.log`. State/gateway/server-bus Clippy passed
in `/tmp/acteon-m06-pending-clippy.log`.

Redis now distinguishes derived hint reads from authoritative bounded scans. Fast
hint reads use maintained indexes immediately and do not bootstrap the whole
keyspace. They must never be used to infer canonical absence. Strong ticket audit
pages independently repair missing hint indexes. A regression exposed an old
completion marker incorrectly blessing a deleted/recreated partial index; both
bounded and legacy index bootstrap now use the same generation/sentinel checks.
The reproducer failed before the fix and passed afterward. Pool-size-one coverage
also verifies bootstrap does not retain a connection while acquiring another.
Evidence: `/tmp/acteon-m06-redis-generation-red.log`,
`/tmp/acteon-m06-repair-hint-redis.log`.

`persist_chain_state` now enqueues after the successful canonical mutation. A
ticket failure is reported and recovered by the canonical sweep without falsely
reporting that the committed mutation failed. `BackgroundJob::PendingRepairs`
defaults to five seconds (`[background.recovery].interval_ms`), rotates scopes,
and shares record/page/time limits across their work. Empty-scope cleanup removes
its in-memory cursor too. Cancellation stops admissions while an admitted repair
finishes. A leased cancellation notification is unfinished work and cannot ACK
its ticket. These operational defaults remain provisional until measurement.

The focused gateway run passed **19 tests, zero ignored**: nine chain recovery,
three cancellation handoff, and seven worker-time tests. New cases cover a large
tenant followed by a small tenant, canonical write followed by failed ticket
creation, failed catalog registration with an independently failing canonical
repair, and a leased notification retained until delivery completes. Evidence:
`/tmp/acteon-m06-pending-tests.log`. Broader gateway/server qualification is being
rerun together with the additional periodic worker migration below.

Next: migrate the remaining periodic families and nested repair scans, reuse
pending work where appropriate, and implement bounded execution queries. Do not
claim normal repair cost is independent of history until these consumers and
the 1k/10k/100k measurements are complete. M06 remains in progress.

### M06 approval, task, and scheduled discovery (in progress)

Approval notification recovery, stale-task recovery, terminal-task audit repair,
and scheduled-action discovery repair now each retain bounded traversal progress
under `BackgroundConfig::recovery_budget`. Cancellation interrupts discovery;
started domain operations finish through their existing protocols. These are
bounded canonical sweeps, not yet pending-only work queues, so complete traversal
latency still grows with retained records.

Approval retry reserves channel capacity before consuming a discovery row and
limits that wait to the same admission deadline. This prevents both an indefinitely
blocked cleanup and repeatedly skipping an unsent row when the channel fills.
Buffered discovery reloads the current approval before checking status, expiry,
notification state, and scoped identity. Channel admission timeout is reported
separately from page/record exhaustion. Shutdown does not delete pending approvals.

Task audit recovery now calls one canonical-key repair operation, reloads the
record, validates its identity, and uses the existing stable audit receipt.
Individual audit failures do not suppress later records in a turn. Stale tasks
still use `fail_if_stale` and its fresh CAS liveness check. Scheduled discovery
repair similarly reloads current canonical records, validates scope, and continues
past a failed hint write. Due delivery retains its existing lease/admission path.

Red/green evidence:

- Approval budget regression initially processed 12 rows with a three-record
  budget; the bounded version processes three per turn and visits all 12.
  `/tmp/acteon-m06-approval-budget-red.log`.
- Stale-task budget regression initially failed all 12 tasks in one turn;
  the bounded version fails three per turn through the existing task engine.
  `/tmp/acteon-m06-stale-budget-red.log`.
- Scheduled repair initially stopped at the first failed write. The bounded
  version continues its other two admitted repairs and returns to the failed
  record on the next traversal. `/tmp/acteon-m06-scheduled-budget-red.log`.
- The focused approval/task run passed 12 worker-time tests and three terminal
  audit tests, including full-channel deadlines, shutdown, buffered-row refresh,
  multi-turn bounds, and stable receipt recovery after an outage.
  `/tmp/acteon-m06-task-workers.log`. The existing task audit outage unit test
  also passed: `/tmp/acteon-m06-task-audit-unit.log`.

The latest focused run passed **28 tests, zero ignored** (13 durable scheduling,
12 worker-time, three terminal audit): `/tmp/acteon-m06-periodic-workers.log`.
Gateway/server-bus Clippy passed: `/tmp/acteon-m06-periodic-clippy.log`.

The combined gateway/server and all-target qualification attempts hit filesystem
exhaustion before tests could execute: the server linker reported `errno=28`, and
all-target metadata writes also failed. These are not passes. Acteon's generated
debug artifacts occupied about 202 GiB, including 120 GiB of incremental cache.
Only that generated incremental cache was removed; source, unrelated files, and
the separately running project build were preserved. Incremental compilation was
disabled for the rerun to limit cache growth.
Evidence for the failed attempts: `/tmp/acteon-m06-pending-periodic-regressions.log`
and `/tmp/acteon-m06-pending-periodic-all-targets.log`.

The rerun passed **1,303 tests, zero failures**, with 24 explicit opt-in cases
ignored (gateway: 705 passed/8 ignored; server-bus: 598 passed/16 ignored), and
all-target compilation passed. Commands were
`CARGO_INCREMENTAL=0 cargo test -p acteon-gateway -p acteon-server --features acteon-server/bus --lib --bins --tests`
and `CARGO_INCREMENTAL=0 cargo check --all-targets`. Evidence:
`/tmp/acteon-m06-pending-periodic-regressions-final.log`,
`/tmp/acteon-m06-pending-periodic-all-targets-final.log`.

The already-built opt-in gateway runtime/input/authorization and server
cutover/authentication/preparation binaries then passed **12 live backend tests**
against the isolated PostgreSQL and Redis services. The separate federation case
initially lacked Python's `a2a` module; installing CI's pinned `a2a-sdk==1.2.2`
in the task-owned Python environment and setting `ACTEON_A2A_PYTHON` made it pass.
Evidence: `/tmp/acteon-m06-other-live-contracts.log`,
`/tmp/acteon-m06-federation-live-final.log`. The separate live agent check exposed
the cold-discovery issue below; it was not counted as a pass.

Remaining periodic families, nested scans, pending-only indexes, execution
queries, metrics, and scale measurements remain required for M06.

Next concrete M06 sequence:

1. Bound nested cancellation discovery and terminal-history retention, then
   pinned-definition GC. Missing child indexes must never authorize duplicate
   child admission; a repair ticket cannot be acknowledged merely because a
   notification lease or a descendant cascade is still pending.
2. Migrate remaining recurring/configuration/retention, push/replay/timeline,
   and memory-expiry work from the scan inventory. Distinguish bounded discovery
   from currently unbounded due-index result lists and channel sends. Stage
   configuration snapshots until a complete validated traversal is available.
3. Extend outstanding-work scheduling to the remaining domains, preserving each
   canonical commit boundary and independently repairing ticket/index write gaps.
   Implement ordered execution query indexes and bounded filtered pagination.
4. Finish metrics and 1k/10k/100k measurements, count domain/index/ACK operations
   separately from page-discovery requests, qualify all four backends and affected
   authority scenarios, and select operational defaults from that evidence.

### M06 agent hint discovery and independent audit (in progress)

Live Redis qualification reproduced an agent uncertainty test timeout both in
the ten-test run and in isolation, without changing its 15-second deadline. A
four-record driver budget also limited each cold Redis `SCAN` to a tiny work hint;
scoped index bootstrap had to traverse the shared keyspace before newly written
acceptances could be discovered. Evidence:
`/tmp/acteon-m06-agent-live-final.log`,
`/tmp/acteon-m06-agent-timeout-isolated.log`.

The driver now uses maintained acceptance hints for normal discovery. An
independent canonical audit receives a complete bounded turn every
`scan_audit_interval_ms` (default 5000, valid range 50–60000). Both modes retain
their own opaque cursors and scope rotation and share the same configured
per-turn budget. There is always a hint turn after an audit, even if the audit
overruns its cadence. The canonical audit remains mandatory to recover lost hint
indexes; a missing hint is not authoritative absence. Selection still observes
current authority, and `resume` retains the existing effect admission checks.

The final live run passed **31 tests, zero ignored** in 9.09 seconds, including
the formerly timing-out uncertainty case with its original deadline. The new
index-loss test deletes only its own Redis prefix's derived acceptance index,
restarts the real server, and requires canonical audit recovery and one completed
effect across another restart. Evidence: `/tmp/acteon-m06-agent-hints-final.log`.
The command was `CARGO_INCREMENTAL=0 ACTEON_GOVERNANCE_REDIS_URL=redis://127.0.0.1:16379 cargo test -p acteon-server --features bus --test agent_services_http -- --include-ignored`.
Unit coverage also checks independent mode progress, starvation prevention, and
legacy configuration defaults. Server Clippy passed in
`/tmp/acteon-m06-agent-hints-clippy.log`. The post-change server-bus regression
suite passed **600 tests, 17 explicit opt-in cases ignored**, and all-target
compilation also passed; evidence is
`/tmp/acteon-m06-server-hints-regressions.log` and
`/tmp/acteon-m06-agent-hints-all-targets.log`. Pending-only agent work and scale
measurements are still required; faster discovery alone does not complete M06.

### M06 coordinated worker-queue and workflow repair (in progress)

Cleanup now shares one bounded canonical worker-task traversal for index repair
and terminal result handoffs, instead of scanning that population twice. Pending
and legacy leased index pruning have separate bounded cursors. Workflow discovery
also retains a bounded cursor and calls the same canonical-key repair as the
explicit full-maintenance facade. It still reloads under its workflow lock,
releases that lock before follow-up delivery, and acknowledges only the exact
terminal revision that supplied those effects.

Each record repair reloads current state; handoff claim/renewal/acknowledgement,
encryption, context verification, and receiver CAS protocols remain unchanged.
An index failure does not suppress that record's handoff, and failures in one
population do not suppress the other bounded traversals. Shutdown completes an
admitted repair and stops before another record. Public
`reconcile_worker_task_indexes`, `reconcile_worker_handoffs`, and
`reconcile_workflow_discovery` remain full-maintenance facades using these shared
record operations. Terminal index cleanup retains its existing best-effort
behavior, backed by the independent bounded stale-index pruning pass.

New red tests demonstrated eight queue repairs despite a three-record budget
with one failed write, and nine workflow continuation repairs despite a budget
of three. Evidence: `/tmp/acteon-m06-worker-budget-red.log`,
`/tmp/acteon-m06-workflow-budget-red.log`. The final focused run passed **66 tests,
zero ignored** (16 queue recovery, 17 handoff, 13 durable scheduling, 12 worker-time,
eight workflow-context contracts). Added coverage also checks bounded deletion
across both stale index families and shutdown while a repair is paused. Evidence:
`/tmp/acteon-m06-worker-workflow-tests-final.log`. Gateway Clippy passed in
`/tmp/acteon-m06-worker-workflow-clippy.log`. Full gateway tests and all-target
compilation also passed after this slice. Commands:
`CARGO_INCREMENTAL=0 cargo test -p acteon-gateway --lib --bins --tests` and
`CARGO_INCREMENTAL=0 cargo check --all-targets`; evidence:
`/tmp/acteon-m06-worker-workflow-gateway.log`,
`/tmp/acteon-m06-worker-workflow-all-targets.log`.

These remain bounded canonical audits. Pending-only work indexes, nested child
and follow-up traversal, retention/GC, remaining periodic families, execution
query indexes, and measurements remain outstanding. M06 is not complete.

### M06 nested cancellation admission (in progress)

The shared parent-cancellation repair previously called the public recursive
`cancel_chain` operation. A regression with nine descendants, missing cached
parent links, and a one-record budget cancelled all nine in its first turn
(`/tmp/acteon-m06-nested-cancellation-red.log`). Recovery now uses the same
single-chain transition, authority fence, and durable notification handoff with
the synchronous descendant walk disabled. Each descendant's canonical reverse
relation is independently checked in later bounded visits. The public operation
retains its immediate cascade and reverse-relation discovery.

Regressions cover one descendant per admitted record, reverse traversal order,
and a worker restart that loses process-local cursors. Existing child-admission
and cancellation-handoff contracts also pass
(`/tmp/acteon-m06-nested-cancellation-green.log`). This removes the recursive
population walk from periodic parent-cancellation repair. It does not establish
pending-only cascade discovery, a durable descendant-completion receipt, or a
latency guarantee before terminal parent expiry. Those remain required design
work alongside bounded terminal-history retention and pinned-definition GC.

### M06 history-counter retention guard (in progress)

Before changing history-retention traversal, a regression confirmed that replaying
an older terminal receipt with retention enabled could reset the sequence counter
to that receipt's event ID. A subsequent append then overwrote an already
acknowledged newer event (`/tmp/acteon-m06-history-counter-red.log`). Both history
append paths now retain the counter through a bounded CAS retry, preserving the
greater of its current value and the receipted sequence. A competing allocation
invalidates the retention CAS and is reread; retention never deliberately moves
an existing counter backward.

Focused checks cover terminal receipt replay, a concurrent append paused at the
counter retention write, lost receipt acknowledgements, bounded descendant
cancellation/restart, public child admission, cancellation handoffs, and durable
executions: 38 tests passed, none ignored
(`/tmp/acteon-m06-nested-history-tests.log`). Gateway Clippy with the repository's
`--no-deps -- -D warnings` invocation passed
(`/tmp/acteon-m06-nested-history-clippy.log`). An additional all-targets Clippy
attempt reported lint failures in test code and is not a passing gate
(`/tmp/acteon-m06-nested-cancellation-clippy.log`).

History event retention still scans and rewrites the full execution history.
Its replacement needs a durable bounded cursor and absolute expiration policy,
with progress surviving canonical execution expiry. Old retention work must not
rewrite newer event values or expire a reset execution's newer events/counter.
The counter guard is a prerequisite correctness fix, not completion of bounded
history retention or M06.

Broader validation of this slice: gateway `--lib --bins --tests` passed **713
tests, with 8 explicitly ignored**, across 25 suites
(`/tmp/acteon-m06-nested-history-gateway.log`); `cargo check --all-targets` passed
(`/tmp/acteon-m06-nested-history-all-targets.log`). Three live Redis/PostgreSQL
agent-runtime recovery and continuation cases passed separately, with no ignored
cases (`/tmp/acteon-m06-nested-history-authority.log`). The shared counter
conformance test now verifies that an increment invalidates a stale retention CAS
and remains valid after a successful retention CAS. All four backend store and
lock conformance suites passed with integration features enabled: **8 passed,
0 ignored**, against Memory and the isolated Redis/PostgreSQL/DynamoDB services
(`/tmp/acteon-m06-history-counter-backends-integration.log`). Preliminary commands
without integration features did not exercise the external stores and are not
counted as backend qualification. Formatting and diff whitespace checks passed.

### M06 bounded retention policies and records (in progress)

Tracing history cleanup exposed a second canonical-expiry path: the configured
retention reaper can delete terminal chains independently of their native TTL.
Its policy, chain, and event traversals were unbounded, and event deletion used
the scan payload with an unconditional delete. The new regression suite failed
on all three initial cases: a three-record budget deleted all nine records,
partial policy traversal was not staged, and event deletion had no version fence
(`/tmp/acteon-m06-retention-red.log`).

The reaper now retains independent bounded cursors for policies, chains, and
events. A complete validated policy traversal publishes its staged snapshot;
malformed or conflicting snapshots do not publish. Each admitted row reloads its
source policy and current versioned record. Both record families use conditional
deletion, retain receipt-owned chains, and keep existing retention cutoff
semantics. Per-record errors do not suppress other records or the other family.
Shutdown finishes an admitted record, then stops new admissions and skips starting
pinned-definition GC. Oversized duration values are retained rather than wrapping
into a destructive cutoff. Existing policy records whose storage ID differs from
their payload ID remain supported; discovery retains their actual canonical key.

A second regression demonstrated that version-only deletion still removed a new
event after delete/recreate restarted its revision
(`/tmp/acteon-m06-retention-aba-red.log`). Retention now uses the additive
`StateStore::compare_and_delete_value` primitive, which atomically compares both
the observed version and raw stored value. All four stores share their existing
conditional-delete implementation with this optional value predicate; existing
version-only callers remain supported. Fault injection and the borrowed store
adapter forward the new operation. Custom stores explicitly report unsupported
until they implement its atomic predicate, rather than using an unsafe fallback.
DynamoDB performs a consistent point read to preserve the exact string/numeric
attribute representation, followed by conditional deletion; the read itself
cannot authorize a delete. This costs at most two logical requests before SDK
retries. All four backend library suites passed **53 tests, 0 ignored** with
integration features enabled (`/tmp/acteon-m06-value-delete-backends.log`). Shared
conformance covers recreated revisions, mismatched values, concurrent updates,
numeric and empty values, expiry, and tenant isolation.

Regression coverage includes bounded deletion progress, policy staging/restart,
invalid-snapshot recovery, policy holds during an incomplete refresh, event
reopening during deletion, failure isolation, shutdown, and duration overflow.
These bounds apply to policy/record traversal, **not** to the subsequent full
pinned-definition GC. The scans still traverse canonical populations and do not
satisfy the pending-only repair or scale-measurement criteria. M06 remains open.

The history-retention protocol must account for **both** native terminal TTL and
policy deletion. Merely recording a cursor after appending a terminal event is
insufficient: a crash before that cursor write followed by canonical expiry can
leave older history without discoverable cleanup work. The next implementation
must establish durable cleanup intent before either irreversible expiry path,
retain it through canonical deletion, fence reset/reopened execution generations,
and preserve sequence bounds for newer appends. Workflow terminal retention and
the public history append path must share the resulting contract.

Validation of the final retention slice: gateway `--lib --bins --tests` passed
**722 tests with 8 explicitly ignored**, across 26 suites
(`/tmp/acteon-m06-retention-value-gateway.log`). The three live Redis/PostgreSQL
agent-runtime cases and four authorization/input-challenge cases passed separately:
**7 passed, 0 ignored** (`/tmp/acteon-m06-retention-value-authority.log`). The
expanded Redis legacy-string/shadow deletion test passed
(`/tmp/acteon-m06-value-delete-redis-legacy.log`). Clippy passed for the gateway,
state interface, and all four backends
(`/tmp/acteon-m06-value-delete-final-clippy.log`), and `cargo check --all-targets`
passed (`/tmp/acteon-m06-retention-value-all-targets.log`). Formatting and diff
whitespace checks passed. These are affected-slice gates; the final workspace,
frontend, SDK, and full AWS validation remains part of goal completion.

### M06 bounded due indexes and scheduled delivery (in progress)

History cleanup needs due-work scheduling as well as durable intent: repeatedly
scanning all unexpired cleanup records would make normal cost follow retained
terminal history again. The existing timeout and chain-ready interfaces returned
entire due lists. The additive `scan_due_page_bounded` interface now bounds reads
for both indexes on all four backends and exposes candidate/request accounting.
The old full-list interfaces remain available for explicit maintenance and
unmigrated consumers; unsupported custom stores do not silently fall back to them.

Memory uses ordered `(deadline, key)` pairs and reverse key lookup, removing the
old full-index walk on reschedule/removal. PostgreSQL uses composite binary-order
deadline/key indexes; migration creates their replacements before retiring the
superseded single-column indexes. A live migration test preserves existing
entries and verifies an ordered index plan without a sort. DynamoDB issues one
limited native Query, with numeric filtering for legacy negative timestamps.
Redis issues one bounded Lua request against its existing sorted set. Its cursor
keeps the first unreturned member as a witness; deletion/rescheduling of that
witness revisits the deadline bucket, allowing duplicates without dropping
remaining stable hints. Cursor context binds the index and fixed horizon;
insertions behind a cursor appear on the next traversal.

Scheduled delivery now consumes bounded due pages and reserves channel capacity
before claiming a record. The prior behavior delivered all nine records despite
a three-record budget (`/tmp/acteon-m06-scheduled-due-red.log`). Regressions now
cover three-per-turn progress, a fixed horizon across clock advancement, bounded
channel backpressure without leasing unsent rows, and shutdown during a capacity
wait. Its existing CAS lease and canonical due-time checks remain in place.
Discovery completion can be observed after the last row without reserving another
channel slot. Focused scheduled/worker-time validation passed **28 tests, 0 ignored**
(`/tmp/acteon-m06-scheduled-due-tests-final.log`).

This is a scheduling prerequisite, not completed history cleanup. Durable
write-ahead history-retention intent, its producer/cleanup lifecycle, and other due
consumers remain required. DynamoDB mutation bounds are addressed by the follow-up
below.
The history path must not be called bounded while any of those nested mutation
or cleanup scans remain. Pending-only scheduling, tenant fairness, resource
measurements, and final operational defaults also remain open.

The live PostgreSQL recovery gate exposed a migration failure with long configured
prefixes (`/tmp/acteon-m06-due-authority.log`): PostgreSQL's 63-byte identifier
truncation made an old index name resolve to a table. Generated long index names
now use stable UUID-derived identifiers. Legacy retirement checks the catalog for
an actual index on the expected table, then quotes the catalog schema/name.
Short identifiers remain unchanged. A regression creates a long-prefix store,
persists rows and both due hints, reruns migration, and checks all five distinct
indexes and retained data. PostgreSQL passed **9 tests, 0 ignored**
(`/tmp/acteon-m06-due-postgres-migration.log`). The live recovery and challenge
gate then passed **7 tests, 0 ignored**
(`/tmp/acteon-m06-due-authority-fixed.log`). Gateway validation for this scheduler
slice passed **725 tests with 8 explicitly ignored**, across 26 suites
(`/tmp/acteon-m06-due-gateway.log`); the state scan-budget suite passed **8 tests**
(`/tmp/acteon-m06-due-state-tests.log`).

### M06 bounded DynamoDB due-index mutations (in progress)

Reindexing and removal no longer Query the whole time-index partition. Each key
has a generation-fenced pointer; a transaction writes its replacement and new
hint and removes its known predecessor atomically. Five bounded consistent-read /
transaction attempts replace the old unbounded cleanup loop. A lost transaction
response can leave uncertainty about success, but cannot expose a partially
deleted hint set. Exhausted contention returns an error for canonical recovery
or the caller to retry.

Existing timestamp/key rows remain readable without an eager migration. Bounded
pages fetch pointer metadata in consistent batches of up to 100 keys, suppress
superseded hints, and conditionally delete them using their observed generation.
Cleanup cannot erase a replacement reusing the same timestamp/key. A page now
costs at most `1 + ceil(limit / 100) + limit` logical requests on DynamoDB; the
shared conformance bound and architecture documentation reflect that cost rather
than continuing to claim one request. Candidate limits and opaque fixed-horizon
cursors are unchanged. Unprocessed pointer batches fail without advancing the
cursor. Old full-list methods explicitly traverse the bounded primitive and
remain unbounded compatibility operations.

Removal retains pointer tombstones to suppress unknown legacy duplicates; there
is no automatic tombstone retirement yet. All writers of a prefix must upgrade
together because pointer-unaware binaries can invalidate this protocol. This
persisted-format compatibility and mixed-writer limitation is documented in
`docs/book/backends/dynamodb.md`, along with batch/transaction IAM requirements.
This is a local implementation; no production migration has been performed.

Four new live DynamoDB scenarios cover stale replacement/removal transactions,
delete/recreate generations, cleanup after legacy adoption and deadline reuse,
bounded legacy pruning with restart, and concurrent writers leaving one hint.
The DynamoDB suite passed **15 tests, 0 ignored**
(`/tmp/acteon-m06-due-dynamo-races.log`). Required-scope Clippy passed for gateway,
state, and all four backends
(`/tmp/acteon-m06-due-pointer-clippy.log`). An optional broader `--all-targets`
Clippy run also exposed test-only lint debt (including large futures and long
tests); it is not a passing gate
(`/tmp/acteon-m06-due-clippy-migration-final.log`). The required repository command
does not add `--all-targets` to Clippy; compile coverage remains a separate gate.

Combined backend validation passed **60 tests, 0 ignored**, with all three
external integration features enabled
(`/tmp/acteon-m06-due-pointer-backends.log`). The expanded DynamoDB suite then
passed **17 tests, 0 ignored**
(`/tmp/acteon-m06-due-pointer-dynamo-final.log`), including a 105-row boundary
requiring one Query and two pointer batches. Final malformed-pointer isolation
passed separately (`/tmp/acteon-m06-due-pointer-malformed.log`): invalid metadata
retains its hint and logs the fault, while healthy hints on the page still advance.
After metadata repair the original hint is discoverable. The affected-package
Clippy gate passed (`/tmp/acteon-m06-due-pointer-clippy-final.log`), and final
DynamoDB Clippy passed after that isolation refinement
(`/tmp/acteon-m06-due-pointer-dynamo-clippy.log`). `cargo check --all-targets`
passed (`/tmp/acteon-m06-due-pointer-all-targets-final.log`); formatting and diff
whitespace checks passed. Full workspace/frontend/SDK/AWS qualification remains
part of goal completion.

Next: establish durable history cleanup intent before terminal TTL or policy
deletion and consume it through
bounded due pages. Other due consumers, cascade completion, pinned-definition GC,
execution listing, pending-only scheduling, fairness, and scale measurements
remain required. No M06 acceptance criterion is checked complete by this slice.

History protocol tests must cover expiry before recovery, a failed terminal CAS
after intent preparation, reset/reopen while cleanup is pending, sequence
allocation during cleanup, and duplicate/stale cleanup intents after counter
expiry or recreation. The history counter must not restart while any older
cleanup intent can still address the reused event IDs. A staged terminal record
without TTL is a possible recovery anchor before cleanup intent becomes durable;
it must not be reported as rolled back when a later secondary write fails.
These are design constraints for the next change, not implemented behavior.

### M06 persistent history identity (in progress)

Before introducing cleanup watermarks, sequence IDs must not recycle underneath
an old cleanup intent. A manual-clock regression demonstrated that incrementing
a legacy counter with no TTL argument preserved its old expiry: event IDs were
`[1, 8]` instead of `[8, 9]` after the deadline
(`/tmp/acteon-m06-history-sequence-red.log`). Terminal history retention also
explicitly expired counters, allowing later appends to restart at 1.

History allocation now uses a bounded five-attempt CAS/create protocol and clears
TTL atomically with the successful update. It carries the greatest observed
sequence across a legacy expiry during the retry loop. Receipt retention uses
the same non-expiring identity rule and never replaces a higher counter with an
older receipt's sequence. Event IDs and numeric stored-counter format remain
compatible. One counter remains per execution after event retention; deleting
that metadata while delayed operations or cleanup intents can still reference
the execution is unsupported. This does not reconstruct counters that already
expired before adoption, nor does it infer the maximum sequence from orphaned
legacy event rows. That migration boundary must be addressed before claiming
the entire history cleanup protocol complete.

An acknowledged allocation is unique; an uncertain write can leave a gap, and
exhausted contention returns an error. Public history append retains its existing
best-effort failure behavior; receipted chain history remains recoverable through
its existing retry path. The counter logic lives in `execution/sequence.rs`,
depending only on the state interface. The existing retention/append race test
now pauses after storing the event before arming its retention CAS boundary,
so it continues to test that race rather than the newly introduced allocation
CAS. New coverage exercises legacy expiry, expiry between read and CAS, terminal
retention followed by a later append, and lost allocation acknowledgements.

Focused validation passed **26 tests, 0 ignored** across terminal-history
recovery and durable-execution tests
(`/tmp/acteon-m06-history-identity-tests.log`). Gateway Clippy passed
(`/tmp/acteon-m06-history-identity-clippy.log`). Existing shared state conformance
explicitly covers successful no-TTL CAS clearing expiry and conflicting CAS
preserving expiry. This is an identity prerequisite: event-retention full scans
and native terminal TTL ordering are not yet replaced.

The next protocol should stage terminal canonical state without TTL, persist a
durable history cleanup seal, and only then atomically mark/apply its canonical
expiry. A secondary failure after the terminal state commits must remain
recoverable and must not be reported as rolling back that committed transition.
An atomic canonical marker is needed to recognize lost acknowledgements without
refreshing TTL or changing terminal receipt identity on every repair. Policy
deletion and workflow close must use the same intent contract. Cleanup seals
need durable sequence bounds and handling for appends delayed past a cleanup
pass; deleting a work ticket alone cannot prove that no old writer will resume.
These protocol details remain design work, not delivered behavior.

Broader identity validation passed **729 gateway tests with 8 explicitly ignored**
across 26 suites (`/tmp/acteon-m06-history-identity-gateway.log`). All seven live
Redis/PostgreSQL recovery and challenge cases passed separately
(`/tmp/acteon-m06-history-identity-authority.log`). `cargo check --all-targets`
passed (`/tmp/acteon-m06-history-identity-targets.log`). Allocation and retention
were then consolidated into one state-interface update routine; the seven
terminal-history tests passed again
(`/tmp/acteon-m06-history-identity-shared-counter.log`). This avoids maintaining
two copies of the observed-floor, CAS, expiry-removal, and contention rules.

### M06 native chain history-expiry handoff (in progress)

Native terminal TTL now has a durable handoff. The additive optional
`ChainState.history_retention` marker contains an intent identity, absolute
deadline, committed sequence boundary, and applied flag. Legacy records default
to no marker. A terminal mutation first commits without TTL; a further CAS seals
the observed counter boundary onto that owner before the independent
`exec_history_retention` intent is published. The applied flag and native TTL
are then installed in one canonical CAS. A secondary failure preserves the
committed terminal state for recovery and is not reported as rolling it back.
Receipt-owned chains keep their no-TTL invariant. Canonical history repair adopts
legacy terminal records and finishes interrupted prepared handoffs.

The intent's owner, ID, deadline, and high-water mark are stored independently
without TTL. Bounded CAS retries merge explicit deadline/high-water extensions;
stale retries cannot shorten either. Timeout-index publication is secondary to
that durable record. The bounded consumer and missing-index audit were added in
the next slice below; broader lifecycle integration remains incomplete. The
shared event-timeout worker now rejects other key kinds before
loading timeout data; history intents, scheduled work, and other due hints cannot
be interpreted as event-timeout authority.

Recovery does not refresh the deadline merely by observing a terminal record.
Explicit terminal mutations still extend TTL as before, using the same intent
identity. That identity also keys terminal history receipts, preventing the
extra watermark/expiry CAS revisions or an uncertain commit from duplicating
the terminal event. Reset clears its marker; an old expiry CAS cannot overwrite
the reset's newer revision.

The original crash regression failed because the terminal record disappeared
before cleanup intent could be durable (`/tmp/acteon-m06-history-intent-red.log`).
A second forced interleaving exposed a stale terminal-history pass expiring the
new reset history (`/tmp/acteon-m06-history-intent-reset.log`). Terminal appends
now reload current state, and existing TTL traversal is restricted to its sealed
sequence boundary. Public TTL appends likewise exclude sequences newer than
their own event. The sequence boundary is committed on the owner before intent
publication, so an intent cannot accidentally capture reset history while an
older expiry handoff is delayed. The six handoff scenarios passed together with
seven terminal-history scenarios
(`/tmp/acteon-m06-history-intent-watermark.log`). They cover both sides of intent
acknowledgement loss, an uncertain expiry commit, committed-error semantics,
explicit TTL extension, and a reset winning after the old execution lock expires.

Remaining after this handoff (consumer/audits advanced in the next slice):
bounded event cleanup and cursor persistence; independent bounded intent/index
and delayed-event audits; workflow and policy deletion adoption; a durable rule
for late appends after cleanup completion;
legacy orphaned histories whose counters are already absent; and SDK/schema
inventory for the additive optional marker. Event TTL traversal remains full-list
and must be removed when the consumer and lifecycle are complete. M06 remains
open; no acceptance criterion is checked complete by this handoff alone.

Validation of the handoff and sequence fence passed **735 gateway tests with
8 explicitly ignored**, across 27 suites
(`/tmp/acteon-m06-history-intent-gateway-final.log`). The live Redis/PostgreSQL
recovery and challenge tests passed **7 tests, 0 ignored**
(`/tmp/acteon-m06-history-intent-authority.log`), and core passed **581 tests**
(`/tmp/acteon-m06-history-intent-core.log`). `cargo check --all-targets` passed
(`/tmp/acteon-m06-history-intent-all-targets-final.log`). The existing event TTL
rewrite continues using its legacy relative duration pending replacement by the
bounded consumer; the absolute deadline currently governs canonical expiry.
Final focused history/worker validation passed **25 tests, 0 ignored**
(`/tmp/acteon-m06-history-intent-focused-final.log`), and gateway Clippy passed
(`/tmp/acteon-m06-history-intent-clippy-qualified.log`). Formatting and whitespace
checks passed. The earlier focused compile missing a `StateKey` import and the
initial full run's reset failure were corrected; those earlier logs are not
passing evidence. Final workspace/frontend/SDK/full-AWS gates remain outstanding.

### M06 bounded history cleanup and independent audits (in progress)

`HistoryCleanupProgress` now alternates bounded timeout-index discovery with one
history page per work turn. A work turn persists its opaque continuation and
pending canonical keys before any delete. It checks the current intent revision
and canonical owner before admitting each deletion, then conditionally deletes
the observed event version and value. Failed or conflicting deletes remain
pending; shutdown and deadline expiry preserve the unadmitted remainder. An
already admitted delete finishes before the turn stops. A large intent rotates
after one page, allowing another due intent to progress.

The independent slow audit scans durable intent records and restores missing due
hints. A completed intent remains as a durable boundary for delayed writers. Its
separate history-page audit reopens pending work when it discovers a recreated
event at or below that boundary. Newer sequences do not trigger false pending
work. Active or receipt-owned owners prevent deletion, and malformed owner scope
fails conservatively while other intents continue. Concurrent intent extension
is guarded by CAS; hint retirement rechecks canonical intent state so a stale
completion cannot hide newly extended work indefinitely.

The recovery suite passed **18 tests, 0 ignored**
(`/tmp/acteon-m06-history-cleanup-isolation.log`). In addition to the six native
handoff cases, these cover bounded progress and restart, lost hints, delete
failure and CAS conflict, admitted-delete deadline and shutdown behavior,
large/small intent rotation, a crash after publishing a page, extension racing
completion, completed-intent late-write recovery, active-owner protection, and
malformed-owner isolation. These are protocol checks, not scale measurements or
a general tenant-fairness proof.

The same restart, checkpoint, newer-sequence preservation, and late-write
contract passed on **Memory, Redis, PostgreSQL, and DynamoDB: 4 tests, 0 ignored**
(`/tmp/acteon-m06-history-cleanup-backends-final.log`). The first Redis run failed
the late-write check because test setup warmed only the scoped history index;
the slow audit's separate cross-scope index was still bootstrapping against the
shared database. Setup now explicitly completes that index bootstrap before
testing checkpoint/recovery behavior. Production budgets were unchanged. Native
index migration bounds remain covered by the state backend suites; this test
does not establish a fixed recovery latency during a cold migration.

The full gateway run passed **747 tests, 8 explicitly ignored, across 27 suites**
(`/tmp/acteon-m06-history-cleanup-gateway-final.log`); it preceded the final two
isolation cases, which passed in the 18-test focused run above. All **7 live
Redis/PostgreSQL recovery and challenge tests** passed separately
(`/tmp/acteon-m06-history-cleanup-authority.log`). Gateway/simulation Clippy passed
(`/tmp/acteon-m06-history-cleanup-clippy-qualified.log`), and
`cargo check --all-targets` passed
(`/tmp/acteon-m06-history-cleanup-all-targets.log`). Scan traces report examined
candidates and scan requests separately from attempted deletes; the scan-request
field does not count all point reads and writes.

Still required after this consumer slice (workflow close advances below):
workflow-close and policy-deletion intent production; a retention
rule for appends allocated after a sealed high-water mark; compatible visibility
of expired events before asynchronous physical deletion; legacy orphan/counter
migration; removal of the full-list TTL rewrites; completed-intent metadata
retirement or an explicit operational retention contract; remaining worker/query
migrations; tenant fairness; and measured resource bounds/defaults. Completed
intents currently remain indefinitely so delayed writes within their sealed
boundaries can be found. No M06 acceptance criterion or goal-completion gate is
closed by this consumer slice alone.

### M06 shared workflow history-expiry handoff (in progress)

Workflow closure now uses the same retention protocol as native chain expiry.
`RetentionOwner` supplies only owner identity, expiry eligibility, marker, and
store revision; sealing the history sequence, publishing the durable intent, and
atomically applying native TTL share one implementation. Cleanup admission also
uses this owner adapter, with workflow scope validation and protection for active
executions and pending close effects. This consolidates the protocol rather than
introducing a second copy of its recovery rules.

After cross-execution close effects finish, the exact delivered workflow revision
is acknowledged without TTL and with a prepared marker. Canonical recovery
finishes that marker even after `close_pending` becomes false. Intent/expiry
errors after acknowledgement are logged as pending repair and do not report a
rollback of the committed close. A lost expiry acknowledgement is recognized by
reloading the applied marker. Ordinary workflow persistence no longer accepts a
TTL argument; only the shared handoff may expire the canonical workflow.

Compatibility: the new optional persisted workflow marker defaults to absent.
Legacy terminal workflows receive one seven-day period when adopted, because
the state interface cannot recover their original native deadline. This may
extend legacy retention once; repeated recovery preserves the adopted deadline.
Existing workflow HTTP DTOs exclude the marker, so this persisted addition does
not add a workflow HTTP response field or SDK request control. The M10 inventory
now records that distinction.

The regression first failed because a committed cancelled workflow disappeared
while its cleanup intent write was unavailable
(`/tmp/acteon-m06-workflow-history-red.log`). The completed focused suite passed
**7 tests, 0 ignored** (`/tmp/acteon-m06-workflow-history-isolation.log`): intent
failure, interrupted close past its deadline, lost intent acknowledgement,
uncertain expiry commit, cleanup after owner expiry with newer-sequence
preservation, one-time legacy adoption, and active/pending-close owner checks.

The broader gateway/core run passed **1,337 tests, 8 explicitly ignored, across
30 suites** (`/tmp/acteon-m06-workflow-history-gateway-core.log`). It includes six
of the new workflow cases; the final active/pending-close check passed in the
seven-test focused run. Existing child-result acknowledgement, stale handoff,
workflow provenance, encrypted receiver, and chain retention tests passed in
that run. The independent live Redis/PostgreSQL recovery and challenge gate
passed **7 tests, 0 ignored**
(`/tmp/acteon-m06-workflow-history-authority.log`).

The four-backend history contract now also exercises workflow intent
acknowledgement loss and recovery through a separate state client, preserving
the intent identity/deadline and cleaning eligible history through the bounded
consumer. **Memory, Redis, PostgreSQL, and DynamoDB all passed: 4 tests, 0 ignored**
(`/tmp/acteon-m06-workflow-history-backends-final.log`). `cargo check --all-targets`
passed (`/tmp/acteon-m06-workflow-history-all-targets.log`), and gateway Clippy
passed (`/tmp/acteon-m06-workflow-history-clippy.log`).

Focused Clippy for the new gateway test and the feature-enabled backend test
also passed (`/tmp/acteon-m06-workflow-history-test-clippy.log` and
`/tmp/acteon-m06-workflow-history-backend-clippy-final.log`). Its earlier test-only
warnings were resolved by separating index-bootstrap setup, sharing workflow
loading, and boxing the large workflow-test future; the final four-backend run
above validates those changes. Formatting and whitespace checks passed. Final
workspace/frontend/SDK/full-AWS gates remain outstanding.

Next after the workflow slice (implemented below): policy-deletion handoff must establish durable ownership before removing
the canonical record, preserve policy holds and concurrent updates, and avoid
turning an aborted deletion attempt into later cleanup authority. Public/late
append retention and read-visible expiry still precede removal of full-list TTL
rewrites. Remaining worker/query migration, pending-only discovery, tenant
fairness, measurements, and M07–M10 remain required; M06 stays open.

### M06 atomic policy-deletion handoff (in progress)

Policy-driven chain deletion now publishes its independent history-cleanup
receipt in the same atomic commit that removes the chain. The commit checks
the exact raw values and versions of both the live chain and live policy, and
requires an absent or expired receipt key. A new hold, reset, or existing receipt
prevents both mutations. Sequence identity is pinned before attempting the
commit; an aborted attempt can retain that counter but cannot publish cleanup
authority. A lost commit acknowledgement leaves a durable receipt for the slow
audit, even when no due hint was written and the chain is already gone.

The new bounded `StateStore::delete_with_receipt` contract has implementations
for all four backends and an unsupported default for custom stores. A live
receipt always conflicts, including identical contents, preventing replay from
deleting a recreated owner. Memory uses an exclusive three-key commit barrier
with shared access for ordinary canonical operations. Redis validates index
types before executing its Lua mutations. PostgreSQL locks observed rows and
commits receipt insertion/deletion in one transaction. DynamoDB resolves exact
value attribute types through at most two consistent reads and performs one
three-item transaction; SDK retries are outside that logical request count.
No backend scans history to perform this commit. Memory barrier overhead and
backend request/byte costs still belong in the pending scale measurements.

Policy receipts retain the history high-water mark, policy source, and original
retention timestamp. They preserve any later recorded native history deadline;
without one, cleanup is eligible at the policy deletion time. Before each history
delete is admitted, the consumer reloads the current policy. A hold, disabled or
missing policy, or longer TTL defers that policy's work. Already admitted
conditional deletes may finish. Independently configured native TTL expiration
keeps its existing contract; this change does not make a policy hold override
native expiry. Newer history sequence IDs remain outside the sealed boundary.

The new hold-race regression failed before the fix
(`/tmp/acteon-m06-policy-delete-red.log`). The storage conformance regression
also initially rejected the unsupported operation
(`/tmp/acteon-m06-deletion-receipt-red.log`). Focused gateway validation then
passed **39 tests, 0 ignored** across retention, chain-history, and workflow
history recovery (`/tmp/acteon-m06-policy-delete-focused.log`). The policy suite
covers hold races, failed commits with no receipt, acknowledgement loss with no
owner/hint, later holds and TTL extensions, and preservation of native deadlines.
The existing reset-race test now pauses the new atomic boundary and verifies no
policy receipt is published for the reset execution.

Broader validation passed **759 gateway tests, 8 explicitly ignored, across
28 suites** (`/tmp/acteon-m06-policy-delete-gateway-final.log`). All **7 live
Redis/PostgreSQL recovery and authorization/input challenge cases** passed
(`/tmp/acteon-m06-policy-delete-authority.log`). The backend run passed **62 tests,
0 ignored** (`/tmp/acteon-m06-deletion-receipt-backends-final.log`). An additional
four-backend conformance run covers canonical key aliases, same-kind keys, empty
values, expiry of either observed row, replacement of an expired receipt, numeric
attributes, guard recreation, conflicting receipts, and receipt discovery
(`/tmp/acteon-m06-deletion-receipt-alias-conformance.log`).

The independent-client simulation now includes policy deletion acknowledgement
loss, missing-hint audit recovery, and a hold applied after owner deletion.
It passed on **Memory, Redis, PostgreSQL, and DynamoDB: 4 tests, 0 ignored**
(`/tmp/acteon-m06-policy-delete-cross-client-verified.log`). Initial harness
failures were corrected by enabling the reaper and allowing its bounded DynamoDB
traversal to continue across empty filtered pages. The hold assertion explicitly
waits for the audit to restore the hint, so missing discovery cannot masquerade
as hold enforcement. Production budgets were not enlarged.

`cargo check --all-targets` passed
(`/tmp/acteon-m06-policy-delete-all-targets.log`). Clippy passed for state,
all four backends, and gateway
(`/tmp/acteon-m06-policy-delete-clippy-qualified.log`), and for the feature-enabled
backend harness (`/tmp/acteon-m06-policy-delete-harness-clippy-verified.log`).
Formatting and whitespace checks passed. Earlier runs with the obsolete
reset-test fault hook or test-only lint failures are not passing evidence.

Operational documentation now describes the custom-store contract, deferred
policy cleanup, and DynamoDB's additional `dynamodb:ConditionCheckItem` guard
permission, verified against the linked AWS transaction IAM documentation.
Final workspace/frontend/SDK/full-AWS gates remain outstanding.

Next: join public and delayed history appends to durable retention ownership,
define read-visible expiry before physical cleanup, handle legacy orphaned
histories, and remove full-list TTL rewrites. Completed receipt retirement,
remaining workers, bounded execution queries, tenant fairness, measured defaults,
and M07–M10 remain required. M06 acceptance and goal completion remain open.

### M06 native post-seal history membership (in progress)

Public `ttl=None` appends now resolve native chain/workflow retention after
allocating a permanent sequence ID. An already applied seal supplies internal
event membership containing the exact owner and intent identity. A later seal
includes a sequence allocated before its observation; an incomplete handoff
drops the best-effort append rather than leaving an unowned post-seal row.
Membership does not appear in the public `ExecutionEvent` response.

Reads hide tagged events at their intent's absolute deadline, including a write
that resumes after canonical expiry or after cleanup completes. The deadline is
resolved once per intent within a history response, so explicit native deadline
extensions apply to tagged events without rewriting them. The bounded cleanup
and completed-intent audit recognize matching membership beyond the numeric
seal. Foreign or malformed explicit membership cannot be overridden by an older
numeric boundary. Owner/revision admission and conditional deletion remain in
place; membership grants no execution authority.

A permanent `exec_history_owner` directory records owner identity before native
TTL can be applied. If the canonical owner is absent, it prevents a fresh append
from recreating history. A crash before directory creation leaves the canonical
owner non-expiring and recoverable. Receipt-owned chain history now ignores an
explicit TTL passed to the public append method. Sequence allocation and owner
resolution use bounded point operations, independent of history length.

Two new regressions first failed against the previous implementation
(`/tmp/acteon-m06-late-history-red.log`). Coverage now includes post-seal expiry,
a delayed write after completed cleanup, fresh appends after canonical expiry,
native deadline extension, internal metadata exclusion from public responses,
foreign/malformed membership, the directory crash boundary, and receipt-owned
history protection. The cross-client workflow contract also appends beyond the
seal and checks logical expiry before physical deletion on all four backends.

Validation passed **766 gateway tests, 8 explicitly ignored, across 28 suites**
(`/tmp/acteon-m06-late-history-gateway-final.log`), **7 live Redis/PostgreSQL
recovery and authorization/input challenge cases**
(`/tmp/acteon-m06-late-history-authority.log`), and **4 backend contracts,
0 ignored** (`/tmp/acteon-m06-late-history-backends-final.log`). Production
gateway Clippy, Clippy for the changed gateway regression suite and feature-enabled
backend harness, and `cargo check --all-targets` passed
(`/tmp/acteon-m06-late-history-{production-clippy,focused-clippy,backends-clippy,all-targets}.log`).
Formatting and whitespace checks passed. The exploratory broader `--tests`
Clippy invocation also checked unrelated unit-test targets and failed on
additional test-code warnings; it is not recorded as a passing gate. This does
not replace the required final workspace lint/frontend/SDK/AWS checks.

The first directory-fault fixture allowed cancellation to finish, which could
retry the handoff immediately; it was replaced by a crash at the actual directory
boundary. Its initial worker-based restart also waited on the interrupted
operation's lease with a stationary manual clock. The corrected test directly
exercises terminal-history reconciliation, matching the existing crash fixtures.
Neither initial run is passing evidence. The late-write test explicitly verifies
that the intent was completed before resuming the writer.

This slice does **not** finish history retention or M06. Public explicit-TTL
appends and receipted terminal-event producers still use legacy full-list TTL
rewrites; the public rewrite is now isolated in a helper without changing its
cost or semantics. Policy-only deletion can still race sequence allocation after
its observed high-water mark. Legacy orphan migration, read-visible expiry for
untagged rows, and metadata retirement remain pending. History responses still
load and sort the full log. Owner directories, sequence counters, and completed
intents currently remain durable indefinitely. Remaining workers, indexed
queries, tenant fairness, measured defaults, M07–M10, and final gates are open.

### M06 policy deletion sequence fence (in progress)

Two regressions reproduced a remaining retention gap: allocating a history
sequence after policy cleanup captured its boundary did not prevent owner
deletion, and a fresh public append could recreate history after policy deletion
(`/tmp/acteon-m06-policy-sequence-red.log`). Both now pass. Policy preparation
pins the sequence counter, reloads its exact version and raw value, and uses
that observation as an additional atomic fence on `delete_with_receipt`. Any
intervening allocation prevents both deletion and receipt publication. The
next bounded reaper visit captures a fresh boundary. An event delayed until
after deletion remains included because its sequence was already allocated.

Policy receipts now use the stable scoped key `policy:{execution_id}`. A public
append resolves this receipt when its canonical owner and native owner directory
are absent, rejecting recreation even after cleanup completes. The tombstone is
published atomically with deletion, so a lost acknowledgement cannot leave an
unprotected absence. Receipt contents are identity-validated and remain durable;
they do not authorize execution or override holds. Existing live receipts still
conflict with deletion, preventing a replay against a recreated owner.

`DeleteWithReceipt` now accepts an optional additional observed-row fence. All
three or four canonical identities must differ. Memory checks it inside the same
exclusive commit barrier. Redis checks it in the existing Lua operation before
any mutation. PostgreSQL locks all observed rows in stable order and rechecks
live expiry at deletion. DynamoDB resolves at most three value attribute types
with consistent point reads, samples the expiry cutoff after those reads, and
submits one transaction of at most four items. No implementation scans history
or retries without a bound. Custom stores must honor the optional fence.

The shared backend contract covers changed counter revisions, changed raw
values, missing/expired fence rows, numeric attributes, conflicting key identities,
and preservation of both guards on success. The independent-client history
harness races a second client's allocation against deletion, retries with a new
boundary, loses the commit acknowledgement, writes the allocated event late,
rejects a fresh append, and checks hold/deferred cleanup behavior.

Validation passed **768 gateway tests, 8 explicitly ignored, across 28 suites**
(`/tmp/acteon-m06-policy-sequence-gateway.log`), **62 backend tests, 0 ignored**
(`/tmp/acteon-m06-policy-sequence-backends.log`), and **7 live Redis/PostgreSQL
recovery and authorization/input challenge cases**
(`/tmp/acteon-m06-policy-sequence-authority.log`). After refining the DynamoDB
expiry cutoff and extracting conformance helpers, the remote store conformance
tests were rerun successfully
(`/tmp/acteon-m06-policy-sequence-conformance-final.log`); Memory's differently
named `conformance` filter was run separately and passed both store and lock
contracts (`/tmp/acteon-m06-policy-sequence-memory-final.log`). A filter matching
zero Memory tests is not used as its passing evidence.

The final independent-client harness passed on **Memory, Redis, PostgreSQL, and
DynamoDB: 4 tests, 0 ignored**
(`/tmp/acteon-m06-policy-sequence-cross-client-final.log`). Clippy passed for
state, all four backends, and gateway
(`/tmp/acteon-m06-policy-sequence-clippy-final.log`) and for the feature-enabled
history harness (`/tmp/acteon-m06-policy-sequence-harness-clippy-final.log`).
`cargo check --all-targets`, formatting, and whitespace checks passed
(`/tmp/acteon-m06-policy-sequence-all-targets.log`). Initial test-helper lint
failures were corrected by extracting contract helpers and boxing the concurrent
test driver; they are not passing evidence.

Metadata lifecycle decision (resolving the earlier retirement question): retain
sequence counters, owner identities, and completed cleanup receipts permanently.
There is no maximum lifetime for an allocated or paused writer, so expiring
these markers would permit sequence reuse or forget a late write's cleanup
owner. Completed receipts leave the fast due queue and remain available to the
slower bounded audit. This preserves bounded per-turn work; it does not promise
constant total storage across an unbounded number of executions. The required
scale measurements must include marker bytes and audit work. Safe automatic
marker retirement would require a separate enforceable writer-lifetime contract;
it is not an implementation shortcut for this goal's data-expiry requirement.

Upgrade all writers sharing a state prefix before depending on this race
guarantee. Older random-ID policy receipts still support their existing bounded
cleanup but do not supply the new absent-owner point lookup; their adoption
belongs with legacy orphan migration. This slice does not remove full-list TTL
rewrites, bound history reads, or complete M06. The remaining
retention producers, worker/query migration, tenant fairness, scale measurements,
M07–M10, and final workspace/frontend/SDK/AWS gates remain required.

### M06 bounded history expiry without TTL rewrites (in progress)

The two remaining full-history TTL rewrites have been removed. Public explicit
TTLs now create or extend one stable `explicit:{execution_id}` cleanup intent
using bounded point writes. The intent records an absolute deadline and numeric
high-water mark; the newly allocated event carries exact membership, while the
boundary covers prior untagged events. Reads make that boundary invisible at the
deadline, and the existing paged cleanup reclaims it. An explicit intent bypasses
canonical owner admission, preserving the prior API behavior that history can
expire while its execution remains active. A later ordinary append has a higher
sequence and remains visible. Receipt-owned chain history continues to ignore an
explicit TTL.

Workflow completion, failure, and cancellation now append their terminal events
without row TTL before completing the shared close handoff. The native seal
therefore owns those events. Receipt-backed chain terminal events may allocate
after the native numeric seal; their stored event carries exact intent membership,
and the receipt is permanent rather than expiring independently. The bounded
completed-intent audit recovers delayed member writes beyond the seal.

Native owner directories now persist both owner and intent identity. History
reads use that point lookup to hide pre-seal untagged rows at the native deadline,
including after canonical expiry and before physical cleanup. Owner-only
directories written by the preceding format are upgraded with a versioned CAS;
their owner identity must match. Missing, conflicting, or cross-scope metadata
fails closed. Internal directory and event membership remain absent from public
event and workflow response models.

Focused validation covers prior untagged rows, explicit expiry with an active
owner, a later append outside the explicit boundary, native deadline extension,
post-seal chain events, delayed writes after completed cleanup, receipt-owned
protection, canonical expiry, and legacy directory upgrade. The updated gateway
suite passed **769 tests, 8 explicitly ignored, across 28 suites**
(`/tmp/acteon-m06-history-no-rewrite-gateway.log`). The independent-client
history contract passed on **Memory, Redis, PostgreSQL, and DynamoDB: 4 tests,
0 ignored** (`/tmp/acteon-m06-history-no-rewrite-backends.log`). Production
Clippy for gateway and the feature-enabled simulation passed
(`/tmp/acteon-m06-history-no-rewrite-clippy.log`).

Legacy orphan counters now fail closed rather than being reconstructed
optimistically. New canonical chains/workflows initialize counter zero only after
their create commits. When an older counter is absent, a bounded prefix probe
that finds history stores permanent `i64::MAX`; allocation then reports exhaustion
instead of reusing an ID held by a delayed writer. Native and policy seals adopt
that full numeric range for bounded cleanup. An empty result is accepted only
when the bounded traversal is complete; Redis/DynamoDB index migration may need
later first-touch attempts. This deliberately drops future best-effort history
for an affected legacy execution while preserving its state and authority.
Memory coverage verifies no overwrite and terminal reclamation; the four-backend
independent-client contract verifies the quarantine through separate writers.

At that checkpoint this closed the full-list write path and the legacy orphan
lifecycle, but not the foreground query requirement:
`get_execution_history` still loads and sorts the complete execution log before
returning it. Remaining worker/query migration, tenant
fairness, scale measurements, M07–M10, and final gates remain open.

### M06 bounded periodic work and visibility projections (in progress)

Periodic work no longer treats an index as sufficient while still collecting
every due row. Event timeouts, chain-ready work, recurring dispatch, recurring
counter reconciliation, pinned-definition collection, group cache sync, and
changed-version template/silence/time-interval rebuilds now retain opaque cursor
progress and obey the shared record/page/time budget. Cache rebuilds stage rows
until a complete traversal and then publish one atomic snapshot. The memory
backend sweeper independently resumes state and lock-name traversal with the new
`state.memory_sweep_max_records` setting (default 1,000). Insertions before a
cursor wait for the next traversal; restart begins a new idempotent traversal.

Chain and workflow visibility now write recoverable, newest-first projections.
List APIs reload canonical state, cap results at 200 and examined projection rows
at 1,000, and return opaque `next_cursor` values. Selective filters may therefore
return a short page with a continuation. Execution history reads use bounded
storage pages, a hard 5,001-row compatibility cap, and the same cursor contract;
the legacy gateway methods adapt to one bounded page. Canonical recovery repairs
missing projections. Child admission has a stable parent/step receipt and a
reverse child projection, removing full tenant-chain scans from retry and public
cascade discovery. Parent cancellation publishes per-child repair tickets before
releasing its lock; the slower canonical sweep remains the missing-index/ticket
audit. The permanent admission receipt deliberately prevents identity reuse by
an arbitrarily delayed retry.

Normal chain repair rotates a durable scope catalog and grants each
namespace/tenant at most one page quantum before advancing, while retaining a
separate cursor per scope. This prevents one tenant's backlog from consuming the
whole turn. Canonical audits remain global but progress past an inserted/deleted
cursor and do not authorize an effect without the existing point reload,
authority fence, CAS/lease, and receipt checks.

Focused validation on December 2, 2026:

- bounded due/background coverage: 26 background tests passed
  (`/tmp/acteon-m06-due-bounded-tests.log`); the new multi-turn recurring
  reconciliation and atomic group-snapshot tests pass independently;
- chain list, workflow list, and history cursor reconstruction tests pass
  (`/tmp/acteon-m06-execution-index-test.log`,
  `/tmp/acteon-m06-workflow-query-test.log`, and
  `/tmp/acteon-m06-history-page-test.log`);
- memory state and lock expiry each prove a two-record turn bound across five
  expired entries (`/tmp/acteon-m06-memory-bounded-sweep-tests.log`);
- the reproducible `m06_scale_measurement` example used 64-record pages and a
  fixed 100-ticket backlog. At 1k/10k/100k retained records, each sweep admitted
  64 records, examined 65 including the ordered-index lookahead, issued zero
  external backend requests, and took 48/45/53 microseconds. Pending work likewise
  returned 64 and examined 65 in 40/39/45 microseconds. Maximum resident size was
  8,339,456 / 12,075,008 / 35,880,960 bytes; this includes the retained in-memory
  population, while per-turn rows stayed fixed (`/tmp/acteon-m06-scale-measurements.log`).

The measurements support the existing production recovery defaults of 64 records,
two pages, page size 64, and 2,000 ms: they bound admission without asserting a
deployment latency SLA. The memory sweeper's 1,000-record default trades a
60-second cadence against faster reclamation and remains independently
configurable. Four-backend projection/history qualification, production Clippy,
and the broader gateway suite completed after this slice. The independent query
contract passed on Memory, Redis, PostgreSQL, and DynamoDB (4/4, zero ignored;
`/tmp/acteon-m06-query-four-backends.log`). Production Clippy for memory state,
gateway, server, client, and simulation passed
(`/tmp/acteon-m06-final-clippy.log`). The final gateway run passed all 490 unit
tests and every selected integration suite (environment-only cases remain declared
ignored), and the gateway/server/client/simulation all-target check passed
(`/tmp/acteon-m06-final-gateway.log` and
`/tmp/acteon-m06-final-all-targets.log`). This closes M06; the repository-wide
final gates remain goal-completion work after M10.

### M07 domain ownership extraction

`Gateway` now composes dedicated rule configuration and chain-domain owners.
`ChainDomain` owns definitions, step indexes, and pinned-definition state, while
`ChainRecoveryProgress` owns coordinated repair cursors. The facade retains its
public methods as compatibility adapters. Approval claim, rejection, delivery,
pending-index cleanup, and recovery share `ApprovalOperations`; neither HTTP nor
the reconciler owns an alternate transition. Bus topic-schema validation and
agent/conversation loading live under `bus_operations`. The bounded JSON CAS loop
also lives there; HTTP supplies authentication/context and maps typed results.

Architecture documentation records these dependency and ownership boundaries.
The full gateway run passed 490 unit tests and every selected integration suite,
and gateway/server/client/simulation all-target compilation passed
(`/tmp/acteon-m07-gateway.log` and the M06 final all-target evidence). The
bus-focused server run passed 353 library tests and 119 API tests
(`/tmp/acteon-m07-server-bus.log`). After the final CAS extraction, 17 bus-domain
tests plus the schema-recovery HTTP regression passed
(`/tmp/acteon-m07-cas-tests.log`), and production Clippy for gateway and the
bus-enabled server passed (`/tmp/acteon-m07-final-clippy.log`).

### M08 webhook consolidation

Both webhook adapters now use the response engine in
`acteon-provider::webhook_transport`, selected by an explicit compatibility
contract. Request construction, authentication, redirect/SSRF policy, and static
provider qualification remain adapter-owned inputs; the consolidation does not
change a qualified destination or silently add retries. The compatibility matrix
in `docs/design/webhook-compatibility.md` records the intentional differences in
overflow, non-JSON bodies, headers, custom success statuses, and HTTP 429.

The provider suite passed 30 tests and the extended webhook suite passed 38,
including their shared bounds/error contract and adapter-specific cases
(`/tmp/acteon-m08-provider.log` and `/tmp/acteon-m08-webhook.log`). Production
Clippy passed (`/tmp/acteon-m08-clippy.log`). There is no qualification-contract
version change because immutable execution inputs and security policy did not
change; future changes to those inputs require an explicit migration.

### M09 canonical route metadata

`crates/server/src/api/routes.json` is the checked, Rust-owned declaration for
235 physical operations. The server build validates it and generates both router
registration and runtime metadata. Visibility, permission, response kind, body
limit, shared-method routes, streaming routes, and logical peer/federation
variants are explicit. The old permission JSON and Rust-source regex extraction
were removed. Protected routes without a permission fail generation, and runtime
authorization still denies undeclared routes. Public HEAD behavior has a real
router regression.

Server all-target compilation, permission unit tests, public HEAD behavior, and
protected mutation denial passed (`/tmp/acteon-m09-all-targets.log`,
`/tmp/acteon-m09-permissions.log`, `/tmp/acteon-m09-head.log`, and
`/tmp/acteon-m09-protected.log`). The manifest checks report 235 physical
operations, 6 public contracts, and 237 compatible logical catalog operations.

### M10 canonical wire contracts

`clients/contract-fixtures/wire-contracts.json` inventories all 16 shared fixture
families, their canonical owner, generation mode, and consumers. Quota DTO schema
is exported reproducibly from the Rust `ApiDoc` into
`quota-schema.json`; its unit test rejects drift and any internal authority or
history-retention field. `docs/design/wire-contract-inventory.md` defines the
generated/handwritten boundary and contracts for absent versus null, enums,
timestamps, durations, large integers, unknown data, and persisted versus public
models. CI validates the exact inventory rather than silently ignoring an
unconverted family.

The wire checker passed all 16 families and the Rust schema freshness test passed.
All five SDKs passed: Rust 118 tests, Python 293 tests plus 16 subtests under the
declared Python 3.11 runtime, Node 237 tests plus lint/build/package checks, Go
`go test ./...`, and Java Gradle tests (`/tmp/acteon-m10-rust-client.log`,
`/tmp/acteon-m10-python.log`, `/tmp/acteon-m10-node.log`,
`/tmp/acteon-m10-go.log`, and `/tmp/acteon-m10-java.log`). Browser quota fixture
coverage and UI validation are also part of M03/M04 and the final gate.

### Final integrated qualification

The final integrated tree passed the repository checks on December 2, 2026:

- `cargo fmt --all -- --check` and `git diff --check`;
- `cargo clippy --workspace --no-deps -- -D warnings`;
- `cargo test --workspace --lib --bins --tests`;
- `cargo check --all-targets`;
- UI `npm run lint` and `npm run build`;
- `cargo test -p acteon-aws --features full --lib --tests` (90 passed);
- platform catalog, route permission, and wire contract checks (237 logical
  operations, 235 physical operations, 6 public contracts, 16 wire families);
- all five native SDK suites and package/type checks recorded under M10;
- changed Memory, Redis, PostgreSQL, and DynamoDB contracts recorded under M06.

The workspace suite preserved the execution-authority, current-revocation,
credential-context, cancellation, recovery, provider-qualification, webhook
binding, tenant-isolation, and route-denial regressions. Tests whose declarations
require external Redis/PostgreSQL/DynamoDB/Kafka environments remained explicitly
ignored in the ordinary workspace command and are not represented as passes. The
macOS linker emitted its existing compact-unwind size warning for the server test
binary; it did not fail compilation or execution. Python SDK validation used the
project's required Python 3.11 runtime rather than the system Python 3.9.

## CI follow-up after the structural implementation

The first GitHub runs for `b3c86323` exposed gaps beyond the original local
validation: older/newer Clippy diagnostics, feature-gated simulation adapters,
Python formatting, and newly published dependency/container advisories. The
follow-up branch repairs the failures without relaxing lint, test, or security
gates:

- Rename ambiguous scan bindings for Rust 1.88 and simplify the transport
  predicate for current stable Clippy.
- Forward bounded scans through the scheduling fault adapter and pause the
  chain-fencing scenario at the receipt-backed deletion now used in production.
  Both scenarios retain their unsafe-mutation rejection assertions.
- Format the Python quota contract fixture and refresh the UI/Node lockfiles.
- Update affected Rust dependencies, including Ed25519 and Wasmtime. A published
  RFC 8032 vector checks the signing wire format across the Ed25519 upgrade;
  generated keys still use OS randomness and the temporary seed is zeroized.
- Run dependency security on hosted Linux runners so the required audit can
  execute independently of the unavailable self-hosted runner.
- Match the distroless runtime to Debian 12 and overlay Debian's patched
  OpenSSL package with its real package metadata. Keep the HIGH/CRITICAL gate,
  including unfixed findings, enabled. See [container evidence](../container-evidence.md)
  for the update/removal procedure.

Local evidence: Clippy passes on Rust 1.88 and current stable; the
workspace suite passes 4,105 tests with 53 explicit backend skips, and all-target
compilation passes. The `swarm,redis,postgres` simulation suite passes all 89
tests, including both previously failing scenarios; the AWS `full` suite passes
all 90 tests. UI lint,
build, audit, and 263 browser cases pass (one pre-existing skip); Node lint,
types, 237 tests, build, package installation, and audit pass, including Node 20
compatibility; Python lint, formatting, types, and 293 tests pass. Rust security,
license/source, and secret checks pass with no new advisory exceptions. The
patched runtime has zero HIGH/CRITICAL findings and serves health/UI endpoints
using the prior CI server binary. The original Java job passed on rerun after
Maven Central's temporary HTTP 429 response.

The follow-up is published in [PR #499](https://github.com/penserai/acteon/pull/499).
Its check results record the fresh Linux toolchain matrix, rebuilt container,
and backend integration evidence. The client matrix (Python 3.11–3.14,
Node 20/22/24, Go, Java) and restored hosted security job have passed.

The first complete backend scenario run then exposed a Redis-only fencing
harness assumption: one retention tick cannot always complete bounded index
discovery. The scenario now drives successive bounded turns until the same
receipt-deletion barrier is reached, preserving the ten-second timeout and all
unsafe-mutation assertions. Keeping that future local also cancels the reaper
when the barrier fails. The published Redis manifest reproduced three failed
trials before the repair and three passing trials afterward. The complete
`scripts/ci/scenarios.sh memory redis postgres` run now passes all 58 scenario
executions/replays locally. The PostgreSQL CI health probe also names the
configured `acteon_test` database, avoiding misleading missing-database logs.

## Goal completion

- [x] M01 through M10 are complete with implementation and validation evidence.
- [x] Each of the eight original findings maps to a delivered change and a test,
  contract check, or measured resource bound that prevents recurrence.
- [x] Public API and persisted-record compatibility decisions are documented.
- [x] The contract migration inventory has no unexplained remaining duplication.
- [x] Required Rust, frontend, SDK, feature, and backend validation has passed.
- [x] Architecture, API, operational guidance, and applicable examples are updated.
- [x] Final review checks recovery, multi-tenant isolation, provider qualification,
  cancellation, and revocation behavior across the changed boundaries.
- [x] Final delivery identifies changed files, validation evidence, and any material
  operational limitations. Creating this plan alone does not complete the goal.
