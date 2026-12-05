# Codebase Consistency Audit

**Baseline commit:** `5a50a587` (`main`, after PR #530 post-quantum cryptography readiness)
**Date:** 2026-12-04
**Scope:** TLS & transport security, cryptographic signing, server configuration, CLI, Rust & polyglot client SDKs, Cargo workspace manifests & feature flags, and user documentation.

---

## Summary Table

| ID | Severity | Area | Title | Status |
| --- | --- | --- | --- | --- |
| **C01** | High | Server TLS | Silent TLS downgrade & silent plaintext startup on misconfiguration | Fixed |
| **C02** | High | Docs / Config | Broken `[tls]` and `[tls.client]` TOML schema in `post-quantum.md` | Fixed |
| **C03** | High | Docs / Config | Broken `[tls]` and `[signing]` TOML schema in `configuration.md` | Fixed |
| **C04** | High | Server API | `GET /v1/actions/{id}/verify` hardcodes `"Ed25519"` in 3 early-return branches & rejection log | Fixed |
| **C05** | High | Rust Client | `ActeonClientBuilder::ca_cert_path` contradicts CA-pinning doc & lacks PQC/TLS policy controls | Fixed |
| **C06** | High | Server Signing | `signing.server_key` is loaded into keyring but never wired to sign server-originated actions | Fixed |
| **C07** | High | Cargo / AWS | Default `acteon-server` build unconditionally pulls in `acteon-aws` + `aws-sdk-sesv2` | Fixed |
| **C08** | High | Cargo / Deps | Unused `utoipa-axum` forces duplicate `utoipa` major versions (`5.5.0` and `6.0.0`) | Fixed |
| **C09** | High | Cargo / Deps | Duplicate `reqwest` (`0.12` / `0.13`) and triplicated `rand` / `rand_core` in `Cargo.lock` | Fixed |
| **C10** | High | Docs / SDK | Non-compiling Rust client signing example in `action-signing.md` | Fixed |
| **C11** | Medium | Crypto / CLI | Inconsistent signing algorithm names across `SecurityPosture`, `SigningAlgorithm::as_str()`, and CLI | Fixed |
| **C12** | Medium | CLI | `acteon keys` UX drift (`list` omits `ALGORITHM`, `rotate` defaults to `Ed25519`, help text stream split) | Fixed |
| **C13** | Medium | Crypto / TLS | Partial mTLS cert/key handling differs between `build_client_config_with_pqc` and `LoadedTlsClientConfig` | Fixed |
| **C14** | Medium | Crypto / API | Panic-prone fixed 32-byte key accessors (`to_bytes`, `public_key_bytes`) un-deprecated | Fixed |
| **C15** | Medium | Transport | Bare `reqwest::Client::builder()` calls bypass `[tls.client]` policy across integration/provider crates | Fixed |
| **C16** | Medium | Cargo / Crypto | `ring` still resolved alongside `aws_lc_rs`; stale `[profile.dev.package.ring]` | Fixed |
| **C17** | Medium | Cargo / Features | Accidental implicit public features from optional dependencies without `dep:` syntax | Fixed |
| **C18** | Medium | Cargo / Hygiene | 6 unused `[workspace.dependencies]`, 32 unused crate dependencies, and misplaced dev-only deps | Fixed |
| **C19** | Medium | Cargo / Hygiene | Hardcoded dependency versions bypassing `[workspace.dependencies]` and duplicated shared deps | Fixed |
| **C20** | Medium | Cargo / Features | Feature-flag inconsistencies across `acteon-azure`, `acteon-simulation`, and `acteon-crypto` | Fixed |
| **C21** | Low | OpenAPI / Docs | Stale Ed25519-only OpenAPI descriptions, metrics, Rust/polyglot SDK comments, and `mtls.md` / `action-signing.md` | Fixed |
| **C22** | Low | Config / Examples | Incomplete `examples/full.toml` | Fixed |
| **C23** | Low | Cargo / Hygiene | Redundant `[dev-dependencies]` and inconsistent `repository.workspace = true` inheritance | Fixed |

---

## High Severity Findings

### C01 — Silent TLS downgrade & silent plaintext startup on misconfiguration
- **Locations:**
  - `crates/server/src/main.rs:3092-3127` (inbound TLS setup)
  - `crates/server/src/main.rs:312-320` (outbound TLS setup, for contrast)
- **Details:**
  1. `MinTlsVersion::parse(&config.tls.server.min_version).unwrap_or_default()` silently downgrades invalid or typo'd values (e.g. `"TLS1.3"`) to TLS 1.2, whereas `tls.client.min_version` fails startup with an explicit error.
  2. When `config.tls.enabled = true` but `tls.server.cert_path` or `tls.server.key_path` is `None`, the server silently boots in plaintext HTTP without erroring or warning.
- **Recommended Fix:**
  - Return a startup error on invalid `tls.server.min_version` (matching `tls.client.min_version`).
  - When `config.tls.enabled = true`, fail startup if `tls.server.cert_path` or `tls.server.key_path` is missing (or require explicit separation if outbound-only TLS is intended).
  - Consider adding `#[serde(deny_unknown_fields)]` to `TlsConfig`, `ServerTlsConfig`, and `ClientTlsConfig` so misplaced keys fail loudly instead of silently booting plaintext.

### C02 — Broken `[tls]` and `[tls.client]` TOML schema in `docs/book/features/post-quantum.md`
- **Locations:**
  - `docs/book/features/post-quantum.md:29-45`
  - `crates/server/src/config/tls.rs:22-100`
- **Details:**
  - `post-quantum.md` places `cert_path`, `key_path`, `ca_path`, `min_version`, and `post_quantum` directly under `[tls]`, whereas `TlsConfig` expects them under `[tls.server]` and names the CA field `client_ca_path` (`tls.rs:49`).
  - `post-quantum.md` uses `[tls.client].ca_path`, whereas `ClientTlsConfig` expects `[tls.client].ca_bundle_path` (`tls.rs:86`).
  - Because `TlsConfig` does not use `#[serde(deny_unknown_fields)]`, operators copying the documented snippet silently get plaintext HTTP.
- **Recommended Fix:** Update `docs/book/features/post-quantum.md` to use `[tls.server]` (`cert_path`, `key_path`, `client_ca_path`, `min_version`, `post_quantum`) and `[tls.client]` (`ca_bundle_path`, `min_version`, `post_quantum`).

### C03 — Broken `[tls]` and `[signing]` TOML schema in `docs/book/getting-started/configuration.md`
- **Locations:**
  - `docs/book/getting-started/configuration.md:253-264` (`[tls]`)
  - `docs/book/getting-started/configuration.md:551-570` (`[signing]`)
  - `crates/server/src/config/tls.rs:22-100`
  - `crates/server/src/config/signing.rs:27-68`
- **Details:**
  - `[tls]` puts `cert_path`, `key_path`, `client_ca_path` directly under `[tls]` instead of `[tls.server]`, documents a nonexistent `require_client_cert` field, and omits `[tls.server]`, `[tls.client]`, `min_version`, `post_quantum`, `ca_bundle_path`, and `danger_accept_invalid_certs`.
  - `[signing]` documents a nonexistent `key_dir` field instead of `[[signing.keyring]]`, `reject_unsigned`, `reject_replay`, `replay_ttl_seconds`, `server_key`, `server_key_algorithm`, and `server_signer_id`.
- **Recommended Fix:** Rewrite both sections in `configuration.md` to match the actual Rust structs in `crates/server/src/config/{tls,signing}.rs`.

### C04 — `GET /v1/actions/{id}/verify` hardcodes `"Ed25519"` in early-return branches & rejection log
- **Locations:**
  - `crates/server/src/api/verify.rs:493, 516, 541`
  - `crates/server/src/api/verify.rs:315`
- **Details:**
  - Three early-return branches (signing disabled, missing `canonical_hash`, unknown signer) hardcode `algorithm: Some("Ed25519".into())`, misreporting `ML-DSA-65`, `Ed25519+ML-DSA-65`, and malformed signatures.
  - `VerifyOutcome::log_rejection()` at line 315 logs `"signature verification rejected: Ed25519 signature did not validate"` regardless of the actual key algorithm.
- **Recommended Fix:** Detect the algorithm from the decoded signature length (`SigningAlgorithm::from_signature_len`) in all `verify` branches (falling back to `None` or `"unknown"` when undecodable) and make the rejection log message algorithm-agnostic.

### C05 — `ActeonClientBuilder::ca_cert_path` contradicts CA-pinning doc & lacks PQC/TLS policy controls
- **Locations:**
  - `crates/client/src/lib.rs:169-179, 211-219, 268-310`
- **Details:**
  - Doc comment (line 213) states *"When set, only certificates signed by this CA will be trusted"*, but `build()` calls `builder.add_root_certificate(ca_cert)` **without** `.tls_built_in_root_certs(false)`, leaving system/WebPKI roots trusted (inconsistent with server outbound TLS in `docs/book/features/mtls.md:45-46`).
  - Uses `reqwest::Certificate::from_pem(&ca_pem)`, which only parses the first certificate in a multi-cert PEM bundle (unlike `from_pem_bundle` / `LoadedTlsClientConfig`).
  - Does not call `acteon_crypto::tls::install_default_crypto_provider()` and exposes no `min_tls_version` or `post_quantum` (`PostQuantumTlsMode`) builder options.
- **Recommended Fix:** Use `Certificate::from_pem_bundle` + `.tls_built_in_root_certs(false)` when `ca_cert_path` is set (or align the API with `LoadedTlsClientConfig`), and expose `min_tls_version` / `post_quantum_tls` methods on `ActeonClientBuilder`.

### C06 — `signing.server_key` is loaded into the verifier keyring but never used to sign
- **Locations:**
  - `crates/server/src/main.rs:2771-2789`
  - `crates/server/src/config/signing.rs:5-7, 50-54`
- **Details:**
  - `config.signing.server_key` is parsed into `sk`, its public verifying key is inserted into `keyring`, and then `sk` is dropped without being passed to any dispatch/chain/recurring/DLQ signing path.
- **Recommended Fix:** Either wire `Arc<ActionSigningKey>` into server-originated action dispatchers (chains, recurring, DLQ replays) or update the config documentation to accurately describe its current behavior until wired.

### C07 — Default `acteon-server` build unconditionally pulls in `acteon-aws` + `aws-sdk-sesv2`
- **Locations:**
  - `crates/server/Cargo.toml:25, 30, 79`
  - `crates/integrations/email/Cargo.toml:11, 16`
  - `crates/server/src/main.rs:1320-1339`
- **Details:**
  - `crates/server/Cargo.toml:79` enables `acteon-email = { workspace = true, features = ["ses"] }` unconditionally, which pulls in `acteon-aws`, `aws-config`, and `aws-sdk-sesv2` on every default build, contradicting `AGENTS.md` ("The default build excludes AWS providers") and making `aws-ses` redundant.
- **Recommended Fix:** Drop unconditional `features = ["ses"]` from `acteon-email` in `crates/server/Cargo.toml`, wire `aws-ses = ["dep:acteon-aws", "acteon-aws/ses", "acteon-email/ses"]`, and gate the `"ses"` email backend in `crates/server/src/main.rs:1320-1339` with `#[cfg(feature = "aws-ses")]`.

### C08 — Unused `utoipa-axum` forces duplicate `utoipa` major versions (`5.5.0` and `6.0.0`)
- **Locations:**
  - `crates/server/Cargo.toml:134`
  - `Cargo.toml:268`
- **Details:**
  - `utoipa-axum = "0.2"` has zero references in `crates/server/` and is the sole crate pulling `utoipa 5.5.0` into `Cargo.lock` alongside `utoipa 6.0.0`.
- **Recommended Fix:** Remove `utoipa-axum` from `crates/server/Cargo.toml` and root `Cargo.toml`.

### C09 — Duplicate `reqwest` (`0.12` / `0.13`) and triplicated `rand` / `rand_core` in `Cargo.lock`
- **Locations:**
  - `Cargo.toml:243` (`reqwest = "0.12"`), `Cargo.toml:282` (`rand_core = "0.6"`)
  - `crates/simulation/Cargo.toml:64` (`rand = "0.10"`)
- **Details:**
  - Transitive dependencies (`opentelemetry-otlp 0.33.1`, `object_store 0.14.2`, `google-cloud-*`, `typespec_client_core`) pull in `reqwest 0.13.2`, duplicating `reqwest 0.12.28`.
  - `rand` (`0.8.8`, `0.9.5`, `0.10.4`) and `rand_core` (`0.6.4`, `0.9.5`, `0.10.0`) are triplicated in `Cargo.lock`.
- **Recommended Fix:** Track upgrading workspace `reqwest` to `0.13` as a coordinated PR once downstream integrations are ready; unify `rand`/`rand_core` where not pinned by `ed25519-dalek` / `argon2`.
- **Resolution:** Upgraded workspace `reqwest` to `0.13` (`0.13.2`), eliminating `reqwest 0.12` from `Cargo.lock`. Audited `rand`/`rand_core` trees: `0.8`/`0.6` is pinned by `sqlx`/`argon2`/`aes-gcm`/`ed25519-dalek`, `0.9` by `opentelemetry_sdk`, and `0.10` by `proptest`/`uuid`/`google-cloud-gax`/`typespec_client_core` (with `acteon-simulation` already on `rand 0.10`).

### C10 — Non-compiling Rust client signing example in `docs/book/features/action-signing.md`
- **Locations:**
  - `docs/book/features/action-signing.md:438-448`
  - `crates/client/src/dispatch.rs:115-119`
- **Details:**
  - The docs construct `Action::new("prod", "acme", "email", "send", payload)` and pass `&action` to `client.dispatch_signed(&action, &key)`, but `dispatch_signed` expects `&ActionRequest`.
- **Recommended Fix:** Update the example to construct and pass an `ActionRequest` (or document the exact signature of `dispatch_signed`).

---

## Medium Severity Findings

### C11 — Inconsistent signing algorithm names across `SecurityPosture`, `SigningAlgorithm::as_str()`, and CLI
- **Locations:**
  - `crates/crypto/src/signing.rs:70-76` (`"Ed25519"`, `"ML-DSA-65"`, `"Ed25519+ML-DSA-65"`)
  - `crates/crypto/src/pqc.rs:280` (`&["ed25519", "mldsa65", "hybrid-ed25519-mldsa65"]`)
  - `crates/cli/src/commands/keys/mod.rs:30-40`
- **Details:**
  - `SecurityPosture::current().signing_algorithms` uses lowercase CLI slugs instead of canonical `SigningAlgorithm::as_str()` identifiers.
  - `KeyAlgorithm` in the CLI does not accept `"ed25519+ml-dsa-65"` / `"Ed25519+ML-DSA-65"` as an alias even though `acteon keys` prints `algorithm = "Ed25519+ML-DSA-65"`.
- **Recommended Fix:** Use `SigningAlgorithm::as_str()` values in `SecurityPosture::current()` and add `alias = "ed25519+ml-dsa-65"` to `KeyAlgorithm::HybridEd25519MlDsa65`.

### C12 — `acteon keys` CLI UX drift
- **Locations:**
  - `crates/cli/src/commands/keys/mod.rs:82-88, 164-168, 217-264, 425-430`
- **Details:**
  1. `keys list` parses `KeyringEntry.algorithm` with `#[allow(dead_code)]` and omits the `ALGORITHM` column from the table; `public_key` has a stale comment claiming it is surfaced in the table.
  2. `keys rotate --signer-id <id>` without `--algorithm` silently defaults to `Ed25519` even when rotating a signer whose existing keys are `ML-DSA-65` or `Ed25519+ML-DSA-65`.
  3. `keys generate` help text says *"Generate a fresh Ed25519 keypair"* and *"The secret is emitted to stdout once"*, whereas `emit_keypair` emits the secret to **stderr** (and only the public TOML stub to **stdout**).
- **Recommended Fix:** Display `ALGORITHM` in `keys list`, make `keys rotate` inherit the signer's latest key algorithm when `--algorithm` is omitted, and fix the help text to reflect PQ support and the stdout/stderr split.

### C13 — Partial mTLS cert/key handling inconsistency
- **Locations:**
  - `crates/crypto/src/tls.rs:322-331` (`build_client_config_with_pqc`)
  - `crates/crypto/src/tls.rs:448-452` (`LoadedTlsClientConfig::load_with_policy`)
- **Details:**
  - `build_client_config_with_pqc` silently falls back to `with_no_client_auth()` when only one of `client_cert_path` or `client_key_path` is provided, whereas `LoadedTlsClientConfig::load_with_policy` returns an error.
- **Recommended Fix:** Return `CryptoError::TlsConfig` in `build_client_config_with_pqc` when only one of `client_cert_path`/`client_key_path` is set.

### C14 — Panic-prone fixed 32-byte key accessors un-deprecated
- **Locations:**
  - `crates/crypto/src/signing.rs:325-333` (`ActionSigningKey::to_bytes`)
  - `crates/crypto/src/signing.rs:502-507` (`ActionVerifyingKey::public_key_bytes`)
- **Details:**
  - `to_bytes()` panics on `HybridEd25519MlDsa65` (and returns an unzeroized `[u8; 32]`), and `public_key_bytes()` panics on both `MlDsa65` and `HybridEd25519MlDsa65`. Neither is marked `#[deprecated]` in favor of `secret_bytes()` / `public_key_vec()`.
- **Recommended Fix:** Mark both `#[deprecated(note = "use secret_bytes() / public_key_vec() for algorithm-agile keys")]` and migrate internal tests (`signing.rs`, `keys/mod.rs`) to the non-panicking accessors.

### C15 — Bare `reqwest::Client::builder()` calls bypass `[tls.client]` policy
- **Locations:**
  - `crates/integrations/{discord:36, opsgenie:97, pagerduty:46, pushover:77, slack:36, teams:36, telegram:78, twilio:36, victorops:84, webhook:36, wechat:103,1173,1201}/src/provider.rs`
  - `crates/llm/src/{http.rs:23, provider.rs:96, typed.rs:143}`
  - `crates/embedding/src/http.rs:22`
  - `crates/audit/elasticsearch/src/store.rs:31`
  - `crates/swarm/src/{memory/client.rs:48, hooks/gate.rs:122}`
  - `crates/server/src/execution_authority/{peer_http.rs:44, federation_http.rs:329}`
- **Details:**
  - These construct `reqwest::Client::builder()` directly instead of accepting a `LoadedTlsClientConfig` / shared HTTP client builder, so custom CA bundles, outbound mTLS, `min_version`, and `post_quantum = "hybrid_required"` configured under `[tls.client]` are not propagated to them.
- **Recommended Fix:** Thread the server's configured outbound `LoadedTlsClientConfig` (or preconfigured `reqwest::ClientBuilder`) into provider/integration constructors where feasible, and explicitly set `.use_rustls_tls()` on fallback builders.

### C16 — `ring` still resolved alongside `aws_lc_rs`; stale `[profile.dev.package.ring]`
- **Locations:**
  - `Cargo.toml:243, 331, 341`
  - `Cargo.lock:6455`
- **Details:**
  - `rustls v0.23.46` still compiles with both `aws_lc_rs` and `ring` features enabled (pulled in via `reqwest`'s `rustls-tls` feature, `aws-smithy-http-client`, and `jsonwebtoken v9.3.1`).
  - `Cargo.toml:331, 341` optimizes `[profile.dev.package.ring]` but has no `[profile.dev.package.aws-lc-rs]`.
- **Recommended Fix:** Add `[profile.dev.package.aws-lc-rs] opt-level = 2` (and `aws-lc-sys` if appropriate) alongside or replacing `ring`, and switch `reqwest` to `rustls-tls-webpki-roots-no-provider` once transitive `ring` consumers allow.

### C17 — Accidental implicit public features from optional dependencies without `dep:` syntax
- **Locations:**
  - `crates/server/Cargo.toml:26-42, 80-82` (`acteon-aws`, `acteon-azure`, `acteon-gcp`)
  - `crates/core/Cargo.toml:11, 24` (`utoipa`)
  - `crates/audit/audit/Cargo.toml:11, 25` (`utoipa`)
  - `crates/provider/Cargo.toml:11-12, 22` (`reqwest`)
- **Details:**
  - Referencing optional dependencies without `dep:` in `[features]` automatically exposes public features named after those dependencies (e.g., `--features acteon-aws` compiles `acteon-aws` with zero SDK features).
- **Recommended Fix:** Use `dep:<crate>` consistently in `[features]` (matching `crates/secrets/Cargo.toml` and `crates/swarm-provider/Cargo.toml`).

### C18 — Unused workspace & crate dependencies and misplaced dev-only dependencies
- **Locations:**
  - Root `Cargo.toml`: 6 unused `[workspace.dependencies]` (`acteon-simulation:101`, `acteon-slack:148`, `acteon-pagerduty:149`, `acteon-webhook:155`, `acteon-mcp-server:162`, `acteon-cli:163`; also `crates/server/Cargo.toml:45-46` has a stale comment claiming `slack, pagerduty, webhook` are part of the default build).
  - Member `Cargo.toml`s: 32 unused dependencies across `audit/clickhouse`, `azure`, `cli`, `embedding`, `gateway`, `gcp`, `integrations/email`, `mcp-server`, `ops`, `provider`, `rules/cel`, `rules/yaml`, `server` (`utoipa-axum`, `axum-test`), `simulation`, `state/{dynamodb,postgres,redis}`, `swarm`, `swarm-provider`, and `wasm-runtime`.
  - Example/test-only deps in `[dependencies]` instead of `[dev-dependencies]`: 13 entries in `crates/simulation/Cargo.toml` (`11,20,35,36,38,44-50,59`) and 2 entries in `crates/state/memory/Cargo.toml` (`11,15`).
- **Recommended Fix:** Prune unused workspace/crate dependencies and move test/example-only dependencies to `[dev-dependencies]` to eliminate all `cargo::unused_dependencies` and `cargo::unused_workspace_dependencies` warnings.

### C19 — Hardcoded dependency versions bypassing `[workspace.dependencies]`
- **Locations:**
  - Already in `[workspace.dependencies]` but hardcoded: `clap` in `crates/cli/Cargo.toml:31`, `crates/mcp-server/Cargo.toml:24`, `crates/swarm/Cargo.toml:35`; `bytes` in `crates/timeline/Cargo.toml:37`.
  - Duplicated across multiple crates instead of hoisted to `[workspace.dependencies]`: `parking_lot = "0.12"` (4 crates), `tempfile = "3"` (4 crates), `anyhow = "1"` (3 crates), `rcgen = "0.13"` (3 crates), `jsonschema = "0.49"` (2 crates).
- **Recommended Fix:** Switch hardcoded entries to `.workspace = true` and hoist shared dependencies to root `[workspace.dependencies]`.

### C20 — Feature-flag inconsistencies across `acteon-azure`, `acteon-simulation`, and `acteon-crypto`
- **Locations:**
  - `crates/azure/Cargo.toml:11, 15-21`: 7 empty placeholder features (`integration`, `functions`, `servicebus`, `email`, `vm`, `vmss`, `eventgrid`) never referenced in `#[cfg(feature = ...)]`, with 6 bundled into `full`.
  - `crates/simulation/Cargo.toml:74-76`: `dynamodb` omits `acteon-audit-dynamodb` (unlike `postgres` and `acteon-server`), and `clickhouse` has no matching example/bench.
  - `crates/crypto/Cargo.toml:10`: `default = ["pqc"]` compiles `aws-lc-rs` for every crate that only uses symmetric AES-256-GCM encryption (`acteon-audit`, `acteon-executor`, `acteon-gateway`, `acteon-secrets`).
- **Recommended Fix:** Remove or document placeholder features in `acteon-azure`, align `acteon-simulation` backend features, and consider making `pqc` opt-in or enabled explicitly by `acteon-server`/`acteon-cli` if compile-time reduction is desired.

---

## Low Severity Findings

### C21 — Stale Ed25519-only OpenAPI descriptions, metrics, SDK comments, and feature docs
- **Locations:**
  - Server OpenAPI & logs: `crates/server/src/api/signing_keys.rs:6-7, 72`; `crates/server/src/api/verify.rs:3, 40, 43, 374, 383-385, 408, 531-532`; `crates/server/src/api/prometheus.rs:418`; `crates/server/src/api/schemas.rs:141`.
  - Core, gateway, audit, client, CLI: `crates/core/src/action.rs:105, 192, 306, 476`; `crates/gateway/src/metrics.rs:101, 334, 502`; `crates/audit/audit/src/record.rs:144`; `crates/client/src/signing_keys.rs:24, 26`; `crates/client/src/dispatch.rs:88`; `crates/cli/src/commands/keys/mod.rs:1, 311-316`; `crates/cli/src/main.rs:83`.
  - Polyglot SDKs (`SigningKeyEntry`): `clients/python/acteon_client/models.py:4225`; `clients/nodejs/src/models.ts:3550`; `clients/go/acteon/models.go:2417`; `clients/java/src/main/java/com/acteon/client/models/SigningKeyEntry.java:12, 39`.
  - Feature docs: `docs/book/features/mtls.md:10-27, 77-82` (missing `post_quantum`, `[tls.client].min_version`, Redis `tls_ca_cert_path`); `docs/book/features/action-signing.md:3-122, 170, 282-285, 375` (missing `server_key_algorithm`, `keyring[].algorithm`, CLI `--algorithm`, and `# algorithm = ...` in sample output).
- **Recommended Fix:** Update descriptions and doc comments to reflect algorithm-agile signing (`Ed25519`, `ML-DSA-65`, `Ed25519+ML-DSA-65`) and PQ TLS fields.

### C22 — Incomplete `examples/full.toml`
- **Locations:** `examples/full.toml:1-81`
- **Details:** Claims to be the *"Full Acteon configuration with all sections and options"*, but omits `[tls]`, `[signing]`, `[auth]`, `[rate_limit]`, `[wasm]`, `[compliance]`, `[bus]`, `[attachments]`, `[telemetry]`, etc.
- **Recommended Fix:** Either expand `examples/full.toml` to cover all top-level config sections or narrow its header comment to reflect its actual scope.

### C23 — Redundant `[dev-dependencies]` and inconsistent `repository.workspace = true`
- **Locations:**
  - Redundant `[dev-dependencies]` duplicating `[dependencies]` with no extra features: `crates/gateway/Cargo.toml`, `crates/server/Cargo.toml:148-149`, `crates/aws/Cargo.toml:43`, `crates/azure/Cargo.toml:40`, `crates/client/Cargo.toml:36`, `crates/integrations/email/Cargo.toml:26`, `crates/gcp/Cargo.toml:32`, `crates/simulation/Cargo.toml:68`.
  - Only 8 of 51 member crates inherit `repository.workspace = true` from root `Cargo.toml:88`.
- **Recommended Fix:** Remove redundant `[dev-dependencies]` entries and add `repository.workspace = true` across the remaining 43 workspace crates.
