//! Pairing a phone with the Mac hub.
//!
//! 1. The hub makes a [`PairingOffer`]: a one-time 32-byte secret, a pairing id, the
//!    hub's public keys, the relay URL and an expiry. It shows the offer as a QR code
//!    ([`PairingOffer::encode`]) and opens a slot on the relay with a token derived
//!    from the secret (the relay sees only `SHA-256(token)` and later the token).
//! 2. The phone scans it, makes its own identity, and sends a `PairRequest` frame,
//!    sealed with a key derived from the secret. The request carries the phone's
//!    public keys and its signature over the transcript hash.
//! 3. The hub opens it, checks the signature, and answers with a `PairAccept` frame
//!    (sealed with a second key from the secret) that carries the hub's signature.
//! 4. Both sides derive the link keys from `X25519(hub, phone) || secret` with the
//!    transcript as salt. The secret is then thrown away. Both can show a 6-digit
//!    code ([`sas`](PairedDevice::sas)) that must match.
//!
//! Someone who sees the QR code before it expires can try to pair in the phone's
//! place; the hub accepts only one device per offer and lists every paired device,
//! and the code comparison catches it. Someone who sees only relay traffic learns
//! nothing: the relay never has the secret.

use serde::{Deserialize, Serialize};

use crate::crypto::{DeviceId, Identity, PublicIdentity, SecretKey, hkdf32, random_bytes, sha256};
use crate::error::SyncError;
use crate::frame::{FrameHeader, FrameKind, SecureChannel, open_frame, seal_frame};
use crate::protocol::PROTOCOL_VERSION;

const OFFER_VERSION: u8 = 1;
const QR_PREFIX: &str = "BIRDSONG1:";
const MAX_URL_LEN: usize = 512;
const MAX_NAME_LEN: usize = 64;
/// How many times a phone may retry the same offer (only the first phone wins).
const MAX_OFFER_USES: u8 = 5;

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// What the hub shows in the QR code. It holds a secret: show it on screen only.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingOffer {
    pub pairing_id: [u8; 16],
    pub secret: [u8; 32],
    pub hub: PublicIdentity,
    /// Shown on the phone ("Pair with <name>?").
    pub hub_name: String,
    /// The relay both sides use for on-server sync, if any.
    pub relay_url: Option<String>,
    /// Opaque connection hint for a P2P transport (for example an iroh node ticket).
    pub p2p_hint: Option<String>,
    /// Unix seconds.
    pub expires_at: u64,
}

impl std::fmt::Debug for PairingOffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingOffer")
            .field("hub", &self.hub.device_id())
            .field("relay_url", &self.relay_url)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// The relay's view of a pairing: a token the phone presents to post its request to
/// the hub before they are paired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingSlot {
    pub token: [u8; 32],
    pub expires_at: u64,
}

impl PairingSlot {
    /// What the hub registers with the relay. The relay cannot derive the token from it.
    pub fn token_hash(&self) -> [u8; 32] {
        sha256(&[&self.token])
    }
}

impl PairingOffer {
    pub fn new(
        hub: &Identity,
        hub_name: &str,
        relay_url: Option<String>,
        p2p_hint: Option<String>,
        ttl_secs: u64,
    ) -> Result<Self, SyncError> {
        let name: String = hub_name.chars().take(MAX_NAME_LEN).collect();
        for s in [&relay_url, &p2p_hint].into_iter().flatten() {
            if s.len() > MAX_URL_LEN {
                return Err(SyncError::Pairing("relay URL or hint too long".into()));
            }
        }
        Ok(Self {
            pairing_id: random_bytes()?,
            secret: random_bytes()?,
            hub: hub.public(),
            hub_name: name,
            relay_url,
            p2p_hint,
            expires_at: now_secs().saturating_add(ttl_secs),
        })
    }

    pub fn expired(&self) -> bool {
        now_secs() > self.expires_at
    }

    pub fn slot(&self) -> Result<PairingSlot, SyncError> {
        Ok(PairingSlot {
            token: hkdf32(&self.pairing_id, &self.secret, b"birdsong/pair/v1/relay-token")?.0,
            expires_at: self.expires_at,
        })
    }

    fn request_key(&self) -> Result<SecretKey, SyncError> {
        hkdf32(&self.pairing_id, &self.secret, b"birdsong/pair/v1/request")
    }

    fn accept_key(&self) -> Result<SecretKey, SyncError> {
        hkdf32(&self.pairing_id, &self.secret, b"birdsong/pair/v1/accept")
    }

    fn transcript(&self, device: &PublicIdentity) -> [u8; 32] {
        sha256(&[b"birdsong/pair/v1", &self.pairing_id, &self.hub.sign, &self.hub.dh, &device.sign, &device.dh])
    }

    /// The QR payload: `BIRDSONG1:` + base32 (RFC 4648, no padding) of a compact
    /// binary form. Upper-case base32 fits the QR alphanumeric mode.
    pub fn encode(&self) -> String {
        let mut b = Vec::with_capacity(160);
        b.push(OFFER_VERSION);
        b.extend_from_slice(&self.pairing_id);
        b.extend_from_slice(&self.secret);
        b.extend_from_slice(&self.hub.sign);
        b.extend_from_slice(&self.hub.dh);
        b.extend_from_slice(&self.expires_at.to_be_bytes());
        for s in [self.relay_url.as_deref().unwrap_or(""), self.p2p_hint.as_deref().unwrap_or(""), &self.hub_name] {
            let bytes = s.as_bytes();
            let len = u16::try_from(bytes.len()).unwrap_or(0);
            b.extend_from_slice(&len.to_be_bytes());
            b.extend_from_slice(bytes.get(..usize::from(len)).unwrap_or(&[]));
        }
        format!("{QR_PREFIX}{}", data_encoding::BASE32_NOPAD.encode(&b))
    }

    pub fn decode(text: &str) -> Result<Self, SyncError> {
        let bad = |why: &str| SyncError::Pairing(format!("not a Birdsong pairing code: {why}"));
        let body = text.trim().strip_prefix(QR_PREFIX).ok_or_else(|| bad("prefix"))?;
        let cleaned: String = body.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
        let b = data_encoding::BASE32_NOPAD.decode(cleaned.to_ascii_uppercase().as_bytes()).map_err(|_| bad("base32"))?;
        let mut r = Reader { b: &b, at: 0 };
        if r.take(1)? != [OFFER_VERSION] {
            return Err(SyncError::Pairing("pairing code from a newer Birdsong".into()));
        }
        let pairing_id = r.arr::<16>()?;
        let secret = r.arr::<32>()?;
        let sign = r.arr::<32>()?;
        let dh = r.arr::<32>()?;
        let expires_at = u64::from_be_bytes(r.arr::<8>()?);
        let mut strings = Vec::with_capacity(3);
        for _ in 0..3 {
            let len = usize::from(u16::from_be_bytes(r.arr::<2>()?));
            strings.push(String::from_utf8(r.take(len)?.to_vec()).map_err(|_| bad("utf-8"))?);
        }
        let mut it = strings.into_iter();
        let opt = |s: Option<String>| s.filter(|s| !s.is_empty());
        let relay_url = opt(it.next());
        let p2p_hint = opt(it.next());
        let hub_name = it.next().unwrap_or_default();
        Ok(Self { pairing_id, secret, hub: PublicIdentity { sign, dh }, hub_name, relay_url, p2p_hint, expires_at })
    }
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], SyncError> {
        let end = self.at.checked_add(n).ok_or_else(|| SyncError::Pairing("truncated code".into()))?;
        let s = self.b.get(self.at..end).ok_or_else(|| SyncError::Pairing("truncated code".into()))?;
        self.at = end;
        Ok(s)
    }

    fn arr<const N: usize>(&mut self) -> Result<[u8; N], SyncError> {
        self.take(N)?.try_into().map_err(|_| SyncError::Pairing("truncated code".into()))
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct PairRequest {
    proto: u16,
    device: PublicIdentity,
    device_name: String,
    platform: String,
    #[serde(with = "crate::b64::bytes")]
    signature: Vec<u8>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PairAccept {
    proto: u16,
    hub_name: String,
    #[serde(with = "crate::b64::bytes")]
    signature: Vec<u8>,
}

struct LinkKeys {
    hub_to_device: SecretKey,
    device_to_hub: SecretKey,
    sas: String,
}

fn link_keys(offer: &PairingOffer, transcript: &[u8; 32], dh: &[u8; 32]) -> Result<LinkKeys, SyncError> {
    let mut ikm = [0u8; 64];
    ikm.get_mut(..32).unwrap_or(&mut []).copy_from_slice(dh);
    ikm.get_mut(32..).unwrap_or(&mut []).copy_from_slice(&offer.secret);
    let root = hkdf32(transcript, &ikm, b"birdsong/pair/v1/root")?;
    zeroize::Zeroize::zeroize(&mut ikm);
    let sas_key = hkdf32(transcript, &root.0, b"birdsong/pair/v1/sas")?;
    let n = u32::from_be_bytes([sas_key.0[0], sas_key.0[1], sas_key.0[2], sas_key.0[3]]) % 1_000_000;
    Ok(LinkKeys {
        hub_to_device: hkdf32(transcript, &root.0, b"birdsong/pair/v1/hub->device")?,
        device_to_hub: hkdf32(transcript, &root.0, b"birdsong/pair/v1/device->hub")?,
        sas: format!("{n:06}"),
    })
}

/// A device the hub just paired.
#[derive(Debug, Clone)]
pub struct PairedDevice {
    pub id: DeviceId,
    pub public: PublicIdentity,
    pub name: String,
    pub platform: String,
    pub channel: SecureChannel,
    /// The 6-digit code both screens can show.
    pub sas: String,
}

/// An offer the hub is waiting on.
#[derive(Debug, Clone)]
pub struct PendingPairing {
    pub offer: PairingOffer,
    uses: u8,
    /// The device that won this offer, and the accept frame to resend on retries.
    claimed: Option<(PublicIdentity, Vec<u8>)>,
}

impl PendingPairing {
    pub fn new(offer: PairingOffer) -> Self {
        Self { offer, uses: 0, claimed: None }
    }

    /// Tries to open a pair-request frame with this offer's key.
    ///
    /// Returns `Ok(None)` when the frame is not for this offer, `Ok(Some((device,
    /// accept_frame)))` on success, and an error for a request that matches this
    /// offer but is not acceptable (expired, used by another device, bad signature).
    pub fn accept(&mut self, hub: &Identity, frame: &[u8]) -> Result<Option<(PairedDevice, Vec<u8>)>, SyncError> {
        let header = FrameHeader::parse(frame)?;
        if header.kind != FrameKind::PairRequest || header.recipient != hub.device_id() {
            return Ok(None);
        }
        let Ok(plain) = open_frame(&self.offer.request_key()?, &header, frame) else { return Ok(None) };
        if self.offer.expired() {
            return Err(SyncError::Pairing("offer expired".into()));
        }
        self.uses = self.uses.saturating_add(1);
        if self.uses > MAX_OFFER_USES {
            return Err(SyncError::Pairing("offer used too many times".into()));
        }
        let req: PairRequest = serde_json::from_slice(&plain)?;
        if req.device.device_id() != header.sender {
            return Err(SyncError::Pairing("sender id does not match its key".into()));
        }
        if req.proto < crate::protocol::MIN_PROTOCOL_VERSION {
            return Err(SyncError::Version(req.proto));
        }
        let transcript = self.offer.transcript(&req.device);
        req.device.verify(&[&transcript[..], b"request"].concat(), &req.signature)?;
        if let Some((claimed, _)) = &self.claimed
            && *claimed != req.device
        {
            return Err(SyncError::Pairing("offer already used by another device".into()));
        }
        let keys = link_keys(&self.offer, &transcript, &hub.dh(&req.device.dh)?)?;
        let accept = PairAccept {
            proto: PROTOCOL_VERSION,
            hub_name: self.offer.hub_name.clone(),
            signature: hub.sign(&[&transcript[..], b"accept"].concat()).to_vec(),
        };
        let accept_frame = seal_frame(
            &self.offer.accept_key()?,
            FrameKind::PairAccept,
            hub.device_id(),
            header.sender,
            1,
            &serde_json::to_vec(&accept)?,
        )?;
        self.claimed = Some((req.device, accept_frame.clone()));
        let device = PairedDevice {
            id: header.sender,
            public: req.device,
            name: req.device_name.chars().take(MAX_NAME_LEN).collect(),
            platform: req.platform.chars().take(MAX_NAME_LEN).collect(),
            channel: SecureChannel::new(hub.device_id(), header.sender, keys.hub_to_device, keys.device_to_hub),
            sas: keys.sas,
        };
        Ok(Some((device, accept_frame)))
    }
}

/// The hub as the phone knows it after pairing.
#[derive(Debug, Clone)]
pub struct PairedHub {
    pub id: DeviceId,
    pub public: PublicIdentity,
    pub name: String,
    pub relay_url: Option<String>,
    pub p2p_hint: Option<String>,
    pub channel: SecureChannel,
    pub sas: String,
}

/// The phone's half of a pairing in progress.
pub struct PhonePairing {
    offer: PairingOffer,
    identity: Identity,
}

impl PhonePairing {
    /// Builds the pair-request frame for a scanned offer. Send it with
    /// [`Transport::send_pairing`](crate::transport::Transport::send_pairing) to
    /// `offer.hub.device_id()` with [`PairingOffer::slot`].
    pub fn start(
        offer: PairingOffer,
        identity: &Identity,
        device_name: &str,
        platform: &str,
    ) -> Result<(Self, Vec<u8>), SyncError> {
        if offer.expired() {
            return Err(SyncError::Pairing("this pairing code has expired; show a new one on the Mac".into()));
        }
        let me = identity.public();
        let transcript = offer.transcript(&me);
        let req = PairRequest {
            proto: PROTOCOL_VERSION,
            device: me,
            device_name: device_name.chars().take(MAX_NAME_LEN).collect(),
            platform: platform.chars().take(MAX_NAME_LEN).collect(),
            signature: identity.sign(&[&transcript[..], b"request"].concat()).to_vec(),
        };
        let frame = seal_frame(
            &offer.request_key()?,
            FrameKind::PairRequest,
            me.device_id(),
            offer.hub.device_id(),
            1,
            &serde_json::to_vec(&req)?,
        )?;
        Ok((Self { offer, identity: identity.clone() }, frame))
    }

    pub fn offer(&self) -> &PairingOffer {
        &self.offer
    }

    /// Opens the hub's pair-accept frame and returns the finished link.
    pub fn finish(&self, frame: &[u8]) -> Result<PairedHub, SyncError> {
        let header = FrameHeader::parse(frame)?;
        let hub_id = self.offer.hub.device_id();
        if header.kind != FrameKind::PairAccept || header.sender != hub_id || header.recipient != self.identity.device_id()
        {
            return Err(SyncError::Pairing("not a pair-accept frame for this pairing".into()));
        }
        let plain = open_frame(&self.offer.accept_key()?, &header, frame)?;
        let accept: PairAccept = serde_json::from_slice(&plain)?;
        if accept.proto < crate::protocol::MIN_PROTOCOL_VERSION {
            return Err(SyncError::Version(accept.proto));
        }
        let me = self.identity.public();
        let transcript = self.offer.transcript(&me);
        self.offer.hub.verify(&[&transcript[..], b"accept"].concat(), &accept.signature)?;
        let keys = link_keys(&self.offer, &transcript, &self.identity.dh(&self.offer.hub.dh)?)?;
        Ok(PairedHub {
            id: hub_id,
            public: self.offer.hub,
            name: accept.hub_name,
            relay_url: self.offer.relay_url.clone(),
            p2p_hint: self.offer.p2p_hint.clone(),
            channel: SecureChannel::new(me.device_id(), hub_id, keys.device_to_hub, keys.hub_to_device),
            sas: keys.sas,
        })
    }
}

/// Groups a 6-digit confirmation code for display (`123 456`).
pub fn format_sas(sas: &str) -> String {
    match sas.len() {
        6 => format!("{} {}", sas.get(..3).unwrap_or(""), sas.get(3..).unwrap_or("")),
        _ => sas.to_string(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::indexing_slicing)]
    use super::*;
    use ::core::prelude::v1::test;

    fn offer(hub: &Identity) -> PairingOffer {
        PairingOffer::new(hub, "Chang's Mac", Some("wss://relay.example.org".into()), None, 600).unwrap()
    }

    #[test]
    fn qr_round_trip() {
        let hub = Identity::generate().unwrap();
        let o = offer(&hub);
        let text = o.encode();
        assert!(text.starts_with("BIRDSONG1:"));
        assert!(text.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == ':'));
        let back = PairingOffer::decode(&text).unwrap();
        assert!(back == o);
        // Lower case and grouping are accepted for typed codes.
        let typed = format!("BIRDSONG1:{}", text[10..].to_lowercase());
        assert!(PairingOffer::decode(&typed).unwrap() == o);
        assert!(PairingOffer::decode("BIRDSONG1:AAAA").is_err());
        assert!(PairingOffer::decode("hello").is_err());
    }

    #[test]
    fn full_pairing_agrees_on_keys() {
        let hub = Identity::generate().unwrap();
        let phone = Identity::generate().unwrap();
        let o = offer(&hub);
        let mut pending = PendingPairing::new(o.clone());
        let (pp, req) = PhonePairing::start(PairingOffer::decode(&o.encode()).unwrap(), &phone, "iPhone", "ios").unwrap();
        let (device, accept) = pending.accept(&hub, &req).unwrap().unwrap();
        assert_eq!(device.id, phone.device_id());
        assert_eq!(device.name, "iPhone");
        let paired = pp.finish(&accept).unwrap();
        assert_eq!(paired.sas, device.sas);
        assert_eq!(paired.name, "Chang's Mac");
        let mut hub_ch = device.channel;
        let mut phone_ch = paired.channel;
        assert_eq!(phone_ch.open(&hub_ch.seal(b"hi phone").unwrap()).unwrap(), b"hi phone");
        assert_eq!(hub_ch.open(&phone_ch.seal(b"hi mac").unwrap()).unwrap(), b"hi mac");
    }

    #[test]
    fn second_device_cannot_reuse_offer_but_retry_works() {
        let hub = Identity::generate().unwrap();
        let o = offer(&hub);
        let mut pending = PendingPairing::new(o.clone());
        let phone = Identity::generate().unwrap();
        let (_, req) = PhonePairing::start(o.clone(), &phone, "a", "ios").unwrap();
        assert!(pending.accept(&hub, &req).unwrap().is_some());
        let (_, again) = PhonePairing::start(o.clone(), &phone, "a", "ios").unwrap();
        assert!(pending.accept(&hub, &again).unwrap().is_some());
        let thief = Identity::generate().unwrap();
        let (_, req2) = PhonePairing::start(o, &thief, "b", "ios").unwrap();
        assert!(pending.accept(&hub, &req2).is_err());
    }

    #[test]
    fn wrong_secret_or_tamper_is_ignored() {
        let hub = Identity::generate().unwrap();
        let phone = Identity::generate().unwrap();
        let mut pending = PendingPairing::new(offer(&hub));
        let other = offer(&hub);
        let (_, req) = PhonePairing::start(other, &phone, "a", "ios").unwrap();
        assert!(pending.accept(&hub, &req).unwrap().is_none());
        let o = pending.offer.clone();
        let (_, mut req) = PhonePairing::start(o, &phone, "a", "ios").unwrap();
        let n = req.len() - 3;
        req[n] ^= 1;
        assert!(pending.accept(&hub, &req).unwrap().is_none());
    }

    #[test]
    fn forged_accept_rejected() {
        let hub = Identity::generate().unwrap();
        let fake_hub = Identity::generate().unwrap();
        let phone = Identity::generate().unwrap();
        let o = offer(&hub);
        let (pp, req) = PhonePairing::start(o.clone(), &phone, "a", "ios").unwrap();
        // Someone with the secret but not the hub's key cannot finish the pairing.
        let mut forged_offer = o;
        forged_offer.hub = fake_hub.public();
        let mut forged = PendingPairing::new(forged_offer);
        // The fake hub's id differs, so it does not even recognise the request.
        assert!(forged.accept(&fake_hub, &req).unwrap().is_none());
        let mut pending = PendingPairing::new(pp.offer().clone());
        let (_, accept) = pending.accept(&hub, &req).unwrap().unwrap();
        let mut bad = accept.clone();
        let n = bad.len() - 1;
        bad[n] ^= 1;
        assert!(pp.finish(&bad).is_err());
        assert!(pp.finish(&accept).is_ok());
    }

    #[test]
    fn expired_offer_rejected() {
        let hub = Identity::generate().unwrap();
        let mut o = offer(&hub);
        o.expires_at = 1;
        let phone = Identity::generate().unwrap();
        assert!(PhonePairing::start(o, &phone, "a", "ios").is_err());
    }
}
