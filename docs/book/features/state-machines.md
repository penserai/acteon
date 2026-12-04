# State Machines

State machines track event lifecycles through configurable states. Events transition between states based on incoming actions, with support for automatic timeout transitions and notification triggers.

## How It Works

```mermaid
stateDiagram-v2
    [*] --> firing: New alert
    firing --> acknowledged: Operator ack
    firing --> stale: Timeout (1h)
    acknowledged --> resolved: Fix confirmed
    firing --> resolved: Auto-resolve
    resolved --> [*]
```

1. An action matching a state machine rule is fingerprinted (using configurable fields)
2. The fingerprint identifies a unique event instance in the state store
3. If no state exists, the event starts in the `initial_state`
4. Subsequent actions with the same fingerprint trigger state transitions
5. Timeouts can automatically transition events that stay too long in a state

## Configuration

### State Machine Definition

Define state machines in `acteon.toml`:

```toml title="acteon.toml"
[[state_machines]]
name = "alert"
initial_state = "firing"
states = ["firing", "acknowledged", "resolved", "stale"]

[[state_machines.transitions]]
from = "firing"
to = "acknowledged"

[[state_machines.transitions]]
from = "firing"
to = "resolved"

[[state_machines.transitions]]
from = "acknowledged"
to = "resolved"

[[state_machines.timeouts]]
state = "firing"
after_seconds = 3600
transition_to = "stale"
```

### Rule That Activates the State Machine

```yaml title="rules/state-machine.yaml"
rules:
  - name: alert-lifecycle
    priority: 5
    condition:
      field: action.action_type
      eq: "alert"
    action:
      type: state_machine
      state_machine: alert
      fingerprint_fields:
        - action_type
        - metadata.cluster
        - metadata.service
```

### Parameters

| Parameter | Type | Required | Description |
|-----------|------|----------|-------------|
| `state_machine` | string | Yes | References `[[state_machines]]` in config |
| `fingerprint_fields` | string[] | Yes | Fields used to compute unique event fingerprint |

## Fingerprinting

The fingerprint uniquely identifies an event instance. It's computed as a SHA-256 hash of the specified fields:

```
Fingerprint = SHA-256(action_type + metadata.cluster + metadata.service)

Alert A: action_type=alert, cluster=prod, service=api → "fp-abc123"
Alert B: action_type=alert, cluster=prod, service=api → "fp-abc123"  (same event)
Alert C: action_type=alert, cluster=prod, service=db  → "fp-def456"  (different event)
```

### Supported Fingerprint Fields

| Field Path | Source |
|------------|--------|
| `namespace` | Action namespace |
| `tenant` | Action tenant |
| `provider` | Action provider |
| `action_type` | Action type |
| `id` | Action ID |
| `status` | Action status |
| `metadata.key` | Metadata label value |
| `payload.field.nested` | Payload JSON field |

## State Transitions

### Allowed Transitions

Only transitions defined in the config are allowed:

```toml
[[state_machines.transitions]]
from = "firing"
to = "acknowledged"
```

Attempting an invalid transition returns an error.

### Transition Effects

Transitions can trigger notifications:

```rust
TransitionEffects {
    notify: true,                    // Send notification
    webhook_url: Some("https://..."),// Call webhook
    metadata: HashMap::new(),        // Additional metadata
}
```

### Manual Transitions via API

```bash
# Acknowledge an alert
curl -X PUT http://localhost:8080/v1/events/{fingerprint}/transition \
  -H "Content-Type: application/json" \
  -d '{
    "to_state": "acknowledged",
    "namespace": "monitoring",
    "tenant": "tenant-1"
  }'
```

## Automatic Timeouts

Events that remain in a state beyond the timeout are automatically transitioned:

```toml
[[state_machines.timeouts]]
state = "firing"
after_seconds = 3600          # 1 hour
transition_to = "stale"
```

The background processor periodically checks for timed-out events and transitions them.

```mermaid
sequenceDiagram
    participant BG as Background Processor
    participant S as State Store

    loop Every tick_interval_ms
        BG->>S: get_expired_timeouts(now)
        S-->>BG: [event_fp_1, event_fp_2]
        BG->>S: Transition event_fp_1: firing → stale
        BG->>S: Transition event_fp_2: firing → stale
    end
```

## API Endpoints

### List Events

```bash
# One bounded page in the authenticated credential context
curl "http://localhost:8080/v1/events?limit=25"

# Filter by state; keep both parameters unchanged when following a cursor
curl "http://localhost:8080/v1/events?status=firing&limit=25"
```

The response contains `events`, a page-local `count`, `next_cursor`, `examined`
and `index_migration`. `limit` accepts 1 through 100, defaulting to 100. To
continue, URL-encode `next_cursor` as the `cursor` query parameter and preserve
`status` and `limit`. Stop only when `next_cursor` is null, even after an empty
page or a repeated migration cursor.

Each request reads one scoped candidate page under a two-second storage deadline.
Filtering, expired records and backend index migration can produce empty pages
with continuation. There is no refill loop or full scoped scan. `examined`
reports actual candidate work, including native lookahead; Redis legacy index
migration uses SCAN's work hint and may examine more candidates than `limit`.
`count` is not the total number of matching events.

Continuation is bound to the credential, current grants, scope, status and limit.
Changed queries or invalid cursors return 400; inaccessible scopes return 403;
unavailable discovery returns 503. Deleting a previously returned row does not
break its continuation. Traversal is not a snapshot: restart to see inserts
before the cursor. Plaintext legacy event states remain readable, and fingerprints
containing colons are returned intact.

All SDKs expose cursor input on their event query and continuation metadata on
the response. Existing first-page calls remain available; follow continuation
when complete discovery is needed. Rust uses `EventQuery.cursor`, Python and Go
use `EventQuery`, Node uses `listEvents({status, limit, cursor})`, and Java uses
`EventQuery.setCursor(...)`. CLI `events list` accepts `--status`, `--limit` and
`--cursor`; MCP `list_events` accepts the equivalent fields. The MCP events
resource is the first 50-row page; follow its continuation through `list_events`
with limit 50 and no status filter.

The Events UI and Alerting dashboard provide previous/next/restart controls.
The dashboard's active-event count describes only its current 20-candidate page.
Credential changes reset discovery. The Events UI supports status filtering and
restarts after a successful manual transition.

Run `cargo run -p acteon-simulation --example event_pagination` against a running
server, optionally setting `ACTEON_URL`, `ACTEON_API_KEY`, `ACTEON_EVENT_STATUS`
and `ACTEON_EVENT_CURSOR`. The example follows empty pages and stops after 100
requests, printing a cursor if more work remains.

### Get Event State

```bash
curl "http://localhost:8080/v1/events/{fingerprint}"
```

### Transition Event

```bash
curl -X PUT http://localhost:8080/v1/events/{fingerprint}/transition \
  -H "Content-Type: application/json" \
  -d '{"to_state": "resolved", "namespace": "monitoring", "tenant": "tenant-1"}'
```

## Inhibition

Use state machine events to suppress dependent alerts:

```yaml
rules:
  # Track cluster-level events
  - name: cluster-state-machine
    priority: 1
    condition:
      field: action.action_type
      eq: "cluster_down"
    action:
      type: state_machine
      state_machine: alert
      fingerprint_fields:
        - action_type
        - metadata.cluster

  # Suppress pod alerts when cluster is down
  - name: inhibit-pod-alerts
    priority: 2
    condition:
      all:
        - field: action.action_type
          starts_with: "pod_"
        - call: has_active_event
          args: [cluster_down, action.metadata.cluster]
    action:
      type: suppress
      reason: "Parent cluster is down"
```

## Response

```json
{
  "outcome": "state_changed",
  "fingerprint": "fp-abc123",
  "previous_state": "firing",
  "new_state": "acknowledged",
  "notify": true
}
```

## Use Cases

### Alert Lifecycle

Track alerts from firing through acknowledgment to resolution, with stale timeouts.

### Incident Management

Model incident states: `detected → triaging → mitigating → resolved → postmortem`.

### Deployment Tracking

Track deployments: `pending → rolling_out → canary → promoted → complete`.
