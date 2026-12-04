# DynamoDB Backend

The DynamoDB backend provides state storage and an audit trail using AWS DynamoDB with conditional writes.

Canonical state queries and scans explicitly request strong consistency,
including bounded/paginated variants. Configuration publication reads a revision
before and after scanning; eventual scans could otherwise omit records committed
before that revision. Strong reads consume more read capacity than eventual
reads. They do not provide a cross-page snapshot, so the revision fence is still
required when concurrent writers can change the catalog.

<span class="badge production">Production</span> for AWS-native deployments

## When to Use

- AWS-native infrastructure
- Serverless architectures
- When you need managed, scalable state and audit storage
- Strong consistency requirements without self-managed databases
- SOC2/HIPAA compliance with hash chaining (audit backend supports conditional writes for CAS)

## Configuration

```toml title="acteon.toml"
[state]
backend = "dynamodb"
url = "http://localhost:8000"      # DynamoDB Local for development
region = "us-east-1"
table_name = "acteon_state"
```

### Configuration Options

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `url` | string | — | DynamoDB endpoint (local or AWS) |
| `region` | string | — | AWS region |
| `table_name` | string | — | DynamoDB table name |

## Docker Setup (DynamoDB Local)

```bash
# Start DynamoDB Local
docker compose --profile dynamodb up -d

# Or manually
docker run -d --name acteon-dynamodb -p 8000:8000 \
  amazon/dynamodb-local:latest
```

## Characteristics

| Property | Value |
|----------|-------|
| **Throughput** | ~340 ops/sec |
| **Latency** | 50-100ms |
| **Persistence** | Fully managed |
| **Distribution** | Multi-region capable |
| **Mutual Exclusion** | Strong (conditional writes) |
| **Feature Flag** | `dynamodb` |

## How It Works

DynamoDB uses **conditional writes** for atomic operations:

- `check_and_set` → `PutItem` with `attribute_not_exists` condition
- `compare_and_swap` → `UpdateItem` with version condition
- Distributed locking → `PutItem` with TTL and condition expressions

### Due-index upgrades

Timeout and chain-ready indexes retain their existing timestamp/key rows. New
writes also maintain a per-key pointer with a random generation. A transaction
atomically replaces that pointer, writes the new row, and deletes the previous
row. Removal writes a tombstone and deletes the current row. Mutations perform
at most five consistent-read/transaction attempts, independent of index size;
contention exhaustion is returned for the caller to retry.

Existing rows without pointers remain discoverable. Once a key is replaced or
removed, bounded due pages suppress its old rows and delete them with a generation
condition. Reusing the same key/deadline cannot make stale cleanup delete a new
row. Pointer tombstones have no TTL: deleting them can resurrect legacy hints.
No automatic tombstone retirement is currently provided.

Upgrade all writers of a shared state prefix together. Older binaries do not
maintain pointers and can invalidate the new index protocol; concurrent old/new
writers and rollback to pointer-unaware writers are unsupported. Existing stored
records require no eager rewrite. Canonical recovery remains necessary to repair
index omissions and does not grant permission to execute a discovered hint.

The state-table role now needs batch reads and transactional writes in addition
to existing operations. Its permissions must cover `BatchGetItem` and the
`GetItem`, `PutItem`, and `DeleteItem` operations used by transactions. Atomic
policy deletion also requires `dynamodb:ConditionCheckItem` for its policy guard; see
[AWS transaction IAM permissions](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/transaction-apis-iam.html).
A bounded
due page performs one Query, up to `ceil(limit / 100)` consistent batch reads,
and at most `limit` conditional stale-row deletes. Unprocessed batch keys fail
the page without advancing its cursor; SDK retries are outside these logical
request counts. Full-list compatibility methods traverse these pages and remain
unbounded operations.

Policy-driven chain deletion commits the chain removal and durable history
receipt together with conditions on the current policy and history counter. It uses at most three
consistent `GetItem` calls to resolve exact value attribute types and one
four-item transaction, before SDK retries. Target, policy, and counter conditions include
raw value, version, and live expiry. A live receipt key conflicts, including when
its contents match; an expired receipt is replaced with version 1 and no TTL.
The receipt survives acknowledgement loss and missing due hints. Custom IAM
policies must permit the guard as well as the delete and put on the state table.

## AWS Configuration

For production AWS deployments, configure credentials via standard AWS methods:

```bash
# Environment variables
export AWS_ACCESS_KEY_ID=your-key
export AWS_SECRET_ACCESS_KEY=your-secret
export AWS_DEFAULT_REGION=us-east-1

# Or use AWS profiles
export AWS_PROFILE=production
```

## Audit Backend

The DynamoDB audit backend stores audit records in a dedicated table with three Global Secondary Indexes for efficient querying. It supports hash chain integrity via `TransactWriteItems` with conditional writes for SOC2/HIPAA compliance.

```toml title="acteon.toml"
[audit]
enabled = true
backend = "dynamodb"
url = "http://localhost:8000"      # DynamoDB Local for development (omit for AWS)
region = "us-east-1"
table_name = "acteon_audit"
```

### Audit Configuration Options

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `url` | string | — | DynamoDB endpoint (set for local dev, omit for AWS) |
| `region` | string | `us-east-1` | AWS region |
| `table_name` | string | `acteon_audit` | DynamoDB audit table name |

### Hash Chain Support

DynamoDB supports hash chain integrity for SOC2/HIPAA compliance mode. Sequence number uniqueness is enforced via `TransactWriteItems` with a fence item using `attribute_not_exists`. See [Compliance Mode](../features/compliance-mode.md) for details.

### TTL / Record Expiration

DynamoDB native TTL is used for automatic record expiration. The `expires_at_ttl` attribute (epoch seconds) is set on each audit record. DynamoDB deletes expired items in the background — no manual cleanup is needed.

## Example Configuration

```toml title="examples/dynamodb.toml"
[server]
host = "127.0.0.1"
port = 8080

[state]
backend = "dynamodb"
url = "http://localhost:8000"
region = "us-east-1"
table_name = "acteon_state"

[audit]
enabled = true
backend = "dynamodb"
url = "http://localhost:8000"
region = "us-east-1"
table_name = "acteon_audit"

[rules]
directory = "./rules"
```

## Building with DynamoDB Support

```bash
cargo build -p acteon-server --features dynamodb
```

## Usage

```bash
docker compose --profile dynamodb up -d
scripts/migrate.sh -c examples/dynamodb.toml
cargo run -p acteon-server --features dynamodb -- -c examples/dynamodb.toml
```
