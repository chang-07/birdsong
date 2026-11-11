use aes::cipher::{KeyIvInit, StreamCipher};
use base64::Engine;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD, STANDARD_NO_PAD};
use base64::engine::DecodePaddingMode;
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::{Sha256, Sha512};

type Aes256Ctr = ctr::Ctr128BE<aes::Aes256>;
type HmacSha256 = Hmac<Sha256>;

const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SecretStorageError(pub String);

fn err(m: impl Into<String>) -> SecretStorageError {
    SecretStorageError(m.into())
}

pub fn decode_recovery_key(input: &str) -> Result<Vec<u8>, SecretStorageError> {
    let cleaned: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return Err(err("the recovery key is empty"));
    }
    let bytes = base58_decode(&cleaned).ok_or_else(|| err("that does not look like a recovery key (base58 decode failed)"))?;
    if bytes.len() != 35 {
        return Err(err(format!("a recovery key decodes to 35 bytes, this one is {}", bytes.len())));
    }
    if bytes.first() != Some(&0x8B) || bytes.get(1) != Some(&0x01) {
        return Err(err("the recovery key header is wrong — check for typos"));
    }
    if bytes.iter().fold(0u8, |a, b| a ^ b) != 0 {
        return Err(err("the recovery key failed its checksum — check for typos"));
    }
    Ok(bytes.get(2..34).map(<[u8]>::to_vec).unwrap_or_default())
}

pub fn encode_recovery_key(key: &[u8]) -> String {
    let mut bytes = vec![0x8B, 0x01];
    bytes.extend_from_slice(key);
    let parity = bytes.iter().fold(0u8, |a, b| a ^ b);
    bytes.push(parity);
    base58_encode(&bytes)
}

pub fn key_from_passphrase(passphrase: &str, salt: &str, iterations: u32) -> Vec<u8> {
    let mut out = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<Sha512>(passphrase.as_bytes(), salt.as_bytes(), iterations.max(1), &mut out);
    out.to_vec()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedSecret {
    pub iv: String,
    pub ciphertext: String,
    pub mac: String,
}

impl EncryptedSecret {
    pub fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            iv: v.get("iv")?.as_str()?.to_string(),
            ciphertext: v.get("ciphertext")?.as_str()?.to_string(),
            mac: v.get("mac")?.as_str()?.to_string(),
        })
    }
}

pub fn derive_keys(storage_key: &[u8], name: &str) -> ([u8; 32], [u8; 32]) {
    let hk = hkdf::Hkdf::<Sha256>::new(Some(&[0u8; 32]), storage_key);
    let mut okm = [0u8; 64];
    let _ = hk.expand(name.as_bytes(), &mut okm);
    let mut aes = [0u8; 32];
    let mut mac = [0u8; 32];
    let (a, m) = okm.split_at(32);
    aes.copy_from_slice(a);
    mac.copy_from_slice(m);
    (aes, mac)
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    match HmacSha256::new_from_slice(key) {
        Ok(mut m) => {
            m.update(data);
            m.finalize().into_bytes().to_vec()
        }
        Err(_) => Vec::new(),
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn decrypt_secret(secret: &EncryptedSecret, name: &str, storage_key: &[u8]) -> Result<Vec<u8>, SecretStorageError> {
    let (aes_key, hmac_key) = derive_keys(storage_key, name);
    let iv = decode_base64(&secret.iv).filter(|v| v.len() == 16).ok_or_else(|| err("the secret's IV is malformed"))?;
    let ciphertext = decode_base64(&secret.ciphertext).ok_or_else(|| err("the secret's ciphertext is malformed"))?;
    let mac = decode_base64(&secret.mac).ok_or_else(|| err("the secret's MAC is malformed"))?;
    let raw = hmac(&hmac_key, &ciphertext);
    let legacy = hmac(&hmac_key, secret.ciphertext.as_bytes());
    if !(ct_eq(&raw, &mac) || ct_eq(&legacy, &mac)) {
        return Err(err("the recovery key does not match this secret (MAC check failed)"));
    }
    aes_ctr(&ciphertext, &aes_key, &iv)
}

pub fn encrypt_secret(plaintext: &[u8], name: &str, storage_key: &[u8], iv: [u8; 16]) -> EncryptedSecret {
    let (aes_key, hmac_key) = derive_keys(storage_key, name);
    let ciphertext = aes_ctr(plaintext, &aes_key, &iv).unwrap_or_default();
    let mac = hmac(&hmac_key, &ciphertext);
    EncryptedSecret { iv: STANDARD.encode(iv), ciphertext: STANDARD.encode(&ciphertext), mac: STANDARD.encode(mac) }
}

pub fn verify_key(storage_key: &[u8], iv: &str, mac: &str) -> bool {
    let (aes_key, hmac_key) = derive_keys(storage_key, "");
    let Some(iv) = decode_base64(iv).filter(|v| v.len() == 16) else { return false };
    let Ok(ciphertext) = aes_ctr(&[0u8; 32], &aes_key, &iv) else { return false };
    let Some(expected) = decode_base64(mac) else { return false };
    let computed = hmac(&hmac_key, &ciphertext);
    let legacy = hmac(&hmac_key, encode_base64(&ciphertext).as_bytes());
    ct_eq(&computed, &expected) || ct_eq(&legacy, &expected)
}

pub fn aes_ctr(data: &[u8], key: &[u8], iv: &[u8]) -> Result<Vec<u8>, SecretStorageError> {
    let mut cipher = Aes256Ctr::new_from_slices(key, iv).map_err(|_| err("could not initialise AES-CTR"))?;
    let mut out = data.to_vec();
    cipher.try_apply_keystream(&mut out).map_err(|_| err("AES-CTR failed"))?;
    Ok(out)
}

pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let normalized = text.trim().replace('-', "+").replace('_', "/");
    LENIENT.decode(normalized.as_bytes()).ok()
}

pub fn encode_base64(data: &[u8]) -> String {
    STANDARD_NO_PAD.encode(data)
}

const BASE58: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

pub fn base58_decode(input: &str) -> Option<Vec<u8>> {
    if input.len() > 512 {
        return None;
    }
    let mut result: Vec<u8> = Vec::new();
    for ch in input.bytes() {
        let digit = BASE58.iter().position(|c| *c == ch)?;
        let mut carry = digit as u32;
        for byte in result.iter_mut().rev() {
            carry += 58 * u32::from(*byte);
            *byte = (carry & 0xFF) as u8;
            carry >>= 8;
        }
        while carry > 0 {
            result.insert(0, (carry & 0xFF) as u8);
            carry >>= 8;
        }
    }
    let zeros = input.bytes().take_while(|c| *c == b'1').count();
    let mut out = vec![0u8; zeros];
    out.extend(result);
    Some(out)
}

pub fn base58_encode(bytes: &[u8]) -> String {
    let mut digits: Vec<u32> = Vec::new();
    for byte in bytes {
        let mut carry = u32::from(*byte);
        for d in digits.iter_mut() {
            carry += *d << 8;
            *d = carry % 58;
            carry /= 58;
        }
        while carry > 0 {
            digits.push(carry % 58);
            carry /= 58;
        }
    }
    let mut text: String = bytes.iter().take_while(|b| **b == 0).map(|_| '1').collect();
    for d in digits.iter().rev() {
        if let Some(c) = BASE58.get(*d as usize) {
            text.push(char::from(*c));
        }
    }
    text
}
