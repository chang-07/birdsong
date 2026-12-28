// A test client for the relay: device identities, frames and a WebSocket that
// queues what the relay sends.

import { env, exports } from "cloudflare:workers";

import { deviceIdFromKey } from "../src/crypto";
import { authMessage, b64decode, b64encode, concat, toHex } from "../src/proto";

export const testEnv = env as unknown as import("../src/config").Env & { TEST_APNS_PUBLIC_JWK: string };
/** The Worker's default export (`fetch`). */
export const worker = (exports as unknown as { default: Fetcher }).default;

let ipCounter = 0;
/** A fresh client address, so per-IP limits do not leak between tests. */
export function freshIp(): string {
  ipCounter += 1;
  return `198.51.100.${ipCounter}`;
}

export interface Identity {
  keys: CryptoKeyPair;
  publicKey: Uint8Array;
  id: Uint8Array;
  hex: string;
}

export async function identity(): Promise<Identity> {
  const keys = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, ["sign", "verify"])) as CryptoKeyPair;
  const publicKey = new Uint8Array((await crypto.subtle.exportKey("raw", keys.publicKey)) as ArrayBuffer);
  const id = await deviceIdFromKey(publicKey);
  return { keys, publicKey, id, hex: toHex(id) };
}

export async function sign(who: Identity, message: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.sign({ name: "Ed25519" }, who.keys.privateKey, message));
}

/** A frame the relay accepts: a valid header and opaque bytes (the relay never opens it). */
export function frame(kind: number, from: Identity, to: Identity, counter: number, bodyLen = 32): Uint8Array {
  const head = new Uint8Array(66);
  head[0] = 1;
  head[1] = kind;
  head.set(from.id, 2);
  head.set(to.id, 18);
  new DataView(head.buffer).setBigUint64(34, BigInt(counter));
  return concat(head, new Uint8Array(16 + bodyLen).fill(7));
}

export type Received = { text: string } | { binary: Uint8Array } | { close: number; reason: string };

export class Client {
  readonly received: Received[] = [];
  private waiters: (() => void)[] = [];
  closed: { code: number; reason: string } | null = null;

  constructor(readonly ws: WebSocket) {
    // Blobs are read asynchronously: a chain keeps messages in order.
    let chain = Promise.resolve();
    const push = (f: () => Promise<Received>) => {
      chain = chain.then(async () => {
        this.received.push(await f());
        this.wakeUp();
      });
    };
    ws.addEventListener("message", (e: MessageEvent) => {
      const d: unknown = e.data;
      push(async () => {
        if (typeof d === "string") return { text: d };
        if (d instanceof Blob) return { binary: new Uint8Array(await d.arrayBuffer()) };
        if (ArrayBuffer.isView(d)) return { binary: new Uint8Array(d.buffer, d.byteOffset, d.byteLength).slice() };
        return { binary: new Uint8Array(d as ArrayBuffer) };
      });
    });
    ws.addEventListener("close", (e: CloseEvent) => {
      this.closed = { code: e.code, reason: e.reason };
      push(async () => ({ close: e.code, reason: e.reason }));
    });
  }

  private wakeUp(): void {
    const w = this.waiters;
    this.waiters = [];
    for (const f of w) f();
  }

  async next(timeoutMs = 5000): Promise<Received> {
    const deadline = Date.now() + timeoutMs;
    while (this.received.length === 0) {
      const left = deadline - Date.now();
      if (left <= 0) throw new Error("timed out waiting for a message");
      await new Promise<void>((resolve) => {
        const t = setTimeout(resolve, left);
        this.waiters.push(() => {
          clearTimeout(t);
          resolve();
        });
      });
    }
    return this.received.shift()!;
  }

  async json(timeoutMs?: number): Promise<Record<string, unknown>> {
    const m = await this.next(timeoutMs);
    if (!("text" in m)) throw new Error(`expected text, got ${JSON.stringify(m)}`);
    return JSON.parse(m.text) as Record<string, unknown>;
  }

  async delivery(timeoutMs?: number): Promise<{ id: number; frame: Uint8Array }> {
    const m = await this.next(timeoutMs);
    if (!("binary" in m)) throw new Error(`expected a delivery, got ${JSON.stringify(m)}`);
    const id = Number(new DataView(m.binary.buffer, m.binary.byteOffset).getBigUint64(0));
    return { id, frame: m.binary.subarray(8) };
  }

  /** Waits for the close (skipping nothing else). */
  async closedWith(timeoutMs?: number): Promise<{ close: number; reason: string }> {
    const m = await this.next(timeoutMs);
    if (!("close" in m)) throw new Error(`expected a close, got ${JSON.stringify(m)}`);
    return m;
  }

  /** Nothing arrives within `ms`. */
  async quiet(ms = 300): Promise<boolean> {
    await new Promise((r) => setTimeout(r, ms));
    return this.received.length === 0;
  }

  send(v: string | Uint8Array | Record<string, unknown>): void {
    if (typeof v === "string" || v instanceof Uint8Array) this.ws.send(v);
    else this.ws.send(JSON.stringify(v));
  }

  close(): void {
    try {
      this.ws.close(1000, "bye");
    } catch {
      // Already closed.
    }
  }
}

/** Opens `/v1/ws`. Returns the HTTP response when the upgrade is refused. */
export async function open(ip = freshIp()): Promise<Client | Response> {
  const res = await worker.fetch(new Request("http://relay.test/v1/ws", { headers: { upgrade: "websocket", "cf-connecting-ip": ip } }));
  if (!res.webSocket) return res;
  res.webSocket.accept();
  return new Client(res.webSocket);
}

export async function connect(ip?: string): Promise<{ client: Client; nonce: Uint8Array }> {
  const c = await open(ip);
  if (c instanceof Response) throw new Error(`upgrade refused: ${c.status}`);
  const ch = await c.json();
  if (ch.t !== "challenge" || ch.proto !== 1) throw new Error(`expected a challenge, got ${JSON.stringify(ch)}`);
  return { client: c, nonce: b64decode(ch.nonce as string)! };
}

export async function authFor(who: Identity, nonce: Uint8Array): Promise<Record<string, unknown>> {
  return {
    t: "auth",
    proto: 1,
    device: who.hex,
    public_key: b64encode(who.publicKey),
    signature: b64encode(await sign(who, authMessage(nonce, who.id))),
  };
}

/** Connects and logs in. Returns the client and `queued` from `ready`. */
export async function login(who: Identity, ip?: string): Promise<{ client: Client; queued: number }> {
  const { client, nonce } = await connect(ip);
  client.send(await authFor(who, nonce));
  const r = await client.json();
  if (r.t !== "ready") throw new Error(`expected ready, got ${JSON.stringify(r)}`);
  return { client, queued: r.queued as number };
}

/**
 * Round trip: every earlier message from this client has been handled. Not the
 * exact `{"t":"ping"}`: the runtime answers that one at once (auto-response), ahead
 * of replies to earlier messages.
 */
export async function sync(c: Client): Promise<void> {
  c.send({ t: "ping", sync: true });
  const m = await c.json();
  if (m.t !== "pong") throw new Error(`expected pong, got ${JSON.stringify(m)}`);
}

export async function sha256(b: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", b));
}

/** Pairs `phone` with `hub` at the relay level: slot, pair post, grant. */
export async function link(hubId: Identity, hub: Client, phoneId: Identity, phone: Client): Promise<void> {
  const token = crypto.getRandomValues(new Uint8Array(32));
  hub.send({ t: "pair_open", token_hash: b64encode(await sha256(token)), expires_at: Math.floor(Date.now() / 1000) + 300 });
  await sync(hub);
  phone.send({ t: "pair_post", token: b64encode(token), frame: b64encode(frame(1, phoneId, hubId, 1)) });
  await sync(phone);
  const d = await hub.delivery();
  hub.send({ t: "ack", ids: [d.id] });
  hub.send({ t: "grant", peer: phoneId.hex });
  await sync(hub);
}

export function deviceStub(who: Identity) {
  return testEnv.DEVICES.get(testEnv.DEVICES.idFromName(who.hex));
}

export async function metricsText(): Promise<string> {
  const res = await worker.fetch(new Request("http://relay.test/metrics", { headers: { authorization: "Bearer test-token" } }));
  return res.text();
}

export function metric(textBody: string, name: string): number {
  const m = new RegExp(`^birdsong_relay_${name} (\\d+)$`, "m").exec(textBody);
  return m ? Number(m[1]) : Number.NaN;
}

/** Polls until `f` returns true. */
export async function eventually(what: string, f: () => Promise<boolean> | boolean, timeoutMs = 8000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!(await f())) {
    if (Date.now() > deadline) throw new Error(`timed out: ${what}`);
    await new Promise((r) => setTimeout(r, 50));
  }
}
