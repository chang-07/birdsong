// Configuration from Worker vars and secrets. The names and defaults are those of
// the Rust relay's environment variables (`crates/relay/src/config.rs`), so one
// table in docs/relay.md covers both. Options that only make sense for a process
// with its own sockets (listen address, TLS, proxy headers, pending-connection cap)
// do not exist here; see the README.

import { MAX_FRAME_LEN } from "./proto";

export interface Env {
  SESSIONS: DurableObjectNamespace<import("./session").Session>;
  DEVICES: DurableObjectNamespace<import("./device").Device>;
  SLOTS: DurableObjectNamespace<import("./slot").Slot>;
  LIMITERS: DurableObjectNamespace<import("./limiter").Limiter>;
  METRICS: DurableObjectNamespace<import("./metrics_do").MetricsStore>;
  APNS_TOKENS: DurableObjectNamespace<import("./apns_token").ApnsTokens>;

  BIRDSONG_RELAY_TTL_DAYS?: string;
  BIRDSONG_RELAY_MAX_FRAME_BYTES?: string;
  BIRDSONG_RELAY_MAILBOX_BYTES?: string;
  BIRDSONG_RELAY_MAILBOX_FRAMES?: string;
  BIRDSONG_RELAY_STORE_MAX_BYTES?: string;
  BIRDSONG_RELAY_CONNECTS_PER_MINUTE?: string;
  BIRDSONG_RELAY_MAX_CONNECTIONS_PER_IP?: string;
  BIRDSONG_RELAY_REGISTRATIONS_PER_HOUR?: string;
  BIRDSONG_RELAY_FRAMES_PER_SECOND?: string;
  BIRDSONG_RELAY_BYTES_PER_SECOND?: string;
  BIRDSONG_RELAY_IDLE_DEVICE_DAYS?: string;
  BIRDSONG_RELAY_WAKE_INTERVAL_SECS?: string;
  /** Secret. Unset: `/metrics` answers 404. */
  BIRDSONG_RELAY_METRICS_TOKEN?: string;
  /** Secret: the `.p8` PEM text (`\n` escapes accepted). Unset: wake pushes are off. */
  BIRDSONG_RELAY_APNS_KEY?: string;
  BIRDSONG_RELAY_APNS_KEY_ID?: string;
  BIRDSONG_RELAY_APNS_TEAM_ID?: string;
  BIRDSONG_RELAY_APNS_TOPIC?: string;
  BIRDSONG_RELAY_APNS_SANDBOX?: string;
  /** Worker only: another APNs base URL (a test server, or an HTTP/2 forwarder). */
  BIRDSONG_RELAY_APNS_BASE_URL?: string;
}

export const PRODUCTION_URL = "https://api.push.apple.com";
export const SANDBOX_URL = "https://api.sandbox.push.apple.com";
export const DEFAULT_TOPIC = "work.chang.birdsong.ios";

export interface ApnsConfig {
  keyPem: string;
  keyId: string;
  teamId: string;
  topic: string;
  baseUrl: string;
}

export interface Config {
  frameTtlSecs: number;
  maxFrameBytes: number;
  mailboxMaxBytes: number;
  mailboxMaxFrames: number;
  storeMaxBytes: number;
  connectsPerMinute: number;
  maxConnectionsPerIp: number;
  registrationsPerHour: number;
  framesPerSecond: number;
  bytesPerSecond: number;
  idleDeviceSecs: number;
  wakeIntervalSecs: number;
  metricsToken: string | null;
  apns: ApnsConfig | null;
}

function str(v: unknown): string | undefined {
  if (v === undefined || v === null) return undefined;
  const s = String(v).trim();
  return s === "" ? undefined : s;
}

/** An unsigned integer, like Rust's `str::parse::<u64>`. Bad values are errors. */
function num(env: Env, name: keyof Env): number | undefined {
  const v = str(env[name]);
  if (v === undefined) return undefined;
  if (!/^\+?\d+$/.test(v)) throw new Error(`${name} is not a valid number: ${v}`);
  return Number(v);
}

function flag(env: Env, name: keyof Env): boolean {
  const v = str(env[name]);
  return v === "1" || v === "true" || v === "yes";
}

const clamp = (v: number, lo: number, hi: number): number => Math.min(hi, Math.max(lo, v));

const cache = new WeakMap<object, Config>();

export function loadConfig(env: Env): Config {
  const hit = cache.get(env);
  if (hit) return hit;
  const c: Config = {
    frameTtlSecs: clamp(num(env, "BIRDSONG_RELAY_TTL_DAYS") ?? 30, 1, 365) * 86_400,
    maxFrameBytes: clamp(num(env, "BIRDSONG_RELAY_MAX_FRAME_BYTES") ?? MAX_FRAME_LEN, 1024, MAX_FRAME_LEN),
    mailboxMaxBytes: num(env, "BIRDSONG_RELAY_MAILBOX_BYTES") ?? 64 * 1024 * 1024,
    mailboxMaxFrames: num(env, "BIRDSONG_RELAY_MAILBOX_FRAMES") ?? 20_000,
    storeMaxBytes: num(env, "BIRDSONG_RELAY_STORE_MAX_BYTES") ?? 8 * 1024 * 1024 * 1024,
    connectsPerMinute: num(env, "BIRDSONG_RELAY_CONNECTS_PER_MINUTE") ?? 30,
    maxConnectionsPerIp: Math.max(1, num(env, "BIRDSONG_RELAY_MAX_CONNECTIONS_PER_IP") ?? 64),
    registrationsPerHour: num(env, "BIRDSONG_RELAY_REGISTRATIONS_PER_HOUR") ?? 60,
    framesPerSecond: num(env, "BIRDSONG_RELAY_FRAMES_PER_SECOND") ?? 50,
    bytesPerSecond: num(env, "BIRDSONG_RELAY_BYTES_PER_SECOND") ?? 4 * 1024 * 1024,
    idleDeviceSecs: Math.max(1, num(env, "BIRDSONG_RELAY_IDLE_DEVICE_DAYS") ?? 180) * 86_400,
    wakeIntervalSecs: Math.max(1, num(env, "BIRDSONG_RELAY_WAKE_INTERVAL_SECS") ?? 60),
    metricsToken: str(env.BIRDSONG_RELAY_METRICS_TOKEN) ?? null,
    apns: apnsConfig(env),
  };
  cache.set(env, c);
  return c;
}

function apnsConfig(env: Env): ApnsConfig | null {
  const key = str(env.BIRDSONG_RELAY_APNS_KEY);
  if (!key) {
    if (str(env.BIRDSONG_RELAY_APNS_KEY_ID)) {
      throw new Error("BIRDSONG_RELAY_APNS_KEY_ID is set but no key: set the BIRDSONG_RELAY_APNS_KEY secret");
    }
    return null;
  }
  const need = (name: keyof Env): string => {
    const v = str(env[name]);
    if (!v) throw new Error(`${name} is required with an APNs key`);
    return v;
  };
  const base = str(env.BIRDSONG_RELAY_APNS_BASE_URL) ?? (flag(env, "BIRDSONG_RELAY_APNS_SANDBOX") ? SANDBOX_URL : PRODUCTION_URL);
  return {
    keyPem: key.replaceAll("\\n", "\n"),
    keyId: need("BIRDSONG_RELAY_APNS_KEY_ID"),
    teamId: need("BIRDSONG_RELAY_APNS_TEAM_ID"),
    topic: str(env.BIRDSONG_RELAY_APNS_TOPIC) ?? DEFAULT_TOPIC,
    baseUrl: base.replace(/\/+$/, ""),
  };
}
