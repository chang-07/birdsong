//! Keys and primitives. Everything here uses well-reviewed RustCrypto / dalek crates:
//! Ed25519 for signatures, X25519 for key agreement, HKDF-SHA256 for derivation and
//! XChaCha20-Poly1305 for authenticated encryption.

use std::fmt;

use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::SyncError;

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 24;
pub const TAG_LEN: usize = 16;

/// Fills a fixed-size array with OS randomness.
pub fn random_bytes<const N: usize>() -> Result<[u8; N], SyncError> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|e| SyncError::Crypto(format!("no randomness: {e}")))?;
    Ok(out)
}

pub fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

/// HKDF-SHA256 extract-and-expand into a 32-byte key.
pub fn hkdf32(salt: &[u8], ikm: &[u8], info: &[u8]) -> Result<SecretKey, SyncError> {
    let hk = Hkdf::<Sha256>::new(Some(salt), ikm);
    let mut out = [0u8; KEY_LEN];
    hk.expand(info, &mut out).map_err(|_| SyncError::Crypto("hkdf expand".into()))?;
    Ok(SecretKey(out))
}

/// A 32-byte symmetric key, wiped on drop.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop, Serialize, Deserialize)]
pub struct SecretKey(#[serde(with = "crate::b64::arr32")] pub [u8; KEY_LEN]);

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(..)")
    }
}

/// XChaCha20-Poly1305. Returns `ciphertext || tag`. The caller supplies a fresh
/// random 24-byte nonce for every call.
pub fn seal(key: &SecretKey, nonce: &[u8; NONCE_LEN], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, SyncError> {
    let cipher = XChaCha20Poly1305::new(&key.0.into());
    cipher
        .encrypt(&(*nonce).into(), Payload { msg: plaintext, aad })
        .map_err(|_| SyncError::Crypto("seal failed".into()))
}

pub fn open(key: &SecretKey, nonce: &[u8; NONCE_LEN], aad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, SyncError> {
    let cipher = XChaCha20Poly1305::new(&key.0.into());
    cipher.decrypt(&(*nonce).into(), Payload { msg: ciphertext, aad }).map_err(|_| SyncError::BadFrame("authentication failed"))
}

/// Checks an Ed25519 signature (strict verification).
pub fn verify_ed25519(public_key: &[u8; 32], message: &[u8], signature: &[u8]) -> Result<(), SyncError> {
    let key = VerifyingKey::from_bytes(public_key).map_err(|_| SyncError::Crypto("bad public key".into()))?;
    let sig: [u8; 64] = signature.try_into().map_err(|_| SyncError::Crypto("bad signature length".into()))?;
    key.verify_strict(message, &Signature::from_bytes(&sig)).map_err(|_| SyncError::Crypto("bad signature".into()))
}

/// The public half of a device identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PublicIdentity {
    /// Ed25519 key: signs pairing transcripts and relay logins.
    #[serde(with = "crate::b64::arr32")]
    pub sign: [u8; 32],
    /// X25519 key: static Diffie-Hellman with the peer at pairing time.
    #[serde(with = "crate::b64::arr32")]
    pub dh: [u8; 32],
}

impl PublicIdentity {
    pub fn device_id(&self) -> DeviceId {
        DeviceId::from_sign_key(&self.sign)
    }

    pub fn verify(&self, message: &[u8], signature: &[u8]) -> Result<(), SyncError> {
        verify_ed25519(&self.sign, message, signature)
    }
}

/// A device's long-term secret keys. Kept in the secrets folder (Mac) or the
/// Keychain (phone); never sent anywhere.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct Identity {
    #[serde(with = "crate::b64::arr32")]
    sign_secret: [u8; 32],
    #[serde(with = "crate::b64::arr32")]
    dh_secret: [u8; 32],
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Identity({})", self.public().device_id())
    }
}

impl Identity {
    pub fn generate() -> Result<Self, SyncError> {
        Ok(Self { sign_secret: random_bytes()?, dh_secret: random_bytes()? })
    }

    pub fn public(&self) -> PublicIdentity {
        let sign = SigningKey::from_bytes(&self.sign_secret).verifying_key().to_bytes();
        let dh = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(self.dh_secret)).to_bytes();
        PublicIdentity { sign, dh }
    }

    pub fn device_id(&self) -> DeviceId {
        self.public().device_id()
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        SigningKey::from_bytes(&self.sign_secret).sign(message).to_bytes()
    }

    /// X25519 with a peer's public DH key. Rejects low-order points (all-zero output).
    pub fn dh(&self, peer: &[u8; 32]) -> Result<[u8; 32], SyncError> {
        let shared =
            x25519_dalek::StaticSecret::from(self.dh_secret).diffie_hellman(&x25519_dalek::PublicKey::from(*peer));
        if !shared.was_contributory() {
            return Err(SyncError::Crypto("peer DH key is a low-order point".into()));
        }
        Ok(shared.to_bytes())
    }

    /// The raw Ed25519 secret, for a transport that needs the same key (iroh's node
    /// key is an Ed25519 key, so a P2P transport can reuse the device identity).
    pub fn ed25519_secret(&self) -> [u8; 32] {
        self.sign_secret
    }
}

/// A device id: the first 16 bytes of SHA-256 over the device's Ed25519 public key.
/// The relay checks that ids match keys, so an id cannot be claimed without the key.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceId(pub [u8; 16]);

impl DeviceId {
    pub fn from_sign_key(key: &[u8; 32]) -> Self {
        let digest = sha256(&[b"birdsong-device-id", key]);
        let mut id = [0u8; 16];
        id.copy_from_slice(digest.get(..16).unwrap_or(&[0u8; 16]));
        Self(id)
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    pub fn from_hex(s: &str) -> Result<Self, SyncError> {
        let bytes = hex::decode(s).map_err(|_| SyncError::Protocol("bad device id".into()))?;
        let arr: [u8; 16] = bytes.try_into().map_err(|_| SyncError::Protocol("bad device id length".into()))?;
        Ok(Self(arr))
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Short form keeps logs readable and does not print whole ids.
        write!(f, "DeviceId({}…)", hex::encode(self.0.get(..4).unwrap_or(&[])))
    }
}

impl Serialize for DeviceId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for DeviceId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::from_hex(&s).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn dh_agrees_and_signatures_verify() {
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        assert_eq!(a.dh(&b.public().dh).unwrap(), b.dh(&a.public().dh).unwrap());
        let sig = a.sign(b"hello");
        a.public().verify(b"hello", &sig).unwrap();
        assert!(a.public().verify(b"hellO", &sig).is_err());
        assert!(b.public().verify(b"hello", &sig).is_err());
    }

    #[test]
    fn low_order_point_rejected() {
        let a = Identity::generate().unwrap();
        assert!(a.dh(&[0u8; 32]).is_err());
    }

    #[test]
    fn seal_open_round_trip_and_tamper() {
        let k = SecretKey(random_bytes().unwrap());
        let n = random_bytes().unwrap();
        let mut ct = seal(&k, &n, b"aad", b"secret").unwrap();
        assert_eq!(open(&k, &n, b"aad", &ct).unwrap(), b"secret");
        assert!(open(&k, &n, b"aaD", &ct).is_err());
        ct[0] ^= 1;
        assert!(open(&k, &n, b"aad", &ct).is_err());
    }

    #[test]
    fn device_id_hex_round_trip() {
        let id = Identity::generate().unwrap().device_id();
        assert_eq!(DeviceId::from_hex(&id.to_hex()).unwrap(), id);
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(serde_json::from_str::<DeviceId>(&json).unwrap(), id);
    }
}
