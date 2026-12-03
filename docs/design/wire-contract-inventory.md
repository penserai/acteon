# Wire contract ownership and generation

The machine-readable denominator is
[`clients/contract-fixtures/wire-contracts.json`](../../clients/contract-fixtures/wire-contracts.json).
Every language-neutral fixture has a named Rust canonical owner and at least one
checked consumer; `scripts/sdk/wire_contracts.py` rejects missing, stale, or
unconsumed families.

## Ownership modes

| Family | Canonical definition | Checked distribution |
| --- | --- | --- |
| HTTP operations and streaming classification | `crates/server/src/api/routes.json` | Generates Axum registration and runtime permission metadata; `platform_catalog.py` generates all five SDK catalogs and `platform-api.json` |
| Quota create/update/response/error DTOs | Rust `acteon-server` DTOs and `ApiDoc` | `export_wire_schema` generates `quota-schema.json`; a server unit test rejects stale output; `quotas.json` is consumed by the server, Rust client, Python, TypeScript, Go, Java, and browser |
| Action, outcomes, identity, permits, workflow directives | `acteon-core` serde definitions | Shared fixtures pin enum representation, defaults, large values, optional fields, and unknown/malformed-data handling |
| Agent services, bus approvals, governance, federation, workforce, provider evidence | Public Rust API DTOs or `acteon-core` serde definitions | Shared fixtures are consumed by the applicable five SDKs and browser flows listed in the machine inventory |
| Administrative helpers not listed above (templates, silences, recurring schedules, retention, audit queries) | Rust OpenAPI DTO schema | Handwritten language-idiomatic wrappers remain; server endpoint tests plus per-SDK model suites are the checked boundary. They are intentionally not represented as generated runtime authority objects. |

Generation is used where it removes mechanical duplication: route catalogs and
the quota JSON Schema. SDK request builders, streaming runtimes, workflow runners,
and string-friendly quota helpers stay handwritten. Their fixtures are normative:
generated schemas describe the wire, while helpers may map names and structured
Rust enums into idiomatic language values.

## Compatibility and authority exclusions

Optional and nullable are distinct. Omitted create-time `enabled` defaults true;
an explicit false is retained. Update omission means no change, while empty
descriptions and label maps are explicit replacements. Timestamps remain RFC 3339
strings, durations retain each endpoint's documented JSON representation, and
large counters are tested without narrowing in languages whose JSON number model
requires care. Rust externally tagged unit/tuple/struct enum shapes stay pinned by
the outcome, quota, workflow, and governance fixtures. SDK decoders follow their
documented strictness: authority-bearing receipts and discriminators reject
unknown or malformed data; additive display metadata may be ignored.

Persisted `ChainState.history_retention` and
`WorkflowExecution.history_retention` are storage lifecycle markers, not HTTP
fields. `WorkflowExecutionDto` remains the public projection. The generated quota
schema test rejects internal identity/approval/permit names and the retention
marker, preventing a storage or credential-derived authority object from becoming
client-supplied through generation.

To add a field, first change the Rust API DTO and its serde/OpenAPI annotations,
regenerate the relevant checked schema or fixture, update every consumer named in
the inventory, and run `wire_contracts.py`. Add operations only through
`routes.json`; do not hand-edit generated catalogs. Persisted-record migrations
remain separate from public DTO generation.
