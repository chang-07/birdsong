// Per-IP limits, one object per client address: the connect rate, the number of
// open sessions, and the rate of new device registrations. The Rust relay keeps
// these in process memory (`ip_limit`, `sessions_per_ip`, `registration_limit`).

import { DurableObject } from "cloudflare:workers";

import { type Env, loadConfig } from "./config";
import { type Bucket, RateLimit } from "./limits";
import { LocalMetrics, scheduleAlarm } from "./metrics";

export type Admission = "ok" | "rate_limited" | "full";

export class Limiter extends DurableObject<Env> {
  private readonly metrics: LocalMetrics;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.metrics = new LocalMetrics(ctx, env);
    this.init();
  }

  private init(): void {
    this.metrics.reset();
    this.ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS sessions (sid TEXT PRIMARY KEY, opened_at INTEGER NOT NULL)");
  }

  private limits() {
    const c = loadConfig(this.env);
    return {
      connect: new RateLimit(c.connectsPerMinute / 60, Math.max(1, c.connectsPerMinute)),
      register: new RateLimit(c.registrationsPerHour / 3600, Math.max(1, c.registrationsPerHour)),
      maxSessions: c.maxConnectionsPerIp,
    };
  }

  private take(name: "connect" | "register", limit: RateLimit, now: number): boolean {
    const key = `bucket:${name}`;
    const r = limit.check(this.ctx.storage.kv.get<Bucket>(key), 1, now);
    this.ctx.storage.kv.put(key, r.bucket);
    return r.ok;
  }

  private count(): number {
    return this.ctx.storage.sql.exec<{ c: number }>("SELECT COUNT(*) AS c FROM sessions").one().c;
  }

  /** A WebSocket upgrade from this address, for session `sid`. */
  async admit(sid: string): Promise<Admission> {
    const now = Date.now();
    const l = this.limits();
    if (!this.take("connect", l.connect, now)) {
      this.metrics.add("connections_refused_total");
      await this.reschedule();
      return "rate_limited";
    }
    if (this.count() >= l.maxSessions) await this.dropDeadSessions();
    if (this.count() >= l.maxSessions) {
      this.metrics.add("connections_refused_total");
      await this.reschedule();
      return "full";
    }
    this.ctx.storage.sql.exec("INSERT OR REPLACE INTO sessions (sid, opened_at) VALUES (?, ?)", sid, now);
    await this.reschedule();
    return "ok";
  }

  /** The session ended. */
  async release(sid: string): Promise<void> {
    this.ctx.storage.sql.exec("DELETE FROM sessions WHERE sid = ?", sid);
    await this.reschedule();
  }

  /** A first login of a new device key from this address. */
  async register(): Promise<boolean> {
    const ok = this.take("register", this.limits().register, Date.now());
    await this.reschedule();
    return ok;
  }

  /**
   * At the cap, asks each recorded session whether it still has its socket, and
   * forgets the ones that do not (a session object that was reset without running
   * its close handler).
   */
  private async dropDeadSessions(): Promise<void> {
    const rows = this.ctx.storage.sql.exec<{ sid: string }>("SELECT sid FROM sessions").toArray();
    await Promise.all(
      rows.map(async ({ sid }) => {
        let alive = true;
        try {
          alive = await this.env.SESSIONS.get(this.env.SESSIONS.idFromString(sid)).alive();
        } catch {
          // Unknown: keep it.
        }
        if (!alive) this.ctx.storage.sql.exec("DELETE FROM sessions WHERE sid = ?", sid);
      }),
    );
  }

  private async reschedule(): Promise<void> {
    const l = this.limits();
    // With no open session, forget the address once its buckets are full again.
    const idle = this.count() === 0 ? Date.now() + Math.min(Math.max(l.connect.refillMs(), l.register.refillMs()), 86_400_000) : null;
    await scheduleAlarm(this.ctx, [this.metrics.dueAt(), idle]);
  }

  async alarm(): Promise<void> {
    if (this.metrics.pending()) await this.metrics.flush();
    if (this.count() === 0 && !this.metrics.pending()) {
      const l = this.limits();
      const last = Math.max(
        this.ctx.storage.kv.get<Bucket>("bucket:connect")?.last ?? 0,
        this.ctx.storage.kv.get<Bucket>("bucket:register")?.last ?? 0,
      );
      if (Date.now() - last >= Math.min(Math.max(l.connect.refillMs(), l.register.refillMs()), 86_400_000)) {
        await this.ctx.storage.deleteAlarm();
        await this.ctx.storage.deleteAll();
        this.init();
        return;
      }
    }
    await this.reschedule();
  }
}
