// One object ("global") that holds the relay-wide metric totals.

import { DurableObject } from "cloudflare:workers";

import type { Env } from "./config";
import { render, type Totals } from "./metrics";

export class MetricsStore extends DurableObject<Env> {
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS totals (name TEXT PRIMARY KEY, n INTEGER NOT NULL)");
  }

  add(deltas: Record<string, number>): Totals {
    for (const [name, n] of Object.entries(deltas)) {
      if (!Number.isFinite(n) || n === 0) continue;
      this.ctx.storage.sql.exec(
        "INSERT INTO totals (name, n) VALUES (?, ?) ON CONFLICT(name) DO UPDATE SET n = n + excluded.n",
        name,
        n,
      );
    }
    return this.totals();
  }

  totals(): Totals {
    return { mailboxBytes: Math.max(0, this.get("mailbox_bytes")) };
  }

  render(): string {
    const values = new Map<string, number>();
    for (const r of this.ctx.storage.sql.exec<{ name: string; n: number }>("SELECT name, n FROM totals")) {
      values.set(r.name, r.n);
    }
    return render(values);
  }

  /** For `/healthz`: storage answers. */
  health(): boolean {
    this.ctx.storage.sql.exec("SELECT 1").toArray();
    return true;
  }

  private get(name: string): number {
    const row = this.ctx.storage.sql.exec<{ n: number }>("SELECT n FROM totals WHERE name = ?", name).toArray()[0];
    return row?.n ?? 0;
  }
}
