// One object ("global") that signs the relay's APNs provider token and keeps it
// for 50 minutes (Apple accepts a token for 60 and refuses refreshes more often
// than every 20).

import { DurableObject } from "cloudflare:workers";

import { importKey, signJwt, TOKEN_LIFETIME_MS } from "./apns";
import { type Env, loadConfig } from "./config";

interface Issued {
  jwt: string;
  issuedAt: number;
}

export class ApnsTokens extends DurableObject<Env> {
  private key: Promise<CryptoKey> | null = null;

  /** The current token; a new one when it is old or when `rejected` is the current one. */
  async token(rejected?: string): Promise<Issued> {
    const cfg = loadConfig(this.env).apns;
    if (!cfg) throw new Error("APNs is not configured");
    const now = Date.now();
    const cur = this.ctx.storage.kv.get<Issued & { keyId: string }>("token");
    if (cur && cur.keyId === cfg.keyId && cur.jwt !== rejected && now - cur.issuedAt < TOKEN_LIFETIME_MS) {
      return { jwt: cur.jwt, issuedAt: cur.issuedAt };
    }
    this.key ??= importKey(cfg.keyPem);
    let key: CryptoKey;
    try {
      key = await this.key;
    } catch (e) {
      this.key = null;
      throw e;
    }
    const jwt = await signJwt(key, cfg.keyId, cfg.teamId, Math.floor(now / 1000));
    this.ctx.storage.kv.put("token", { jwt, issuedAt: now, keyId: cfg.keyId });
    return { jwt, issuedAt: now };
  }
}
