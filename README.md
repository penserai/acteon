<p align="center">
  <img src="docs/logo.svg" alt="Acteon — Actions forged in Rust" width="200">
</p>

<p align="center">
  <a href="https://github.com/penserai/acteon/actions/workflows/ci.yml"><img src="https://github.com/penserai/acteon/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
</p>

# Turn intent into accountable action.

**Acteon is an open-source execution and governance platform for AI agents and
deterministic operations.** It turns agent decisions, application requests, and
events into work governed by identity, policy, durable execution, and operational
evidence.

Use one platform to dispatch an integration, enforce execution permits and
workforce mandates, federate across independent agent domains, run durable
workflows, invoke contract-validated models, or turn live Kafka streams into
audited incident responses.

Acteon includes an HTTP server, 40-page Admin UI, CLI (`acteon`), 47-tool MCP
server (`acteon-mcp-server`), and polyglot SDKs for Rust, Python, TypeScript,
Go, and Java. Built in Rust (`unsafe_code = "forbid"`), self-hosted, and
licensed under Apache 2.0. Start locally with an in-memory log provider; add
persistent backends, post-quantum cryptography, workers, and optional swarm,
timeline, cloud, or Kafka bus features as needed.

**[Run the quick start](https://penserai.github.io/acteon/getting-started/quickstart/)** ·
[Explore the platform](https://penserai.github.io/acteon/concepts/) ·
[Choose an execution model](https://penserai.github.io/acteon/concepts/execution-model/)

## A name rooted in transformation

In Greek mythology, **Actaeon** was a hunter transformed by Artemis into a stag—the
very creature he pursued. That idea of transformation gives Acteon its name and
its stag emblem.

Acteon brings that spirit to automation: raw intent takes shape through policy
and execution. An agent's proposal, a service request, or a burst of events can
be filtered, reshaped, routed, and carried through a durable workflow. **Actions
forged in Rust**, with controls that you define and outcomes you can inspect.

## Build a complete flow

- [Governed city](https://penserai.github.io/acteon/guides/governed-city/) and [Agent workforce](https://penserai.github.io/acteon/guides/agent-workforce/): authenticated execution permits, representation mandates, and live operator interventions.
- [Federated agent mesh](https://penserai.github.io/acteon/guides/federated-agent-mesh/): independently operated Acteon domains exchanging signed capability cards, attenuated authority imports, and durable cross-domain invocations.
- [Cascading neural observability](https://penserai.github.io/acteon/guides/neural-observability-detector/): real Kafka, Redis, managed stream stages, and local Laya inference with deterministic routing, recovery, and audited controls.
- [Agent swarm coordination](https://penserai.github.io/acteon/guides/agent-swarm-coordination/): coordinated multi-agent work with identity, policy, approvals, adversarial critique, evaluation, and recovery.
- [Incident response](https://penserai.github.io/acteon/guides/incident-response-pipeline/), [order processing](https://penserai.github.io/acteon/guides/ecommerce-order-pipeline/), and [ads measurement](https://penserai.github.io/acteon/guides/ads-measurement-pipeline/): durable operations across services and human decisions.
- [All guides](https://penserai.github.io/acteon/guides/), including A2A, AWS pipelines, healthcare/banking flows, and migration from Alertmanager or to the Agentic Bus.

## Features

### Rule-Based Action Processing & Policy Controls

- **Routing & Filtering** — Suppression, deduplication (configurable keys & TTLs), per-tenant/provider throttling with retry-after hints, dynamic rerouting, and payload modification (redaction, enrichment, normalization)
- **YAML & CEL Rules** — Human-readable YAML rule files with Common Expression Language (CEL) predicates, time-based conditions, hot reload, and dynamic enable/disable
- **Human Approvals** — Pause sensitive dispatches with signed approval/rejection URLs and tenant-scoped execution
- **Tenant Quotas** — Named and custom-second sliding/fixed windows, per-principal quotas, and parameterized overage behaviors (`block`, `warn`, `degrade:<provider>`, `notify:<target>`)
- **Silences & Time Intervals** — Alertmanager-compatible silences and recurring operating/maintenance windows (including `acteon import alertmanager`)
- **Payload Templates & Attachments** — Fuel-bounded MiniJinja payload templates and profiles (`/v1/templates/*`), plus inline and `BlobRef` file attachments across supported providers
- **WASM Plugins** — Sandboxed WebAssembly (Wasmtime) plugins for custom rule evaluation with fuel and memory bounds (`/v1/plugins/*`)
- **Policy Validation** — Dry-run dispatch (`?dry_run=true`), interactive Rule Playground (`/v1/rules/evaluate`), condition coverage reports (`/v1/rules/coverage`), and CLI/MCP rule testing

### Execution Authority, Workforce & Governance

- **Execution Permits & Authority Coordinator (`acteon-governance`)** — Single-CAS per-tenant coordination substrate binding effect-start registrations, bounded execution permits, atomic root budgets, credential ceilings, configuration snapshots, immutable result-evidence references, resource closures, and participant revocations
- **Durable Dispatch Admission** — Accept governed work with idempotent receipts, recover recorded outcomes across restarts, and reconcile uncertain attempts (`/v1/governance/executions/*`)
- **Agent Workforce (`/v1/workforce/*`)** — Model humans, personal agents, standing team agents, and services with `TeamRef` memberships, ownership pinning, duty assignments, explicit representation mandates, and represented permits evaluated against current relationships
- **Reviewed Protocol Cutovers** — Explicit two-phase preview/apply cutovers with review digests (`acteon-server scope-upgrade`, `acteon-server a2a-push-cutover`)

### Durable Execution & Workflows

- **Chains, Sub-Chains & Parallel Steps** — Compose multi-step provider workflows with conditional branching, nested sub-chains, parallel fan-out, step-level retries, and DAG inspection (`/v1/chains/*`)
- **Durable Execution Runtime** — Append-only event history (`/v1/executions/{id}/history`), durable timers (`timer` steps surviving restarts), buffered signals with timeouts (`wait_for_signal`), definition versioning (in-flight runs pin their starting definition), execution reset, and searchable visibility attributes
- **Task Queues & Workers** — CAS-guarded queues with lease/heartbeat/complete/fail semantics; `worker` chain steps run on external workers with automatic retry, backoff, and DLQ
- **Workflows as Code** — Checkpoint-based durable workflows in Python and TypeScript (`ctx.step()`, `ctx.sleep()`, `ctx.wait_for_signal()`, child workflows with parent-close policies) orchestrated and policy-gated by Acteon
- **Scheduled & Recurring Actions** — Deferred one-shot execution and cron-based recurring actions (`/v1/recurring/*`) with pause, resume, backfill, per-tenant limits, and max-execution enforcement

### AI Agents, Models & Federated Mesh

- **A2A Protocol v1.0** — 8-state CAS Task engine (`Submitted`, `Working`, `InputRequired`, `AuthRequired`, `Completed`, `Canceled`, `Failed`, `Rejected`), multi-hop cycle detection, stale-task reaper, unified JSON-RPC 2.0 + REST binding, atomic pause-for-human approvals, artifact streaming gatekeeper, SSE task events, push notifications with bounded worker + DLQ, and authenticated `.well-known/agent.json` / `.well-known/agent-card.json` discovery
- **Cross-Domain Federated Agent Mesh (`/a2a/federation/*`, `/v1/governance/federation/*`)** — Independently operated Acteon domains exchanging audience-bound signed capability cards, attenuated envelope imports (`execution_started == false`), governed remote invocations, durable export observe/replay, sanitized delivery evidence, and peer trust revocation
- **Governed Model Provider, Guardrails & Semantic Routing** — Built-in `governed-model` provider with SHA-256 content-addressed request/response JSON Schema contracts, model/contract pinning, and runtime identity verification; LLM guardrails (`acteon-llm`); vector embedding cosine-similarity semantic routing (`acteon-embedding`, `/v1/embeddings/similarity`)
- **MCP Server (`acteon-mcp-server`)** — 47 Model Context Protocol tools over stdio exposing dispatch, rules, approvals, chains, bus, DLQ, and circuit breakers to LLMs and agents, with fail-closed `--fixtures-dir` confinement for `test_rules`
- **Autonomous Agent Swarm (`acteon-swarm`, `acteon-swarm-provider`)** — Multi-agent goal orchestrator with adversarial critique, evaluation harness, and recovery; opt-in `swarm` provider exposing long-running goals via `/v1/swarm/runs`

### Agentic Message Bus, Managed Streams & Event Timeline

- **Agentic Message Bus (`acteon-bus`, `--features bus`)** — Kafka-backed topics, JSON Schema registry (`/v1/bus/schemas`), durable consumer subscriptions with lag inspection, and live acknowledged receipt sessions (`/v1/bus/subscriptions/*/sessions`)
- **Managed Stream Processing** — Event-time windows, durable stream checkpoints, managed stream stages with typed consume contracts, dead-letter quarantine & replay (`/v1/bus/stages/*`), and managed stream outbox delivery
- **Agent Registry, Conversations & Approvals** — Live agent registry with heartbeats and operator admin-state lifecycle controls (`/v1/bus/agents/*`), multi-agent conversation threads, tool-call envelopes, streaming chunks, and bus human approvals (`/v1/bus/approvals/*`)
- **Event Grouping & State Machines** — Batch correlated alerts with configurable wait/interval/size bounds, track event lifecycles with timeout transitions, and suppress dependent events via inhibition expressions (`has_active_event`, `get_event_state`, `event_in_state`)
- **Event Timeline & CDC Ledger (`acteon-timeline`)** — Durable local CDC ledger (including Debezium ingestion), optional cold CDC archive (`--features timeline-archive`), and independently configured current-event projections (`elasticsearch`, `clickhouse`, `memory`) with `eventGroup` correlation, resurrection-preventing tombstones, and replay (`/v1/timeline/*`)

### Security, Cryptography & Compliance

- **Post-Quantum & Classical Cryptography (`acteon-crypto`)** — Hybrid post-quantum TLS key exchange (`hybrid_preferred`, `hybrid_required`, `classical`), mutual TLS (mTLS) for server and outbound clients, and action signing (`Ed25519`, `ML-DSA-65`, hybrid `Ed25519+ML-DSA-65`) with keyring publication (`/.well-known/acteon-signing-keys`) and replay protection
- **Payload Encryption & Secret Custody (`acteon-secrets`)** — AES-256-GCM payload encryption at rest; non-secret `SecretRef` pointers resolved only at the final effect boundary with tenant, purpose, and audience binding—never persisted in durable execution state
- **Authentication, Tenancy & SSRF Defense** — Credential-derived namespace and tenant isolation (API keys & JWTs), RBAC (`admin`, `operator`, `viewer`, `executor`) with grant-level scoping, stable principal identity (`/v1/auth/identity`), hot-reloaded auth & rate-limit configs, and outbound SSRF protection (`acteon-http`)
- **Compliance & Audit Integrity** — `SOC2` and `HIPAA` compliance modes (`/v1/compliance/status`), cryptographic SHA-256 audit hash-chain verification (`/v1/audit/verify`), configurable PII redaction, and per-tenant data retention policies (`/v1/retention`)

### Pluggable Backends & Integrations

- **State Storage** — Memory, Redis, PostgreSQL, or DynamoDB
- **Audit Trail** — Memory, PostgreSQL, ClickHouse, Elasticsearch, or DynamoDB (native TTL & hash-chain CAS)
- **Timeline Projections** — Elasticsearch, ClickHouse, or Memory (backed by the durable local CDC ledger)
- **Providers & Cloud SDKs** — Built-in `log`, `webhook`, `governed-model`, and opt-in `swarm`; 12 messaging/alerting integrations (Email/SMTP/SES, Slack, PagerDuty, Twilio, Teams, plus opt-in `extras-alerting`: OpsGenie, VictorOps, Pushover, Telegram, WeChat Work, Discord); opt-in cloud SDKs for AWS (SNS, SQS, Lambda, EventBridge, SES v2, S3, EC2, AutoScaling), Azure (Blob Storage, Event Hubs), and GCP (Cloud Storage, Cloud Pub/Sub)

### Operations, Observability & Developer Experience

- **Admin UI** — 40-page React + Vite + Tailwind console covering dashboard, dispatch, rules & playground, approvals, chains, executions, workflows, scheduled/recurring actions, governance, workforce, A2A agents, bus & conversations, timeline, swarm, templates, quotas, silences, plugins, DLQ, compliance, analytics, and settings
- **CLI & OpenAPI** — Full terminal CLI (`acteon`) across 20+ command groups, plus auto-generated OpenAPI 3.0 schemas and Swagger UI (`/swagger-ui/`)
- **Polyglot Clients** — Official SDKs for Rust, Python, Node.js/TypeScript, Go, and Java with typed helpers (including governance and federation) plus a generated platform operation catalog covering all 237 finite HTTP operations (244 logical operations with streaming/polymorphic routes)
- **Observability & Resilience** — Prometheus metrics, generated Prometheus alerting rules, prebuilt Grafana dashboards, OpenTelemetry tracing, analytics (`/v1/analytics`), SSE streaming (`/v1/stream`), provider health, administrative circuit breakers, structured DLQ (claim/ack/replay/discard/resolve/drain), and bulk audit replay
- **Formal Verification & Simulation** — 24 TLA+ concurrency specifications (`specs/tla/`, model-checked with TLC), 13 deterministic scenario & replay suites (`scenarios/`), and `acteon-simulation` multi-node testing harness with failure injection and virtual time

## Architecture

All 51 workspace crates are organized under `crates/` by layer:

### Core Components

| Crate | Description |
|-------|-------------|
| `crates/core` | Shared domain models (`Action`, `ActionOutcome`, keys, attachments, DAGs, timeline & governance types) |
| [`crates/client`](crates/client/README.md) | Native Rust HTTP client with typed helpers and generated 237-operation platform catalog |
| `crates/server` | HTTP server (Axum) with OpenAPI documentation, Swagger UI, auth, and background services |
| `crates/gateway` | Dispatch pipeline: locking, rules, execution, chains, workflows, grouping, state machines, A2A engine |
| [`crates/governance`](crates/governance/README.md) | Single-CAS execution authority coordinator: permits, root budgets, credentials, workforce, federation |
| `crates/executor` | Action execution engine with retries, timeouts, governed provider mediation, and dead-lettering |
| `crates/provider` | Core `Provider` trait, provider registry, built-in `log`, `webhook`, and `governed-model` providers |
| `crates/http` | Outbound HTTP transport client abstraction with SSRF `OutboundPolicy` protection |
| `crates/time` | Time abstraction supporting wall clock and deterministic manual virtual time |
| `crates/timeline` | Durable CDC ingestion ledger, Debezium support, cold archive, and current-event projections |
| `crates/crypto` | Cryptographic primitives: AES-256-GCM encryption, Ed25519 / ML-DSA-65 signing, mTLS, PQ hybrid TLS |
| `crates/secrets` | Host-owned `SecretRef` custody pointers resolved only at the final effect boundary |
| [`crates/simulation`](crates/simulation/README.md) | Multi-node testing harness, mock providers, failure injection, and deterministic scenario runner |
| `crates/wasm-runtime` | Sandboxed WASM plugin runtime (Wasmtime) for custom rule evaluations |
| `crates/llm` | LLM guardrail client for AI-assisted safety and content evaluation |
| `crates/embedding` | Vector embedding generation and cosine similarity for semantic routing |
| `crates/ops` | Shared operations client library powering CLI, MCP server, and tests |
| `crates/mcp-server` | Model Context Protocol (MCP) server exposing 47 tools to LLMs and agents |
| `crates/cli` | Terminal CLI (`acteon`) for administration, rules, bus, keys, Alertmanager import, and operations |
| `crates/swarm` | Autonomous agent swarm orchestrator with adversarial critique, evaluation, and recovery |
| `crates/swarm-provider` | Ambient Swarm provider turning multi-agent goals into Acteon actions |
| `crates/bus` | Agentic message bus (Kafka-backed) for topics, schemas, sessions, managed stages, agents, and threads |

### State Backends

| Crate | Description |
|-------|-------------|
| `crates/state/state` | Abstract state store and distributed lock traits |
| `crates/state/memory` | In-memory state backend (zero external dependencies) |
| `crates/state/redis` | Redis state backend (high-throughput distributed locks and CAS) |
| `crates/state/postgres` | PostgreSQL state backend (ACID consistency) |
| `crates/state/dynamodb` | DynamoDB state backend (AWS-native serverless, strong consistency) |

### Audit Backends

| Crate | Description |
|-------|-------------|
| `crates/audit/audit` | Abstract audit trail trait, compliance verification, and hash-chain integrity |
| `crates/audit/memory` | In-memory audit backend |
| `crates/audit/postgres` | PostgreSQL audit backend (ACID, indexed queries, TTL) |
| `crates/audit/clickhouse` | ClickHouse audit backend (columnar analytics) |
| `crates/audit/elasticsearch` | Elasticsearch audit backend (full-text search and ILM) |
| `crates/audit/dynamodb` | DynamoDB audit backend (AWS-native, native TTL, hash-chain CAS) |

### Rules Frontends

| Crate | Description |
|-------|-------------|
| `crates/rules/rules` | Rule engine IR, evaluation engine, and matching predicates |
| `crates/rules/yaml` | YAML rule file parser and schema validator |
| `crates/rules/cel` | Common Expression Language (CEL) frontend |

### Cloud Providers

| Crate | Description |
|-------|-------------|
| `crates/aws` | AWS providers: SNS, SQS, Lambda, EventBridge, SES v2, S3, EC2, AutoScaling |
| `crates/azure` | Azure providers: Blob Storage, Event Hubs |
| `crates/gcp` | GCP providers: Cloud Storage, Cloud Pub/Sub |

### Integrations

| Crate | Description |
|-------|-------------|
| `crates/integrations/webhook` | Generic HTTP webhook dispatcher (Bearer, Basic, HMAC, API key) |
| `crates/integrations/email` | Email provider (SMTP via Lettre, AWS SES v2) |
| `crates/integrations/slack` | Slack Web API / Webhook messaging |
| `crates/integrations/pagerduty` | PagerDuty Events API v2 incident management |
| `crates/integrations/twilio` | Twilio SMS and MMS provider |
| `crates/integrations/teams` | Microsoft Teams Incoming Webhook (MessageCard & Adaptive Card) |
| `crates/integrations/opsgenie` | Atlassian OpsGenie Alert API v2 *(opt-in: `opsgenie` / `extras-alerting`)* |
| `crates/integrations/victorops` | VictorOps / Splunk On-Call REST integration *(opt-in: `victorops` / `extras-alerting`)* |
| `crates/integrations/pushover` | Pushover mobile push notification delivery *(opt-in: `pushover` / `extras-alerting`)* |
| `crates/integrations/telegram` | Telegram Bot messaging *(opt-in: `telegram` / `extras-alerting`)* |
| `crates/integrations/wechat` | WeChat Work (企业微信) notification provider *(opt-in: `wechat` / `extras-alerting`)* |
| `crates/integrations/discord` | Discord Webhook provider with embeds and avatars *(opt-in: `discord` / `extras-alerting`)* |

## Running locally

### Prerequisites

- Rust 1.91.1+ (Edition 2024)
- Cargo

### Quick start (in-memory, no external services)

```sh
cargo run --locked -p acteon-server -- -c examples/quickstart/acteon.toml
```

Run from the repository root. This config starts `http://127.0.0.1:8080` with
in-memory state, suppression/deduplication rules, and a log provider named `email`
that sends no real email. Follow the [verified quick start](docs/book/getting-started/quickstart.md)
for complete dispatch requests and expected responses. Omitting `-c` loads the
repository's separate `acteon.toml` demo if present; it does not force defaults.
You can then:

- Open the **Admin UI** at [http://127.0.0.1:8080/](http://127.0.0.1:8080/) after building it with `cd ui && npm ci && npm run build`
- Open **Swagger UI** at [http://127.0.0.1:8080/swagger-ui/](http://127.0.0.1:8080/swagger-ui/)
- Fetch the **OpenAPI spec** at [http://127.0.0.1:8080/api-doc/openapi.json](http://127.0.0.1:8080/api-doc/openapi.json)
- Hit the **health endpoint**: `curl http://127.0.0.1:8080/health`

### Server feature flags

`acteon-server` enables `redis` by default (`--no-default-features` builds a memory-only binary). Opt into additional backends, cloud SDKs, messaging providers, or subsystems with `--features`:

- **Backends**: `redis` *(default)*, `postgres`, `clickhouse`, `dynamodb`, `elasticsearch`, `all-backends`
- **Cloud providers**: `aws-sns`, `aws-lambda`, `aws-eventbridge`, `aws-sqs`, `aws-ses`, `aws-s3`, `aws-ec2`, `aws-autoscaling` (or `aws-all`); `azure-blob`, `azure-eventhubs` (or `azure-all`); `gcp-pubsub`, `gcp-storage` (or `gcp-all`)
- **Opt-in messaging**: `opsgenie`, `victorops`, `pushover`, `telegram`, `wechat`, `discord` (or `extras-alerting`)
- **Subsystems**: `bus` (Kafka Agentic Bus & managed stages), `swarm` (ambient Swarm provider), `timeline-archive` (cold CDC archive)

### CLI options

```
cargo run -p acteon-server -- [OPTIONS] [COMMAND]

Options:
  -c, --config <PATH>                  Path to TOML config file [default: acteon.toml]
      --host <HOST>                    Override bind host
      --port <PORT>                    Override bind port
      --allow-unauthenticated-remote   Permit an unauthenticated non-loopback listener for development

Commands:
  encrypt           Encrypt a value for use in auth.toml (reads from stdin)
  migrate           Run database migrations for configured backends, then exit
  scope-upgrade     Preview or apply a reviewed authority protocol cutover (`--review-digest`)
  a2a-push-cutover  Preview or apply the reviewed backend-wide A2A callback cutover (`--review-digest`)
```

Examples:

```sh
# Custom port
cargo run -p acteon-server -- --port 3000

# With a config file
cargo run -p acteon-server -- -c my-config.toml

# Run database migrations before first start
scripts/migrate.sh -c my-config.toml
```

### Configuration

Create an `acteon.toml` file (all sections are optional—defaults are shown; see [`examples/full.toml`](examples/full.toml) and [`examples/timeline.toml`](examples/timeline.toml) for TLS/mTLS/PQ, signing, compliance, WASM, timeline, and telemetry options):

```toml
[server]
host = "127.0.0.1"
port = 8080
# shutdown_timeout_seconds = 30  # Max time to wait for pending tasks during shutdown

[ui]
# enabled = true
# dist_path = "ui/dist"

[state]
backend = "memory"   # "memory", "redis", "postgres", or "dynamodb"
# url = "redis://localhost:6379"
# prefix = "acteon"
# region = "us-east-1"       # DynamoDB only
# table_name = "acteon"      # DynamoDB only

[audit]
# enabled = false
# backend = "memory"         # "memory", "postgres", "clickhouse", "elasticsearch", or "dynamodb"
# url = "postgres://acteon:acteon@localhost:5432/acteon"
# prefix = "acteon_"
# ttl_seconds = 2592000      # 30 days
# cleanup_interval_seconds = 3600
# store_payload = true

[rules]
# directory = "./rules"      # Path to YAML rule files

[executor]
# max_retries = 3
# timeout_seconds = 30
# max_concurrent = 100
# dlq_enabled = false
# dlq_retention_seconds = 604800  # Optional DLQ retention (7 days)

[auth]
# enabled = false
# config_path = "auth.toml"   # Path to auth config file
# watch = true                # Hot-reload on file changes

[tls]
# enabled = false             # Server & client mTLS + post-quantum hybrid TLS

[signing]
# enabled = false             # Ed25519, ML-DSA-65, or Ed25519+ML-DSA-65 action signing

[compliance]
# mode = "none"               # "none", "soc2", or "hipaa"

[audit.redact]
# enabled = false
# fields = ["password", "token", "api_key", "secret"]
# placeholder = "[REDACTED]"
```

### Environment

Set the `RUST_LOG` environment variable to control log verbosity:

```sh
RUST_LOG=debug cargo run -p acteon-server
```

## Development with backends

The `docker-compose.yml` ships with profiles for every supported backend, Kafka bus, and monitoring stack. Redis runs by default; all others are opt-in.

### Available services

| Service | Role | Docker profile | Default URL |
|---------|------|----------------|-------------|
| Memory | state, audit, timeline | *(none)* | n/a |
| Redis | state | *(default)* | `redis://localhost:6379` |
| PostgreSQL | state, audit | `postgres` | `postgres://acteon:acteon@localhost:5432/acteon` |
| ClickHouse | audit, timeline | `clickhouse` | `http://localhost:8123` |
| Elasticsearch | audit, timeline | `elasticsearch` | `http://localhost:9200` |
| DynamoDB Local | state, audit | `dynamodb` | `http://localhost:8000` |
| Apache Kafka (KRaft) | agentic bus & stages | `kafka` | `localhost:9092` |
| Prometheus & Grafana | metrics & dashboards | `monitoring` | `http://localhost:9090` / `http://localhost:3000` |

### Starting backends

```sh
# Start Redis (default, always runs)
docker compose up -d

# Start a single optional backend or service
docker compose --profile postgres up -d
docker compose --profile kafka up -d

# Start multiple profiles at once
docker compose --profile postgres --profile elasticsearch --profile monitoring up -d
```

### Example configurations

Ready-to-use config files are provided in the `examples/` directory. Pair each one with the matching Docker profile:

```sh
# Redis state (default Docker services)
docker compose up -d
cargo run -p acteon-server -- -c examples/redis.toml

# PostgreSQL state + audit
docker compose --profile postgres up -d
scripts/migrate.sh -c examples/postgres.toml
cargo run -p acteon-server --features postgres -- -c examples/postgres.toml

# ClickHouse audit (with Redis state)
docker compose --profile clickhouse up -d
scripts/migrate.sh -c examples/clickhouse.toml
cargo run -p acteon-server --features clickhouse -- -c examples/clickhouse.toml

# Redis state + Elasticsearch audit
docker compose --profile elasticsearch up -d
cargo run -p acteon-server --features elasticsearch -- -c examples/elasticsearch-audit.toml

# DynamoDB Local state + audit
docker compose --profile dynamodb up -d
scripts/migrate.sh -c examples/dynamodb.toml
cargo run -p acteon-server --features dynamodb -- -c examples/dynamodb.toml

# ClickHouse audit + Elasticsearch event timeline
docker compose --profile clickhouse --profile elasticsearch up -d
cargo run -p acteon-server --features clickhouse,elasticsearch -- -c examples/timeline.toml
```

### Combining backends

State, audit, and timeline backends are independent. You can mix any state backend with any audit or timeline backend:

```toml
# Redis for state, PostgreSQL for audit
[state]
backend = "redis"
url = "redis://localhost:6379"

[audit]
enabled = true
backend = "postgres"
url = "postgres://acteon:acteon@localhost:5432/acteon"
```

```sh
docker compose --profile postgres up -d
scripts/migrate.sh -c acteon.toml
cargo run -p acteon-server --features postgres -- -c acteon.toml
```

## API endpoints

Representative routes across the platform (237 finite HTTP operations plus streaming/polymorphic endpoints are checked against the OpenAPI router manifest in `/swagger-ui/`):

| Method | Path | Description |
|--------|------|-------------|
| **System, Identity & Observability** |||
| GET | `/health` | Health check with provider status and metrics snapshot |
| GET | `/metrics`, `/metrics/prometheus` | Dispatch counters and Prometheus exposition with retention gauges |
| GET | `/v1/metrics/alerts/prometheus.yaml` | Generated Prometheus alerting rules for active configuration |
| GET | `/v1/analytics` | Multi-dimensional dispatch and outcome analytics |
| GET | `/v1/auth/identity` | Authenticated credential identity, role, grants, and stable principal |
| GET | `/.well-known/acteon-signing-keys` | Published action-signing public key set |
| **Dispatch, Approvals & Streams** |||
| POST | `/v1/dispatch`, `/v1/dispatch/batch` | Dispatch single or batched actions (supports `?dry_run=true` & `Idempotency-Key`) |
| GET | `/v1/approvals` | List, inspect, approve, or reject pending human approvals |
| GET | `/v1/stream`, `/v1/subscribe/{entity_type}/{entity_id}` | Server-Sent Events (SSE) live outcome and entity streams |
| **Rules, Policy & Extensions** |||
| GET / POST | `/v1/rules`, `/v1/rules/reload`, `/v1/rules/evaluate`, `/v1/rules/coverage` | List, hot-reload, enable/disable, dry-run evaluate, and measure rule coverage |
| GET / POST | `/v1/quotas`, `/v1/silences`, `/v1/time-intervals` | Tenant quotas, Alertmanager-compatible silences, and temporal routing windows |
| GET / POST | `/v1/templates`, `/v1/templates/profiles`, `/v1/templates/render` | Payload template CRUD, profiles, and rendering |
| GET / DELETE | `/v1/plugins` | Manage sandboxed WASM rule plugins |
| POST | `/v1/embeddings/similarity` | Evaluate vector embedding cosine similarity for semantic routing |
| **Execution Authority, Workforce & Federation** |||
| GET / POST | `/v1/governance`, `/v1/governance/permits`, `/v1/governance/changes` | Inspect permitted routes, issue bounded execution permits, and record interventions |
| GET / POST | `/v1/governance/executions/{id}`, `.../correlation`, `.../reconciliation` | Inspect governed execution attempts, correlate receipts, and reconcile outcomes |
| GET / POST | `/v1/workforce`, `/v1/workforce/changes` | Manage teams, memberships, ownership, duty assignments, and representation mandates |
| GET / POST | `/v1/governance/federation/trusts`, `.../deliveries` | Manage cross-domain federation trusts, delivery evidence, and reconciliation |
| GET / POST | `/a2a/federation/agents/{agent}/capabilities`, `/a2a/federation/envelopes:import` | Fetch signed peer capability cards, import attenuated authority, and invoke federated agents |
| **Durable Execution, Workflows & Scheduling** |||
| GET / POST | `/v1/chains`, `/v1/chains/{id}/dag`, `/v1/chains/definitions` | Manage chain definitions, running instances, history, cancellation, and DAGs |
| GET / POST | `/v1/executions`, `/v1/executions/{id}/history`, `.../signal/{name}`, `.../reset` | Inspect durable execution histories, send signals, update attributes, and reset runs |
| POST | `/v1/queues/{queue}/poll`, `/v1/queues/tasks/{id}/complete` | Worker task queue polling, leases, heartbeats, completion, and failure reporting |
| POST / GET | `/v1/workflows/start`, `/v1/workflows/executions/{id}` | Start and control code-based durable workflows, checkpoints, signals, and children |
| GET / POST | `/v1/recurring`, `/v1/recurring/{id}/pause`, `.../resume`, `.../backfill` | Manage recurring cron actions and backfills |
| **A2A Protocol & Swarm** |||
| POST | `/a2a`, `/a2a/v1/message:send` | A2A JSON-RPC 2.0 and REST task submission |
| GET / POST | `/a2a/v1/tasks/{id}`, `.../events`, `.../pushNotificationConfigs` | A2A task status, SSE events, push webhook configs, and `/v1/a2a/push-dlq` |
| GET / POST | `/a2a/agents/{agent}/v1/tasks/{id}/...` | Agent-scoped tasks, authorization challenges, peer handoffs, and federated exports |
| GET | `/a2a/.well-known/agent.json`, `/a2a/.well-known/agent-card.json` | Authenticated A2A agent discovery cards |
| GET / POST | `/v1/swarm/runs`, `/v1/swarm/runs/{run_id}/cancel` | Inspect and cancel autonomous agent swarm runs |
| **Agentic Message Bus & Event Timeline** |||
| GET / POST | `/v1/bus/topics`, `/v1/bus/publish`, `/v1/bus/schemas` | Kafka-backed bus topics, schema-validated publishing, and JSON Schema registry |
| GET / POST | `/v1/bus/subscriptions`, `.../sessions`, `.../ack`, `.../lag` | Durable subscriptions, live acknowledged receipt sessions, lag, and dead-lettering |
| GET / POST | `/v1/bus/stages/{id}`, `.../control`, `.../quarantine` | Managed stream stages, lifecycle controls, and quarantine replay |
| GET / POST | `/v1/bus/agents`, `/v1/bus/conversations`, `/v1/bus/approvals` | Agent registry & admin state, conversation threads, tool envelopes, chunks, and bus approvals |
| POST / GET | `/v1/timeline/changes`, `/v1/timeline/query`, `/v1/timeline/replays` | Ingest CDC changes, query current event projections, inspect ledger status, and replay |
| **Audit, Compliance & Resilience** |||
| GET / POST | `/v1/audit`, `/v1/audit/replay`, `/v1/audit/verify` | Query audit records, bulk replay actions, and verify SHA-256 compliance hash chain |
| GET | `/v1/compliance/status`, `/v1/actions/{id}/verify`, `/v1/retention` | Compliance mode status, action signature verification, and per-tenant retention policies |
| GET / POST | `/v1/providers/health`, `/admin/circuit-breakers/{provider}/trip` | Provider health metrics and circuit-breaker trip/reset controls |
| GET / POST | `/v1/dlq/entries`, `/v1/dlq/drain`, `/v1/dlq/stats` | Inspect, claim, acknowledge, replay, discard, resolve, or drain dead-letter records |

Full OpenAPI 3.0 schemas and interactive testing are available in Swagger UI (`/swagger-ui/`).

## Event Grouping & State Machines

### State Machine Rules

Track event lifecycle through configurable states with automatic timeout transitions:

```yaml
# rules/alert-lifecycle.yaml
rules:
  - name: alert-state-machine
    condition:
      field: action.action_type
      eq: alert
    action:
      type: state_machine
      state_machine: alert
      fingerprint_fields:
        - action_type
        - metadata.cluster
        - metadata.service
```

Configure state machines in your `acteon.toml`:

```toml
[[state_machines]]
name = "alert"
initial_state = "firing"
states = ["firing", "acknowledged", "resolved"]

[[state_machines.transitions]]
from = "firing"
to = "acknowledged"

[[state_machines.transitions]]
from = "acknowledged"
to = "resolved"

[[state_machines.timeouts]]
state = "firing"
after_seconds = 3600
transition_to = "stale"
```

### Event Grouping

Batch related events for consolidated notifications:

```yaml
rules:
  - name: group-cluster-alerts
    condition:
      field: action.action_type
      starts_with: cluster_
    action:
      type: group
      group_by:
        - metadata.cluster
        - metadata.severity
      group_wait_seconds: 60      # Wait before first notification
      group_interval_seconds: 300 # Min time between notifications
      max_group_size: 100
```

### Inhibition

Suppress dependent events when parent events are active using expression functions:

```yaml
rules:
  - name: inhibit-pod-alerts-on-cluster-down
    condition:
      all:
        - field: action.action_type
          starts_with: pod_
        - call: has_active_event
          args: [cluster_down, action.metadata.cluster]
    action:
      type: suppress
      reason: "Cluster is down"
```

Available expression functions for state lookups:
- `has_active_event(event_type, label_value)` — Check if an active event exists
- `get_event_state(fingerprint)` — Get current state of an event
- `event_in_state(fingerprint, state)` — Check if event is in a specific state

## Lock consistency

Acteon uses distributed locks to ensure only one instance processes a given action at a time. The consistency guarantees vary by backend:

| Backend | Failover Behavior | Recommendation |
|---------|-------------------|----------------|
| Redis (single) | Strong mutual exclusion | Good for development, single-node production |
| Redis (Sentinel/Cluster) | Lock may be lost during failover | Use only if occasional duplicates are acceptable |
| PostgreSQL | Locks survive failover (ACID) | Recommended for strong consistency |
| DynamoDB | Strong consistency available | Recommended for strong consistency |
| Memory | Single-process only | Development/testing only |

If your application requires strict mutual exclusion guarantees (e.g., financial transactions), use PostgreSQL or DynamoDB as your state backend. The Redis backend is suitable for scenarios where occasional duplicate processing during rare failover events is acceptable.

## Testing, Simulation & Formal Verification

The `acteon-simulation` crate provides multi-node testing, failure injection, and deterministic replay:

```rust
use acteon_simulation::prelude::*;
use acteon_core::Action;

#[tokio::test]
async fn test_deduplication() {
    let harness = SimulationHarness::start(
        SimulationConfig::builder()
            .nodes(1)
            .add_recording_provider("email")
            .add_rule_yaml(DEDUP_RULE)
            .build()
    ).await.unwrap();

    let action = Action::new("ns", "tenant", "email", "notify", json!({}))
        .with_dedup_key("unique-key");

    harness.dispatch(&action).await.unwrap().assert_executed();
    harness.dispatch(&action).await.unwrap().assert_deduplicated();

    harness.provider("email").unwrap().assert_called(1);
    harness.teardown().await.unwrap();
}
```

### Capabilities

- **RecordingProvider & FailingProvider**: Capture calls and inject timeouts, connection errors, or rate limits (`FailureMode::EveryN`, `FirstN`, `Probabilistic`)
- **Mixed Backends & Virtual Time**: Exercise any combination of state/audit backends and advance deterministic clocks for deadlines, retries, and retention
- **Deterministic Scenario & Replay Suites (`scenarios/`)**: 13 executable evaluation and recovery suites (`scripts/ci/scenarios.sh memory redis postgres`) verifying replay determinism across Memory, Redis, and PostgreSQL
- **Formal TLA+ Specifications (`specs/tla/`)**: 24 TLA+ concurrency specs (locks, dedup, approvals, chains, circuit breakers, quotas, hash chains, key rotation, A2A tasks, message bus, retention/stale-task reapers) model-checked with TLC (`./specs/tla/ci/run-tlc.sh`)

### Running Simulations

```sh
# Single backend simulations
cargo run -p acteon-simulation --example redis_simulation --features redis
cargo run -p acteon-simulation --example postgres_simulation --features postgres

# Mixed backend simulations (e.g., Redis state + PostgreSQL audit)
cargo run -p acteon-simulation --example mixed_backends_simulation \
  --features "redis,postgres" -- redis-postgres

# Deterministic scenario & replay suites
scripts/ci/scenarios.sh memory

# TLA+ model checking (requires Java 11+)
./specs/tla/ci/run-tlc.sh
```

See the [acteon-simulation README](crates/simulation/README.md) for full documentation.

## Client Libraries

Official client libraries are available for five languages. All clients derive tenant context from the configured credential, decode all 17 dispatch outcome variants, provide typed governance and cross-domain federation helpers, and expose a generated platform operation catalog for every finite HTTP route:

| Language | Package | Documentation |
|----------|---------|---------------|
| Rust | `acteon-client` | [README](crates/client/README.md) |
| Python | `acteon-client` | [README](clients/python/README.md) |
| Node.js/TypeScript | `@acteon/client` | [README](clients/nodejs/README.md) |
| Go | `github.com/penserai/acteon/clients/go/acteon` | [README](clients/go/README.md) |
| Java | `com.acteon:acteon-client` | [README](clients/java/README.md) |

### Quick Examples

**Rust:**
```rust
let client = ActeonClient::new("http://localhost:8080");
let action = ActionRequest::new("email", "send", json!({"to": "user@example.com"}));
let outcome = client.dispatch(&action).await?;
```

**Python:**
```python
client = ActeonClient("http://localhost:8080")
action = Action("email", "send", {"to": "user@example.com"})
outcome = client.dispatch(action)
```

**Node.js/TypeScript:**
```typescript
const client = new ActeonClient("http://localhost:8080");
const action = createAction("email", "send", { to: "user@example.com" });
const outcome = await client.dispatch(action);
```

**Go:**
```go
client := acteon.NewClient("http://localhost:8080")
action := acteon.NewAction("email", "send", map[string]any{"to": "user@example.com"})
outcome, _ := client.Dispatch(ctx, action)
```

**Java:**
```java
ActeonClient client = new ActeonClient("http://localhost:8080");
Action action = new Action("email", "send", Map.of("to", "user@example.com"));
ActionOutcome outcome = client.dispatch(action);
```

See the [clients directory](clients/README.md) and [SDK coverage & contracts](https://penserai.github.io/acteon/api/sdk-coverage/) for full documentation.

## Tests

```sh
cargo test --workspace --lib --bins --tests
```

## Linting

```sh
cargo clippy --workspace --no-deps -- -D warnings
cargo fmt --all -- --check
```

## License

Copyright 2026 Renzo C. Sanchez-Silva

Licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE) for details.
