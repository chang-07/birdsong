// Hashing and login signatures, matching `birdsong_sync::crypto`.

import { concat } from "./proto";

export async function sha256(...parts: Uint8Array[]): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", concat(...parts)));
}

/** `DeviceId::from_sign_key`: the first 16 bytes of SHA-256("birdsong-device-id" || key). */
export async function deviceIdFromKey(publicKey: Uint8Array): Promise<Uint8Array> {
  return (await sha256(new TextEncoder().encode("birdsong-device-id"), publicKey)).slice(0, 16);
}

export function randomBytes(n: number): Uint8Array {
  return crypto.getRandomValues(new Uint8Array(n));
}

// ---- Ed25519 small-order checks ----------------------------------------------
// The Rust relay uses ed25519-dalek's `verify_strict`, which also refuses public
// keys and signature R points of small order. WebCrypto does the cofactorless
// check only, so those two checks are done here.

const P = (1n << 255n) - 19n;
const mod = (a: bigint): bigint => ((a % P) + P) % P;

function pow(b: bigint, e: bigint): bigint {
  let r = 1n;
  b = mod(b);
  while (e > 0n) {
    if (e & 1n) r = (r * b) % P;
    b = (b * b) % P;
    e >>= 1n;
  }
  return r;
}

const inv = (a: bigint): bigint => pow(a, P - 2n);
const D = mod(-121665n * inv(121666n));
const SQRT_M1 = pow(2n, (P - 1n) / 4n);

type Point = [bigint, bigint];

/** Decodes a compressed Edwards point, or `null` when it is not on the curve. */
function decompress(bytes: Uint8Array): Point | null {
  if (bytes.length !== 32) return null;
  let y = 0n;
  for (let i = 31; i >= 0; i--) y = (y << 8n) | BigInt(bytes[i]!);
  const sign = y >> 255n;
  y &= (1n << 255n) - 1n;
  y = mod(y);
  const u = mod(y * y - 1n);
  const v = mod(D * y * y + 1n);
  const v3 = (v * v * v) % P;
  let x = (u * v3 * pow(u * v3 * v3 * v, (P - 5n) / 8n)) % P;
  const vx2 = (v * x * x) % P;
  if (vx2 !== u) {
    if (vx2 === mod(-u)) x = (x * SQRT_M1) % P;
    else return null;
  }
  if (x === 0n && sign === 1n) return null;
  if ((x & 1n) !== sign) x = mod(-x);
  return [x, y];
}

function add([x1, y1]: Point, [x2, y2]: Point): Point {
  const t = (D * x1 * x2 * y1 * y2) % P;
  return [mod((x1 * y2 + y1 * x2) * inv(1n + t)), mod((y1 * y2 + x1 * x2) * inv(1n - t))];
}

/** Whether the encoded point has order 1, 2, 4 or 8. */
export function isSmallOrder(bytes: Uint8Array): boolean {
  let p = decompress(bytes);
  if (!p) return false;
  for (let i = 0; i < 3; i++) p = add(p, p);
  return p[0] === 0n && p[1] === 1n;
}

/** `verify_ed25519`: 32-byte key, 64-byte signature, strict about small-order points. */
export async function verifyEd25519(publicKey: Uint8Array, message: Uint8Array, signature: Uint8Array): Promise<boolean> {
  if (publicKey.length !== 32 || signature.length !== 64) return false;
  if (isSmallOrder(publicKey) || isSmallOrder(signature.subarray(0, 32))) return false;
  try {
    const key = await crypto.subtle.importKey("raw", publicKey, { name: "Ed25519" }, false, ["verify"]);
    return await crypto.subtle.verify({ name: "Ed25519" }, key, signature, message);
  } catch {
    return false;
  }
}
