# Post-Quantum Cryptography Readiness

Acteon's cryptographic security layer is built on **NIST post-quantum standards** — **FIPS 203 (ML-KEM-768)** and **FIPS 204 (ML-DSA-65)** — backed by `aws-lc-rs`, while preserving backwards compatibility with classical clients and keys.

## Cryptographic Posture Summary

| Security Layer | Primitive | Quantum Resistance | Status |
| --- | --- | --- | --- |
| **Inbound & Outbound TLS / mTLS** | TLS 1.3 `X25519MLKEM768` (`aws-lc-rs`) | Hybrid PQ key exchange (protects against harvest-now, decrypt-later) | **Enabled by default** (`hybrid_preferred`) |
| **Database & Mail TLS (`sqlx`, `lettre`, `reqwest`)** | `rustls` with `aws-lc-rs` provider | Hybrid PQ key exchange (`X25519MLKEM768`) | **Enabled by default** |
| **Action Signing** | `Ed25519`, `ML-DSA-65`, `Ed25519+ML-DSA-65` | Algorithm-agile; hybrid & pure PQ supported | **Supported** (zero-downtime rotation via `kid`) |
| **At-Rest Payload & Config Encryption** | AES-256-GCM (`ENC[AES256-GCM,...]`) | 128-bit post-quantum security (Grover's bound) | **Quantum-resistant** |
| **Asymmetric Envelope Encryption** | ML-KEM-768 + HKDF-SHA-384 + AES-256-GCM (`ENC[MLKEM768-AES256-GCM,...]`) | NIST Level 3 PQ KEM | **Supported** (`acteon_crypto::pqc`) |
| **JWTs, Approvals, Permits, Receipts, Webhooks** | HMAC-SHA-256 (HS256) | Symmetric MAC (128-bit PQ security) | **Quantum-resistant** |
| **Passwords, API Keys & Audit Hash Chains** | Argon2id, SHA-256 | Symmetric / hash-based (128-bit PQ security) | **Quantum-resistant** |
| **RSA** | None | Eliminated from compiled dependency graph | **Enforced by CI** (`scripts/ci/security.sh`) |

---

## 1. Post-Quantum Hybrid TLS 1.3 (`X25519MLKEM768`)

Acteon installs `rustls::crypto::aws_lc_rs::default_provider()` at server startup and configures all HTTP/mTLS listeners, outbound provider clients (`reqwest`), SQL connections (`sqlx`), and SMTP clients (`lettre`) to use `rustls` with `aws-lc-rs`.

By default, TLS 1.3 connections negotiate **`X25519MLKEM768`** (a hybrid combining X25519 ECDHE with NIST FIPS 203 ML-KEM-768) whenever the peer supports it, and fall back gracefully to classical ECDHE for older peers.

### Configuration (`acteon.toml`)

```toml
[tls]
enabled = true

[tls.server]
cert_path = "/etc/acteon/server.crt"
key_path = "/etc/acteon/server.key"
client_ca_path = "/etc/acteon/ca.crt"
min_version = "1.3"
# Options:
# - "hybrid_preferred" (default): prefer X25519MLKEM768, allow classical fallback
# - "hybrid_required": require X25519MLKEM768 (forces TLS 1.3; rejects classical-only peers)
# - "classical": classical ECDHE only (X25519 / P-256 / P-384)
post_quantum = "hybrid_preferred"

[tls.client]
ca_bundle_path = "/etc/acteon/outbound-ca.crt"
min_version = "1.3"
post_quantum = "hybrid_preferred"
```

When `post_quantum = "hybrid_required"` is set:

- Acteon restricts the key exchange group list exclusively to `X25519MLKEM768`.
- TLS 1.3 is enforced automatically (TLS 1.2 cannot negotiate `X25519MLKEM768`).
- Any classical-only client or server attempting to connect is rejected during the TLS handshake.

---

## 2. Post-Quantum Action Signing (ML-DSA-65 & Hybrid)

Action signing supports three algorithms with zero-downtime key rotation via `kid`:

| Algorithm | Config / Discovery Name | Seed Size | Public Key Size | Signature Size |
| --- | --- | --- | --- | --- |
| Classical Ed25519 | `Ed25519` | 32 B | 32 B | 64 B |
| Pure Post-Quantum (FIPS 204) | `ML-DSA-65` | 32 B | 1952 B | 3309 B |
| **Composite Hybrid (Recommended)** | `Ed25519+ML-DSA-65` | 64 B | 1984 B | 3373 B |

In **Hybrid (`Ed25519+ML-DSA-65`)** mode, every signature contains both an Ed25519 signature and an ML-DSA-65 signature, and verification requires **both** to succeed. Security holds as long as either algorithm remains unbroken.

### Generating and Rotating Post-Quantum Keys

Use the `acteon keys` CLI to generate or rotate into hybrid or pure ML-DSA-65 keys:

```bash
# Generate a new hybrid Ed25519 + ML-DSA-65 keypair
acteon keys generate ci-bot --algorithm hybrid-ed25519-mldsa65

# Or generate a pure FIPS 204 ML-DSA-65 keypair
acteon keys generate ci-bot --algorithm mldsa65

# Stage a zero-downtime rotation from an existing Ed25519 key (k1) to Hybrid (k2)
acteon keys rotate acteon.toml --signer-id ci-bot --algorithm hybrid-ed25519-mldsa65
```

Append the emitted `[[signing.keyring]]` block to `acteon.toml`:

```toml
[[signing.keyring]]
signer_id = "ci-bot"
kid = "k2"
algorithm = "Ed25519+ML-DSA-65"
public_key = "<base64-encoded-1984-byte-hybrid-public-key>"
```

The `GET /.well-known/acteon-signing-keys` discovery endpoint automatically advertises each key's `algorithm` (`Ed25519`, `ML-DSA-65`, or `Ed25519+ML-DSA-65`) alongside its `public_key`, `signer_id`, and `kid`.

---

## 3. ML-KEM-768 Asymmetric Envelope Encryption

For asymmetric encryption of secrets or payloads to a recipient's public key without sharing a symmetric `MasterKey`, `acteon-crypto` provides `acteon_crypto::pqc::HybridKemKeypair` (enabled by default via the `pqc` feature):

- Encapsulates a fresh shared secret with **NIST FIPS 203 ML-KEM-768**.
- Derives a 256-bit AEAD key with **HKDF-SHA-384** binding the KEM ciphertext into the derivation context.
- Encrypts the plaintext with **AES-256-GCM** using the envelope algorithm identifier as AAD.
- Formats the output as `ENC[MLKEM768-AES256-GCM,kem:<b64>,data:<b64>,iv:<b64>,tag:<b64>]`.

You can also inspect the runtime cryptographic posture programmatically via `acteon_crypto::pqc::SecurityPosture::current()`.
