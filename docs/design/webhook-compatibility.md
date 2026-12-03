# Webhook adapter compatibility matrix

Acteon retains two public webhook adapters while sharing one bounded response
transport in `acteon-provider::webhook_transport`. The server's `type =
"webhook"` factory continues to construct the legacy `acteon-provider` adapter;
this consolidation does not substitute the extended `acteon-webhook` adapter or
reuse its qualification evidence.

| Contract | Legacy `acteon-provider` adapter | Extended `acteon-webhook` adapter |
| --- | --- | --- |
| Payload | Complete `Action` JSON | Complete action or payload-only mode |
| Method | POST; HEAD health check | Configured method; HEAD health check |
| Authentication | Static headers | Static headers, bearer, basic, API key, or HMAC-SHA256 |
| Trace headers | No implicit injection | W3C trace context injection |
| Attachments | Unsupported | Multipart `payload` plus files |
| Timeout | Fixed 30 seconds unless a qualified custom client is supplied | Configured duration |
| Redirects / proxies / SSRF | Existing `GuardedClient` default outbound policy | Configured `GuardedClient` policy and explicit redirect setting |
| Success statuses | HTTP 2xx | HTTP 2xx or an explicit status list |
| Response bound | 1 MiB for every status; overflow is an execution error | 1 MiB success, 2 KiB failure; excess is truncated |
| Non-JSON body | `{ "status_code": n }` | `{ "status_code": n, "body": "..." }` |
| Response headers | Not returned | Returned when UTF-8 |
| HTTP 429 | Ordinary failed `ProviderResponse` | Retryable `ProviderError::RateLimited` |
| Transport errors | Timeout, connection, or execution-failed classification | Timeout or connection classification with URL redaction |

The shared layer owns status matching, bounded chunk reads, JSON parsing,
fallback envelopes, optional header capture, and the 429 switch. Each differing
behavior is an explicit `WebhookResponseContract` field and is exercised by
common tests. Request construction, auth, attachments, timeout, redirects, and
outbound destination policy remain adapter inputs; consolidation cannot enable a
new destination, retry, redirect, proxy, or method for a previously qualified
legacy provider.

Qualification contract: no provider binding or immutable transport input changes.
The server still qualifies and executes the exact legacy instance it constructs.
A future switch to the extended adapter, or a change to redirect/outbound policy,
requires a new qualification version and migration; it must not be treated as
this internal response-code reuse.
