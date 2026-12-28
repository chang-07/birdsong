// Relay-wide counters in Prometheus text, as in `crates/relay/src/metrics.rs`: the
// same names, help texts and order. Only totals: no device ids, no IP addresses.
//
// On Workers the counting is spread over many Durable Objects. Each one adds its
// changes to a small local table in the same synchronous step as the change itself,
// and sends them to the `MetricsStore` object about once a second (see `LocalMetrics`).

import type { Env } from "./config";

export const COUNTERS: [string, string][] = [
  ["connections_total", "WebSocket upgrades accepted."],
  ["connections_refused_total", "Connections refused by connection caps or the per-IP connect rate."],
  ["logins_total", "Successful device logins."],
  ["login_failures_total", "Failed or timed-out logins."],
  ["registrations_total", "First logins of new device keys."],
  ["registrations_refused_total", "New device keys refused by the per-IP registration rate."],
  ["frames_in_total", "Frames accepted into a mailbox."],
  ["frame_bytes_in_total", "Bytes of frames accepted into a mailbox."],
  ["frames_out_total", "Frames sent to a connected device."],
  ["frames_acked_total", "Delivery ids acknowledged by devices."],
  ["rejected_rate_limited_total", "Frames refused by per-device rate limits."],
  ["rejected_quota_total", "Frames refused because a mailbox was full."],
  ["rejected_store_full_total", "Frames refused because the store limit was reached."],
  ["rejected_too_large_total", "Frames refused for size."],
  ["rejected_unauthorized_total", "Frames refused because the devices are not paired."],
  ["rejected_bad_request_total", "Malformed messages."],
  ["pushes_sent_total", "Wake pushes accepted by the push service."],
  ["pushes_failed_total", "Wake pushes that failed."],
  ["pushes_coalesced_total", "Wake requests folded into an earlier or later push."],
  ["push_tokens_dropped_total", "Push tokens deleted after the push service called them unregistered."],
  ["pending_refused_total", "TCP connections closed because too many were still in the handshake."],
  ["swept_frames_total", "Expired frames deleted by the sweeper."],
];

/** Gauges are kept as running sums of +/- changes. */
export const GAUGES: [string, string, string][] = [
  ["sessions", "sessions", "Device sessions open now."],
  ["pending_connections", "pending_connections", "TCP connections not yet a device session."],
  ["mailbox_frames", "mailbox_frames", "Frames waiting in all mailboxes."],
  ["mailbox_bytes", "mailbox_bytes", "Bytes waiting in all mailboxes."],
  ["devices", "devices", "Registered devices."],
];

export type MetricName =
  | (typeof COUNTERS)[number][0]
  | "sessions"
  | "mailbox_frames"
  | "mailbox_bytes"
  | "devices";

export function render(values: Map<string, number>): string {
  let out = "";
  for (const [name, help] of COUNTERS) {
    out += `# HELP birdsong_relay_${name} ${help}\n# TYPE birdsong_relay_${name} counter\n`;
    out += `birdsong_relay_${name} ${Math.max(0, values.get(name) ?? 0)}\n`;
  }
  for (const [name, key, help] of GAUGES) {
    out += `# HELP birdsong_relay_${name} ${help}\n# TYPE birdsong_relay_${name} gauge\n`;
    out += `birdsong_relay_${name} ${Math.max(0, values.get(key) ?? 0)}\n`;
  }
  return out;
}

/** How long changes may wait in a Durable Object before they are sent. */
export const FLUSH_MS = 1000;

export interface Totals {
  mailboxBytes: number;
}

/**
 * Metric changes waiting in one Durable Object. `add` is synchronous and durable
 * (SQLite in the object's own storage), so a change is never lost with an evicted
 * object. `flush` sends them to the `MetricsStore`.
 */
export class LocalMetrics {
  private readonly sql: SqlStorage;
  private flushing: Promise<Totals | null> | null = null;
  private ready = false;

  constructor(
    private readonly ctx: DurableObjectState,
    private readonly env: Env,
  ) {
    this.sql = ctx.storage.sql;
  }

  /**
   * The table is created on the first change, so an object that only answers
   * questions stores nothing. Call `reset` after `deleteAll`.
   */
  private init(): void {
    if (this.ready) return;
    this.sql.exec("CREATE TABLE IF NOT EXISTS _metrics (name TEXT PRIMARY KEY, n INTEGER NOT NULL)");
    this.ready = true;
  }

  reset(): void {
    this.ready = false;
  }

  add(name: MetricName, n = 1): void {
    if (n === 0) return;
    this.init();
    this.sql.exec("INSERT INTO _metrics (name, n) VALUES (?, ?) ON CONFLICT(name) DO UPDATE SET n = n + excluded.n", name, n);
    if (this.ctx.storage.kv.get<number>("_metrics_due") === undefined) {
      this.ctx.storage.kv.put("_metrics_due", Date.now() + FLUSH_MS);
    }
  }

  /** When the waiting changes should be sent, or `null` if none wait. */
  dueAt(): number | null {
    return this.ctx.storage.kv.get<number>("_metrics_due") ?? null;
  }

  pending(): boolean {
    return this.dueAt() !== null;
  }

  /** Sends waiting changes. Returns the store's totals, or `null` when nothing was sent. */
  flush(): Promise<Totals | null> {
    this.flushing ??= this.doFlush().finally(() => {
      this.flushing = null;
    });
    return this.flushing;
  }

  private async doFlush(): Promise<Totals | null> {
    if (!this.pending()) return null;
    this.init();
    const rows = this.sql.exec<{ name: string; n: number }>("SELECT name, n FROM _metrics WHERE n != 0").toArray();
    if (rows.length === 0) {
      this.ctx.storage.kv.delete("_metrics_due");
      this.sql.exec("DELETE FROM _metrics");
      return null;
    }
    const deltas: Record<string, number> = {};
    for (const r of rows) deltas[r.name] = r.n;
    let totals: Totals;
    try {
      totals = await metricsStub(this.env).add(deltas);
    } catch (e) {
      // Try again later, not in a loop.
      this.ctx.storage.kv.put("_metrics_due", Date.now() + 10 * FLUSH_MS);
      throw e;
    }
    // Subtract what was sent: changes made during the call stay for the next flush.
    for (const r of rows) this.sql.exec("UPDATE _metrics SET n = n - ? WHERE name = ?", r.n, r.name);
    this.sql.exec("DELETE FROM _metrics WHERE n = 0");
    const left = this.sql.exec<{ c: number }>("SELECT COUNT(*) AS c FROM _metrics").one().c;
    if (left === 0) this.ctx.storage.kv.delete("_metrics_due");
    else this.ctx.storage.kv.put("_metrics_due", Date.now() + FLUSH_MS);
    return totals;
  }
}

export function metricsStub(env: Env) {
  return env.METRICS.get(env.METRICS.idFromName("global"));
}

/**
 * Points the object's single alarm at the earliest of `times` (milliseconds), or
 * clears it when there are none.
 */
export async function scheduleAlarm(ctx: DurableObjectState, times: (number | null | undefined)[]): Promise<void> {
  const want = times.filter((t): t is number => typeof t === "number" && Number.isFinite(t));
  const current = await ctx.storage.getAlarm();
  if (want.length === 0) {
    if (current !== null) await ctx.storage.deleteAlarm();
    return;
  }
  const at = Math.min(...want);
  if (current !== at) await ctx.storage.setAlarm(at);
}
