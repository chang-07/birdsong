// One object per device id (`DEVICES.idFromName(hex id)`): the device's public
// key, its grants, the pairing slots it opened and pair requests posted to them,
// its push token and its mailbox. This is the Rust relay's `db.rs`, split by
// device. The mailbox's 30-day TTL, trailing wake pushes, idle-device forgetting
// and metric flushes share the object's one alarm.
//
// The device's WebSocket lives in a `Session` object (the relay only learns the
// device id after the login on that socket). `session` below names it.

import { DurableObject } from "cloudflare:workers";

import { relayTokens, sendWake } from "./apns";
import { type Env, loadConfig } from "./config";
import { LocalMetrics, metricsStub, scheduleAlarm } from "./metrics";

/** How many slots one device may have open at once. */
export const MAX_SLOTS_PER_OWNER = 8;
/** The longest a slot stays open, whatever the hub asks for. */
export const MAX_SLOT_SECS = 3600;
/** Largest total of frame bytes returned by one `fetchFrames` call. */
const FETCH_MAX_BYTES = 8 * 1024 * 1024;
/** How long the relay-wide store total may be reused before it is asked again. */
const STORE_TOTAL_MAX_AGE_MS = 30_000;

export type StoreResult = "ok" | "not_authorized" | "quota" | "store_full";

export type LoginResult = { status: "ok"; queued: number; registered: boolean } | { status: "unknown" } | { status: "mismatch" };

interface DeviceRecord {
  id: string;
  publicKey: string;
  createdAt: number;
  lastSeen: number;
}

interface WakeState {
  /** Milliseconds of the last push. */
  last: number;
  pending: boolean;
}

const SCHEMA = `
CREATE TABLE IF NOT EXISTS grants (peer TEXT PRIMARY KEY, created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS slots (token_hash TEXT PRIMARY KEY, expires_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS pair_posts (sender TEXT PRIMARY KEY, expires_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS mailbox (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  sender TEXT NOT NULL,
  frame BLOB NOT NULL,
  size INTEGER NOT NULL,
  expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_mailbox_expiry ON mailbox(expires_at);
CREATE INDEX IF NOT EXISTS idx_mailbox_sender ON mailbox(sender);
`;

function toArrayBuffer(b: Uint8Array): ArrayBuffer {
  return b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength) as ArrayBuffer;
}

export class Device extends DurableObject<Env> {
  private readonly metrics: LocalMetrics;
  private readonly sql: SqlStorage;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.sql = ctx.storage.sql;
    this.metrics = new LocalMetrics(ctx, env);
  }

  // ---- storage helpers -------------------------------------------------------

  /** Tables are created on the first write: an id that is only asked about stores nothing. */
  private schema(): void {
    if (this.ctx.storage.kv.get("schema") === 1) return;
    this.sql.exec(SCHEMA);
    this.ctx.storage.kv.put("schema", 1);
  }

  private has(): boolean {
    return this.ctx.storage.kv.get("schema") === 1;
  }

  private count(sql: string, ...args: (string | number)[]): number {
    if (!this.has()) return 0;
    return this.sql.exec<{ c: number }>(sql, ...args).one().c;
  }

  private get record(): DeviceRecord | undefined {
    return this.ctx.storage.kv.get<DeviceRecord>("device");
  }

  private authorized(peer: string): boolean {
    return this.count("SELECT COUNT(*) AS c FROM grants WHERE peer = ?", peer) > 0;
  }

  private peer(id: string) {
    return this.env.DEVICES.get(this.env.DEVICES.idFromName(id));
  }

  private sessionStub(sid: string) {
    return this.env.SESSIONS.get(this.env.SESSIONS.idFromString(sid));
  }

  /** Deletes rows and keeps the mailbox gauges in step. Returns rows deleted. */
  private deleteFrames(where: string, ...args: (string | number)[]): number {
    if (!this.has()) return 0;
    const rows = this.sql.exec<{ size: number }>(`DELETE FROM mailbox WHERE ${where} RETURNING size`, ...args).toArray();
    if (rows.length > 0) {
      this.metrics.add("mailbox_frames", -rows.length);
      this.metrics.add("mailbox_bytes", -rows.reduce((n, r) => n + r.size, 0));
    }
    return rows.length;
  }

  // ---- login and sessions -----------------------------------------------------

  /**
   * Registers the device on first login (only with `allowRegister`), or checks its
   * key on later ones. Makes `sid` the device's session; an older session is closed.
   */
  async login(id: string, publicKey: string, now: number, sid: string, allowRegister: boolean): Promise<LoginResult> {
    const rec = this.record;
    let registered = false;
    if (!rec) {
      if (!allowRegister) return { status: "unknown" };
      this.schema();
      this.ctx.storage.kv.put<DeviceRecord>("device", { id, publicKey, createdAt: now, lastSeen: now });
      this.metrics.add("devices", 1);
      registered = true;
    } else if (rec.publicKey !== publicKey) {
      return { status: "mismatch" };
    } else {
      this.schema();
      rec.lastSeen = now;
      this.ctx.storage.kv.put("device", rec);
    }
    const old = this.ctx.storage.kv.get<string>("session");
    this.ctx.storage.kv.put("session", sid);
    // Online: drop any trailing wake push and start fresh next time.
    this.ctx.storage.kv.delete("wake");
    if (old && old !== sid) {
      // A newer login replaces the older connection.
      this.ctx.waitUntil(this.sessionStub(old).kick().catch(() => {}));
    }
    const queued = this.queued();
    await this.reschedule();
    return { status: "ok", queued, registered };
  }

  /** The session closed. */
  sessionEnded(sid: string): void {
    if (this.ctx.storage.kv.get("session") === sid) this.ctx.storage.kv.delete("session");
  }

  queued(): number {
    return this.count("SELECT COUNT(*) AS c FROM mailbox");
  }

  /** Frames with delivery id above `after`, oldest first, not expired. */
  fetchFrames(after: number, limit: number, now: number): { id: number; frame: Uint8Array }[] {
    if (!this.has()) return [];
    const out: { id: number; frame: Uint8Array }[] = [];
    let bytes = 0;
    const rows = this.sql.exec<{ id: number; frame: ArrayBuffer }>(
      "SELECT id, frame FROM mailbox WHERE id > ? AND expires_at >= ? ORDER BY id LIMIT ?",
      after,
      now,
      limit,
    );
    for (const r of rows) {
      if (out.length > 0 && bytes + r.frame.byteLength > FETCH_MAX_BYTES) break;
      bytes += r.frame.byteLength;
      out.push({ id: r.id, frame: new Uint8Array(r.frame) });
    }
    return out;
  }

  /** Deletes delivered frames. */
  async ack(ids: number[]): Promise<void> {
    if (!this.has() || ids.length === 0) return;
    this.ctx.storage.transactionSync(() => {
      for (const id of ids) this.deleteFrames("id = ?", id);
    });
    await this.reschedule();
  }

  async setPushToken(token: string | null): Promise<void> {
    if (!this.record) return;
    if (token === null) this.ctx.storage.kv.delete("push_token");
    else this.ctx.storage.kv.put("push_token", token);
  }

  // ---- grants and pairing -------------------------------------------------------

  /**
   * `self` allows `peer`. Only possible when the link already exists or `peer`
   * recently posted a pair request to one of this device's slots.
   */
  async grant(self: string, peer: string, now: number): Promise<boolean> {
    if (!this.authorized(peer)) {
      const posted = this.count("SELECT COUNT(*) AS c FROM pair_posts WHERE sender = ? AND expires_at >= ?", peer, now) > 0;
      if (!posted) return false;
      this.schema();
      this.sql.exec("INSERT OR IGNORE INTO grants (peer, created_at) VALUES (?, ?)", peer, now);
      this.sql.exec("DELETE FROM pair_posts WHERE sender = ?", peer);
      await this.reschedule();
    }
    // Grants are kept on both sides. Repeating it heals a side that missed it.
    await this.peer(peer).addGrant(self, now);
    return true;
  }

  async addGrant(peer: string, now: number): Promise<void> {
    this.schema();
    this.sql.exec("INSERT OR IGNORE INTO grants (peer, created_at) VALUES (?, ?)", peer, now);
    await this.reschedule();
  }

  async removeGrant(peer: string): Promise<void> {
    if (!this.has()) return;
    this.sql.exec("DELETE FROM grants WHERE peer = ?", peer);
    await this.reschedule();
  }

  /** Removes the link and deletes frames waiting for this device from `peer`. */
  async revoke(self: string, peer: string): Promise<void> {
    if (this.has()) {
      this.sql.exec("DELETE FROM grants WHERE peer = ?", peer);
      this.deleteFrames("sender = ?", peer);
      await this.reschedule();
    }
    await this.peer(peer).removeGrant(self);
  }

  /** Opens a pairing slot owned by this device. */
  async openSlot(self: string, tokenHash: string, expiresAt: number, now: number): Promise<"ok" | "too_many"> {
    const open = this.count("SELECT COUNT(*) AS c FROM slots WHERE expires_at >= ?", now);
    if (open >= MAX_SLOTS_PER_OWNER) return "too_many";
    const at = Math.min(expiresAt, now + MAX_SLOT_SECS);
    await this.env.SLOTS.get(this.env.SLOTS.idFromName(tokenHash)).open(self, at);
    this.schema();
    this.sql.exec("INSERT OR REPLACE INTO slots (token_hash, expires_at) VALUES (?, ?)", tokenHash, at);
    await this.reschedule();
    return "ok";
  }

  /**
   * `sender` spent a use of one of this device's slots: it may now be granted.
   * `frame` (its pair request) is stored when the request was addressed here.
   */
  async pairPost(sender: string, slotExpiresAt: number, frame: Uint8Array | null, now: number): Promise<StoreResult | null> {
    this.schema();
    this.sql.exec("INSERT OR REPLACE INTO pair_posts (sender, expires_at) VALUES (?, ?)", sender, slotExpiresAt);
    if (!frame) {
      await this.reschedule();
      return null;
    }
    return this.store(sender, frame, now);
  }

  /** A data or pair-accept frame from `sender`, which must be paired with this device. */
  async enqueue(sender: string, frame: Uint8Array, now: number): Promise<StoreResult> {
    if (!this.authorized(sender)) return "not_authorized";
    return this.store(sender, frame, now);
  }

  // ---- the mailbox ----------------------------------------------------------------

  private async storeTotal(): Promise<number> {
    const at = this.ctx.storage.kv.get<number>("store_total_at") ?? 0;
    if (Date.now() - at > STORE_TOTAL_MAX_AGE_MS) {
      try {
        const t = await metricsStub(this.env).totals();
        this.ctx.storage.kv.put("store_total", t.mailboxBytes);
        this.ctx.storage.kv.put("store_total_at", Date.now());
      } catch {
        // Use the last known total.
      }
    }
    return this.ctx.storage.kv.get<number>("store_total") ?? 0;
  }

  private async store(sender: string, frame: Uint8Array, now: number): Promise<StoreResult> {
    const cfg = loadConfig(this.env);
    const len = frame.byteLength;
    if ((await this.storeTotal()) + len > cfg.storeMaxBytes) {
      this.metrics.add("rejected_store_full_total");
      console.warn("store limit reached: refusing frames");
      await this.reschedule();
      return "store_full";
    }
    this.schema();
    const { c, b } = this.sql.exec<{ c: number; b: number }>("SELECT COUNT(*) AS c, COALESCE(SUM(size), 0) AS b FROM mailbox").one();
    if (c >= cfg.mailboxMaxFrames || b + len > cfg.mailboxMaxBytes) {
      this.metrics.add("rejected_quota_total");
      await this.reschedule();
      return "quota";
    }
    this.sql.exec(
      "INSERT INTO mailbox (sender, frame, size, expires_at) VALUES (?, ?, ?, ?)",
      sender,
      toArrayBuffer(frame),
      len,
      now + cfg.frameTtlSecs,
    );
    // Our own frames count towards the cached total until the next refresh.
    this.ctx.storage.kv.put("store_total", (this.ctx.storage.kv.get<number>("store_total") ?? 0) + len);
    this.metrics.add("frames_in_total");
    this.metrics.add("frame_bytes_in_total", len);
    this.metrics.add("mailbox_frames", 1);
    this.metrics.add("mailbox_bytes", len);
    await this.reschedule();
    this.ctx.waitUntil(this.notify());
    return "ok";
  }

  // ---- delivery and wake pushes -------------------------------------------------------

  /** Whether the device's session is still there (it is told that frames wait). */
  private async online(): Promise<boolean> {
    const sid = this.ctx.storage.kv.get<string>("session");
    if (!sid) return false;
    let alive = false;
    try {
      alive = (await this.sessionStub(sid).wake()).alive;
    } catch {
      alive = false;
    }
    if (!alive) this.sessionEnded(sid);
    return alive;
  }

  /** A frame was stored: tell the session, or ask for a wake push. */
  private async notify(): Promise<void> {
    if (await this.online()) return;
    const now = Date.now();
    const interval = loadConfig(this.env).wakeIntervalSecs * 1000;
    const w = this.ctx.storage.kv.get<WakeState>("wake");
    if (!w || (!w.pending && now >= w.last + interval)) {
      this.ctx.storage.kv.put<WakeState>("wake", { last: now, pending: false });
      await this.fireWake();
    } else if (w.pending) {
      this.metrics.add("pushes_coalesced_total");
    } else {
      w.pending = true;
      this.ctx.storage.kv.put("wake", w);
      this.metrics.add("pushes_coalesced_total");
    }
    await this.reschedule();
  }

  /** One wake push, if the device is still offline, frames still wait and it has a token. */
  private async fireWake(): Promise<void> {
    if (await this.online()) return;
    if (this.queued() === 0) return;
    const token = this.ctx.storage.kv.get<string>("push_token");
    if (!token) return;
    const apns = loadConfig(this.env).apns;
    if (!apns) {
      // No APNs key: like the Rust relay's no-op notifier, the "push" succeeds.
      this.metrics.add("pushes_sent_total");
      return;
    }
    const r = await sendWake(apns, token, relayTokens(this.env));
    if (r.ok) {
      this.metrics.add("pushes_sent_total");
    } else if (r.unregistered) {
      this.metrics.add("push_tokens_dropped_total");
      // Only if the phone has not registered a new token meanwhile.
      if (this.ctx.storage.kv.get("push_token") === token) this.ctx.storage.kv.delete("push_token");
    } else {
      this.metrics.add("pushes_failed_total");
      console.warn(`wake push failed: ${r.message}`);
    }
    await this.reschedule();
  }

  // ---- the alarm ----------------------------------------------------------------------

  private async reschedule(): Promise<void> {
    const times: (number | null)[] = [this.metrics.dueAt()];
    const w = this.ctx.storage.kv.get<WakeState>("wake");
    if (w?.pending) times.push(w.last + loadConfig(this.env).wakeIntervalSecs * 1000);
    if (this.has()) {
      const { m } = this.sql
        .exec<{ m: number | null }>(
          `SELECT MIN(m) AS m FROM (
             SELECT MIN(expires_at) AS m FROM mailbox
             UNION ALL SELECT MIN(expires_at) FROM pair_posts
             UNION ALL SELECT MIN(expires_at) FROM slots)`,
        )
        .one();
      if (m !== null) times.push((m + 1) * 1000);
      const rec = this.record;
      if (rec && this.idleCandidate()) times.push((rec.lastSeen + loadConfig(this.env).idleDeviceSecs + 1) * 1000);
    }
    await scheduleAlarm(this.ctx, times);
  }

  private idleCandidate(): boolean {
    return this.count("SELECT COUNT(*) AS c FROM grants") === 0 && this.queued() === 0;
  }

  async alarm(): Promise<void> {
    const nowMs = Date.now();
    const now = Math.floor(nowMs / 1000);
    const cfg = loadConfig(this.env);
    if (this.has()) {
      // Expired frames, slots and pair posts.
      const swept = this.deleteFrames("expires_at < ?", now);
      if (swept > 0) {
        this.metrics.add("swept_frames_total", swept);
        console.log(`swept ${swept} expired frames`);
      }
      this.sql.exec("DELETE FROM slots WHERE expires_at < ?", now);
      this.sql.exec("DELETE FROM pair_posts WHERE expires_at < ?", now);
    }
    // A trailing wake push is due.
    const w = this.ctx.storage.kv.get<WakeState>("wake");
    if (w?.pending && nowMs >= w.last + cfg.wakeIntervalSecs * 1000) {
      this.ctx.storage.kv.put<WakeState>("wake", { last: nowMs, pending: false });
      await this.fireWake();
    }
    // Idle devices with no grants and no frames are forgotten.
    const rec = this.record;
    if (rec && this.idleCandidate() && rec.lastSeen < now - cfg.idleDeviceSecs) {
      // Send waiting metric changes first: deleteAll drops them. On failure, the
      // next alarm tries again.
      try {
        await this.metrics.flush();
        await metricsStub(this.env).add({ devices: -1 });
        await this.ctx.storage.deleteAlarm();
        await this.ctx.storage.deleteAll();
        this.metrics.reset();
        return;
      } catch (e) {
        console.warn(`could not forget an idle device: ${e instanceof Error ? e.message : "error"}`);
        await this.ctx.storage.setAlarm(Date.now() + 60_000);
        return;
      }
    }
    if (this.metrics.pending()) {
      const t = await this.metrics.flush().catch(() => null);
      if (t) {
        this.ctx.storage.kv.put("store_total", t.mailboxBytes);
        this.ctx.storage.kv.put("store_total_at", Date.now());
      }
    }
    await this.reschedule();
  }
}
