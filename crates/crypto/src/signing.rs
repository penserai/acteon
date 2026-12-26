//! Algorithm-agile action signing and verification (Ed25519, NIST FIPS 204
//! ML-DSA-65, and Hybrid Ed25519 + ML-DSA-65).
//!
//! Provides [`ActionSigningKey`] for signing canonical action bytes and
//! [`Keyring`] for verifying signatures against a set of named public
//! keys. Key material is zeroized on drop and redacted in `Debug`
//! output, following the same hygiene pattern as
//! [`MasterKey`](crate::MasterKey).
//!
//! ## Post-Quantum Migration
//!
//! Acteon supports three signing algorithms via [`SigningAlgorithm`]:
//!
//! - [`SigningAlgorithm::Ed25519`]: classical RFC 8032 Ed25519 (32-byte seed,
//!   32-byte public key, 64-byte signature). Default for backwards compatibility.
//! - [`SigningAlgorithm::MlDsa65`]: NIST FIPS 204 ML-DSA-65 (32-byte seed,
//!   1952-byte public key, 3309-byte signature), backed by `aws-lc-rs`.
//! - [`SigningAlgorithm::HybridEd25519MlDsa65`]: composite hybrid combining
//!   Ed25519 and ML-DSA-65 (64-byte seed, 1984-byte public key, 3373-byte
//!   signature). **Both** signatures are required to verify, ensuring security
//!   as long as either classical Ed25519 or post-quantum ML-DSA-65 remains
//!   unbroken.

use std::collections::HashMap;
use std::fmt;

use aws_lc_rs::signature::{
    KeyPair as _, ML_DSA_65, ML_DSA_65_SIGNING, PqdsaKeyPair, UnparsedPublicKey,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::CryptoError;

/// Length in bytes of an Ed25519 seed and public key.
pub const ED25519_KEY_LEN: usize = 32;
/// Length in bytes of an Ed25519 signature.
pub const ED25519_SIG_LEN: usize = 64;
/// Length in bytes of a NIST FIPS 204 ML-DSA-65 deterministic seed.
pub const ML_DSA_65_SEED_LEN: usize = 32;
/// Length in bytes of a NIST FIPS 204 ML-DSA-65 public key.
pub const ML_DSA_65_PUBKEY_LEN: usize = 1952;
/// Length in bytes of a NIST FIPS 204 ML-DSA-65 signature.
pub const ML_DSA_65_SIG_LEN: usize = 3309;
/// Length in bytes of a Hybrid Ed25519 + ML-DSA-65 seed (`32 + 32`).
pub const HYBRID_SEED_LEN: usize = ED25519_KEY_LEN + ML_DSA_65_SEED_LEN;
/// Length in bytes of a Hybrid Ed25519 + ML-DSA-65 public key (`32 + 1952`).
pub const HYBRID_PUBKEY_LEN: usize = ED25519_KEY_LEN + ML_DSA_65_PUBKEY_LEN;
/// Length in bytes of a Hybrid Ed25519 + ML-DSA-65 signature (`64 + 3309`).
pub const HYBRID_SIG_LEN: usize = ED25519_SIG_LEN + ML_DSA_65_SIG_LEN;

/// Cryptographic signature algorithm used for action signing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SigningAlgorithm {
    /// Classical RFC 8032 Ed25519 (32-byte public key, 64-byte signature).
    #[default]
    Ed25519,
    /// Post-quantum NIST FIPS 204 ML-DSA-65 (1952-byte public key, 3309-byte signature).
    MlDsa65,
    /// Composite Hybrid Ed25519 + ML-DSA-65 (1984-byte public key, 3373-byte signature).
    /// Both the classical and post-quantum signatures must verify.
    HybridEd25519MlDsa65,
}

impl SigningAlgorithm {
    /// Canonical algorithm identifier for discovery endpoints and configuration.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ed25519 => "Ed25519",
            Self::MlDsa65 => "ML-DSA-65",
            Self::HybridEd25519MlDsa65 => "Ed25519+ML-DSA-65",
        }
    }

    /// Parse an algorithm name from configuration or CLI input (case-insensitive).
    pub fn parse(value: &str) -> Result<Self, CryptoError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ed25519" => Ok(Self::Ed25519),
            "ml-dsa-65" | "mldsa65" | "ml_dsa_65" => Ok(Self::MlDsa65),
            "ed25519+ml-dsa-65"
            | "hybrid-ed25519-mldsa65"
            | "hybrid_ed25519_mldsa65"
            | "ed25519-mldsa65"
            | "hybrid" => Ok(Self::HybridEd25519MlDsa65),
            other => Err(CryptoError::InvalidKey(format!(
                "unsupported signing algorithm '{other}' (expected 'Ed25519', 'ML-DSA-65', or 'Ed25519+ML-DSA-65')"
            ))),
        }
    }

    /// Returns `true` if this algorithm provides post-quantum signature security.
    #[must_use]
    pub const fn is_post_quantum(self) -> bool {
        matches!(self, Self::MlDsa65 | Self::HybridEd25519MlDsa65)
    }

    /// Expected raw seed length in bytes.
    #[must_use]
    pub const fn seed_len(self) -> usize {
        match self {
            Self::Ed25519 => ED25519_KEY_LEN,
            Self::MlDsa65 => ML_DSA_65_SEED_LEN,
            Self::HybridEd25519MlDsa65 => HYBRID_SEED_LEN,
        }
    }

    /// Expected raw public key length in bytes.
    #[must_use]
    pub const fn public_key_len(self) -> usize {
        match self {
            Self::Ed25519 => ED25519_KEY_LEN,
            Self::MlDsa65 => ML_DSA_65_PUBKEY_LEN,
            Self::HybridEd25519MlDsa65 => HYBRID_PUBKEY_LEN,
        }
    }

    /// Expected raw signature length in bytes.
    #[must_use]
    pub const fn signature_len(self) -> usize {
        match self {
            Self::Ed25519 => ED25519_SIG_LEN,
            Self::MlDsa65 => ML_DSA_65_SIG_LEN,
            Self::HybridEd25519MlDsa65 => HYBRID_SIG_LEN,
        }
    }

    /// Infer the signing algorithm from a decoded raw public key length.
    #[must_use]
    pub const fn from_public_key_len(len: usize) -> Option<Self> {
        match len {
            ED25519_KEY_LEN => Some(Self::Ed25519),
            ML_DSA_65_PUBKEY_LEN => Some(Self::MlDsa65),
            HYBRID_PUBKEY_LEN => Some(Self::HybridEd25519MlDsa65),
            _ => None,
        }
    }

    /// Infer the signing algorithm from a decoded raw signature length.
    #[must_use]
    pub const fn from_signature_len(len: usize) -> Option<Self> {
        match len {
            ED25519_SIG_LEN => Some(Self::Ed25519),
            ML_DSA_65_SIG_LEN => Some(Self::MlDsa65),
            HYBRID_SIG_LEN => Some(Self::HybridEd25519MlDsa65),
            _ => None,
        }
    }
}

impl fmt::Display for SigningAlgorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

enum SigningKeyInner {
    Ed25519(ed25519_dalek::SigningKey),
    MlDsa65 {
        seed: Zeroizing<[u8; ML_DSA_65_SEED_LEN]>,
        keypair: PqdsaKeyPair,
    },
    HybridEd25519MlDsa65 {
        ed25519: ed25519_dalek::SigningKey,
        mldsa_seed: Zeroizing<[u8; ML_DSA_65_SEED_LEN]>,
        mldsa: PqdsaKeyPair,
    },
}

/// An action signing key (Ed25519, ML-DSA-65, or Hybrid Ed25519+ML-DSA-65)
/// whose secret material is zeroized when dropped.
///
/// The `Debug` implementation is redacted to prevent accidental logging of
/// secret key material.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct ActionSigningKey {
    #[zeroize(skip)] // Inner types zeroize their own secrets on drop (dalek, Zeroizing, aws-lc)
    inner: SigningKeyInner,
    signer_id: String,
}

impl ActionSigningKey {
    /// Create an Ed25519 signing key from raw 32-byte seed material.
    pub fn from_bytes(bytes: [u8; 32], signer_id: impl Into<String>) -> Self {
        Self {
            inner: SigningKeyInner::Ed25519(ed25519_dalek::SigningKey::from_bytes(&bytes)),
            signer_id: signer_id.into(),
        }
    }

    /// Create an algorithm-agile signing key from raw seed bytes.
    ///
    /// - `Ed25519`: 32-byte seed
    /// - `MlDsa65`: 32-byte FIPS 204 seed
    /// - `HybridEd25519MlDsa65`: 64-byte seed (`ed25519_seed[32] || mldsa65_seed[32]`)
    pub fn from_seed(
        algorithm: SigningAlgorithm,
        seed: &[u8],
        signer_id: impl Into<String>,
    ) -> Result<Self, CryptoError> {
        let expected = algorithm.seed_len();
        if seed.len() != expected {
            return Err(CryptoError::InvalidKey(format!(
                "expected {expected} seed bytes for {algorithm}, got {}",
                seed.len()
            )));
        }
        let inner = match algorithm {
            SigningAlgorithm::Ed25519 => {
                let mut arr = Zeroizing::new([0u8; ED25519_KEY_LEN]);
                arr.copy_from_slice(seed);
                SigningKeyInner::Ed25519(ed25519_dalek::SigningKey::from_bytes(&arr))
            }
            SigningAlgorithm::MlDsa65 => {
                let mut arr = Zeroizing::new([0u8; ML_DSA_65_SEED_LEN]);
                arr.copy_from_slice(seed);
                let keypair = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, arr.as_slice())
                    .map_err(|e| CryptoError::InvalidKey(format!("invalid ML-DSA-65 seed: {e}")))?;
                SigningKeyInner::MlDsa65 { seed: arr, keypair }
            }
            SigningAlgorithm::HybridEd25519MlDsa65 => {
                let mut ed_seed = Zeroizing::new([0u8; ED25519_KEY_LEN]);
                ed_seed.copy_from_slice(&seed[..ED25519_KEY_LEN]);
                let mut pq_seed = Zeroizing::new([0u8; ML_DSA_65_SEED_LEN]);
                pq_seed.copy_from_slice(&seed[ED25519_KEY_LEN..]);
                let ed25519 = ed25519_dalek::SigningKey::from_bytes(&ed_seed);
                let mldsa = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, pq_seed.as_slice())
                    .map_err(|e| CryptoError::InvalidKey(format!("invalid ML-DSA-65 seed: {e}")))?;
                SigningKeyInner::HybridEd25519MlDsa65 {
                    ed25519,
                    mldsa_seed: pq_seed,
                    mldsa,
                }
            }
        };
        Ok(Self {
            inner,
            signer_id: signer_id.into(),
        })
    }

    /// The cryptographic algorithm of this signing key.
    #[must_use]
    pub fn algorithm(&self) -> SigningAlgorithm {
        match &self.inner {
            SigningKeyInner::Ed25519(_) => SigningAlgorithm::Ed25519,
            SigningKeyInner::MlDsa65 { .. } => SigningAlgorithm::MlDsa65,
            SigningKeyInner::HybridEd25519MlDsa65 { .. } => SigningAlgorithm::HybridEd25519MlDsa65,
        }
    }

    /// The `signer_id` that will be stamped on signed actions.
    #[must_use]
    pub fn signer_id(&self) -> &str {
        &self.signer_id
    }

    /// Derive the corresponding public verifying key with the default
    /// `kid` ([`DEFAULT_KID`]).
    #[must_use]
    pub fn verifying_key(&self) -> ActionVerifyingKey {
        let inner = match &self.inner {
            SigningKeyInner::Ed25519(sk) => VerifyingKeyInner::Ed25519(sk.verifying_key()),
            SigningKeyInner::MlDsa65 { keypair, .. } => {
                VerifyingKeyInner::MlDsa65(keypair.public_key().as_ref().to_vec())
            }
            SigningKeyInner::HybridEd25519MlDsa65 { ed25519, mldsa, .. } => {
                VerifyingKeyInner::HybridEd25519MlDsa65 {
                    ed25519: ed25519.verifying_key(),
                    mldsa: mldsa.public_key().as_ref().to_vec(),
                }
            }
        };
        ActionVerifyingKey {
            inner,
            signer_id: self.signer_id.clone(),
            kid: DEFAULT_KID.to_owned(),
        }
    }

    /// Sign arbitrary bytes and return the signature as base64.
    ///
    /// For [`SigningAlgorithm::HybridEd25519MlDsa65`], the returned signature
    /// is the base64 encoding of `ed25519_sig[64] || mldsa65_sig[3309]`.
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> String {
        match &self.inner {
            SigningKeyInner::Ed25519(sk) => {
                let sig = sk.sign(message);
                B64.encode(sig.to_bytes())
            }
            SigningKeyInner::MlDsa65 { keypair, .. } => {
                let mut sig = vec![0u8; ML_DSA_65_SIG_LEN];
                let len = keypair
                    .sign(message, &mut sig)
                    .expect("ML-DSA-65 signing with exact-sized buffer should not fail");
                sig.truncate(len);
                B64.encode(&sig)
            }
            SigningKeyInner::HybridEd25519MlDsa65 { ed25519, mldsa, .. } => {
                let ed_sig = ed25519.sign(message);
                let mut out = vec![0u8; HYBRID_SIG_LEN];
                out[..ED25519_SIG_LEN].copy_from_slice(&ed_sig.to_bytes());
                let pq_len = mldsa
                    .sign(message, &mut out[ED25519_SIG_LEN..])
                    .expect("ML-DSA-65 signing with exact-sized buffer should not fail");
                out.truncate(ED25519_SIG_LEN + pq_len);
                B64.encode(&out)
            }
        }
    }

    /// Raw 32-byte secret seed material for Ed25519 keys.
    ///
    /// For algorithm-agile callers (including ML-DSA-65 and Hybrid keys),
    /// prefer [`Self::secret_bytes`].
    ///
    /// # Panics
    ///
    /// Panics if called on a [`SigningAlgorithm::HybridEd25519MlDsa65`] key
    /// whose seed is 64 bytes. Use [`Self::secret_bytes`] instead.
    #[deprecated(since = "0.1.0", note = "use secret_bytes() for algorithm-agile keys")]
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 32] {
        match &self.inner {
            SigningKeyInner::Ed25519(sk) => sk.to_bytes(),
            SigningKeyInner::MlDsa65 { seed, .. } => **seed,
            SigningKeyInner::HybridEd25519MlDsa65 { .. } => {
                panic!("use ActionSigningKey::secret_bytes() for 64-byte hybrid keys")
            }
        }
    }

    /// Raw secret seed material wrapped in [`Zeroizing`], supporting all
    /// algorithms (32 bytes for Ed25519 or ML-DSA-65, 64 bytes for Hybrid).
    #[must_use]
    pub fn secret_bytes(&self) -> Zeroizing<Vec<u8>> {
        match &self.inner {
            SigningKeyInner::Ed25519(sk) => Zeroizing::new(sk.to_bytes().to_vec()),
            SigningKeyInner::MlDsa65 { seed, .. } => Zeroizing::new(seed.as_slice().to_vec()),
            SigningKeyInner::HybridEd25519MlDsa65 {
                ed25519,
                mldsa_seed,
                ..
            } => {
                let mut buf = Vec::with_capacity(HYBRID_SEED_LEN);
                buf.extend_from_slice(&ed25519.to_bytes());
                buf.extend_from_slice(mldsa_seed.as_slice());
                Zeroizing::new(buf)
            }
        }
    }
}

impl fmt::Debug for ActionSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActionSigningKey")
            .field("algorithm", &self.algorithm())
            .field("signer_id", &self.signer_id)
            .field("key", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

/// Default key identifier stamped on legacy single-key entries that
/// don't specify their own `kid`. Stable so existing TOML configs
/// keep working after the rotation work.
pub const DEFAULT_KID: &str = "k0";

#[derive(Clone)]
enum VerifyingKeyInner {
    Ed25519(ed25519_dalek::VerifyingKey),
    MlDsa65(Vec<u8>),
    HybridEd25519MlDsa65 {
        ed25519: ed25519_dalek::VerifyingKey,
        mldsa: Vec<u8>,
    },
}

/// A public verifying key (Ed25519, ML-DSA-65, or Hybrid Ed25519+ML-DSA-65)
/// associated with a `signer_id` and an opaque `kid` (key identifier).
///
/// The same `signer_id` may have multiple `ActionVerifyingKey`s
/// registered under different `kid`s during a key rotation window — including
/// mixed-algorithm rotations from classical Ed25519 to post-quantum ML-DSA-65
/// or Hybrid Ed25519+ML-DSA-65. See [`Keyring`] for the multi-key lookup story.
#[derive(Clone)]
pub struct ActionVerifyingKey {
    inner: VerifyingKeyInner,
    signer_id: String,
    kid: String,
}

impl ActionVerifyingKey {
    /// Create an Ed25519 verifying key from raw 32-byte public key material
    /// with the default `kid` ([`DEFAULT_KID`]).
    pub fn from_bytes(bytes: [u8; 32], signer_id: impl Into<String>) -> Result<Self, CryptoError> {
        Self::from_bytes_with_kid(bytes, signer_id, DEFAULT_KID)
    }

    /// Create an Ed25519 verifying key from raw 32-byte public key material
    /// with an explicit `kid`.
    pub fn from_bytes_with_kid(
        bytes: [u8; 32],
        signer_id: impl Into<String>,
        kid: impl Into<String>,
    ) -> Result<Self, CryptoError> {
        let inner = ed25519_dalek::VerifyingKey::from_bytes(&bytes)
            .map_err(|e| CryptoError::InvalidKey(e.to_string()))?;
        if inner.is_weak() {
            return Err(CryptoError::InvalidKey(
                "weak small-order Ed25519 public key rejected".into(),
            ));
        }
        Ok(Self {
            inner: VerifyingKeyInner::Ed25519(inner),
            signer_id: signer_id.into(),
            kid: kid.into(),
        })
    }

    /// Create an algorithm-agile verifying key from raw public key bytes.
    pub fn from_slice_with_algorithm(
        algorithm: SigningAlgorithm,
        bytes: &[u8],
        signer_id: impl Into<String>,
        kid: impl Into<String>,
    ) -> Result<Self, CryptoError> {
        let expected = algorithm.public_key_len();
        if bytes.len() != expected {
            return Err(CryptoError::InvalidKey(format!(
                "expected {expected} public key bytes for {algorithm}, got {}",
                bytes.len()
            )));
        }
        let inner = match algorithm {
            SigningAlgorithm::Ed25519 => {
                let mut arr = [0u8; ED25519_KEY_LEN];
                arr.copy_from_slice(bytes);
                let vk = ed25519_dalek::VerifyingKey::from_bytes(&arr)
                    .map_err(|e| CryptoError::InvalidKey(e.to_string()))?;
                if vk.is_weak() {
                    return Err(CryptoError::InvalidKey(
                        "weak small-order Ed25519 public key rejected".into(),
                    ));
                }
                VerifyingKeyInner::Ed25519(vk)
            }
            SigningAlgorithm::MlDsa65 => VerifyingKeyInner::MlDsa65(bytes.to_vec()),
            SigningAlgorithm::HybridEd25519MlDsa65 => {
                let mut ed_arr = [0u8; ED25519_KEY_LEN];
                ed_arr.copy_from_slice(&bytes[..ED25519_KEY_LEN]);
                let ed25519 = ed25519_dalek::VerifyingKey::from_bytes(&ed_arr)
                    .map_err(|e| CryptoError::InvalidKey(e.to_string()))?;
                if ed25519.is_weak() {
                    return Err(CryptoError::InvalidKey(
                        "weak small-order Ed25519 public key rejected".into(),
                    ));
                }
                VerifyingKeyInner::HybridEd25519MlDsa65 {
                    ed25519,
                    mldsa: bytes[ED25519_KEY_LEN..].to_vec(),
                }
            }
        };
        Ok(Self {
            inner,
            signer_id: signer_id.into(),
            kid: kid.into(),
        })
    }

    /// The cryptographic algorithm of this verifying key.
    #[must_use]
    pub fn algorithm(&self) -> SigningAlgorithm {
        match &self.inner {
            VerifyingKeyInner::Ed25519(_) => SigningAlgorithm::Ed25519,
            VerifyingKeyInner::MlDsa65(_) => SigningAlgorithm::MlDsa65,
            VerifyingKeyInner::HybridEd25519MlDsa65 { .. } => {
                SigningAlgorithm::HybridEd25519MlDsa65
            }
        }
    }

    /// The `signer_id` this key is associated with.
    #[must_use]
    pub fn signer_id(&self) -> &str {
        &self.signer_id
    }

    /// The `kid` (key identifier) this key carries. Defaults to
    /// [`DEFAULT_KID`] when not set explicitly.
    #[must_use]
    pub fn kid(&self) -> &str {
        &self.kid
    }

    /// Override the `kid` on an existing key. Used when migrating a
    /// legacy entry into a rotation-aware keyring.
    #[must_use]
    pub fn with_kid(mut self, kid: impl Into<String>) -> Self {
        self.kid = kid.into();
        self
    }

    /// Raw 32-byte public key material for Ed25519 keys.
    ///
    /// For algorithm-agile callers (including ML-DSA-65 and Hybrid keys),
    /// use [`Self::public_key_vec`].
    ///
    /// # Panics
    ///
    /// Panics if called on a non-Ed25519 key. Use [`Self::public_key_vec`] instead.
    #[deprecated(
        since = "0.1.0",
        note = "use public_key_vec() for algorithm-agile keys"
    )]
    #[must_use]
    pub fn public_key_bytes(&self) -> [u8; 32] {
        match &self.inner {
            VerifyingKeyInner::Ed25519(vk) => vk.to_bytes(),
            _ => panic!("use ActionVerifyingKey::public_key_vec() for post-quantum keys"),
        }
    }

    /// Raw public key bytes for any algorithm (32 bytes for Ed25519,
    /// 1952 bytes for ML-DSA-65, 1984 bytes for Hybrid Ed25519+ML-DSA-65).
    #[must_use]
    pub fn public_key_vec(&self) -> Vec<u8> {
        match &self.inner {
            VerifyingKeyInner::Ed25519(vk) => vk.to_bytes().to_vec(),
            VerifyingKeyInner::MlDsa65(pk) => pk.clone(),
            VerifyingKeyInner::HybridEd25519MlDsa65 { ed25519, mldsa } => {
                let mut out = Vec::with_capacity(HYBRID_PUBKEY_LEN);
                out.extend_from_slice(&ed25519.to_bytes());
                out.extend_from_slice(mldsa);
                out
            }
        }
    }

    /// Verify a base64-encoded signature against a message.
    ///
    /// For [`SigningAlgorithm::HybridEd25519MlDsa65`], **both** the Ed25519
    /// and ML-DSA-65 signatures must validate.
    pub fn verify(&self, signature_b64: &str, message: &[u8]) -> Result<(), CryptoError> {
        let sig_bytes = B64
            .decode(signature_b64)
            .map_err(|_| CryptoError::SignatureInvalid)?;
        match &self.inner {
            VerifyingKeyInner::Ed25519(vk) => {
                let sig =
                    Signature::from_slice(&sig_bytes).map_err(|_| CryptoError::SignatureInvalid)?;
                vk.verify_strict(message, &sig)
                    .map_err(|_| CryptoError::SignatureInvalid)
            }
            VerifyingKeyInner::MlDsa65(pk) => {
                if sig_bytes.len() != ML_DSA_65_SIG_LEN {
                    return Err(CryptoError::SignatureInvalid);
                }
                UnparsedPublicKey::new(&ML_DSA_65, pk.as_slice())
                    .verify(message, &sig_bytes)
                    .map_err(|_| CryptoError::SignatureInvalid)
            }
            VerifyingKeyInner::HybridEd25519MlDsa65 { ed25519, mldsa } => {
                if sig_bytes.len() != HYBRID_SIG_LEN {
                    return Err(CryptoError::SignatureInvalid);
                }
                let ed_sig = Signature::from_slice(&sig_bytes[..ED25519_SIG_LEN])
                    .map_err(|_| CryptoError::SignatureInvalid)?;
                ed25519
                    .verify_strict(message, &ed_sig)
                    .map_err(|_| CryptoError::SignatureInvalid)?;
                UnparsedPublicKey::new(&ML_DSA_65, mldsa.as_slice())
                    .verify(message, &sig_bytes[ED25519_SIG_LEN..])
                    .map_err(|_| CryptoError::SignatureInvalid)
            }
        }
    }
}

impl fmt::Debug for ActionVerifyingKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActionVerifyingKey")
            .field("algorithm", &self.algorithm())
            .field("signer_id", &self.signer_id)
            .field("kid", &self.kid)
            .finish_non_exhaustive()
    }
}

/// A set of named verifying keys for multi-signer lookups, with
/// support for **multiple keys per signer** so an operator can stage
/// a key rotation window without coordinated downtime.
///
/// During a rotation:
/// 1. Operator generates a new key and `insert`s it under the same
///    `signer_id` with a new `kid`. Both old and new are now active.
/// 2. The signer (a service, CI bot, etc.) starts producing
///    signatures stamped with the new `kid`.
/// 3. After the in-flight window elapses, the operator removes the
///    old key via [`Keyring::remove`].
///
/// Verification:
/// - When the action carries a `kid`, [`Keyring::verify_with_kid`]
///   selects the exact key to check against. Any `kid` mismatch
///   surfaces as [`CryptoError::UnknownSigner`].
/// - When the action does not carry a `kid` (legacy clients),
///   [`Keyring::verify`] tries every key registered under the
///   signer and accepts the first one that validates the signature.
#[derive(Clone, Debug, Default)]
pub struct Keyring {
    /// `(signer_id, kid)` → key. Allows multiple keys per signer.
    by_kid: HashMap<(String, String), ActionVerifyingKey>,
}

impl Keyring {
    /// Create an empty keyring.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a verifying key. Replaces any existing key with the
    /// same `(signer_id, kid)` pair, but leaves keys for other
    /// `kid`s under the same signer untouched — the multi-key story
    /// for rotation.
    pub fn insert(&mut self, key: ActionVerifyingKey) {
        self.by_kid
            .insert((key.signer_id.clone(), key.kid.clone()), key);
    }

    /// Remove a specific `(signer_id, kid)` entry. Returns true when
    /// the key existed. Use this to retire an old key after a
    /// rotation window has elapsed.
    pub fn remove(&mut self, signer_id: &str, kid: &str) -> bool {
        self.by_kid
            .remove(&(signer_id.to_owned(), kid.to_owned()))
            .is_some()
    }

    /// Total number of keys in the keyring (sum across all signers).
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_kid.len()
    }

    /// Whether the keyring is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_kid.is_empty()
    }

    /// Check whether *any* key for `signer_id` is present in the
    /// keyring (regardless of `kid`).
    #[must_use]
    pub fn contains(&self, signer_id: &str) -> bool {
        self.by_kid.keys().any(|(s, _)| s == signer_id)
    }

    /// Check whether a specific `(signer_id, kid)` pair is registered.
    #[must_use]
    pub fn contains_kid(&self, signer_id: &str, kid: &str) -> bool {
        self.by_kid
            .contains_key(&(signer_id.to_owned(), kid.to_owned()))
    }

    /// Iterate every `(signer_id, kid, ActionVerifyingKey)` triple
    /// in the keyring. Used by the JWKS-style discovery endpoint.
    pub fn iter_keys(&self) -> impl Iterator<Item = &ActionVerifyingKey> {
        self.by_kid.values()
    }

    /// Verify a signature against any key registered under
    /// `signer_id`. Used for legacy clients that don't stamp a
    /// `kid` on signed actions — the verifier tries every active
    /// key for that signer and accepts the first match.
    ///
    /// During a rotation window with both old and new keys active,
    /// this method works for **all** in-flight signatures regardless
    /// of which key produced them. Once you migrate clients to send
    /// `kid`, [`Keyring::verify_with_kid`] is preferred because it
    /// fails fast on key mismatch.
    pub fn verify(
        &self,
        signer_id: &str,
        signature_b64: &str,
        message: &[u8],
    ) -> Result<(), CryptoError> {
        let mut any_key_for_signer = false;
        for ((s, _), key) in &self.by_kid {
            if s == signer_id {
                any_key_for_signer = true;
                if key.verify(signature_b64, message).is_ok() {
                    return Ok(());
                }
            }
        }
        if any_key_for_signer {
            Err(CryptoError::SignatureInvalid)
        } else {
            Err(CryptoError::UnknownSigner(signer_id.to_owned()))
        }
    }

    /// Verify a signature against the specific `(signer_id, kid)`
    /// pair. Use this when the action carries a `kid` so that a
    /// stale or never-issued key is rejected rather than silently
    /// trying every active key for the signer.
    pub fn verify_with_kid(
        &self,
        signer_id: &str,
        kid: &str,
        signature_b64: &str,
        message: &[u8],
    ) -> Result<(), CryptoError> {
        let key = self
            .by_kid
            .get(&(signer_id.to_owned(), kid.to_owned()))
            .ok_or_else(|| CryptoError::UnknownSigner(format!("{signer_id}/{kid}")))?;
        key.verify(signature_b64, message)
    }
}

/// Generate a fresh Ed25519 keypair with the default `kid`
/// ([`DEFAULT_KID`]).
#[must_use]
pub fn generate_keypair(signer_id: impl Into<String>) -> (ActionSigningKey, ActionVerifyingKey) {
    generate_keypair_with_kid(signer_id, DEFAULT_KID)
}

/// Generate a fresh Ed25519 keypair with an explicit `kid` — used
/// by rotation tooling to introduce a new key alongside an existing
/// one for the same signer.
#[must_use]
pub fn generate_keypair_with_kid(
    signer_id: impl Into<String>,
    kid: impl Into<String>,
) -> (ActionSigningKey, ActionVerifyingKey) {
    generate_keypair_for(SigningAlgorithm::Ed25519, signer_id, kid)
        .expect("Ed25519 keypair generation is infallible")
}

/// Generate a fresh keypair for the requested [`SigningAlgorithm`] with an
/// explicit `kid`.
///
/// Supports classical `Ed25519`, post-quantum `ML-DSA-65`, and composite
/// `Ed25519+ML-DSA-65` hybrid keys.
pub fn generate_keypair_for(
    algorithm: SigningAlgorithm,
    signer_id: impl Into<String>,
    kid: impl Into<String>,
) -> Result<(ActionSigningKey, ActionVerifyingKey), CryptoError> {
    let id = signer_id.into();
    let kid = kid.into();
    let mut seed = Zeroizing::new(vec![0u8; algorithm.seed_len()]);
    rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, seed.as_mut_slice());
    let sk = ActionSigningKey::from_seed(algorithm, seed.as_slice(), id)?;
    let vk = sk.verifying_key().with_kid(kid);
    Ok((sk, vk))
}

fn decode_hex_or_base64(raw: &str) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    let trimmed = raw.trim();
    let is_exact_hex_len = matches!(
        trimmed.len(),
        64 | 128 | 3904 | 3968 // 32, 64, 1952, 1984 bytes in hex
    );
    let bytes = if is_exact_hex_len && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        hex::decode(trimmed).map_err(|e| CryptoError::InvalidKey(e.to_string()))?
    } else {
        B64.decode(trimmed)
            .map_err(|e| CryptoError::InvalidKey(e.to_string()))?
    };
    Ok(Zeroizing::new(bytes))
}

/// Parse a signing key from hex or base64.
///
/// Auto-detects `Ed25519` (32-byte seed) or `Ed25519+ML-DSA-65` (64-byte seed).
/// For pure `ML-DSA-65` (which also uses a 32-byte seed), use
/// [`parse_signing_key_with_algorithm`].
pub fn parse_signing_key(
    raw: &str,
    signer_id: impl Into<String>,
) -> Result<ActionSigningKey, CryptoError> {
    let bytes = decode_hex_or_base64(raw)?;
    let algorithm = match bytes.len() {
        ED25519_KEY_LEN => SigningAlgorithm::Ed25519,
        HYBRID_SEED_LEN => SigningAlgorithm::HybridEd25519MlDsa65,
        other => {
            return Err(CryptoError::InvalidKey(format!(
                "expected 32 (Ed25519) or 64 (Ed25519+ML-DSA-65) bytes, got {other}"
            )));
        }
    };
    ActionSigningKey::from_seed(algorithm, bytes.as_slice(), signer_id)
}

/// Parse a signing key from hex or base64 for an explicit [`SigningAlgorithm`].
pub fn parse_signing_key_with_algorithm(
    raw: &str,
    algorithm: SigningAlgorithm,
    signer_id: impl Into<String>,
) -> Result<ActionSigningKey, CryptoError> {
    let bytes = decode_hex_or_base64(raw)?;
    ActionSigningKey::from_seed(algorithm, bytes.as_slice(), signer_id)
}

/// Parse a verifying (public) key from hex or base64 with the
/// default [`DEFAULT_KID`]. Auto-detects `Ed25519` (32 bytes),
/// `ML-DSA-65` (1952 bytes), or `Ed25519+ML-DSA-65` (1984 bytes).
pub fn parse_verifying_key(
    raw: &str,
    signer_id: impl Into<String>,
) -> Result<ActionVerifyingKey, CryptoError> {
    parse_verifying_key_with_kid(raw, signer_id, DEFAULT_KID)
}

/// Parse a verifying (public) key from hex or base64 with an
/// explicit `kid`. Auto-detects `Ed25519` (32 bytes), `ML-DSA-65`
/// (1952 bytes), or `Ed25519+ML-DSA-65` (1984 bytes).
pub fn parse_verifying_key_with_kid(
    raw: &str,
    signer_id: impl Into<String>,
    kid: impl Into<String>,
) -> Result<ActionVerifyingKey, CryptoError> {
    let bytes = decode_hex_or_base64(raw)?;
    let algorithm = SigningAlgorithm::from_public_key_len(bytes.len()).ok_or_else(|| {
        CryptoError::InvalidKey(format!(
            "expected 32 (Ed25519), 1952 (ML-DSA-65), or 1984 (Ed25519+ML-DSA-65) bytes, got {}",
            bytes.len()
        ))
    })?;
    ActionVerifyingKey::from_slice_with_algorithm(algorithm, bytes.as_slice(), signer_id, kid)
}

/// Parse a verifying (public) key from hex or base64, enforcing that it
/// matches the declared [`SigningAlgorithm`].
pub fn parse_verifying_key_with_algorithm(
    raw: &str,
    algorithm: SigningAlgorithm,
    signer_id: impl Into<String>,
    kid: impl Into<String>,
) -> Result<ActionVerifyingKey, CryptoError> {
    let bytes = decode_hex_or_base64(raw)?;
    ActionVerifyingKey::from_slice_with_algorithm(algorithm, bytes.as_slice(), signer_id, kid)
}

// =========================================================================
// Tests
// =========================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc8032_signature_remains_wire_compatible() {
        // RFC 8032 section 7.1, test 1 (public test key, empty message).
        // https://www.rfc-editor.org/rfc/rfc8032#section-7.1
        let seed = hex::decode(concat!(
            "9d61b19deffd5a60ba844af492ec2cc4",
            "4449c5697b326919703bac031cae7f60"
        ))
        .unwrap()
        .try_into()
        .unwrap();
        let public = hex::decode(concat!(
            "d75a980182b10ab7d54bfed3c964073a",
            "0ee172f3daa62325af021a68f707511a"
        ))
        .unwrap()
        .try_into()
        .unwrap();
        let expected = B64.encode(
            hex::decode(concat!(
                "e5564300c360ac729086e2cc806e828a",
                "84877f1eb8e5d974d873e06522490155",
                "5fb8821590a33bacc61e39701cf9b46b",
                "d25bf5f0595bbe24655141438e7a100b"
            ))
            .unwrap(),
        );
        let signing_key = ActionSigningKey::from_bytes(seed, "rfc8032");
        let verifying_key = ActionVerifyingKey::from_bytes(public, "rfc8032").unwrap();
        assert_eq!(signing_key.sign(b""), expected);
        verifying_key.verify(&expected, b"").unwrap();
        assert!(verifying_key.verify(&expected, b"tampered").is_err());
    }

    #[test]
    fn sign_verify_roundtrip() {
        let (sk, vk) = generate_keypair("test-signer");
        let message = b"hello world";
        let sig = sk.sign(message);
        vk.verify(&sig, message).expect("valid signature");
    }

    #[test]
    fn sign_verify_via_keyring() {
        let (sk, vk) = generate_keypair("ci-bot");
        let mut keyring = Keyring::new();
        keyring.insert(vk);

        let message = b"canonical action bytes";
        let sig = sk.sign(message);
        keyring
            .verify("ci-bot", &sig, message)
            .expect("keyring verification should pass");
    }

    #[test]
    fn bad_signature_rejected() {
        let (_, vk) = generate_keypair("test");
        let result = vk.verify("dGhpcyBpcyBub3QgYSByZWFsIHNpZ25hdHVyZQ==", b"msg");
        assert!(result.is_err());
    }

    #[test]
    fn unknown_signer_rejected() {
        let keyring = Keyring::new();
        let result = keyring.verify("nobody", "AAAA", b"msg");
        assert!(matches!(result, Err(CryptoError::UnknownSigner(_))));
    }

    #[test]
    fn tampered_message_rejected() {
        let (sk, vk) = generate_keypair("test");
        let sig = sk.sign(b"original");
        let result = vk.verify(&sig, b"tampered");
        assert!(matches!(result, Err(CryptoError::SignatureInvalid)));
    }

    #[test]
    fn parse_signing_key_hex() {
        let (sk, _) = generate_keypair("test");
        let hex_str = hex::encode(sk.secret_bytes());
        let parsed = parse_signing_key(&hex_str, "test").expect("parse hex key");
        assert_eq!(parsed.signer_id(), "test");

        // Sign with original, verify with parsed-derived pubkey.
        let msg = b"roundtrip";
        let sig = sk.sign(msg);
        parsed.verifying_key().verify(&sig, msg).expect("verify");
    }

    #[test]
    fn parse_signing_key_base64() {
        let (sk, _) = generate_keypair("b64-test");
        let b64_str = B64.encode(sk.secret_bytes());
        let parsed = parse_signing_key(&b64_str, "b64-test").expect("parse b64 key");
        assert_eq!(parsed.signer_id(), "b64-test");
    }

    #[test]
    fn parse_verifying_key_hex() {
        let (sk, vk) = generate_keypair("pub-test");
        let hex_str = hex::encode(vk.public_key_vec());
        let parsed = parse_verifying_key(&hex_str, "pub-test").expect("parse hex pubkey");

        let msg = b"verify me";
        let sig = sk.sign(msg);
        parsed.verify(&sig, msg).expect("verify");
    }

    #[test]
    fn wrong_length_key_rejected() {
        let result = parse_signing_key("deadbeef", "short");
        assert!(matches!(result, Err(CryptoError::InvalidKey(_))));
    }

    #[test]
    fn debug_redacts_secret_key() {
        let (sk, _) = generate_keypair("debug-test");
        let debug = format!("{sk:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains(&hex::encode(sk.secret_bytes())));
    }

    // =====================================================================
    // Multi-key keyring (rotation) tests
    // =====================================================================

    #[test]
    fn keyring_default_kid_is_k0() {
        let (_, vk) = generate_keypair("legacy-signer");
        assert_eq!(vk.kid(), DEFAULT_KID);
        assert_eq!(vk.kid(), "k0");
    }

    #[test]
    fn keyring_supports_multiple_kids_per_signer() {
        // Stage a rotation: same signer_id, two different kids.
        let (sk_old, vk_old) = generate_keypair_with_kid("ci-bot", "k1");
        let (sk_new, vk_new) = generate_keypair_with_kid("ci-bot", "k2");
        let mut keyring = Keyring::new();
        keyring.insert(vk_old);
        keyring.insert(vk_new);

        assert_eq!(keyring.len(), 2);
        assert!(keyring.contains("ci-bot"));
        assert!(keyring.contains_kid("ci-bot", "k1"));
        assert!(keyring.contains_kid("ci-bot", "k2"));

        // verify_with_kid must select the exact key.
        let msg = b"canonical action bytes";
        let sig_old = sk_old.sign(msg);
        let sig_new = sk_new.sign(msg);

        keyring
            .verify_with_kid("ci-bot", "k1", &sig_old, msg)
            .expect("k1 signature verifies under k1");
        keyring
            .verify_with_kid("ci-bot", "k2", &sig_new, msg)
            .expect("k2 signature verifies under k2");

        // Cross-check: k1 signature against k2 must fail.
        assert!(
            keyring
                .verify_with_kid("ci-bot", "k2", &sig_old, msg)
                .is_err()
        );
    }

    #[test]
    fn keyring_legacy_verify_tries_all_kids() {
        // A legacy client doesn't send `kid` — the verifier should
        // try every key for the signer and accept the first match.
        let (sk_old, vk_old) = generate_keypair_with_kid("ci-bot", "k1");
        let (_sk_new, vk_new) = generate_keypair_with_kid("ci-bot", "k2");
        let mut keyring = Keyring::new();
        keyring.insert(vk_old);
        keyring.insert(vk_new);

        let msg = b"canonical action bytes";
        let sig = sk_old.sign(msg);

        // Legacy verify (no kid) finds k1 even with k2 also registered.
        keyring
            .verify("ci-bot", &sig, msg)
            .expect("legacy verify finds the matching kid");
    }

    #[test]
    fn keyring_remove_retires_a_specific_kid() {
        let (_, vk_old) = generate_keypair_with_kid("ci-bot", "k1");
        let (sk_new, vk_new) = generate_keypair_with_kid("ci-bot", "k2");
        let mut keyring = Keyring::new();
        keyring.insert(vk_old);
        keyring.insert(vk_new);

        assert!(keyring.remove("ci-bot", "k1"));
        assert!(!keyring.contains_kid("ci-bot", "k1"));
        assert!(keyring.contains_kid("ci-bot", "k2"));
        assert!(keyring.contains("ci-bot"));

        // Retired kid no longer verifies.
        let msg = b"after rotation";
        let sig_new = sk_new.sign(msg);
        keyring
            .verify_with_kid("ci-bot", "k2", &sig_new, msg)
            .expect("active key still verifies");
        assert!(
            keyring
                .verify_with_kid("ci-bot", "k1", &sig_new, msg)
                .is_err()
        );
    }

    #[test]
    fn keyring_unknown_kid_is_distinct_from_unknown_signer() {
        let (_, vk) = generate_keypair_with_kid("ci-bot", "k1");
        let mut keyring = Keyring::new();
        keyring.insert(vk);

        // Wrong kid for known signer → UnknownSigner with composite name.
        let result = keyring.verify_with_kid("ci-bot", "k2", "AAAA", b"msg");
        assert!(matches!(result, Err(CryptoError::UnknownSigner(_))));

        // Unknown signer entirely → UnknownSigner with the signer name.
        let result = keyring.verify_with_kid("nobody", "k1", "AAAA", b"msg");
        assert!(matches!(result, Err(CryptoError::UnknownSigner(_))));
    }

    #[test]
    fn keyring_iter_keys_returns_every_entry() {
        let (_, vk1) = generate_keypair_with_kid("ci-bot", "k1");
        let (_, vk2) = generate_keypair_with_kid("ci-bot", "k2");
        let (_, vk3) = generate_keypair_with_kid("deploy-bot", "k1");
        let mut keyring = Keyring::new();
        keyring.insert(vk1);
        keyring.insert(vk2);
        keyring.insert(vk3);

        let collected: Vec<(&str, &str)> = keyring
            .iter_keys()
            .map(|k| (k.signer_id(), k.kid()))
            .collect();
        assert_eq!(collected.len(), 3);
        assert!(collected.iter().any(|(s, k)| *s == "ci-bot" && *k == "k1"));
        assert!(collected.iter().any(|(s, k)| *s == "ci-bot" && *k == "k2"));
        assert!(
            collected
                .iter()
                .any(|(s, k)| *s == "deploy-bot" && *k == "k1")
        );
    }

    #[test]
    fn keyring_legacy_signature_with_no_matching_key_is_invalid() {
        // Signer is known but no key validates: SignatureInvalid (not UnknownSigner).
        let (_, vk) = generate_keypair_with_kid("ci-bot", "k1");
        let mut keyring = Keyring::new();
        keyring.insert(vk);
        let result = keyring.verify(
            "ci-bot",
            "MTIzNDU2Nzg5MGFiY2RlZjEyMzQ1Njc4OTBhYmNkZWYxMjM0NTY3ODkwYWJjZGVmMTIzNDU2Nzg5MGFiY2RlZjEyMzQ=",
            b"msg",
        );
        assert!(matches!(result, Err(CryptoError::SignatureInvalid)));
    }

    // -------------------------------------------------------------------------
    // Post-quantum (FIPS 204 ML-DSA-65 & Hybrid Ed25519+ML-DSA-65) tests
    // -------------------------------------------------------------------------

    #[test]
    fn signing_algorithm_parse_and_display() {
        assert_eq!(
            SigningAlgorithm::parse("Ed25519").unwrap(),
            SigningAlgorithm::Ed25519
        );
        assert_eq!(
            SigningAlgorithm::parse("ml-dsa-65").unwrap(),
            SigningAlgorithm::MlDsa65
        );
        assert_eq!(
            SigningAlgorithm::parse("mldsa65").unwrap(),
            SigningAlgorithm::MlDsa65
        );
        assert_eq!(
            SigningAlgorithm::parse("Ed25519+ML-DSA-65").unwrap(),
            SigningAlgorithm::HybridEd25519MlDsa65
        );
        assert_eq!(
            SigningAlgorithm::parse("hybrid-ed25519-mldsa65").unwrap(),
            SigningAlgorithm::HybridEd25519MlDsa65
        );
        assert!(SigningAlgorithm::parse("rsa-2048").is_err());
        assert!(!SigningAlgorithm::Ed25519.is_post_quantum());
        assert!(SigningAlgorithm::MlDsa65.is_post_quantum());
        assert!(SigningAlgorithm::HybridEd25519MlDsa65.is_post_quantum());
    }

    #[test]
    fn mldsa65_sign_verify_roundtrip_and_tamper_rejection() {
        let (sk, vk) = generate_keypair_for(SigningAlgorithm::MlDsa65, "pq-bot", "pq1").unwrap();
        assert_eq!(sk.algorithm(), SigningAlgorithm::MlDsa65);
        assert_eq!(vk.algorithm(), SigningAlgorithm::MlDsa65);
        assert_eq!(vk.public_key_vec().len(), ML_DSA_65_PUBKEY_LEN);

        let msg = b"canonical-action-bytes-for-ml-dsa-65";
        let sig = sk.sign(msg);
        assert_eq!(B64.decode(&sig).unwrap().len(), ML_DSA_65_SIG_LEN);

        vk.verify(&sig, msg).expect("valid ML-DSA-65 signature");
        assert!(vk.verify(&sig, b"tampered").is_err());

        // Round-trip key serialization (seed & public key).
        let seed_hex = hex::encode(sk.secret_bytes().as_slice());
        let sk2 = parse_signing_key_with_algorithm(&seed_hex, SigningAlgorithm::MlDsa65, "pq-bot")
            .unwrap();
        let vk_b64 = B64.encode(vk.public_key_vec());
        let vk2 = parse_verifying_key_with_kid(&vk_b64, "pq-bot", "pq1").unwrap();
        assert_eq!(vk2.algorithm(), SigningAlgorithm::MlDsa65);
        let sig2 = sk2.sign(msg);
        vk2.verify(&sig2, msg)
            .expect("deterministic seed roundtrip");

        // Wrong key must reject.
        let (_, other_vk) =
            generate_keypair_for(SigningAlgorithm::MlDsa65, "pq-bot", "pq2").unwrap();
        assert!(other_vk.verify(&sig, msg).is_err());
    }

    #[test]
    fn hybrid_ed25519_mldsa65_requires_both_halves() {
        let (sk, vk) =
            generate_keypair_for(SigningAlgorithm::HybridEd25519MlDsa65, "hybrid-bot", "h1")
                .unwrap();
        assert_eq!(sk.algorithm(), SigningAlgorithm::HybridEd25519MlDsa65);
        assert_eq!(vk.algorithm(), SigningAlgorithm::HybridEd25519MlDsa65);
        assert_eq!(sk.secret_bytes().len(), HYBRID_SEED_LEN);
        assert_eq!(vk.public_key_vec().len(), HYBRID_PUBKEY_LEN);

        let msg = b"hybrid-action-payload";
        let sig_b64 = sk.sign(msg);
        let raw_sig = B64.decode(&sig_b64).unwrap();
        assert_eq!(raw_sig.len(), HYBRID_SIG_LEN);

        vk.verify(&sig_b64, msg).expect("valid hybrid signature");
        assert!(vk.verify(&sig_b64, b"different").is_err());

        // Corrupting the classical Ed25519 half MUST fail verification.
        let mut bad_ed = raw_sig.clone();
        bad_ed[0] ^= 0xff;
        assert!(
            vk.verify(&B64.encode(&bad_ed), msg).is_err(),
            "corrupted Ed25519 half must be rejected"
        );

        // Corrupting the post-quantum ML-DSA-65 half MUST fail verification.
        let mut bad_pq = raw_sig;
        bad_pq[ED25519_SIG_LEN] ^= 0xff;
        assert!(
            vk.verify(&B64.encode(&bad_pq), msg).is_err(),
            "corrupted ML-DSA-65 half must be rejected"
        );

        // Auto-detect parsing for 64-byte hybrid seed and 1984-byte hybrid public key.
        let parsed_sk =
            parse_signing_key(&B64.encode(sk.secret_bytes().as_slice()), "hybrid-bot").unwrap();
        assert_eq!(
            parsed_sk.algorithm(),
            SigningAlgorithm::HybridEd25519MlDsa65
        );
        let parsed_vk =
            parse_verifying_key_with_kid(&B64.encode(vk.public_key_vec()), "hybrid-bot", "h1")
                .unwrap();
        assert_eq!(
            parsed_vk.algorithm(),
            SigningAlgorithm::HybridEd25519MlDsa65
        );
        parsed_vk.verify(&parsed_sk.sign(msg), msg).unwrap();
    }

    #[test]
    fn keyring_supports_mixed_classical_and_pqc_rotation() {
        let (sk_ed, vk_ed) = generate_keypair_with_kid("ci-bot", "k1");
        let (sk_hyb, vk_hyb) =
            generate_keypair_for(SigningAlgorithm::HybridEd25519MlDsa65, "ci-bot", "k2").unwrap();
        let (sk_pq, vk_pq) =
            generate_keypair_for(SigningAlgorithm::MlDsa65, "ci-bot", "k3").unwrap();

        let mut keyring = Keyring::new();
        keyring.insert(vk_ed);
        keyring.insert(vk_hyb);
        keyring.insert(vk_pq);

        let msg = b"zero-downtime-pqc-migration";
        let sig_ed = sk_ed.sign(msg);
        let sig_hyb = sk_hyb.sign(msg);
        let sig_pq = sk_pq.sign(msg);

        keyring
            .verify_with_kid("ci-bot", "k1", &sig_ed, msg)
            .unwrap();
        keyring
            .verify_with_kid("ci-bot", "k2", &sig_hyb, msg)
            .unwrap();
        keyring
            .verify_with_kid("ci-bot", "k3", &sig_pq, msg)
            .unwrap();

        // Legacy kid-less verification also works across mixed algorithms.
        keyring.verify("ci-bot", &sig_ed, msg).unwrap();
        keyring.verify("ci-bot", &sig_hyb, msg).unwrap();
        keyring.verify("ci-bot", &sig_pq, msg).unwrap();

        // Cross-kid mismatch fails.
        assert!(
            keyring
                .verify_with_kid("ci-bot", "k2", &sig_ed, msg)
                .is_err()
        );
        assert!(
            keyring
                .verify_with_kid("ci-bot", "k1", &sig_pq, msg)
                .is_err()
        );
    }

    #[test]
    fn weak_small_order_ed25519_public_key_rejected() {
        let weak = [0u8; 32];
        assert!(ActionVerifyingKey::from_bytes_with_kid(weak, "bad", "k1").is_err());
        assert!(
            ActionVerifyingKey::from_slice_with_algorithm(
                SigningAlgorithm::Ed25519,
                &weak,
                "bad",
                "k1"
            )
            .is_err()
        );
    }
}
