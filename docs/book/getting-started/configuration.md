# Configuration Reference

Acteon is configured via a TOML file (default: `acteon.toml`). Defaults support a small local setup; enable and configure the providers,
identity controls, storage, and optional runtimes your deployment uses. The
[platform overview](../concepts/index.md) explains how these components fit together.

## CLI Options

```
cargo run -p acteon-server -- [OPTIONS] [COMMAND]

Options:
  -c, --config <PATH>   Path to TOML config file [default: acteon.toml]
      --host <HOST>      Override bind host
      --port <PORT>      Override bind port

Commands:
  encrypt   Encrypt a value for use in auth.toml (reads from stdin)
  migrate   Run database migrations for configured backends, then exit
  a2a-push-cutover  Preview or apply the reviewed backend-wide A2A callback cutover
```

CLI flags override values in the config file.

### Database Migrations

Before starting the server for the first time (or after upgrading), run migrations to create or update database schemas:

```bash
# Using the wrapper script (auto-detects backend from config)
scripts/migrate.sh -c acteon.toml

# Or directly via cargo
cargo run -p acteon-server --features postgres -- -c acteon.toml migrate
```

Migrations are idempotent and safe to run multiple times. They use `CREATE TABLE IF NOT EXISTS` and `ALTER TABLE ADD COLUMN IF NOT EXISTS` patterns. Backends that don't require schemas (memory, Redis) are no-ops.

## Full Configuration

```toml title="acteon.toml"
# ─── Server ───────────────────────────────────────────────
[server]
host = "127.0.0.1"                  # Bind address
port = 8080                          # Bind port
# shutdown_timeout_seconds = 30      # Graceful shutdown drain time
# max_sse_connections_per_tenant = 10  # Max concurrent SSE connections per tenant

# ─── State Backend ────────────────────────────────────────
[state]
backend = "memory"                   # "memory" | "redis" | "postgres" | "dynamodb"
# url = "redis://localhost:6379"     # Connection URL (redis, postgres, dynamodb-local)
# prefix = "acteon"                  # Key/table prefix
# region = "us-east-1"              # AWS region (DynamoDB only)
# table_name = "acteon_state"       # Table name (DynamoDB only)

# ─── Audit Trail ──────────────────────────────────────────
[audit]
enabled = false                      # Enable audit recording
backend = "memory"                   # "memory" | "postgres" | "clickhouse" | "elasticsearch"
# url = "postgres://..."            # Connection URL
prefix = "acteon_"                   # Table/index prefix
ttl_seconds = 2592000                # Record TTL (30 days)
cleanup_interval_seconds = 3600      # Background cleanup interval
store_payload = true                 # Store action payloads in audit

# ─── Audit Redaction ──────────────────────────────────────
[audit.redact]
enabled = false                      # Enable field redaction
fields = ["password", "token", "api_key", "secret"]  # Fields to redact
placeholder = "[REDACTED]"           # Replacement text

# ─── Rules ────────────────────────────────────────────────
[rules]
# directory = "./rules"              # YAML rule files directory

# ─── Executor ─────────────────────────────────────────────
[executor]
max_retries = 3                      # Max retry attempts per action
timeout_seconds = 30                 # Per-action execution timeout
max_concurrent = 10                  # Max concurrent executions
dlq_enabled = false                  # Enable the dead-letter queue
# dlq_retention_seconds = 604800      # Optional DLQ retention (7 days)

# ─── Providers ───────────────────────────────────────────
# [[providers]]
# name = "email"
# type = "email"
# from_address = "noreply@example.com"

# [[providers]]
# name = "alert-fanout"
# type = "aws-sns"
# aws_region = "us-east-1"
# topic_arn = "arn:aws:sns:us-east-1:123:alerts"
# aws_endpoint_url = "http://localhost:4566"  # LocalStack

# [[providers]]
# name = "archive"
# type = "aws-s3"
# aws_region = "us-east-1"
# bucket_name = "my-bucket"
# object_prefix = "acteon/"

# ─── Authentication ───────────────────────────────────────
# Users and API keys live in auth.toml, a separate file referenced from
# here. Each principal is authorized via a list of grants that scope them
# to specific tenants, namespaces, providers, and action types. Tenant
# grants support hierarchical matching — a grant on "acme" covers
# "acme.us-east" and "acme.us-east.prod". See the "API Key Scoping"
# feature page for the full grant model and worked examples.
[auth]
enabled = false                      # Enable authentication
# config_path = "auth.toml"         # Path to auth config (relative to acteon.toml)
# watch = true                       # Hot-reload auth.toml on file changes

# ─── Background Processing ───────────────────────────────
[background]
# tick_interval_ms = 1000           # Background loop tick interval
# group_flush_timeout_ms = 60000    # Group flush wait time
# timeout_check_batch_size = 100    # Batch size for timeout checks
# enable_scheduled_actions = false  # Enable scheduled action processing
# scheduled_check_interval = 5     # Scheduled action poll interval (seconds)
# enable_recurring_actions = false  # Enable recurring action processing
# recurring_check_interval_seconds = 5  # Recurring action poll interval (seconds)

# ─── State Machines ───────────────────────────────────────
[[state_machines]]
name = "alert"
initial_state = "firing"
states = ["firing", "acknowledged", "resolved", "stale"]

[[state_machines.transitions]]
from = "firing"
to = "acknowledged"

[[state_machines.transitions]]
from = "acknowledged"
to = "resolved"

[[state_machines.transitions]]
from = "firing"
to = "resolved"

[[state_machines.timeouts]]
state = "firing"
after_seconds = 3600
transition_to = "stale"

# ─── Task Chains ──────────────────────────────────────────
[[chains]]
name = "search-summarize-email"
on_failure = "abort"                 # "abort" | "abort_no_dlq"
# timeout_seconds = 604800          # Chain-level timeout (7 days)

[[chains.steps]]
name = "search"
provider = "search-api"
action_type = "web_search"
# delay_seconds = 0                 # Delay before execution
# on_failure = "abort"              # "abort" | "skip" | "dlq"

[[chains.steps]]
name = "summarize"
provider = "llm"
action_type = "summarize"

[[chains.steps]]
name = "send-email"
provider = "email"
action_type = "send_email"

# ─── Circuit Breaker ─────────────────────────────────────
[circuit_breaker]
enabled = false                      # Enable circuit breakers
failure_threshold = 5                # Consecutive failures to open
success_threshold = 2                # Consecutive successes to close
recovery_timeout_seconds = 60        # Seconds before probing

# Per-provider overrides
# [circuit_breaker.providers.email]
# failure_threshold = 10
# recovery_timeout_seconds = 120
# fallback_provider = "webhook"

# ─── LLM Guardrails ──────────────────────────────────────
[llm_guardrail]
# endpoint = "https://api.openai.com/v1/chat/completions"
# model = "gpt-4"
# api_key_env = "OPENAI_API_KEY"
# policy = "block"                  # "block" | "flag"
# temperature = 0.0
# max_tokens = 256

# ─── Embedding / Semantic Routing ────────────────────────
[embedding]
# enabled = false
# endpoint = "https://api.openai.com/v1/embeddings"
# model = "text-embedding-3-small"
# api_key = ""                      # Supports ENC[...] encrypted values
# timeout_seconds = 10
# fail_open = true                  # Return similarity 0.0 on API failure
# topic_cache_capacity = 10000      # Max cached topic embeddings
# topic_cache_ttl_seconds = 3600    # Topic cache TTL (1 hour)
# text_cache_capacity = 1000        # Max cached text embeddings
# text_cache_ttl_seconds = 60       # Text cache TTL (1 minute)

# ─── Telemetry / Distributed Tracing ────────────────────
[telemetry]
# enabled = false                    # Enable OpenTelemetry tracing
# endpoint = "http://localhost:4317" # OTLP collector endpoint
# service_name = "acteon"            # Service name in traces
# sample_ratio = 1.0                 # 0.0 (none) to 1.0 (all)
# protocol = "grpc"                  # "grpc" (port 4317) or "http" (port 4318)
# timeout_seconds = 10               # Exporter timeout

# [telemetry.resource_attributes]
# "deployment.environment" = "production"
# "service.instance.id" = "acteon-01"

# ─── Payload Encryption at Rest ──────────────────────────
[encryption]
# enabled = false                    # Enable AES-256-GCM payload encryption

# ─── Tenant Quota Enforcement ────────────────────────────
[quotas]
# enabled = true                     # Enable tenant quota limits
# default_window = "daily"          # Default quota window
# default_overage_behavior = "block" # "block" | "drop" | "warn"
# policies_file = "quotas.toml"     # Static quota policies manifest
# watch = true                       # Hot-reload quotas file on changes

# ─── Payload Templates & Profiles ────────────────────────
[templates]
# manifest_file = "templates.toml"  # TOML template/profile manifest
# watch = true                       # Hot-reload templates on changes

# ─── Compliance Mode ─────────────────────────────────────
[compliance]
# mode = "soc2"                      # "none" | "soc2" | "hipaa"
# sync_audit_writes = true           # Force synchronous audit writes
# immutable_audit = false            # Prevent audit record mutation
# hash_chain = true                  # Cryptographic SHA-256 chain verification

# ─── WASM Plugin Runtime ─────────────────────────────────
[wasm]
# enabled = false                    # Enable WASM plugin execution
# plugin_dir = "./plugins"           # Directory containing .wasm files
# default_memory_limit_bytes = 16777216  # 16 MB limit per plugin
# default_timeout_ms = 100           # Per-execution timeout

# ─── TLS / Mutual TLS (mTLS) ─────────────────────────────
[tls]
# enabled = false
#
# [tls.server]
# cert_path = "certs/server.crt"
# key_path = "certs/server.key"
# client_ca_path = "certs/ca.crt"     # Enable inbound mTLS client verification
# min_version = "1.2"                 # "1.2" (default) or "1.3"
# post_quantum = "hybrid_preferred"   # "hybrid_preferred", "hybrid_required", or "classical"
#
# [tls.client]
# cert_path = "certs/client.crt"
# key_path = "certs/client.key"
# ca_bundle_path = "certs/ca-bundle.crt"
# danger_accept_invalid_certs = false
# min_version = "1.2"
# post_quantum = "hybrid_preferred"

# ─── Action Signing & Verification ───────────────────────
[signing]
# enabled = false                     # Verify action signatures (Ed25519, ML-DSA-65, Ed25519+ML-DSA-65)
# reject_unsigned = false             # Reject dispatches without a valid signature
# reject_replay = false               # Reject duplicate action IDs within replay_ttl_seconds
# replay_ttl_seconds = 86400          # Replay-protection window (24h)
# server_key = "ENC[AES256-GCM,...]"  # Optional secret key for server-originated actions
# server_key_algorithm = "Ed25519+ML-DSA-65"
# server_signer_id = "acteon-server"
#
# [[signing.keyring]]
# signer_id = "ci-bot"
# kid = "k0"
# algorithm = "Ed25519+ML-DSA-65"     # Optional; inferred from public_key length when omitted
# public_key = "base64-or-hex-public-key"
# tenants = ["*"]
# namespaces = ["*"]

# ─── Attachments ─────────────────────────────────────────
[attachments]
# max_inline_bytes = 5242880         # 5 MB max per attachment
# max_attachments_per_action = 10    # Max attachments per action

# ─── Rate Limiting ───────────────────────────────────────
[rate_limit]
# enabled = false                    # Enable per-tenant sliding window rate limits
# config_path = "ratelimit.toml"    # Path to rate limit rules

# ─── Agentic Message Bus ─────────────────────────────────
[bus]
# enabled = false                    # Enable Kafka-backed agentic message bus
# [bus.kafka]
# bootstrap_servers = "localhost:9092"
# client_id = "acteon-bus"
# produce_timeout_ms = 5000
# transactional_id = "acteon-node-1" # Optional transactional producer
```

## Section Details

### `[server]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `host` | string | `"127.0.0.1"` | Bind address |
| `port` | u16 | `8080` | Bind port |
| `shutdown_timeout_seconds` | u64 | `30` | One overall deadline for HTTP/HTTPS requests, workers, audit and telemetry; SSE streams close when shutdown starts |
| `max_sse_connections_per_tenant` | usize | `10` | Max concurrent SSE stream connections per tenant |

### `[state]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `backend` | string | `"memory"` | Backend type |
| `url` | string | — | Connection URL |
| `prefix` | string | `"acteon"` | Key prefix for all state entries |
| `region` | string | — | AWS region (DynamoDB only) |
| `table_name` | string | — | Table name (DynamoDB only) |

### `[audit]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Enable audit trail recording |
| `backend` | string | `"memory"` | Backend type |
| `url` | string | — | Connection URL |
| `prefix` | string | `"acteon_"` | Table/index prefix |
| `ttl_seconds` | u64 | `2592000` | Record time-to-live (30 days) |
| `cleanup_interval_seconds` | u64 | `3600` | Background cleanup frequency |
| `store_payload` | bool | `true` | Include action payloads in audit records |

### `[audit.redact]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Enable field redaction |
| `fields` | string[] | `["password", "token", "api_key", "secret"]` | Field names to redact |
| `placeholder` | string | `"[REDACTED]"` | Replacement text |

### `[rules]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `directory` | string | — | Path to directory containing YAML rule files |

!!! tip "Hot Reload"
    When a `directory` is specified, Acteon watches the directory for changes and automatically reloads rules. You can also trigger a manual reload via `POST /v1/rules/reload`.

### `[executor]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `max_retries` | u32 | `3` | Maximum retry attempts per action |
| `timeout_seconds` | u64 | `30` | Per-action execution timeout |
| `max_concurrent` | usize | `10` | Maximum concurrent action executions |
| `dlq_enabled` | bool | `false` | Enable the dead-letter queue |
| `dlq_retention_seconds` | u64? | — | Remove built-in action DLQ entries at this age |

### `[auth]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Enable authentication |
| `config_path` | string | — | Path to auth configuration file |
| `watch` | bool | `true` | Hot-reload auth config on file changes |

See [Authentication](../api/authentication.md) for auth config file format.

### `[circuit_breaker]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Enable circuit breakers |
| `failure_threshold` | u32 | `5` | Consecutive failures before opening |
| `success_threshold` | u32 | `2` | Consecutive successes in `HalfOpen` to close |
| `recovery_timeout_seconds` | u64 | `60` | Seconds in `Open` before probing |

#### `[circuit_breaker.providers.<name>]`

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `failure_threshold` | u32 | No | Override default failure threshold |
| `success_threshold` | u32 | No | Override default success threshold |
| `recovery_timeout_seconds` | u64 | No | Override default recovery timeout |
| `fallback_provider` | string | No | Provider to reroute to when circuit is open |

Per-provider fields inherit from the defaults when not specified. The `fallback_provider` must reference a registered provider and cannot reference itself.

See [Circuit Breaker](../features/circuit-breaker.md) for feature documentation.

### `[[state_machines]]`

| Field | Type | Description |
|-------|------|-------------|
| `name` | string | State machine identifier (referenced in rules) |
| `initial_state` | string | State for new events |
| `states` | string[] | Valid state names |

#### `[[state_machines.transitions]]`

| Field | Type | Description |
|-------|------|-------------|
| `from` | string | Source state |
| `to` | string | Target state |

#### `[[state_machines.timeouts]]`

| Field | Type | Description |
|-------|------|-------------|
| `state` | string | State that triggers timeout |
| `after_seconds` | u64 | Timeout duration |
| `transition_to` | string | Target state on timeout |

### `[[chains]]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `name` | string | — | Chain identifier (referenced in rules) |
| `on_failure` | string | `"abort"` | `"abort"` or `"abort_no_dlq"` |
| `timeout_seconds` | u64 | 604800 | Overall chain timeout (7 days) |

See [Task Chains](../features/chains.md) for detailed chain configuration.

### `[embedding]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Enable the embedding provider |
| `endpoint` | string | `"https://api.openai.com/v1/embeddings"` | OpenAI-compatible embeddings API endpoint |
| `model` | string | `"text-embedding-3-small"` | Embedding model name |
| `api_key` | string | `""` | API key (supports `ENC[...]` encrypted values) |
| `timeout_seconds` | u64 | `10` | Request timeout |
| `fail_open` | bool | `true` | Return similarity `0.0` on API failure instead of erroring |
| `topic_cache_capacity` | u64 | `10000` | Max cached topic embeddings |
| `topic_cache_ttl_seconds` | u64 | `3600` | Topic cache TTL (1 hour) |
| `text_cache_capacity` | u64 | `1000` | Max cached text embeddings |
| `text_cache_ttl_seconds` | u64 | `60` | Text cache TTL (1 minute) |

!!! tip "Secret Management"
    The `api_key` field supports encrypted values. Set `ACTEON_AUTH_KEY` and use `acteon-server encrypt` to generate an `ENC[...]` token. See [Semantic Routing](../features/semantic-routing.md) for details.

See [Semantic Routing](../features/semantic-routing.md) for feature documentation.

### `[telemetry]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Enable OpenTelemetry distributed tracing |
| `endpoint` | string | `"http://localhost:4317"` | OTLP exporter endpoint |
| `service_name` | string | `"acteon"` | Service name reported in traces |
| `sample_ratio` | f64 | `1.0` | Sampling ratio (`0.0` = none, `1.0` = all requests) |
| `protocol` | string | `"grpc"` | OTLP transport: `"grpc"` (port 4317) or `"http"` (port 4318) |
| `timeout_seconds` | u64 | `10` | Exporter timeout in seconds |

#### `[telemetry.resource_attributes]`

Arbitrary key-value pairs added to every exported span as OpenTelemetry resource attributes. Useful for tagging deployment environment, region, or instance ID.

See [Distributed Tracing](../features/distributed-tracing.md) for feature documentation.

### `[[providers]]`

Provider configuration. Multiple providers can be defined.

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `name` | string | Yes | Unique provider name used in action dispatch |
| `type` | string | Yes | Provider type (see below) |

**Built-in provider types:**

| Type | Description | Extra Fields |
|------|-------------|-------------|
| `"log"` | Logs actions (no external calls) | — |
| `"webhook"` | HTTP webhook | `url`, `headers` |
| `"slack"` | Slack Web API / Webhook | `webhook_url`, `default_channel` |
| `"email"` | Email (SMTP or AWS SES) | `email_backend`, `from_address`, `smtp_host`, `smtp_port`, `username`, `password`, `tls`, `aws_region`, `ses_configuration_set` |
| `"twilio"` | Twilio SMS / MMS | `account_sid`, `auth_token`, `from_number` |
| `"teams"` | Microsoft Teams | `webhook_url` |
| `"discord"` | Discord Webhook | `webhook_url` |
| `"pagerduty"` | PagerDuty Events API v2 | `routing_key` |
| `"opsgenie"` | OpsGenie Alerts API | `opsgenie.api_key`, `opsgenie.region`, `opsgenie.default_team` |
| `"victorops"` | VictorOps / Splunk On-Call | `victorops.api_key`, `victorops.default_route`, `victorops.routes` |
| `"pushover"` | Pushover push notifications | `pushover.app_token`, `pushover.default_recipient`, `pushover.recipients` |
| `"telegram"` | Telegram Bot | `telegram.bot_token`, `telegram.default_chat`, `telegram.chats` |
| `"wechat"` | WeChat Work (企业微信) | `wechat.corp_id`, `wechat.corp_secret`, `wechat.agent_id`, `wechat.default_touser` |
| `"aws-sns"` | AWS Simple Notification Service | `aws_region`, `topic_arn` |
| `"aws-lambda"` | AWS Lambda function invocation | `aws_region`, `function_name`, `qualifier` |
| `"aws-eventbridge"` | AWS EventBridge custom bus | `aws_region`, `event_bus_name` |
| `"aws-sqs"` | AWS Simple Queue Service | `aws_region`, `queue_url` |
| `"aws-s3"` | AWS S3 object storage | `aws_region`, `bucket_name`, `object_prefix` |
| `"aws-ses"` | AWS Simple Email Service | `aws_region`, `from_address`, `ses_configuration_set` |
| `"aws-ec2"` | AWS EC2 lifecycle actions | `aws_region`, `default_security_group_ids`, `default_subnet_id`, `default_key_name` |
| `"aws-autoscaling"` | AWS Auto Scaling actions | `aws_region` |
| `"azure-blob"` | Azure Blob Storage | `azure_account_name`, `azure_container_name`, `azure_blob_prefix` |
| `"azure-eventhubs"` | Azure Event Hubs | `azure_namespace`, `azure_event_hub_name` |
| `"gcp-storage"` | Google Cloud Storage | `gcp_project_id`, `gcp_bucket`, `gcp_object_prefix` |
| `"gcp-pubsub"` | Google Cloud Pub/Sub | `gcp_project_id`, `gcp_topic` |
| `"swarm"` | Ambient agent swarm orchestrator | `swarm.config_path`, `swarm.hooks_binary`, `swarm.max_concurrent_runs` |
| `"governed-model"` | Content-addressed typed JSON inference | `model.endpoint`, `model.health_endpoint`, `model.lock_file`, `model.response_contract` |

**Common AWS fields** (all optional, shared across all `aws-*` types and `email` with `backend = "ses"`):

| Field | Type | Description |
|-------|------|-------------|
| `aws_region` | string | AWS region (required for AWS types) |
| `aws_endpoint_url` | string | Endpoint URL override (for LocalStack) |
| `aws_role_arn` | string | IAM role ARN to assume via STS |
| `aws_session_name` | string | STS session name (default: `"acteon-aws-provider"`) |
| `aws_external_id` | string | External ID for cross-account trust policies |

See [AWS Providers](../features/aws-providers.md), [Native Providers](../features/native-providers.md), and [Governed Model Provider](../features/governed-model-provider.md) for full payload format documentation.

### `[encryption]`

Payload encryption at rest using AES-256-GCM. Requires `ACTEON_PAYLOAD_KEY` to be set to a 32-byte key (hex or base64 encoded).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Enable payload encryption for state and audit backends |

### `[quotas]`

Tenant quota policy enforcement.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `true` | Enable quota enforcement |
| `default_window` | string | `"daily"` | Default reset window (`"hourly"`, `"daily"`, `"monthly"`) |
| `default_overage_behavior` | string | `"block"` | Overage behavior (`"block"`, `"drop"`, `"warn"`) |
| `policies_file` | string | — | Path to static TOML quota policies file |
| `watch` | bool | `true` | Hot-reload policies file on changes |

### `[templates]`

MiniJinja payload templates and mapping profiles.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `manifest_file` | string | — | Path to TOML template/profile manifest file |
| `watch` | bool | `true` | Hot-reload template manifest on file changes |

### `[compliance]`

Compliance mode presets and cryptographically chained audit logging for SOC2 / HIPAA.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `mode` | string | `"none"` | Compliance preset: `"none"`, `"soc2"`, or `"hipaa"` |
| `sync_audit_writes` | bool | preset | Require synchronous audit writes before dispatch completion |
| `immutable_audit` | bool | preset | Disallow record deletion / updates |
| `hash_chain` | bool | preset | Enable SHA-256 hash chaining of audit records |

### `[wasm]`

WASM plugin runtime for sandboxed custom rule evaluations and transformations.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Enable WASM runtime |
| `plugin_dir` | string | — | Directory to scan for `.wasm` plugins |
| `default_memory_limit_bytes` | u64 | `16777216` | Memory limit per plugin (16 MB) |
| `default_timeout_ms` | u64 | `100` | Per-execution timeout in milliseconds |

### `[tls]`

TLS termination for inbound HTTPS (`[tls.server]`) and outbound mTLS / TLS policy (`[tls.client]`).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Enable TLS. When `true`, `[tls.server].cert_path` and `[tls.server].key_path` must be set. |

#### `[tls.server]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `cert_path` | string | — | Path to server X.509 certificate PEM |
| `key_path` | string | — | Path to server private key PEM |
| `client_ca_path` | string | — | Path to client CA certificate PEM (enables inbound mTLS client verification) |
| `min_version` | string | `"1.2"` | Minimum TLS version (`"1.2"` or `"1.3"`) |
| `post_quantum` | string | `"hybrid_preferred"` | Post-quantum key exchange policy (`"hybrid_preferred"`, `"hybrid_required"`, or `"classical"`) |

#### `[tls.client]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `cert_path` | string | — | Path to client certificate PEM for outbound mTLS |
| `key_path` | string | — | Path to client private key PEM for outbound mTLS |
| `ca_bundle_path` | string | — | Path to custom CA bundle PEM (replaces built-in Mozilla roots when set) |
| `danger_accept_invalid_certs` | bool | `false` | Skip outbound certificate verification (dev/test only) |
| `min_version` | string | `"1.2"` | Minimum outbound TLS version (`"1.2"` or `"1.3"`) |
| `post_quantum` | string | `"hybrid_preferred"` | Outbound post-quantum key exchange policy (`"hybrid_preferred"`, `"hybrid_required"`, or `"classical"`) |

### `[signing]`

Cryptographic action signing and verification (`Ed25519`, `ML-DSA-65`, and composite hybrid `Ed25519+ML-DSA-65`).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Enable signature verification on inbound actions and signing of server-originated actions |
| `reject_unsigned` | bool | `false` | Reject dispatches that do not carry a valid `signature` and `signer_id` |
| `reject_replay` | bool | `false` | Reject actions whose ID has already been seen within `replay_ttl_seconds` |
| `replay_ttl_seconds` | u64 | `86400` | Replay-protection TTL in seconds |
| `server_key` | string | — | Secret key (supports `ENC[...]`) used to sign server-originated actions (chains, recurring, group flushes, DLQ replays) |
| `server_key_algorithm` | string | — | Optional algorithm for `server_key` (`"Ed25519"`, `"ML-DSA-65"`, or `"Ed25519+ML-DSA-65"`) |
| `server_signer_id` | string | `"acteon-server"` | Signer identity stamped on server-originated signatures |
| `keyring` | array | `[]` | `[[signing.keyring]]` entries (`signer_id`, optional `kid`, optional `algorithm`, `public_key`, `tenants`, `namespaces`) |

### `[attachments]`

Controls constraints on action payload attachments.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `max_inline_bytes` | u64 | `5242880` | Maximum size in bytes per attachment (5 MB) |
| `max_attachments_per_action` | usize | `10` | Maximum attachments allowed per action |

### `[bus]`

Agentic message bus backed by Apache Kafka. Requires compiling with `--features bus`.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | bool | `false` | Enable the message bus subsystem |

#### `[bus.kafka]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `bootstrap_servers` | string | `"localhost:9092"` | Kafka broker bootstrap list |
| `client_id` | string | `"acteon-bus"` | Client ID for Kafka connections |
| `produce_timeout_ms` | u64 | `5000` | Produce timeout in milliseconds |
| `transactional_id` | string | — | Optional transactional ID for exactly-once producing |
| `transaction_timeout_ms` | u64 | `60000` | Transaction timeout in milliseconds |

## Environment Variables

| Variable | Description |
|----------|-------------|
| `RUST_LOG` | Log verbosity (`error`, `warn`, `info`, `debug`, `trace`) |
| `OPENAI_API_KEY` | API key for LLM guardrail evaluations |
| `ACTEON_AUTH_KEY` | Hex-encoded 256-bit master key for decrypting `ENC[...]` config values |

## Example Configurations

Ready-to-use configs are in the `examples/` directory:

| File | Description |
|------|-------------|
| `examples/redis.toml` | Redis state backend |
| `examples/postgres.toml` | PostgreSQL state + audit |
| `examples/clickhouse.toml` | ClickHouse audit |
| `examples/elasticsearch-audit.toml` | Redis state + Elasticsearch audit |
| `examples/dynamodb.toml` | DynamoDB state backend |
| `examples/full.toml` | All options documented |
| `examples/aws-event-pipeline/acteon.toml` | AWS providers (SNS, Lambda, EventBridge, SQS) + DynamoDB |
| `examples/agent-swarm-coordination/acteon.toml` | Claude Code agent governance with PostgreSQL |

```bash
# Start with Redis
docker compose up -d
cargo run -p acteon-server -- -c examples/redis.toml

# Start with PostgreSQL
docker compose --profile postgres up -d
scripts/migrate.sh -c examples/postgres.toml
cargo run -p acteon-server --features postgres -- -c examples/postgres.toml
```

## Host-owned secret references

Durable callback configuration can retain a logical credential reference while
the value stays in host custody. Register every allowed environment-backed key:

```toml
[[secret_custody.environment]]
key = "callbacks/incident-router"
env = "ACTEON_INCIDENT_CALLBACK_TOKEN"
version = "2026-10"
namespace = "observability"
tenant = "acme"
purposes = ["a2a.callback.authorization"]
audiences = ["https://incident-router.example/a2a"]
```

Clients use `{ provider = "environment", key =
"callbacks/incident-router", version = "2026-10" }`. Acteon does not permit a
client to name arbitrary environment variables. See [secret
custody](../features/secret-custody.md) for rotation, failure, and callback
examples.

## Replicated authentication configuration

Optional `[auth.authority]` uses the configured state backend to coordinate an explicit
`authority_revision` in `auth.toml`. It publishes configuration before installing
local tables and refuses authentication from stale replicas. Configure a dedicated
control scope and shared fingerprint key. The scope is permanently reserved for
that source; normal startup connects to existing compatible state. See [shared authentication authority](../api/authentication.md#shared-authentication-authority-across-replicas)
for bootstrap, reload and recovery semantics. This setting governs authentication
freshness; it does not enable per-effect execution permits.

## Execution authority

The optional `[execution_authority]` deployment profile installs qualified
provider execution, private credential projection and explicit permits against
the configured `[state]` backend. It requires shared authentication authority
and `ACTEON_EXECUTION_AUTHORITY_KEY`. See [Execution permits](../features/execution-permits.md)
for a complete scope declaration, SDK options, replay behavior and current
execution-path coverage. The sanitized admin configuration exposes only
`execution_authority_enabled` for this profile.

### Cross-domain federation

An execution scope may install a `federation` block with one exact local
audience, reviewed trust revisions, and authenticated peer bindings. Each trust
contains approved grant shapes that pin the foreign source, local recipient,
prepared agent resource and binding digest, skill, ingress effect, direct
effects, budget and delegation depth. Every resource must remain inside the
enclosing namespace and tenant.

Each peer maps one `foreign_domain` to one local private-authentication
principal and an explicit list of trust IDs. That principal must also appear in
the scope's `subjects`. Domains and authentication principals are unique within
the scope. A manager receives federation control only when both
`can_manage_federation = true` and a non-empty `federation_trust_ids` list are
present; this right is independent of permit issuance, intervention, history and
reconciliation rights.

```toml
[execution_authority.scopes.federation]
local_audience = "acteon://prod/acme"

[[execution_authority.scopes.federation.peers]]
foreign_domain = "remote.example"
authentication_principal = { id = "agent/remote-peer", kind = "agent" }
trust_ids = ["remote-prod"]

[execution_authority.scopes.federation.capability_publisher]
key_id = "local-capability-v1"
verifying_key = "<64 hex characters>"
signer_key_env = "ACTEON_FEDERATION_CAPABILITY_SIGNER"
issuer_epoch = 1
lifetime_ms = 300000
protocol_revision = "acteon-federation-v1"
authentication_schemes = ["bearer", "mtls"]
peer_finality = true

[[execution_authority.scopes.managers]]
principal = { id = "operator/federation", kind = "human" }
subjects = [{ id = "agent/remote-peer", kind = "agent" }]
routes = []
valid_from_ms = 0
limits = { max_units = 5, max_concurrent = 1, deadline_ms = 4102444800000 }
can_manage_federation = true
federation_trust_ids = ["remote-prod"]
```

The omitted `trusts` declaration includes the foreign Ed25519 public key plus
complete approved grant shapes and should be generated and reviewed from the
same prepared service plan used for deployment. Startup rejects an unknown
trust ID, mismatched audience or domain, duplicate peer, cross-scope resource,
invalid key, excessive validity interval, or manager whose footprint does not
fit the declaration. See [A2A federation status](../features/a2a.md#federation-status)
for the management and import APIs.

The same block can install outbound export profiles. Each profile binds one
declared source agent service to an exact remote origin and audience. Each
bounded epoch pins its trust/key revision, public signing key, transport
credential policy, foreign agent binding, effect ceiling, budget and depth.
By default, `credential_env` contains a static bearer token. When the optional
`credential_broker` table is present, it contains the OAuth client secret and
Acteon exchanges it for short-lived bearer tokens. Epoch environment variables
resolve secrets only during runtime installation. The signing secret is
exactly 32 bytes encoded as 64 lowercase or uppercase hexadecimal characters.
No client secret or access token appears in retained state, management
evidence, logs, or the sanitized configuration.

```toml
[[execution_authority.scopes.federation.exports]]
id = "remote-triage"
source_agent_id = "notifier"
remote_origin = "https://remote.example"
remote_audience = "acteon://remote/prod"
active_epoch = 1
max_lifetime_ms = 60000
timeout_ms = 10000
internal_hosts = []

[[execution_authority.scopes.federation.exports.epochs]]
trust_id = "local-prod"
trust_revision = 1
key_id = "local-key-v1"
verifying_key = "<64 hex characters>"
signer_key_env = "ACTEON_FEDERATION_SIGNER"
issuer_epoch = 1
credential_env = "ACTEON_REMOTE_CREDENTIAL"

# Optional. Omit this table to use credential_env as a static bearer token.
[execution_authority.scopes.federation.exports.epochs.credential_broker]
revision = "oauth2-client-credentials-v1"
token_endpoint = "https://identity.example/oauth2/token"
client_id = "acteon-prod"
audience = "acteon://remote/prod"
scopes = ["federation.invoke", "federation.read"] # sorted, unique
timeout_ms = 3000
refresh_skew_ms = 30000
internal_hosts = []

[execution_authority.scopes.federation.exports.epochs.peer_capability]
key_id = "remote-capability-v1"
verifying_key = "<destination capability-card public key, 64 hex characters>"
minimum_issuer_epoch = 1
max_clock_skew_ms = 30000
protocol_revision = "acteon-federation-v1"
authentication_scheme = "bearer"
require_peer_finality = true

[execution_authority.scopes.federation.exports.epochs.grant]
source = { id = "agent/notifier", kind = "agent" }
target = { id = "agent/remote-triage", kind = "agent" }
agent_resource = { kind = "agent", namespace = "prod", tenant = "acme", id = "remote-triage" }
binding_digest = "<64 hex characters>"
skill = "triage"
ingress_effect = { operation = "agent.invoke", resources = [
  { kind = "agent", namespace = "prod", tenant = "acme", id = "remote-triage" },
  { kind = "endpoint", namespace = "prod", tenant = "acme", id = "remote-triage-api" },
] }
effects = [{ operation = "provider.execute", resources = [
  { kind = "endpoint", namespace = "prod", tenant = "acme", id = "remote-triage-api" },
] }]
limits = { max_units = 3, max_concurrent = 1, deadline_ms = 4102444800000 }
max_depth = 2
```

The broker uses OAuth 2 client credentials with HTTP Basic client
authentication. It accepts only bounded `Bearer` token responses containing
`access_token`, `token_type`, and `expires_in`, coalesces concurrent refreshes,
and caches tokens only in process memory. The token endpoint uses the same
guarded outbound transport rules as other Acteon integrations: proxies and
redirects are disabled, public endpoints require HTTPS, and private addresses
must be named explicitly in `internal_hosts`. `timeout_ms` must finish at least
250 ms before the export delivery timeout so a broker outage is durably
classified as “not sent” instead of an ambiguous remote effect. Changing any
broker qualification changes the epoch binding digest; rotate the export epoch
for production changes.

For zero-downtime rotation, append a higher epoch with its new signer,
credential, trust/key revision, capability-card key/epoch and complete reviewed remote agent card, then set
`active_epoch` to that highest `issuer_epoch`. New exports use only the active
epoch. Acteon retains exporters for older declared epochs so existing delivery
IDs can be observed or explicitly replayed with their original signed bytes and
transport credential. Remove an older epoch only after reconciliation shows no
retained nonterminal delivery depends on it.

The destination capability publisher signs a separate short-lived card for the
authenticated peer that requested it. The caller identity selects the audience;
there is no audience request parameter. The card exposes the current agent
binding, skill, protocol, replay/finality guarantees and authentication
schemes. Its Ed25519 key must use dedicated material and the configured public
key must match the environment secret at startup. The source fetches
`GET /a2a/federation/agents/{agent}/capabilities`, verifies
the exact epoch requirement before import, and journals the card digest and
negotiated contract. A discovery timeout keeps the export registered and
retryable without calling the import endpoint.

Install an independently reviewed finality source for any epoch whose peer can
produce irrevocable import and invocation receipts. Acteon resolves the profile
and epoch to the exact runtime-built HTTP binding; configuration cannot supply a
binding digest. The verification key must be distinct from federation signing
keys, peer credentials, execution/authentication authority keys, and provider
attempt finality keys.

```toml
[[federation_finality_sources]]
namespace = "prod"
tenant = "acme"
export_profile_id = "remote-triage"
issuer_epoch = 7
source_id = "remote-finality-journal"
qualification_ref = "contracts/remote-finality-v1"
verifier_revision = "remote-finality-v1"
keys = [{ id = "remote-finality-2026-10", secret_env = "ACTEON_FEDERATION_FINALITY_REMOTE_2026_10" }]
```

The source contract must correlate the complete delivery descriptor and prove
irrevocable finality for the ambiguous stage. A missing peer record, elapsed
timeout, or operator statement is insufficient while delivery may still occur.
Import acceptance advances the durable journal to `imported`; Acteon rechecks
the source permit before invocation. Import rejection and either invocation
result are terminal. Proof acceptance never calls the peer or replays a signed
request.

The source agent's deployment permit must list
`federation_exports = ["remote-triage"]`; ordinary routes, chains and local
agents do not imply this effect. The source agent's private credential must
also carry the exact authentication grant below. This grant projects the local
`federation.export` effect into that credential; it does not grant any remote
effect by itself.

```toml
[[api_keys.grants]]
namespaces = ["prod"]
tenants = ["acme"]
providers = ["federation.remote-triage"]
actions = ["export"]
```

An outbound-only domain may set `trusts = []`
and `peers = []` while retaining at least one export. Startup rejects an
unpermitted profile, source/principal mismatch, signer/public-key mismatch,
unsafe origin, invalid environment reference, or profile outside the scope's
credential ceiling. It also rejects an installed source service when its
current private credential lacks any direct effect in the approved service
plan, including this export effect.

Configured agent-service replacements use `retained_agent_services` inside the
same scope. Copy the former binding's card, registry revision, principal, skill,
endpoint, endpoint ID and route, and pin its published binding digest. The
retained entry can recover accepted tasks but cannot accept new work or publish
permits, grants, or registry authority. See [Replacing a configured service
binding](../features/governance.md#replacing-a-configured-service-binding) for
the required revision and grant-ID transition.

`[execution_authority.peer_transport]` controls host-installed outbound service
delivery. It defaults to enabled with a 10-second timeout and an
`acteon-peer-http-v1` adapter revision. `internal_hosts` is an operator-owned
allowlist for private-network destinations; metadata and other special addresses
remain forbidden. Each source service lists exact `onward_agents`; each target
must declare the source grant, and the source's recipient permits must include
that target. `submission_capability = "at_most_once"` is the safe default on a
target service. Use `"verified_idempotent"` only after qualifying the endpoint's
same-context, same-message replay behavior.
For REST peers, configure the target endpoint as its qualified agent-service
`.../v1/message:send` URL. Task refresh derives `.../v1/tasks/{id}` on the same
guarded origin and refuses any endpoint that does not have that shape. Message
content, task metadata, and registry cards cannot provide authority.

`[[execution_authority.authorization_verifiers]]` installs an exact guarded
HTTP verifier revision. Each agent service may bind one `authorization` profile
to that verifier. The profile participates in the service binding digest and
must be copied into a retained declaration when old accepted tasks remain
recoverable.

```toml
[[execution_authority.authorization_verifiers]]
id = "city-workload-identity"
revision = 3
endpoint = "https://identity.internal/v1/task-authorizations:verify"
credential_env = "ACTEON_TASK_AUTH_VERIFIER_TOKEN"
timeout_ms = 5000
internal_hosts = ["identity.internal"]

[execution_authority.scopes.agent_services.authorization]
verifier_id = "city-workload-identity"
verifier_revision = 3
credential_authority = "city-identity"
audience = "incident-api"
required_scopes = ["incident.resolve", "traces.read"]
challenge_ttl_ms = 300000
```

The recipient agent sends an opaque `authorizationRequestId` to the task's
`authorization:request` route. The original requester later sends only the
returned `challengeId` to `authorization:resolve`. Acteon calls the configured
verifier with its host-held bearer credential. OAuth codes, access tokens, and
other credential material stay at the verifier and never enter either request
body, task history, or state backend.
