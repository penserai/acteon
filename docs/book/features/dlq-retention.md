# Dead-letter recovery and retention

The action dead-letter queue (DLQ) retains actions whose retryable provider
failures exhaust the configured attempts. Each failure has a stable ID separate
from its action ID. The original dispatch input, failure time, error and attempt
count remain available through inspection and recovery. The actual failed
provider is recorded separately when routing changed the provider.

```toml
[executor]
dlq_enabled = true
dlq_retention_seconds = 604800 # seven days
```

The built-in sink uses the configured state backend. A durable state backend
retains records across process restarts and shares claims between replicas.
The memory state backend remains process-local. Payload encryption also covers
retained inputs and recorded replay outcomes. An unavailable decryption key
blocks replay without deleting the failure; metadata remains available to
operators for explicit resolution.

## Inspection and recovery

All routes use the authenticated credential context and its provider/action
grants. List and statistics require audit-read permission. Full payloads,
claims and recovery require operations-management permission (operator/admin).
A caller cannot supply a different namespace, tenant or claim owner.

| Method | Route | Result |
|---|---|---|
| GET | `/v1/dlq/stats` | Bounded unresolved count, `recoverable`, `count_is_exact` |
| GET | `/v1/dlq/entries` | Metadata page with `next_cursor` and `examined` |
| GET | `/v1/dlq/entries/{id}` | Original action, recovery state and recorded result |
| POST | `/v1/dlq/entries/{id}/claim` | Caller-bound token and lease deadline |
| POST | `/v1/dlq/entries/{id}/replay` | Recorded dispatch result or unresolved intent |
| POST | `/v1/dlq/entries/{id}/acknowledge` | Resolution receipt |
| POST | `/v1/dlq/entries/{id}/discard` | Explicit discard reason |
| POST | `/v1/dlq/entries/{id}/resolve` | Independent reconciliation evidence |

List accepts `cursor`, `limit` (1–100, default 50), and `include_resolved`
(default false). Follow `next_cursor` even when `entries` is empty: a page can
contain filtered records or backend index migration work. A non-exact statistic
is a lower bound, including when it is zero.

1. Inspect a failure, then claim it with
   `{"request_id":"<caller-generated UUID>","lease_seconds":60}`.
   Keep that request ID to recover a lost response. The lease is 1–300 seconds;
   retrying the same request does not extend it. After expiry, use a new request
   ID. Only the authenticated claimant can use the returned `claim_token`.
2. Replay with `{"claim_token":"..."}`. When execution authority is configured,
   supply current permit references in `x-acteon-execution-permits`, as for
   dispatch. Replay preserves the original action ID, deduplication key,
   signature and input payload and uses current authorization, signature checks,
   rate limits, quotas, rules, templates and execution admission. It does not
   bypass anti-replay protection: that policy may reject a retained action.
   An HTTP preflight rejection leaves the claim and input intact.
3. Inspect `replay_outcome.http_status` and `replay_outcome.body`. HTTP 200 on the
   recovery endpoint means the result was recorded; the provider might still
   have failed, or current policy might have suppressed the action. A retry of
   the same completed attempt returns its recorded result without sending again.
4. Acknowledge a verified resolution with `{"claim_token":"...","receipt":"..."}`
   or deliberately discard with `{"claim_token":"...","reason":"..."}`.
   Both retain the input and any replay result during receipt retention.

Only the winner of a new replay-intent transition can execute. If a response or
process is lost after intent admission, the entry remains `replaying`. Retrying
returns HTTP 409 and cannot start another send. Check the provider outcome
independently. An authorized operator, including a different operator, can then
call `resolve` with `{"attempt_id":"<from inspection>","resolution":"acknowledged",
"evidence":"verified provider receipt ..."}` (or `"discarded"`). The attempt ID
fences resolution against a different attempt. Resolution records the resolver
separately from the claimant and never executes an action. If the original
provider call finishes after resolution, its late result is retained alongside
the resolution without reopening the entry or extending its deadline. Evidence/reasons must
be nonempty and at most 4096 bytes.

A recorded attempt cannot be reopened for blind resending. If replay reaches a
provider and exhausts retryable attempts again, normal execution retains a new
failure ID. Governance-managed execution retains its own attempt journal and
reconciliation rules rather than using a legacy DLQ as execution authority.

## Retention and migration

Background cleanup visits bounded candidate pages. Available entries and
expired claims can expire according to their **original failure time**.
Unexpired claims and uncertain or recorded replays do not expire automatically.
Acknowledged/discarded records retain their input and receipt for at least 24
hours after resolution and until the original retention window has elapsed.
Without a configured retention window, unresolved available entries remain
indefinitely; resolved receipts can expire after 24 hours.

`POST /v1/dlq/drain` now returns HTTP 410 without removing anything. Replace
legacy drain consumers with inspection and explicit recovery. The CLI exposes
`dlq list`, `get`, `claim`, `replay`, `acknowledge`, `discard` and `resolve`; the MCP
`manage_dlq` tool exposes the same operations. All five SDKs have typed methods.
The Admin UI supports bounded browsing, claim recovery, replay review and
explicit reconciliation. Claim tokens stay in the open detail dialog; keep the
claim request UUID if you need to recover a lost response after reopening it.

Custom Rust `DeadLetterSink` implementations must implement the recovery methods
to support these HTTP routes. Legacy custom sinks report `recoverable=false`
and recovery fails without falling back to destructive extraction. The built-in
state sink refuses legacy destructive drain calls. Existing in-memory entries
from an older process cannot be recovered after that process has exited;
embedding applications can import retained entries with identity-preserving
`push_entry` before changing sinks.

The trusted storage simulation needs no external services:

```bash
cargo run -p acteon-simulation --example dead_letter_recovery
```

A2A callback dead letters use a separate ordered-delivery protocol under
`/v1/a2a/push-dlq`; this action-recovery API does not alter that protocol.
