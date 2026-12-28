// APNs: the provider token, the request shape against a mock, and wake pushes
// from the relay to an offline phone.

import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";

import { buildRequest, forgetIsolateToken, importKey, PAYLOAD, sendWake, signJwt, type TokenSource } from "../src/apns";
import { type ApnsConfig, loadConfig, PRODUCTION_URL, SANDBOX_URL } from "../src/config";
import type { Device } from "../src/device";
import { b64decode } from "../src/proto";
import { deviceStub, eventually, frame, identity, link, login, metric, metricsText, sync, testEnv } from "./helpers";

const TOKEN = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
const dec = new TextDecoder();

function cfg(baseUrl = SANDBOX_URL): ApnsConfig {
  return { ...loadConfig(testEnv).apns!, baseUrl };
}

async function publicKey(): Promise<CryptoKey> {
  return crypto.subtle.importKey("jwk", JSON.parse(testEnv.TEST_APNS_PUBLIC_JWK) as JsonWebKey, { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
}

async function verifyJwt(jwt: string): Promise<{ header: Record<string, unknown>; claims: Record<string, unknown> }> {
  const [h, c, s] = jwt.split(".");
  const sig = b64decode(s!)!;
  expect(sig.length).toBe(64);
  const ok = await crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, await publicKey(), sig, new TextEncoder().encode(`${h}.${c}`));
  expect(ok).toBe(true);
  return { header: JSON.parse(dec.decode(b64decode(h!)!)), claims: JSON.parse(dec.decode(b64decode(c!)!)) };
}

type Call = { url: string; headers: Record<string, string>; body: string };

/** A stand-in for Apple: answers from a script and records the requests. */
function mockApns(answers: [number, string?][]): { fetcher: typeof fetch; calls: Call[] } {
  const calls: Call[] = [];
  const fetcher = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const req = new Request(input, init);
    calls.push({ url: req.url, headers: Object.fromEntries(req.headers), body: await req.text() });
    const [status, reason] = answers.shift() ?? [500, "NoScript"];
    return new Response(reason ? JSON.stringify({ reason, timestamp: 1 }) : null, { status });
  }) as typeof fetch;
  return { fetcher, calls };
}

function tokens(): TokenSource & { issued: string[] } {
  const issued: string[] = [];
  return {
    issued,
    async get(rejected?: string) {
      if (issued.length === 0 || rejected === issued.at(-1)) issued.push(`jwt${issued.length}`);
      return issued.at(-1)!;
    },
  };
}

afterEach(() => {
  vi.restoreAllMocks();
  forgetIsolateToken();
});

describe("provider token", () => {
  it("is a valid ES256 JWT", async () => {
    const key = await importKey(loadConfig(testEnv).apns!.keyPem);
    const jwt = await signJwt(key, "KEYID12345", "TEAMID1234", 1_800_000_000);
    const { header, claims } = await verifyJwt(jwt);
    expect(header).toEqual({ alg: "ES256", kid: "KEYID12345" });
    expect(claims).toEqual({ iss: "TEAMID1234", iat: 1_800_000_000 });
  });

  it("refuses bad keys without echoing them", async () => {
    await expect(importKey("-----BEGIN PRIVATE KEY-----\nnot-base64!!\n-----END PRIVATE KEY-----")).rejects.toThrow(/not valid PEM/);
    const err = await importKey("aGVsbG8=").catch((e: Error) => e.message);
    expect(err).toMatch(/PKCS#8/);
    expect(err).not.toContain("aGVsbG8");
  });

  it("is signed once and kept by the ApnsTokens object", async () => {
    const stub = testEnv.APNS_TOKENS.get(testEnv.APNS_TOKENS.idFromName("global"));
    const a = await stub.token();
    const b = await stub.token();
    expect(b.jwt).toBe(a.jwt);
    const c = await stub.token(a.jwt);
    expect(c.jwt).not.toBe(a.jwt);
    expect((await verifyJwt(c.jwt)).claims.iss).toBe("TEAMID1234");
  });
});

describe("push requests", () => {
  it("are silent background pushes", async () => {
    const { fetcher, calls } = mockApns([[200]]);
    expect(await sendWake(cfg(SANDBOX_URL), TOKEN, tokens(), fetcher)).toEqual({ ok: true });
    const c = calls[0]!;
    expect(c.url).toBe(`https://api.sandbox.push.apple.com/3/device/${TOKEN}`);
    expect(c.body).toBe('{"aps":{"content-available":1}}');
    expect(c.headers["apns-topic"]).toBe("work.chang.birdsong.ios");
    expect(c.headers["apns-push-type"]).toBe("background");
    expect(c.headers["apns-priority"]).toBe("5");
    expect(c.headers["apns-collapse-id"]).toBe("birdsong-sync");
    expect(c.headers["content-type"]).toBe("application/json");
    expect(c.headers.authorization).toBe("bearer jwt0");
    const exp = Number(c.headers["apns-expiration"]);
    expect(exp).toBeGreaterThan(Date.now() / 1000 + 23 * 3600);
    expect(buildRequest(cfg(PRODUCTION_URL), TOKEN, "x", 0).url).toBe(`https://api.push.apple.com/3/device/${TOKEN}`);
    expect(PAYLOAD).toBe(c.body);
  });

  it("report dead tokens and skip impossible ones", async () => {
    const { fetcher, calls } = mockApns([[410, "Unregistered"]]);
    expect(await sendWake(cfg(), TOKEN, tokens(), fetcher)).toEqual({ ok: false, unregistered: true });
    expect(await sendWake(cfg(), "abc123", tokens(), fetcher)).toEqual({ ok: false, unregistered: true });
    expect(calls).toHaveLength(1);
  });

  it("re-sign an expired provider token once", async () => {
    let m = mockApns([[403, "ExpiredProviderToken"], [200]]);
    const t = tokens();
    expect(await sendWake(cfg(), TOKEN, t, m.fetcher)).toEqual({ ok: true });
    expect(m.calls.map((c) => c.headers.authorization)).toEqual(["bearer jwt0", "bearer jwt1"]);

    m = mockApns([[403, "InvalidProviderToken"], [403, "InvalidProviderToken"]]);
    const r = await sendWake(cfg(), TOKEN, tokens(), m.fetcher);
    expect(r.ok).toBe(false);
    expect(m.calls).toHaveLength(2);

    m = mockApns([[400, "BadDeviceToken"]]);
    const bad = await sendWake(cfg(), TOKEN, tokens(), m.fetcher);
    expect(bad).toEqual({ ok: false, unregistered: false, message: "APNs answered 400 BadDeviceToken" });
  });
});

describe("wake pushes from the relay", () => {
  async function offlinePhone(pushToken: string) {
    const [hubId, phoneId] = [await identity(), await identity()];
    const hub = (await login(hubId)).client;
    const phone = (await login(phoneId)).client;
    await link(hubId, hub, phoneId, phone);
    phone.send({ t: "push_token", token: pushToken });
    await sync(phone);
    phone.close();
    await eventually("phone offline", async () => (await runInDurableObject(deviceStub(phoneId), (_o: Device, s) => s.storage.kv.get("session"))) === undefined);
    return { hubId, phoneId, hub };
  }

  it("wake an offline phone once, then once more at the end of the interval", async () => {
    const { fetcher, calls } = mockApns([[200], [200], [200]]);
    vi.spyOn(globalThis, "fetch").mockImplementation(fetcher);
    const { hubId, phoneId, hub } = await offlinePhone(TOKEN);
    for (let n = 1; n <= 3; n++) hub.send(frame(3, hubId, phoneId, n));
    await sync(hub);
    await eventually("first push", () => calls.length === 1);
    expect(calls[0]!.url).toBe(`https://apns.test/3/device/${TOKEN}`);
    expect((await verifyJwt(calls[0]!.headers.authorization!.slice(7))).header.kid).toBe("KEYID12345");
    await new Promise((r) => setTimeout(r, 200));
    expect(calls).toHaveLength(1);
    // The interval passes: the trailing push goes out.
    const stub = deviceStub(phoneId);
    await runInDurableObject(stub, (_o: Device, s) => {
      const w = s.storage.kv.get<{ last: number; pending: boolean }>("wake")!;
      expect(w.pending).toBe(true);
      s.storage.kv.put("wake", { last: w.last - 61_000, pending: true });
    });
    await runDurableObjectAlarm(stub);
    await eventually("trailing push", () => calls.length === 2);
    await eventually("metrics", async () => {
      const m = await metricsText();
      return metric(m, "pushes_sent_total") >= 2 && metric(m, "pushes_coalesced_total") >= 2;
    });
  });

  it("drop tokens that APNs calls unregistered", async () => {
    const { fetcher, calls } = mockApns([[410, "Unregistered"]]);
    vi.spyOn(globalThis, "fetch").mockImplementation(fetcher);
    const dead = "dead".padEnd(64, "0");
    const { hubId, phoneId, hub } = await offlinePhone(dead);
    hub.send(frame(3, hubId, phoneId, 1));
    await eventually("push", () => calls.length === 1);
    await eventually("token dropped", async () => (await runInDurableObject(deviceStub(phoneId), (_o: Device, s) => s.storage.kv.get("push_token"))) === undefined);
  });

  it("do not push to a connected phone", async () => {
    const { fetcher, calls } = mockApns([[200]]);
    vi.spyOn(globalThis, "fetch").mockImplementation(fetcher);
    const { hubId, phoneId, hub } = await offlinePhone(TOKEN);
    const again = await login(phoneId);
    hub.send(frame(3, hubId, phoneId, 1));
    await again.client.delivery();
    await new Promise((r) => setTimeout(r, 200));
    expect(calls).toHaveLength(0);
  });

  it("close a silent session so the phone gets a push", async () => {
    const { fetcher, calls } = mockApns([[200]]);
    vi.spyOn(globalThis, "fetch").mockImplementation(fetcher);
    const { hubId, phoneId, hub } = await offlinePhone(TOKEN);
    const again = await login(phoneId);
    // Nothing heard from the phone for over 120 s (a half-open connection).
    const { listDurableObjectIds } = await import("cloudflare:test");
    for (const id of await listDurableObjectIds(testEnv.SESSIONS)) {
      await runInDurableObject(testEnv.SESSIONS.get(id), (_o, s) => {
        for (const ws of s.getWebSockets()) {
          const a = ws.deserializeAttachment() as { device?: string; lastHeard: number } | null;
          if (a?.device === phoneId.hex) ws.serializeAttachment({ ...a, lastHeard: Date.now() - 121_000 });
        }
      });
    }
    hub.send(frame(3, hubId, phoneId, 1));
    expect((await again.client.closedWith()).close).toBe(1005);
    await eventually("push", () => calls.length === 1);
  });
});
