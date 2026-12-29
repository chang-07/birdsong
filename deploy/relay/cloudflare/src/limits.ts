// Token buckets, as in `crates/relay/src/limits.rs`: `rate` tokens per second, up
// to `burst` saved up. A new key starts full.

export interface Bucket {
  tokens: number;
  /** Milliseconds. */
  last: number;
}

export class RateLimit {
  readonly rate: number;
  readonly burst: number;

  constructor(ratePerSec: number, burst: number) {
    this.rate = Math.max(0, ratePerSec);
    this.burst = Math.max(1, burst);
  }

  /** Takes `cost` tokens if the bucket has them. Updates `b` in place. */
  check(b: Bucket | undefined, cost: number, now: number): { ok: boolean; bucket: Bucket } {
    const bucket = b ?? { tokens: this.burst, last: now };
    const elapsed = Math.max(0, now - bucket.last) / 1000;
    bucket.tokens = Math.min(this.burst, bucket.tokens + elapsed * this.rate);
    bucket.last = now;
    if (bucket.tokens >= cost) {
      bucket.tokens -= cost;
      return { ok: true, bucket };
    }
    return { ok: false, bucket };
  }

  /** Milliseconds until an empty bucket is full again. */
  refillMs(): number {
    return this.rate > 0 ? Math.ceil((this.burst / this.rate) * 1000) : Number.POSITIVE_INFINITY;
  }
}
