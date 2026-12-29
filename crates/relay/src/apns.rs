//! Apple Push Notification service: silent background pushes to wake the iPhone app.
//!
//! * Token-based auth: an ES256 JWT signed with the `.p8` key, cached for 50 minutes
//!   (Apple accepts a token for 60 minutes and refuses refreshes more often than every
//!   20). On `403 ExpiredProviderToken` / `InvalidProviderToken` the token is re-signed
//!   and the push retried once.
//! * HTTP/2 to `api.push.apple.com` (or `api.sandbox.push.apple.com`), one multiplexed
//!   connection kept alive by the client.
//! * The payload is always `{"aps":{"content-available":1}}`: no alert, no sound, no
//!   badge, no names, no message content. `apns-push-type: background`,
//!   `apns-priority: 5`, a collapse id so iOS keeps at most one waiting push.
//! * `410 Unregistered` maps to [`WakeError::Unregistered`]; the relay then deletes
//!   the token.
//!
//! Credentials come only from the environment or secret files (see
//! [`ApnsConfig::from_env`]). Nothing here logs the key, the JWT or device tokens.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use birdsong_sync::DeviceId;
use parking_lot::Mutex;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};

use crate::config::{Secret, flag, secret_var, var};
use crate::push::{WakeError, WakeNotifier};

pub const PRODUCTION_URL: &str = "https://api.push.apple.com";
pub const SANDBOX_URL: &str = "https://api.sandbox.push.apple.com";
/// The iPhone app's bundle id, which is the APNs topic.
pub const DEFAULT_TOPIC: &str = "work.chang.birdsong.ios";
/// The only payload the relay ever sends.
pub const PAYLOAD: &str = r#"{"aps":{"content-available":1}}"#;
const COLLAPSE_ID: &str = "birdsong-sync";
const TOKEN_LIFETIME: Duration = Duration::from_secs(50 * 60);
/// How long APNs keeps a push for a phone that is off. Frames live longer, so a late
/// wake is still useful.
const PUSH_EXPIRY_SECS: u64 = 24 * 3600;

#[derive(Debug, Clone)]
pub struct ApnsConfig {
    /// The `.p8` file's PEM text.
    pub key_pem: Secret,
    pub key_id: String,
    pub team_id: String,
    pub topic: String,
    /// `https://api.push.apple.com`, the sandbox, or a test server.
    pub base_url: String,
}

impl ApnsConfig {
    /// Reads:
    ///
    /// * `BIRDSONG_RELAY_APNS_KEY_FILE` (path to the `.p8`) or `BIRDSONG_RELAY_APNS_KEY`
    ///   (its PEM text; `\n` escapes are accepted for one-line secret stores);
    /// * `BIRDSONG_RELAY_APNS_KEY_ID`, `BIRDSONG_RELAY_APNS_TEAM_ID` (required with a key);
    /// * `BIRDSONG_RELAY_APNS_TOPIC`, default `work.chang.birdsong.ios`;
    /// * `BIRDSONG_RELAY_APNS_SANDBOX=1` for development builds of the app.
    ///
    /// Returns `None` when no key is set: wake pushes are then off.
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        let Some(key) = secret_var("BIRDSONG_RELAY_APNS_KEY")? else {
            if var("BIRDSONG_RELAY_APNS_KEY_ID").is_some() {
                anyhow::bail!("BIRDSONG_RELAY_APNS_KEY_ID is set but no key: set BIRDSONG_RELAY_APNS_KEY_FILE");
            }
            return Ok(None);
        };
        let need = |name: &str| var(name).ok_or_else(|| anyhow::anyhow!("{name} is required with an APNs key"));
        let key_pem = Secret::new(key.expose().replace("\\n", "\n"));
        Ok(Some(Self {
            key_pem,
            key_id: need("BIRDSONG_RELAY_APNS_KEY_ID")?,
            team_id: need("BIRDSONG_RELAY_APNS_TEAM_ID")?,
            topic: var("BIRDSONG_RELAY_APNS_TOPIC").unwrap_or_else(|| DEFAULT_TOPIC.to_string()),
            base_url: if flag("BIRDSONG_RELAY_APNS_SANDBOX") { SANDBOX_URL } else { PRODUCTION_URL }.to_string(),
        }))
    }
}

/// Signs and caches APNs provider tokens.
pub struct TokenSigner {
    key: EcdsaKeyPair,
    rng: SystemRandom,
    key_id: String,
    team_id: String,
    cached: Mutex<Option<(String, Instant)>>,
}

impl std::fmt::Debug for TokenSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenSigner").field("key_id", &self.key_id).field("team_id", &self.team_id).finish_non_exhaustive()
    }
}

/// PEM (`-----BEGIN PRIVATE KEY-----`) to DER.
fn pem_to_der(pem: &str) -> anyhow::Result<Vec<u8>> {
    let body: String = pem.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("-----")).collect();
    STANDARD.decode(body.as_bytes()).map_err(|_| anyhow::anyhow!("the APNs key is not valid PEM"))
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

impl TokenSigner {
    pub fn new(key_pem: &Secret, key_id: &str, team_id: &str) -> anyhow::Result<Self> {
        let der = pem_to_der(key_pem.expose())?;
        let rng = SystemRandom::new();
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der, &rng)
            .map_err(|_| anyhow::anyhow!("the APNs key is not a PKCS#8 P-256 key (.p8)"))?;
        Ok(Self { key, rng, key_id: key_id.to_string(), team_id: team_id.to_string(), cached: Mutex::new(None) })
    }

    /// The current token, signed again when older than 50 minutes.
    pub fn token(&self) -> Result<String, WakeError> {
        let mut cached = self.cached.lock();
        if let Some((t, at)) = cached.as_ref()
            && at.elapsed() < TOKEN_LIFETIME
        {
            return Ok(t.clone());
        }
        let t = self.sign(unix_now())?;
        *cached = Some((t.clone(), Instant::now()));
        Ok(t)
    }

    /// Forgets the cached token (APNs refused it).
    pub fn invalidate(&self) {
        *self.cached.lock() = None;
    }

    fn sign(&self, iat: u64) -> Result<String, WakeError> {
        let header = serde_json::json!({ "alg": "ES256", "kid": self.key_id });
        let claims = serde_json::json!({ "iss": self.team_id, "iat": iat });
        let input = format!("{}.{}", URL_SAFE_NO_PAD.encode(header.to_string()), URL_SAFE_NO_PAD.encode(claims.to_string()));
        let sig = self
            .key
            .sign(&self.rng, input.as_bytes())
            .map_err(|_| WakeError::Failed("could not sign the APNs token".into()))?;
        Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig.as_ref())))
    }
}

/// One APNs request. `headers` include the bearer token: never log them.
pub struct ApnsRequest {
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApnsResponse {
    pub status: u16,
    /// APNs's `reason` from the JSON error body, e.g. `BadDeviceToken`.
    pub reason: Option<String>,
}

/// The HTTP/2 seam, so tests can stand in for Apple.
#[async_trait]
pub trait ApnsTransport: Send + Sync + 'static {
    /// Errors must not contain the URL (it holds the device token).
    async fn post(&self, req: ApnsRequest) -> Result<ApnsResponse, String>;
}

/// `reqwest` over HTTP/2 only (ALPN `h2` on TLS, prior knowledge on plain `http://`).
pub struct HttpTransport {
    client: reqwest::Client,
}

impl HttpTransport {
    pub fn new() -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .http2_prior_knowledge()
            .http2_keep_alive_interval(Duration::from_secs(60))
            .http2_keep_alive_while_idle(true)
            .pool_idle_timeout(Duration::from_secs(15 * 60))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self { client })
    }
}

#[async_trait]
impl ApnsTransport for HttpTransport {
    async fn post(&self, req: ApnsRequest) -> Result<ApnsResponse, String> {
        let mut b = self.client.post(&req.url).body(req.body);
        for (k, v) in req.headers {
            b = b.header(k, v);
        }
        // `without_url`: reqwest errors would otherwise print the device token.
        let resp = b.send().await.map_err(|e| format!("APNs request failed: {}", e.without_url()))?;
        let status = resp.status().as_u16();
        let reason = if status == 200 {
            None
        } else {
            let body = resp.bytes().await.unwrap_or_default();
            serde_json::from_slice::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("reason").and_then(|r| r.as_str()).map(str::to_string))
        };
        Ok(ApnsResponse { status, reason })
    }
}

pub struct ApnsNotifier {
    signer: TokenSigner,
    topic: String,
    base_url: String,
    transport: Arc<dyn ApnsTransport>,
}

impl ApnsNotifier {
    pub fn new(config: &ApnsConfig, transport: Arc<dyn ApnsTransport>) -> anyhow::Result<Self> {
        Ok(Self {
            signer: TokenSigner::new(&config.key_pem, &config.key_id, &config.team_id)?,
            topic: config.topic.clone(),
            base_url: config.base_url.trim_end_matches('/').to_string(),
            transport,
        })
    }

    /// With the real HTTP/2 client.
    pub fn from_config(config: &ApnsConfig) -> anyhow::Result<Self> {
        Self::new(config, Arc::new(HttpTransport::new()?))
    }

    fn request(&self, token: &str, jwt: String) -> ApnsRequest {
        ApnsRequest {
            url: format!("{}/3/device/{token}", self.base_url),
            headers: vec![
                ("authorization", format!("bearer {jwt}")),
                ("apns-topic", self.topic.clone()),
                ("apns-push-type", "background".into()),
                ("apns-priority", "5".into()),
                ("apns-expiration", unix_now().saturating_add(PUSH_EXPIRY_SECS).to_string()),
                ("apns-collapse-id", COLLAPSE_ID.into()),
                ("content-type", "application/json".into()),
            ],
            body: PAYLOAD,
        }
    }
}

/// APNs device tokens are hex (64 characters today; Apple says do not assume a length).
fn valid_token(token: &str) -> bool {
    (32..=200).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_hexdigit())
}

#[async_trait]
impl WakeNotifier for ApnsNotifier {
    async fn wake(&self, _device: DeviceId, token: &str) -> Result<(), WakeError> {
        if !valid_token(token) {
            return Err(WakeError::Unregistered);
        }
        for attempt in 0..2 {
            let jwt = self.signer.token()?;
            let resp = self.transport.post(self.request(token, jwt)).await.map_err(WakeError::Failed)?;
            let reason = resp.reason.as_deref().unwrap_or("");
            match resp.status {
                200 => return Ok(()),
                410 => return Err(WakeError::Unregistered),
                403 if attempt == 0 && matches!(reason, "ExpiredProviderToken" | "InvalidProviderToken") => {
                    self.signer.invalidate();
                }
                status => return Err(WakeError::Failed(format!("APNs answered {status} {reason}"))),
            }
        }
        Err(WakeError::Failed("APNs refused the provider token twice".into()))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
    use super::*;
    use ::core::prelude::v1::test;
    use ring::signature::{ECDSA_P256_SHA256_FIXED, KeyPair, UnparsedPublicKey};

    const TOKEN: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";

    fn test_key() -> (Secret, Vec<u8>) {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
        let b64 = STANDARD.encode(pkcs8.as_ref());
        let lines: Vec<&str> = b64.as_bytes().chunks(64).map(|c| std::str::from_utf8(c).unwrap()).collect();
        let pem = format!("-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n", lines.join("\n"));
        (Secret::new(pem), pair.public_key().as_ref().to_vec())
    }

    fn config(key: Secret, base_url: &str) -> ApnsConfig {
        ApnsConfig {
            key_pem: key,
            key_id: "KEYID12345".into(),
            team_id: "TEAMID1234".into(),
            topic: DEFAULT_TOPIC.into(),
            base_url: base_url.into(),
        }
    }

    struct Captured {
        url: String,
        headers: Vec<(&'static str, String)>,
        body: &'static str,
    }

    /// Answers from a script and records what it was sent.
    struct MockTransport {
        answers: Mutex<Vec<ApnsResponse>>,
        seen: Mutex<Vec<Captured>>,
    }

    impl MockTransport {
        fn new(answers: Vec<(u16, Option<&str>)>) -> Arc<Self> {
            let answers =
                answers.into_iter().rev().map(|(status, r)| ApnsResponse { status, reason: r.map(str::to_string) }).collect();
            Arc::new(Self { answers: Mutex::new(answers), seen: Mutex::new(Vec::new()) })
        }
    }

    #[async_trait]
    impl ApnsTransport for MockTransport {
        async fn post(&self, req: ApnsRequest) -> Result<ApnsResponse, String> {
            self.seen.lock().push(Captured { url: req.url, headers: req.headers, body: req.body });
            self.answers.lock().pop().ok_or_else(|| "no scripted answer".to_string())
        }
    }

    fn header<'a>(c: &'a Captured, name: &str) -> &'a str {
        c.headers.iter().find(|(k, _)| *k == name).map(|(_, v)| v.as_str()).unwrap()
    }

    #[test]
    fn jwt_is_a_valid_es256_token() {
        let (key, public) = test_key();
        let signer = TokenSigner::new(&key, "KEYID12345", "TEAMID1234").unwrap();
        let jwt = signer.token().unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let header: serde_json::Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header, serde_json::json!({ "alg": "ES256", "kid": "KEYID12345" }));
        let claims: serde_json::Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["iss"], "TEAMID1234");
        assert!(claims["iat"].as_u64().unwrap() > 1_700_000_000);
        let sig = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        assert_eq!(sig.len(), 64, "ES256 JWTs use the fixed r||s form");
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, &public)
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig)
            .expect("signature verifies");
        assert_eq!(signer.token().unwrap(), jwt, "cached");
        signer.invalidate();
        assert!(format!("{signer:?}").contains("KEYID12345"));
    }

    #[test]
    fn bad_keys_are_refused_without_echoing_them() {
        let err = TokenSigner::new(&Secret::new("-----BEGIN PRIVATE KEY-----\nnot-base64!!\n-----END"), "k", "t")
            .unwrap_err()
            .to_string();
        assert!(!err.contains("not-base64"), "{err}");
        let err = TokenSigner::new(&Secret::new(STANDARD.encode(b"hello")), "k", "t").unwrap_err().to_string();
        assert!(err.contains("PKCS#8"), "{err}");
    }

    #[tokio::test]
    async fn sends_a_silent_background_push() {
        let (key, _) = test_key();
        let mock = MockTransport::new(vec![(200, None)]);
        let n = ApnsNotifier::new(&config(key, SANDBOX_URL), mock.clone()).unwrap();
        n.wake(DeviceId([1; 16]), TOKEN).await.unwrap();
        let seen = mock.seen.lock();
        let c = &seen[0];
        assert_eq!(c.url, format!("https://api.sandbox.push.apple.com/3/device/{TOKEN}"));
        assert_eq!(c.body, r#"{"aps":{"content-available":1}}"#, "no alert, no names, no content");
        assert_eq!(header(c, "apns-topic"), "work.chang.birdsong.ios");
        assert_eq!(header(c, "apns-push-type"), "background");
        assert_eq!(header(c, "apns-priority"), "5");
        assert!(header(c, "authorization").starts_with("bearer ey"));
        assert!(header(c, "apns-expiration").parse::<u64>().unwrap() > unix_now());
    }

    #[tokio::test]
    async fn unregistered_tokens_are_reported() {
        let (key, _) = test_key();
        let mock = MockTransport::new(vec![(410, Some("Unregistered"))]);
        let n = ApnsNotifier::new(&config(key, PRODUCTION_URL), mock.clone()).unwrap();
        assert_eq!(n.wake(DeviceId([1; 16]), TOKEN).await, Err(WakeError::Unregistered));
        // Tokens that cannot be APNs tokens never reach Apple.
        assert_eq!(n.wake(DeviceId([1; 16]), "abc123").await, Err(WakeError::Unregistered));
        assert_eq!(mock.seen.lock().len(), 1);
    }

    #[tokio::test]
    async fn expired_provider_token_is_resigned_once() {
        let (key, _) = test_key();
        let mock = MockTransport::new(vec![(403, Some("ExpiredProviderToken")), (200, None)]);
        let n = ApnsNotifier::new(&config(key.clone(), PRODUCTION_URL), mock.clone()).unwrap();
        n.wake(DeviceId([1; 16]), TOKEN).await.unwrap();
        assert_eq!(mock.seen.lock().len(), 2);

        let mock = MockTransport::new(vec![(403, Some("InvalidProviderToken")), (403, Some("InvalidProviderToken"))]);
        let n = ApnsNotifier::new(&config(key.clone(), PRODUCTION_URL), mock.clone()).unwrap();
        assert!(matches!(n.wake(DeviceId([1; 16]), TOKEN).await, Err(WakeError::Failed(_))));
        assert_eq!(mock.seen.lock().len(), 2, "retried once, not forever");

        let mock = MockTransport::new(vec![(400, Some("BadDeviceToken"))]);
        let n = ApnsNotifier::new(&config(key, PRODUCTION_URL), mock).unwrap();
        let err = n.wake(DeviceId([1; 16]), TOKEN).await.unwrap_err().to_string();
        assert_eq!(err, "APNs answered 400 BadDeviceToken");
        assert!(!err.contains(TOKEN));
    }

    /// The real client against a local HTTP/2 (h2c) server standing in for Apple.
    #[tokio::test]
    async fn http2_transport_talks_to_a_mock_apns_server() {
        use axum::extract::Path;
        use axum::http::{HeaderMap, StatusCode, Version};
        let seen = Arc::new(Mutex::new(Vec::<(Version, String, String, String)>::new()));
        let s2 = seen.clone();
        let app = axum::Router::new().route(
            "/3/device/{token}",
            axum::routing::post(move |Path(token): Path<String>, version: Version, headers: HeaderMap, body: String| {
                let s2 = s2.clone();
                async move {
                    let topic = headers.get("apns-topic").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                    s2.lock().push((version, token.clone(), topic, body));
                    if token.starts_with("dead") {
                        (StatusCode::GONE, r#"{"reason":"Unregistered","timestamp":1}"#)
                    } else {
                        (StatusCode::OK, "")
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });

        let (key, _) = test_key();
        let n = ApnsNotifier::from_config(&config(key, &format!("http://{addr}"))).unwrap();
        n.wake(DeviceId([1; 16]), TOKEN).await.unwrap();
        let dead = format!("dead{}", &TOKEN[4..]);
        assert_eq!(n.wake(DeviceId([1; 16]), &dead).await, Err(WakeError::Unregistered));
        let seen = seen.lock();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].0, Version::HTTP_2);
        assert_eq!(seen[0].1, TOKEN);
        assert_eq!(seen[0].2, DEFAULT_TOPIC);
        assert_eq!(seen[0].3, PAYLOAD);
    }

    #[test]
    fn config_debug_hides_the_key() {
        let (key, _) = test_key();
        let pem = key.expose().to_string();
        let text = format!("{:?}", config(key, PRODUCTION_URL));
        assert!(!text.contains(&pem[30..60]), "{text}");
    }
}
