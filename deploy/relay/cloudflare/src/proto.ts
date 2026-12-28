// The relay wire protocol, byte for byte as in `crates/sync/src/relay_proto.rs`
// and `crates/sync/src/frame.rs`.
//
// * Control messages are JSON text messages tagged by "t".
// * Client -> relay binary messages are sealed frames. Relay -> client binary
//   messages are an 8-byte big-endian delivery id followed by the frame.

export const RELAY_PROTOCOL = 1;
export const WS_PATH = "/v1/ws";

export const FRAME_VERSION = 1;
export const HEADER_LEN = 66;
export const TAG_LEN = 16;
/** Largest frame any transport must carry (header and tag included). */
export const MAX_FRAME_LEN = 1024 * 1024;

export const KIND_PAIR_REQUEST = 1;
export const KIND_PAIR_ACCEPT = 2;
export const KIND_DATA = 3;

export type ErrorCode =
  | "bad_request"
  | "auth_failed"
  | "not_authorized"
  | "quota_exceeded"
  | "rate_limited"
  | "too_large"
  | "unsupported_version"
  | "internal";

// ---- encodings ---------------------------------------------------------------

const B64URL = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const B64URL_REV = new Map<string, number>([...B64URL].map((c, i) => [c, i]));

/** Unpadded base64url, like `birdsong_sync::b64::encode`. */
export function b64encode(bytes: Uint8Array): string {
  let out = "";
  let i = 0;
  for (; i + 2 < bytes.length; i += 3) {
    const n = (bytes[i]! << 16) | (bytes[i + 1]! << 8) | bytes[i + 2]!;
    out += B64URL[(n >> 18) & 63]! + B64URL[(n >> 12) & 63]! + B64URL[(n >> 6) & 63]! + B64URL[n & 63]!;
  }
  const rest = bytes.length - i;
  if (rest === 1) {
    const n = bytes[i]! << 16;
    out += B64URL[(n >> 18) & 63]! + B64URL[(n >> 12) & 63]!;
  } else if (rest === 2) {
    const n = (bytes[i]! << 16) | (bytes[i + 1]! << 8);
    out += B64URL[(n >> 18) & 63]! + B64URL[(n >> 12) & 63]! + B64URL[(n >> 6) & 63]!;
  }
  return out;
}

/**
 * Like `birdsong_sync::b64::decode`: trailing '=' are trimmed, then strict unpadded
 * base64url (the `base64` crate's `URL_SAFE_NO_PAD`: no other alphabet, no
 * impossible lengths, no stray bits in the last symbol). `null` when invalid.
 */
export function b64decode(s: string): Uint8Array | null {
  let end = s.length;
  while (end > 0 && s[end - 1] === "=") end--;
  const t = s.slice(0, end);
  if (t.length % 4 === 1) return null;
  const out = new Uint8Array(Math.floor((t.length * 3) / 4));
  let o = 0;
  let acc = 0;
  let bits = 0;
  for (const c of t) {
    const v = B64URL_REV.get(c);
    if (v === undefined) return null;
    acc = (acc << 6) | v;
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      out[o++] = (acc >> bits) & 0xff;
    }
  }
  // Bits left over in the last symbol must be zero (canonical encoding).
  if (bits > 0 && (acc & ((1 << bits) - 1)) !== 0) return null;
  return out;
}

export function toHex(bytes: Uint8Array): string {
  let s = "";
  for (const b of bytes) s += b.toString(16).padStart(2, "0");
  return s;
}

/** `hex::decode`: even length, either case. */
export function fromHex(s: string): Uint8Array | null {
  if (s.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(s)) return null;
  const out = new Uint8Array(s.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(s.slice(i * 2, i * 2 + 2), 16);
  return out;
}

/** A device id as serde writes it: 32 lowercase hex characters. */
export function parseDeviceId(v: unknown): string | null {
  if (typeof v !== "string") return null;
  const b = fromHex(v);
  return b && b.length === 16 ? toHex(b) : null;
}

export function concat(...parts: Uint8Array[]): Uint8Array {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

export function bytesEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  let d = 0;
  for (let i = 0; i < a.length; i++) d |= a[i]! ^ b[i]!;
  return d === 0;
}

// ---- frames ------------------------------------------------------------------

export interface FrameHeader {
  kind: number;
  sender: string;
  recipient: string;
  counter: bigint;
}

/** `FrameHeader::parse`: all a relay reads of a frame. */
export function parseFrameHeader(frame: Uint8Array): FrameHeader | null {
  if (frame.length < HEADER_LEN + TAG_LEN || frame.length > MAX_FRAME_LEN) return null;
  if (frame[0] !== FRAME_VERSION) return null;
  const kind = frame[1]!;
  if (kind < 1 || kind > 3) return null;
  const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
  return {
    kind,
    sender: toHex(frame.subarray(2, 18)),
    recipient: toHex(frame.subarray(18, 34)),
    counter: view.getBigUint64(34),
  };
}

/** `relay_proto::join_delivery`. */
export function joinDelivery(id: number, frame: Uint8Array): Uint8Array {
  const out = new Uint8Array(8 + frame.length);
  new DataView(out.buffer).setBigUint64(0, BigInt(id));
  out.set(frame, 8);
  return out;
}

/** `relay_proto::auth_message`: the bytes a device signs to log in. */
export function authMessage(nonce: Uint8Array, device: Uint8Array): Uint8Array {
  return concat(new TextEncoder().encode("birdsong-relay-auth-v1"), nonce, device);
}

// ---- control messages ----------------------------------------------------------

export type ClientMsg =
  | { t: "auth"; proto: number; device: string; publicKey: Uint8Array; signature: Uint8Array }
  | { t: "ack"; ids: number[] }
  | { t: "grant"; peer: string }
  | { t: "revoke"; peer: string }
  | { t: "pair_open"; tokenHash: Uint8Array; expiresAt: number }
  | { t: "pair_post"; token: Uint8Array; frame: Uint8Array }
  | { t: "push_token"; token: string | null }
  | { t: "ping" };

const U16_MAX = 0xffff;
const U64_MAX = 18446744073709551615;

function isUint(v: unknown, max: number): v is number {
  return typeof v === "number" && Number.isInteger(v) && v >= 0 && v <= max;
}

function bytesField(v: unknown, len?: number): Uint8Array | null {
  if (typeof v !== "string") return null;
  const b = b64decode(v);
  if (!b || (len !== undefined && b.length !== len)) return null;
  return b;
}

/**
 * Parses a client message with serde's rules for `ClientMsg`: internally tagged by
 * "t", unknown fields ignored, every listed field required and typed (an `Option`
 * may be missing or null). `null` when serde would refuse it.
 */
export function parseClientMsg(text: string): ClientMsg | null {
  let v: unknown;
  try {
    v = JSON.parse(text);
  } catch {
    return null;
  }
  if (typeof v !== "object" || v === null || Array.isArray(v)) return null;
  const o = v as Record<string, unknown>;
  switch (o.t) {
    case "auth": {
      const device = parseDeviceId(o.device);
      const publicKey = bytesField(o.public_key, 32);
      const signature = bytesField(o.signature);
      if (!isUint(o.proto, U16_MAX) || !device || !publicKey || !signature) return null;
      return { t: "auth", proto: o.proto, device, publicKey, signature };
    }
    case "ack": {
      if (!Array.isArray(o.ids) || !o.ids.every((x) => isUint(x, U64_MAX))) return null;
      return { t: "ack", ids: o.ids as number[] };
    }
    case "grant":
    case "revoke": {
      const peer = parseDeviceId(o.peer);
      return peer ? { t: o.t, peer } : null;
    }
    case "pair_open": {
      const tokenHash = bytesField(o.token_hash, 32);
      if (!tokenHash || !isUint(o.expires_at, U64_MAX)) return null;
      return { t: "pair_open", tokenHash, expiresAt: o.expires_at };
    }
    case "pair_post": {
      const token = bytesField(o.token, 32);
      const frame = bytesField(o.frame);
      return token && frame ? { t: "pair_post", token, frame } : null;
    }
    case "push_token": {
      if (o.token === undefined || o.token === null) return { t: "push_token", token: null };
      return typeof o.token === "string" ? { t: "push_token", token: o.token } : null;
    }
    case "ping":
      return { t: "ping" };
    default:
      return null;
  }
}

// Server messages, serialized in serde's field order.

export function challengeMsg(nonce: Uint8Array): string {
  return JSON.stringify({ t: "challenge", proto: RELAY_PROTOCOL, nonce: b64encode(nonce) });
}

export function readyMsg(queued: number): string {
  return JSON.stringify({ t: "ready", queued });
}

export const PONG = JSON.stringify({ t: "pong" });
export const PING = JSON.stringify({ t: "ping" });

export function errorMsg(code: ErrorCode, message: string, to?: string | null): string {
  return to ? JSON.stringify({ t: "error", code, message, to }) : JSON.stringify({ t: "error", code, message });
}
