// Apple Push Notification service: silent background pushes that wake the iPhone
// app. The same requests as `crates/relay/src/apns.rs`:
//
// * an ES256 provider token (JWT) signed with the `.p8` key through WebCrypto,
//   re-signed every 50 minutes, and once more after `403 ExpiredProviderToken` or
//   `InvalidProviderToken` (then the push is retried once);
// * `POST {base}/3/device/{token}` with `{"aps":{"content-available":1}}`,
//   `apns-push-type: background`, `apns-priority: 5`, a collapse id and a 24 h expiry;
// * `410` means the token is dead: the relay deletes it.
//
// Nothing here logs the key, the JWT or device tokens.

import type { ApnsConfig, Env } from "./config";
import { b64decode, b64encode } from "./proto";

/** The only payload the relay ever sends. */
export const PAYLOAD = '{"aps":{"content-available":1}}';
export const COLLAPSE_ID = "birdsong-sync";
export const TOKEN_LIFETIME_MS = 50 * 60 * 1000;
/** How long APNs keeps a push for a phone that is off. */
export const PUSH_EXPIRY_SECS = 24 * 3600;
const REQUEST_TIMEOUT_MS = 15_000;

export type WakeResult = { ok: true } | { ok: false; unregistered: true } | { ok: false; unregistered: false; message: string };

/** PEM (`-----BEGIN PRIVATE KEY-----`) to DER. */
export function pemToDer(pem: string): Uint8Array {
  const body = pem
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => l !== "" && !l.startsWith("-----"))
    .join("");
  // Standard base64 with padding: map to the URL alphabet the decoder knows.
  const der = b64decode(body.replaceAll("+", "-").replaceAll("/", "_"));
  if (!der) throw new Error("the APNs key is not valid PEM");
  return der;
}

export async function importKey(pem: string): Promise<CryptoKey> {
  try {
    return await crypto.subtle.importKey("pkcs8", pemToDer(pem), { name: "ECDSA", namedCurve: "P-256" }, false, ["sign"]);
  } catch (e) {
    if (e instanceof Error && e.message.includes("PEM")) throw e;
    throw new Error("the APNs key is not a PKCS#8 P-256 key (.p8)");
  }
}

const text = (s: string): Uint8Array => new TextEncoder().encode(s);

/** Signs a provider token. WebCrypto's ECDSA output is the fixed r||s form JWTs use. */
export async function signJwt(key: CryptoKey, keyId: string, teamId: string, iat: number): Promise<string> {
  const header = b64encode(text(JSON.stringify({ alg: "ES256", kid: keyId })));
  const claims = b64encode(text(JSON.stringify({ iss: teamId, iat })));
  const input = `${header}.${claims}`;
  const sig = new Uint8Array(await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, key, text(input)));
  return `${input}.${b64encode(sig)}`;
}

/** APNs device tokens are hex (64 characters today; Apple says do not assume a length). */
export function validToken(token: string): boolean {
  return token.length >= 32 && token.length <= 200 && /^[0-9a-fA-F]+$/.test(token);
}

export interface ApnsRequest {
  url: string;
  headers: Record<string, string>;
  body: string;
}

export function buildRequest(cfg: ApnsConfig, token: string, jwt: string, nowSecs: number): ApnsRequest {
  return {
    url: `${cfg.baseUrl}/3/device/${token}`,
    headers: {
      authorization: `bearer ${jwt}`,
      "apns-topic": cfg.topic,
      "apns-push-type": "background",
      "apns-priority": "5",
      "apns-expiration": String(nowSecs + PUSH_EXPIRY_SECS),
      "apns-collapse-id": COLLAPSE_ID,
      "content-type": "application/json",
    },
    body: PAYLOAD,
  };
}

/** Provider tokens: `get(rejected)` returns a fresh one when `rejected` is the current one. */
export interface TokenSource {
  get(rejected?: string): Promise<string>;
}

/** Sends one wake push. Errors never contain the device token, the JWT or the key. */
export async function sendWake(
  cfg: ApnsConfig,
  token: string,
  tokens: TokenSource,
  fetcher: typeof fetch = fetch,
): Promise<WakeResult> {
  if (!validToken(token)) return { ok: false, unregistered: true };
  let rejected: string | undefined;
  for (let attempt = 0; attempt < 2; attempt++) {
    let jwt: string;
    try {
      jwt = await tokens.get(rejected);
    } catch {
      return { ok: false, unregistered: false, message: "could not sign the APNs token" };
    }
    const req = buildRequest(cfg, token, jwt, Math.floor(Date.now() / 1000));
    let resp: Response;
    try {
      resp = await fetcher(req.url, {
        method: "POST",
        headers: req.headers,
        body: req.body,
        signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
      });
    } catch (e) {
      const kind = e instanceof Error ? e.name : "error";
      return { ok: false, unregistered: false, message: `APNs request failed: ${kind}` };
    }
    let reason = "";
    if (resp.status !== 200) {
      try {
        const v = (await resp.json()) as { reason?: unknown };
        if (typeof v.reason === "string") reason = v.reason;
      } catch {
        // No JSON body.
      }
    } else {
      await resp.body?.cancel();
    }
    if (resp.status === 200) return { ok: true };
    if (resp.status === 410) return { ok: false, unregistered: true };
    if (resp.status === 403 && attempt === 0 && (reason === "ExpiredProviderToken" || reason === "InvalidProviderToken")) {
      rejected = jwt;
      continue;
    }
    return { ok: false, unregistered: false, message: `APNs answered ${resp.status} ${reason}`.trimEnd() };
  }
  return { ok: false, unregistered: false, message: "APNs refused the provider token twice" };
}

// One provider token for the whole relay, like the Rust process's cached token:
// the `ApnsTokens` object signs it, and each isolate keeps a copy until it is 50
// minutes old. Apple refuses tokens that change too often, so Durable Objects must
// not each sign their own.
let isolateToken: { jwt: string; issuedAt: number } | null = null;

export function relayTokens(env: Env): TokenSource {
  return {
    async get(rejected?: string): Promise<string> {
      const now = Date.now();
      if (isolateToken && isolateToken.jwt !== rejected && now - isolateToken.issuedAt < TOKEN_LIFETIME_MS) {
        return isolateToken.jwt;
      }
      const stub = env.APNS_TOKENS.get(env.APNS_TOKENS.idFromName("global"));
      isolateToken = await stub.token(rejected);
      return isolateToken.jwt;
    },
  };
}

/** For tests. */
export function forgetIsolateToken(): void {
  isolateToken = null;
}
