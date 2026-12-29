// One object per WebSocket connection (`SESSIONS.newUniqueId()`): the login and
// the per-connection loop of `crates/relay/src/server.rs` (`login`, `Session`).
//
// The socket uses the WebSocket Hibernation API: between messages the object can
// be evicted from memory and the socket stays open. Everything the loop needs is
// in the socket's attachment. The client's `{"t":"ping"}` is answered by the
// runtime (`setWebSocketAutoResponse`) without waking the object.

import { DurableObject } from "cloudflare:workers";

import { type Env, loadConfig } from "./config";
import { deviceIdFromKey, randomBytes, sha256, verifyEd25519 } from "./crypto";
import type { StoreResult } from "./device";
import { type Bucket, RateLimit } from "./limits";
import { LocalMetrics, scheduleAlarm } from "./metrics";
import {
  authMessage,
  b64decode,
  b64encode,
  challengeMsg,
  type ClientMsg,
  type ErrorCode,
  errorMsg,
  fromHex,
  joinDelivery,
  KIND_PAIR_REQUEST,
  parseClientMsg,
  parseFrameHeader,
  PING,
  PONG,
  RELAY_PROTOCOL,
  readyMsg,
  toHex,
} from "./proto";

export const LOGIN_TIMEOUT_MS = 15_000;
export const IDLE_TIMEOUT_MS = 120_000;
/** Frames sent per mailbox read. */
export const DELIVERY_CHUNK = 32;
/** Unacknowledged frames in flight per connection. */
export const DELIVERY_WINDOW = 64;
/** Messages up to this much over the frame limit get `too_large`; bigger ones close the connection. */
export const MESSAGE_SLACK = 64 * 1024;

interface Attachment {
  phase: "login" | "ready" | "closed";
  ip: string;
  nonce: string;
  device?: string;
  /** Highest delivery id sent on this connection. */
  sentUpTo: number;
  inFlight: number;
  /** Milliseconds. */
  lastHeard: number;
  ended?: boolean;
}

const enc = new TextEncoder();

export class Session extends DurableObject<Env> {
  private readonly metrics: LocalMetrics;
  private chain: Promise<unknown> = Promise.resolve();
  private ended = false;
  // Per-device rate limits. In memory: the object only leaves memory after it has
  // been idle long enough for both buckets to be full again.
  private frameBucket: Bucket | undefined;
  private byteBucket: Bucket | undefined;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.metrics = new LocalMetrics(ctx, env);
    const ws = ctx.getWebSockets()[0];
    if (ws && (ws.deserializeAttachment() as Attachment | null)?.phase === "ready") this.autoPong();
  }

  private autoPong(): void {
    this.ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair(PING, PONG));
  }

  /** Runs `fn` after everything queued before it: one message at a time, like the Rust loop. */
  private run<T>(fn: () => Promise<T>): Promise<T> {
    const p = this.chain.then(fn);
    this.chain = p.catch(() => {});
    return p;
  }

  private get sid(): string {
    return this.ctx.id.toString();
  }

  private socket(): WebSocket | undefined {
    return this.ctx.getWebSockets()[0];
  }

  private att(ws: WebSocket): Attachment {
    return ws.deserializeAttachment() as Attachment;
  }

  private save(ws: WebSocket, a: Attachment): void {
    try {
      ws.serializeAttachment(a);
    } catch {
      // The socket is gone.
    }
  }

  private device(id: string) {
    return this.env.DEVICES.get(this.env.DEVICES.idFromName(id));
  }

  // ---- connect ---------------------------------------------------------------------

  /** The WebSocket upgrade, forwarded by the Worker after the per-IP checks. */
  async fetch(request: Request): Promise<Response> {
    const ip = request.headers.get("x-birdsong-ip") ?? "unknown";
    const pair = new WebSocketPair();
    const [client, server] = [pair[0], pair[1]];
    this.ctx.acceptWebSocket(server);
    const nonce = randomBytes(32);
    const now = Date.now();
    server.serializeAttachment({ phase: "login", ip, nonce: b64encode(nonce), sentUpTo: 0, inFlight: 0, lastHeard: now } satisfies Attachment);
    server.send(challengeMsg(nonce));
    this.metrics.add("connections_total");
    this.metrics.add("sessions", 1);
    this.ctx.storage.kv.put("login_deadline", now + LOGIN_TIMEOUT_MS);
    await this.reschedule();
    return new Response(null, { status: 101, webSocket: client });
  }

  // ---- WebSocket events --------------------------------------------------------------

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    await this.run(async () => {
      try {
        await this.onMessage(ws, message);
      } catch (e) {
        console.error(`session error: ${e instanceof Error ? e.message : "error"}`);
        await this.close(ws);
      }
    });
  }

  async webSocketClose(ws: WebSocket): Promise<void> {
    await this.run(() => this.end(ws));
  }

  async webSocketError(ws: WebSocket): Promise<void> {
    await this.run(() => this.end(ws));
  }

  private async onMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    const a = this.att(ws);
    if (!a || a.phase === "closed") return;
    const cfg = loadConfig(this.env);
    const size = typeof message === "string" ? enc.encode(message).byteLength : message.byteLength;
    if (size > cfg.maxFrameBytes + MESSAGE_SLACK) {
      // The Rust relay's WebSocket refuses messages this big and drops the connection.
      if (a.phase === "login") this.metrics.add("login_failures_total");
      a.phase = "closed";
      this.save(ws, a);
      await this.close(ws, 1009, "message too big");
      return;
    }
    a.lastHeard = Date.now();
    if (a.phase === "login") {
      await this.login(ws, a, message);
    } else if (typeof message === "string") {
      await this.onText(ws, a, message);
    } else {
      await this.onFrame(ws, a, new Uint8Array(message));
    }
    if ((a.phase as Attachment["phase"]) !== "closed") this.save(ws, a);
  }

  // ---- login -------------------------------------------------------------------------

  private async login(ws: WebSocket, a: Attachment, message: string | ArrayBuffer): Promise<void> {
    const fail = async (reply?: string) => {
      if (reply) ws.send(reply);
      this.metrics.add("login_failures_total");
      a.phase = "closed";
      this.save(ws, a);
      await this.close(ws);
    };
    const authFailed = (m: string) => errorMsg("auth_failed", m);
    if (typeof message !== "string") return fail();
    const msg = parseClientMsg(message);
    if (!msg || msg.t !== "auth") return fail(authFailed("expected auth"));
    if (msg.proto !== RELAY_PROTOCOL) return fail(errorMsg("unsupported_version", "unsupported relay protocol"));
    if (toHex(await deviceIdFromKey(msg.publicKey)) !== msg.device) return fail(authFailed("device id does not match key"));
    const nonce = b64decode(a.nonce) ?? new Uint8Array();
    if (!(await verifyEd25519(msg.publicKey, authMessage(nonce, fromHex(msg.device)!), msg.signature))) {
      return fail(authFailed("bad signature"));
    }
    const device = this.device(msg.device);
    const key = toHex(msg.publicKey);
    const now = Math.floor(Date.now() / 1000);
    let r;
    try {
      r = await device.login(msg.device, key, now, this.sid, false);
      if (r.status === "unknown") {
        const ok = await this.env.LIMITERS.get(this.env.LIMITERS.idFromName(a.ip)).register();
        if (!ok) {
          this.metrics.add("registrations_refused_total");
          return fail(errorMsg("rate_limited", "too many new devices from this address"));
        }
        this.metrics.add("registrations_total");
        r = await device.login(msg.device, key, now, this.sid, true);
      }
    } catch (e) {
      console.warn(`login refused: ${e instanceof Error ? e.message : "error"}`);
      return fail(authFailed("login refused"));
    }
    if (r.status !== "ok") return fail(authFailed("login refused"));
    this.metrics.add("logins_total");
    a.phase = "ready";
    a.device = msg.device;
    this.ctx.storage.kv.delete("login_deadline");
    await this.reschedule();
    this.autoPong();
    ws.send(readyMsg(r.queued));
    await this.deliver(ws, a);
  }

  // ---- after login ---------------------------------------------------------------------

  /** Sends waiting frames, up to the in-flight window. */
  private async deliver(ws: WebSocket, a: Attachment): Promise<void> {
    if (a.phase !== "ready" || !a.device) return;
    const device = this.device(a.device);
    while (a.inFlight < DELIVERY_WINDOW) {
      const room = Math.min(DELIVERY_WINDOW - a.inFlight, DELIVERY_CHUNK);
      let frames;
      try {
        frames = await device.fetchFrames(a.sentUpTo, room, Math.floor(Date.now() / 1000));
      } catch (e) {
        // As in the Rust relay, a mailbox read error ends the session; the client reconnects.
        console.error(`mailbox read failed: ${e instanceof Error ? e.message : "error"}`);
        a.phase = "closed";
        this.save(ws, a);
        await this.close(ws);
        return;
      }
      if (frames.length === 0) break;
      for (const f of frames) {
        ws.send(joinDelivery(f.id, f.frame));
        a.sentUpTo = Math.max(a.sentUpTo, f.id);
        a.inFlight += 1;
        this.metrics.add("frames_out_total");
      }
    }
    this.save(ws, a);
    await this.reschedule();
  }

  private async replyError(ws: WebSocket, code: ErrorCode, message: string, to?: string | null): Promise<void> {
    switch (code) {
      case "rate_limited":
        this.metrics.add("rejected_rate_limited_total");
        break;
      case "not_authorized":
        this.metrics.add("rejected_unauthorized_total");
        break;
      case "too_large":
        this.metrics.add("rejected_too_large_total");
        break;
      case "bad_request":
        this.metrics.add("rejected_bad_request_total");
        break;
      default:
        break;
    }
    ws.send(errorMsg(code, message, to));
    await this.reschedule();
  }

  private internal(ws: WebSocket, e: unknown): Promise<void> {
    console.error(`relay storage error: ${e instanceof Error ? e.message : "error"}`);
    return this.replyError(ws, "internal", "internal error");
  }

  private async onText(ws: WebSocket, a: Attachment, text: string): Promise<void> {
    const msg: ClientMsg | null = parseClientMsg(text);
    if (!msg) return this.replyError(ws, "bad_request", "unreadable message");
    const self = a.device!;
    const device = this.device(self);
    const now = Math.floor(Date.now() / 1000);
    switch (msg.t) {
      case "ack": {
        if (msg.ids.length > DELIVERY_WINDOW * 4) return this.replyError(ws, "bad_request", "too many ids in one ack");
        this.metrics.add("frames_acked_total", msg.ids.length);
        try {
          await device.ack(msg.ids);
        } catch (e) {
          console.error(`ack failed: ${e instanceof Error ? e.message : "error"}`);
        }
        a.inFlight = Math.max(0, a.inFlight - msg.ids.length);
        return this.deliver(ws, a);
      }
      case "grant":
        try {
          if (!(await device.grant(self, msg.peer, now))) {
            return this.replyError(ws, "not_authorized", "no pair request from that device", msg.peer);
          }
        } catch (e) {
          return this.internal(ws, e);
        }
        return;
      case "revoke":
        try {
          await device.revoke(self, msg.peer);
        } catch (e) {
          return this.internal(ws, e);
        }
        return;
      case "pair_open": {
        const expiresAt = Math.min(msg.expiresAt, Number.MAX_SAFE_INTEGER);
        try {
          if ((await device.openSlot(self, toHex(msg.tokenHash), expiresAt, now)) === "too_many") {
            return this.replyError(ws, "quota_exceeded", "too many open pairing codes");
          }
        } catch (e) {
          return this.internal(ws, e);
        }
        return;
      }
      case "pair_post":
        return this.onPairPost(ws, self, msg.token, msg.frame, now);
      case "push_token": {
        const token = msg.token !== null && msg.token.length <= 256 && /^[A-Za-z0-9]*$/.test(msg.token) ? msg.token : null;
        try {
          await device.setPushToken(token);
        } catch (e) {
          return this.internal(ws, e);
        }
        return;
      }
      case "ping":
        ws.send(PONG);
        return;
      case "auth":
        return this.replyError(ws, "bad_request", "already logged in");
    }
  }

  private rateOk(bytes: number): boolean {
    const cfg = loadConfig(this.env);
    const now = Date.now();
    const frames = new RateLimit(cfg.framesPerSecond, cfg.framesPerSecond * 10).check(this.frameBucket, 1, now);
    this.frameBucket = frames.bucket;
    if (!frames.ok) return false;
    const b = new RateLimit(cfg.bytesPerSecond, cfg.bytesPerSecond * 4).check(this.byteBucket, bytes, now);
    this.byteBucket = b.bucket;
    return b.ok;
  }

  private async onPairPost(ws: WebSocket, self: string, token: Uint8Array, frame: Uint8Array, now: number): Promise<void> {
    if (!this.rateOk(frame.byteLength)) return this.replyError(ws, "rate_limited", "slow down");
    const h = parseFrameHeader(frame);
    if (!h || h.kind !== KIND_PAIR_REQUEST || h.sender !== self) {
      return this.replyError(ws, "bad_request", "not a pair request from this device");
    }
    let result: StoreResult | null;
    try {
      const hash = toHex(await sha256(token));
      const slot = await this.env.SLOTS.get(this.env.SLOTS.idFromName(hash)).use(now);
      if (!slot) return this.replyError(ws, "not_authorized", "unknown or expired pairing code");
      const matches = slot.owner === h.recipient;
      result = await this.device(slot.owner).pairPost(self, slot.expiresAt, matches ? frame : null, now);
      if (!matches) return this.replyError(ws, "not_authorized", "unknown or expired pairing code");
    } catch (e) {
      return this.internal(ws, e);
    }
    return this.stored(ws, result, h.recipient);
  }

  private async onFrame(ws: WebSocket, a: Attachment, frame: Uint8Array): Promise<void> {
    const cfg = loadConfig(this.env);
    if (frame.byteLength > cfg.maxFrameBytes) return this.replyError(ws, "too_large", "frame too large");
    if (!this.rateOk(frame.byteLength)) return this.replyError(ws, "rate_limited", "slow down");
    const h = parseFrameHeader(frame);
    if (!h) return this.replyError(ws, "bad_request", "malformed frame");
    if (h.sender !== a.device || h.kind === KIND_PAIR_REQUEST) {
      return this.replyError(ws, "bad_request", "frame sender must be this device");
    }
    let result: StoreResult;
    try {
      result = await this.device(h.recipient).enqueue(a.device, frame, Math.floor(Date.now() / 1000));
    } catch (e) {
      return this.internal(ws, e);
    }
    if (result === "not_authorized") {
      return this.replyError(ws, "not_authorized", "not paired with that device", h.recipient);
    }
    return this.stored(ws, result, h.recipient);
  }

  private stored(ws: WebSocket, r: StoreResult | null, recipient: string): Promise<void> | void {
    if (r === "quota") return this.replyError(ws, "quota_exceeded", "recipient's mailbox is full", recipient);
    if (r === "store_full") return this.replyError(ws, "quota_exceeded", "relay storage is full; try later", recipient);
  }

  // ---- calls from Device and Limiter objects ---------------------------------------------

  /**
   * Frames wait for this session's device. Returns whether the session is alive. A
   * session that has heard nothing from its client for 120 s (pings included) is
   * closed here, like the Rust relay's idle timeout, so the device gets a wake push.
   */
  async wake(): Promise<{ alive: boolean }> {
    const ws = this.socket();
    if (!ws) return { alive: false };
    const a = this.att(ws);
    if (!a || a.phase !== "ready" || this.ended || a.ended) return { alive: false };
    const pinged = this.ctx.getWebSocketAutoResponseTimestamp(ws)?.getTime() ?? 0;
    if (Date.now() - Math.max(a.lastHeard, pinged) > IDLE_TIMEOUT_MS) {
      await this.run(async () => {
        a.phase = "closed";
        this.save(ws, a);
        await this.close(ws);
      });
      return { alive: false };
    }
    void this.run(async () => {
      const ws2 = this.socket();
      if (ws2) await this.deliver(ws2, this.att(ws2));
    });
    return { alive: true };
  }

  /** A newer login of the same device replaced this session. */
  async kick(): Promise<void> {
    await this.run(async () => {
      const ws = this.socket();
      if (!ws) return;
      const a = this.att(ws);
      a.phase = "closed";
      this.save(ws, a);
      await this.close(ws, 1000, "replaced by a newer login");
    });
  }

  alive(): boolean {
    const ws = this.socket();
    return !!ws && !this.ended && !this.att(ws)?.ended;
  }

  // ---- the end -------------------------------------------------------------------------

  private async close(ws: WebSocket, code?: number, reason?: string): Promise<void> {
    try {
      if (code === undefined) ws.close();
      else ws.close(code, reason);
    } catch {
      // Already closed.
    }
    await this.end(ws);
  }

  /** Releases the session's slot, tells the device object, sends metrics, deletes storage. */
  private async end(ws: WebSocket): Promise<void> {
    const a = this.att(ws);
    if (this.ended || !a || a.ended) return;
    this.ended = true;
    // A client that leaves before logging in failed its login, as in the Rust relay.
    if (a.phase === "login") this.metrics.add("login_failures_total");
    a.phase = "closed";
    a.ended = true;
    this.save(ws, a);
    this.metrics.add("sessions", -1);
    this.ctx.storage.kv.delete("login_deadline");
    const tasks: Promise<unknown>[] = [this.env.LIMITERS.get(this.env.LIMITERS.idFromName(a.ip)).release(this.sid)];
    if (a.device) tasks.push(this.device(a.device).sessionEnded(this.sid));
    await Promise.allSettled(tasks);
    await this.cleanUp();
  }

  /** Deletes the object's storage once its metric changes are sent. */
  private async cleanUp(): Promise<void> {
    try {
      await this.metrics.flush();
    } catch {
      await this.reschedule();
      return;
    }
    await this.ctx.storage.deleteAlarm();
    await this.ctx.storage.deleteAll();
    this.metrics.reset();
  }

  private async reschedule(): Promise<void> {
    if (this.ended) {
      await scheduleAlarm(this.ctx, [this.metrics.dueAt()]);
      return;
    }
    await scheduleAlarm(this.ctx, [this.metrics.dueAt(), this.ctx.storage.kv.get<number>("login_deadline")]);
  }

  async alarm(): Promise<void> {
    await this.run(async () => {
      const ws = this.socket();
      const deadline = this.ctx.storage.kv.get<number>("login_deadline");
      if (ws && deadline !== undefined && Date.now() >= deadline) {
        const a = this.att(ws);
        if (a.phase === "login") {
          // Login timed out.
          await this.close(ws);
          return;
        }
      }
      const a = ws ? this.att(ws) : null;
      if (!ws || this.ended || a?.ended) {
        await this.cleanUp();
        return;
      }
      if (this.metrics.pending()) await this.metrics.flush().catch(() => {});
      await this.reschedule();
    });
  }
}
