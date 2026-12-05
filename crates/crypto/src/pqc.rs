//! Post-quantum cryptography utilities backed by `aws-lc-rs` (NIST FIPS 203 / FIPS 204).
//!
//! Provides:
//! - **ML-KEM-768 + AES-256-GCM hybrid sealed envelopes**
//!   (`ENC[MLKEM768-AES256-GCM,kem:<b64>,data:<b64>,iv:<b64>,tag:<b64>]`)
//!   with HKDF-SHA-384 key derivation bound to the KEM ciphertext and AEAD
//!   associated data binding the envelope algorithm identifier.
//! - **[`SecurityPosture`]**: structured inventory of Acteon's post-quantum
//!   cryptographic posture across transport, at-rest encryption, KEM, and signing.

use std::fmt;
use std::sync::LazyLock;

use aes_gcm::aead::{Aead, KeyInit, OsRng, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use aws_lc_rs::hkdf::{HKDF_SHA384, KeyType, Salt};
use aws_lc_rs::kem::{Ciphertext, DecapsulationKey, EncapsulationKey, ML_KEM_768};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use regex::Regex;
use secrecy::SecretString;
use zeroize::Zeroizing;

use crate::CryptoError;

/// Domain separation salt for HKDF-SHA-384 key derivation from ML-KEM-768 shared secrets.
const HKDF_SALT: &[u8] = b"acteon.mlkem768.aes256gcm.v1";
/// AEAD associated data bound into every ML-KEM-768 + AES-256-GCM sealed envelope.
const ENVELOPE_AAD: &[u8] = b"ENC[MLKEM768-AES256-GCM]";

/// Compiled regex for `ENC[MLKEM768-AES256-GCM,kem:<b64>,data:<b64>,iv:<b64>,tag:<b64>]`.
static KEM_ENC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^ENC\[MLKEM768-AES256-GCM,kem:([^,]+),data:([^,]+),iv:([^,]+),tag:([^\]]+)\]$")
        .expect("KEM_ENC_RE is a valid regex")
});

/// Key length wrapper for HKDF-SHA-384 -> 32-byte AES-256 key derivation.
struct Aes256KeyLen;

impl KeyType for Aes256KeyLen {
    fn len(&self) -> usize {
        32
    }
}

/// Derive a 32-byte AES-256-GCM key from an ML-KEM-768 shared secret using
/// HKDF-SHA-384, binding the KEM ciphertext into `info` so ciphertext
/// substitution is cryptographically rejected.
fn derive_envelope_key(
    shared_secret: &[u8],
    kem_ciphertext: &[u8],
) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
    let salt = Salt::new(HKDF_SHA384, HKDF_SALT);
    let prk = salt.extract(shared_secret);
    let info = [kem_ciphertext];
    let okm = prk
        .expand(&info, Aes256KeyLen)
        .map_err(|_| CryptoError::EncryptionFailed("HKDF-SHA-384 expand failed".into()))?;
    let mut key = Zeroizing::new([0u8; 32]);
    okm.fill(key.as_mut())
        .map_err(|_| CryptoError::EncryptionFailed("HKDF-SHA-384 fill failed".into()))?;
    Ok(key)
}

/// Returns `true` if `value` is a valid `ENC[MLKEM768-AES256-GCM,...]` envelope.
#[must_use]
pub fn is_hybrid_kem_encrypted(value: &str) -> bool {
    KEM_ENC_RE.is_match(value)
}

/// NIST FIPS 203 ML-KEM-768 decapsulation keypair for opening hybrid sealed envelopes.
///
/// Raw private key material is managed by `aws-lc-rs` and redacted from `Debug`.
pub struct HybridKemKeypair {
    decapsulation_key: DecapsulationKey,
}

impl fmt::Debug for HybridKemKeypair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HybridKemKeypair")
            .field("algorithm", &"ML-KEM-768")
            .field("key", &"[REDACTED]")
            .finish()
    }
}

impl HybridKemKeypair {
    /// Generate a fresh ML-KEM-768 keypair using the OS CSPRNG.
    pub fn generate() -> Result<Self, CryptoError> {
        let decapsulation_key = DecapsulationKey::generate(&ML_KEM_768).map_err(|_| {
            CryptoError::EncryptionFailed("ML-KEM-768 keypair generation failed".into())
        })?;
        Ok(Self { decapsulation_key })
    }

    /// Return the corresponding public encapsulation key.
    pub fn public_key(&self) -> Result<HybridKemPublicKey, CryptoError> {
        let enc_key = self.decapsulation_key.encapsulation_key().map_err(|_| {
            CryptoError::EncryptionFailed("ML-KEM-768 public key export failed".into())
        })?;
        let bytes = enc_key
            .key_bytes()
            .map_err(|_| CryptoError::EncryptionFailed("ML-KEM-768 key bytes failed".into()))?;
        Ok(HybridKemPublicKey {
            bytes: bytes.as_ref().to_vec(),
        })
    }

    /// Decapsulate an `ENC[MLKEM768-AES256-GCM,...]` envelope and decrypt its
    /// UTF-8 plaintext into a [`SecretString`].
    pub fn open(&self, envelope: &str) -> Result<SecretString, CryptoError> {
        let caps = KEM_ENC_RE.captures(envelope).ok_or_else(|| {
            CryptoError::InvalidFormat("expected ENC[MLKEM768-AES256-GCM,...] envelope".into())
        })?;

        let kem_ct = B64.decode(&caps[1]).map_err(|e| {
            CryptoError::InvalidFormat(format!("invalid kem ciphertext base64: {e}"))
        })?;
        let data = B64
            .decode(&caps[2])
            .map_err(|e| CryptoError::InvalidFormat(format!("invalid data base64: {e}")))?;
        let iv = B64
            .decode(&caps[3])
            .map_err(|e| CryptoError::InvalidFormat(format!("invalid iv base64: {e}")))?;
        let tag = B64
            .decode(&caps[4])
            .map_err(|e| CryptoError::InvalidFormat(format!("invalid tag base64: {e}")))?;

        if iv.len() != 12 {
            return Err(CryptoError::InvalidFormat(format!(
                "expected 12-byte IV, got {} bytes",
                iv.len()
            )));
        }
        if tag.len() != 16 {
            return Err(CryptoError::InvalidFormat(format!(
                "expected 16-byte tag, got {} bytes",
                tag.len()
            )));
        }

        let shared_secret = self
            .decapsulation_key
            .decapsulate(Ciphertext::from(kem_ct.as_slice()))
            .map_err(|_| CryptoError::DecryptionFailed)?;
        let aes_key = derive_envelope_key(shared_secret.as_ref(), &kem_ct)?;

        let mut combined = Vec::with_capacity(data.len() + tag.len());
        combined.extend_from_slice(&data);
        combined.extend_from_slice(&tag);

        let cipher = Aes256Gcm::new(aes_key.as_slice().into());
        let nonce = Nonce::from_slice(&iv);
        let plaintext = cipher
            .decrypt(
                nonce,
                Payload {
                    msg: combined.as_slice(),
                    aad: ENVELOPE_AAD,
                },
            )
            .map_err(|_| CryptoError::DecryptionFailed)?;

        let s = String::from_utf8(plaintext)
            .map_err(|e| CryptoError::InvalidFormat(format!("invalid UTF-8 plaintext: {e}")))?;
        Ok(SecretString::from(s))
    }
}

/// Public ML-KEM-768 encapsulation key (1,184 bytes) for sealing envelopes.
#[derive(Clone, PartialEq, Eq)]
pub struct HybridKemPublicKey {
    bytes: Vec<u8>,
}

impl fmt::Debug for HybridKemPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HybridKemPublicKey")
            .field("algorithm", &"ML-KEM-768")
            .field("bytes_len", &self.bytes.len())
            .finish()
    }
}

impl HybridKemPublicKey {
    /// Construct from raw ML-KEM-768 encapsulation key bytes, validating the key immediately.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, CryptoError> {
        let _ = EncapsulationKey::new(&ML_KEM_768, &bytes)
            .map_err(|_| CryptoError::InvalidKey("invalid ML-KEM-768 public key".into()))?;
        Ok(Self { bytes })
    }

    /// Parse an ML-KEM-768 public key from hex or standard Base64.
    pub fn parse(input: &str) -> Result<Self, CryptoError> {
        let trimmed = input.trim();
        let bytes = if let Ok(b) = hex::decode(trimmed) {
            b
        } else {
            B64.decode(trimmed).map_err(|e| {
                CryptoError::InvalidKey(format!("invalid ML-KEM-768 public key: {e}"))
            })?
        };
        Self::from_bytes(bytes)
    }

    /// Raw public key bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Encode the public key as standard Base64.
    #[must_use]
    pub fn to_base64(&self) -> String {
        B64.encode(&self.bytes)
    }

    /// Seal `plaintext` to this ML-KEM-768 public key using HKDF-SHA-384 + AES-256-GCM.
    pub fn seal(&self, plaintext: &str) -> Result<String, CryptoError> {
        let enc_key = EncapsulationKey::new(&ML_KEM_768, &self.bytes)
            .map_err(|_| CryptoError::InvalidKey("invalid ML-KEM-768 public key".into()))?;
        let (kem_ct, shared_secret) = enc_key
            .encapsulate()
            .map_err(|_| CryptoError::EncryptionFailed("ML-KEM-768 encapsulate failed".into()))?;

        let aes_key = derive_envelope_key(shared_secret.as_ref(), kem_ct.as_ref())?;
        let cipher = Aes256Gcm::new(aes_key.as_slice().into());
        let nonce = <Aes256Gcm as aes_gcm::AeadCore>::generate_nonce(&mut OsRng);

        let ciphertext_with_tag = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: ENVELOPE_AAD,
                },
            )
            .map_err(|e| CryptoError::EncryptionFailed(e.to_string()))?;

        let split = ciphertext_with_tag.len() - 16;
        let data = &ciphertext_with_tag[..split];
        let tag = &ciphertext_with_tag[split..];

        Ok(format!(
            "ENC[MLKEM768-AES256-GCM,kem:{},data:{},iv:{},tag:{}]",
            B64.encode(kem_ct.as_ref()),
            B64.encode(data),
            B64.encode(nonce.as_slice()),
            B64.encode(tag),
        ))
    }
}

/// Structured summary of Acteon's post-quantum cryptographic readiness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityPosture {
    /// Active TLS hybrid key-exchange algorithm (NIST FIPS 203).
    pub tls_key_exchange: &'static str,
    /// At-rest symmetric encryption cipher (128-bit PQ security under Grover).
    pub at_rest_cipher: &'static str,
    /// Hybrid asymmetric KEM for sealed envelopes (NIST FIPS 203).
    pub envelope_kem: &'static str,
    /// Envelope key derivation function.
    pub envelope_kdf: &'static str,
    /// Supported action signing algorithms (including NIST FIPS 204 ML-DSA-65).
    pub signing_algorithms: &'static [&'static str],
    /// Whether RSA is excluded from the compiled dependency graph.
    pub rsa_excluded: bool,
}

impl SecurityPosture {
    /// Return Acteon's compiled post-quantum security posture.
    #[must_use]
    pub const fn current() -> Self {
        Self {
            tls_key_exchange: "X25519MLKEM768",
            at_rest_cipher: "AES-256-GCM",
            envelope_kem: "ML-KEM-768",
            envelope_kdf: "HKDF-SHA-384",
            signing_algorithms: &["Ed25519", "ML-DSA-65", "Ed25519+ML-DSA-65"],
            rsa_excluded: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::ExposeSecret;

    #[test]
    fn mlkem768_seal_open_roundtrip() {
        let kp = HybridKemKeypair::generate().unwrap();
        let pk = kp.public_key().unwrap();
        assert_eq!(pk.as_bytes().len(), 1184);

        let parsed = HybridKemPublicKey::parse(&pk.to_base64()).unwrap();
        assert_eq!(parsed, pk);

        let secret = "top-secret-post-quantum-payload";
        let envelope = parsed.seal(secret).unwrap();
        assert!(is_hybrid_kem_encrypted(&envelope));
        assert!(!envelope.contains(secret));

        let opened = kp.open(&envelope).unwrap();
        assert_eq!(opened.expose_secret(), secret);
    }

    #[test]
    fn mlkem768_wrong_key_fails() {
        let kp1 = HybridKemKeypair::generate().unwrap();
        let kp2 = HybridKemKeypair::generate().unwrap();
        let envelope = kp1.public_key().unwrap().seal("confidential").unwrap();
        assert!(matches!(
            kp2.open(&envelope),
            Err(CryptoError::DecryptionFailed)
        ));
    }

    #[test]
    fn mlkem768_tampered_ciphertext_fails() {
        let kp = HybridKemKeypair::generate().unwrap();
        let envelope = kp.public_key().unwrap().seal("tamper-test").unwrap();
        // Corrupt a character inside the encrypted data segment.
        let idx = envelope.find("data:").unwrap() + 5;
        let mut bytes = envelope.into_bytes();
        bytes[idx] = if bytes[idx] == b'A' { b'B' } else { b'A' };
        let tampered = String::from_utf8(bytes).unwrap();
        assert!(kp.open(&tampered).is_err());
    }

    #[test]
    fn security_posture_reports_pqc_primitives() {
        let posture = SecurityPosture::current();
        assert_eq!(posture.tls_key_exchange, "X25519MLKEM768");
        assert_eq!(posture.at_rest_cipher, "AES-256-GCM");
        assert_eq!(posture.envelope_kem, "ML-KEM-768");
        assert_eq!(posture.envelope_kdf, "HKDF-SHA-384");
        assert!(posture.signing_algorithms.contains(&"Ed25519"));
        assert!(posture.signing_algorithms.contains(&"ML-DSA-65"));
        assert!(posture.signing_algorithms.contains(&"Ed25519+ML-DSA-65"));
        assert!(posture.rsa_excluded);
    }
}
