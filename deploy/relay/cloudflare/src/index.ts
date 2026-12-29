// birdsong-relay on Cloudflare Workers: the routes of `crates/relay/src/server.rs`.
//
//   GET /          a one-line description
//   GET /healthz   {"protocol":1,"status":"ok"}
//   GET /metrics   Prometheus text, with `Authorization: Bearer <token>`
//   GET /v1/ws     the device WebSocket
//
// See README.md for how the pieces map onto Durable Objects.

import { type Env, loadConfig } from "./config";
import { metricsStub } from "./metrics";
import { RELAY_PROTOCOL, WS_PATH } from "./proto";

export { ApnsTokens } from "./apns_token";
export { Device } from "./device";
export { Limiter } from "./limiter";
export { MetricsStore } from "./metrics_do";
export { Session } from "./session";
export { Slot } from "./slot";

const TEXT = { "content-type": "text/plain; charset=utf-8" };

function text(status: number, body: string, headers: Record<string, string> = {}): Response {
  return new Response(body, { status, headers: { ...TEXT, ...headers } });
}

/** Compares through SHA-256 so the time taken does not depend on where they differ. */
async function tokenMatches(given: string, expected: string): Promise<boolean> {
  const e = new TextEncoder();
  const [a, b] = await Promise.all([
    crypto.subtle.digest("SHA-256", e.encode(given)),
    crypto.subtle.digest("SHA-256", e.encode(expected)),
  ]);
  const x = new Uint8Array(a);
  const y = new Uint8Array(b);
  let d = 0;
  for (let i = 0; i < x.length; i++) d |= x[i]! ^ y[i]!;
  return d === 0;
}

async function metrics(request: Request, env: Env): Promise<Response> {
  const expected = loadConfig(env).metricsToken;
  if (!expected) return new Response(null, { status: 404 });
  const auth = request.headers.get("authorization") ?? "";
  const given = auth.startsWith("Bearer ") ? auth.slice(7) : auth.startsWith("bearer ") ? auth.slice(7) : "";
  if (given === "" || !(await tokenMatches(given, expected))) {
    return text(401, "unauthorized\n", { "www-authenticate": "Bearer" });
  }
  const body = await metricsStub(env).render();
  return new Response(body, { headers: { "content-type": "text/plain; version=0.0.4" } });
}

async function health(env: Env): Promise<Response> {
  let ok = false;
  try {
    ok = await metricsStub(env).health();
  } catch {
    ok = false;
  }
  // serde_json writes the keys of `json!` in sorted order.
  return Response.json({ protocol: RELAY_PROTOCOL, status: ok ? "ok" : "degraded" }, { status: ok ? 200 : 503 });
}

/** The client's address. Cloudflare sets `CF-Connecting-IP`; clients cannot. */
export function clientIp(request: Request): string {
  return request.headers.get("cf-connecting-ip")?.trim() || "unknown";
}

async function upgrade(request: Request, env: Env): Promise<Response> {
  const up = request.headers.get("upgrade");
  if (!up || up.toLowerCase() !== "websocket") {
    return text(400, "Connection header did not include 'upgrade'");
  }
  const ip = clientIp(request);
  const id = env.SESSIONS.newUniqueId();
  const admission = await env.LIMITERS.get(env.LIMITERS.idFromName(ip)).admit(id.toString());
  if (admission === "rate_limited") return text(429, "slow down\n");
  if (admission === "full") return text(503, "too many connections\n", { "retry-after": "30" });
  const headers = new Headers(request.headers);
  headers.set("x-birdsong-ip", ip);
  return env.SESSIONS.get(id).fetch(new Request(request.url, { headers }));
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    const route = url.pathname;
    const known = route === "/" || route === "/healthz" || route === "/metrics" || route === WS_PATH;
    if (!known) return new Response(null, { status: 404 });
    if (request.method !== "GET" && request.method !== "HEAD") return new Response(null, { status: 405, headers: { allow: "GET,HEAD" } });
    switch (route) {
      case "/":
        return text(200, "birdsong-relay: end-to-end encrypted store-and-forward. See /healthz.\n");
      case "/healthz":
        return health(env);
      case "/metrics":
        return metrics(request, env);
      default:
        return upgrade(request, env);
    }
  },
} satisfies ExportedHandler<Env>;
