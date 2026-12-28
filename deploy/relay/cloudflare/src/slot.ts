// A pairing slot, one object per SHA-256 of a pairing token (the `slots` table of
// the Rust relay's `db.rs`). It forgets itself when it expires.

import { DurableObject } from "cloudflare:workers";

import type { Env } from "./config";

/** How many pair requests one slot accepts. */
export const MAX_SLOT_USES = 5;

interface SlotState {
  owner: string;
  /** Unix seconds. */
  expiresAt: number;
  uses: number;
}

export class Slot extends DurableObject<Env> {
  private get state(): SlotState | undefined {
    return this.ctx.storage.kv.get<SlotState>("slot");
  }

  /** `INSERT OR REPLACE`: (re)opens the slot for `owner` with no uses. */
  async open(owner: string, expiresAt: number): Promise<void> {
    this.ctx.storage.kv.put<SlotState>("slot", { owner, expiresAt, uses: 0 });
    await this.ctx.storage.setAlarm((expiresAt + 1) * 1000);
  }

  /** Spends one use. Returns the owner and expiry, or `null` when unknown, used up or expired. */
  use(now: number): { owner: string; expiresAt: number } | null {
    const s = this.state;
    if (!s || s.uses >= MAX_SLOT_USES || s.expiresAt < now) return null;
    s.uses += 1;
    this.ctx.storage.kv.put("slot", s);
    return { owner: s.owner, expiresAt: s.expiresAt };
  }

  async alarm(): Promise<void> {
    const s = this.state;
    const now = Math.floor(Date.now() / 1000);
    if (s && s.expiresAt >= now) {
      await this.ctx.storage.setAlarm((s.expiresAt + 1) * 1000);
      return;
    }
    await this.ctx.storage.deleteAll();
  }
}
