// The relay through its Worker entry point, over real WebSockets inside workerd.

import { evictDurableObject, listDurableObjectIds, runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";

import type { Device } from "../src/device";
import type { Session } from "../src/session";
import { b64encode } from "../src/proto";
import {
  authFor,
  type Client,
  connect,
  deviceStub,
  eventually,
  frame,
  freshIp,
  identity,
  link,
  login,
  metric,
  metricsText,
  open,
  sha256,
  sync,
  testEnv,
  worker,
} from "./helpers";

const get = (path: string, headers: Record<string, string> = {}) =>
  worker.fetch(new Request(`http://relay.test${path}`, { headers }));

describe("HTTP routes", () => {
  it("answers /, /healthz and refuses the rest", async () => {
    expect(await (await get("/")).text()).toBe("birdsong-relay: end-to-end encrypted store-and-forward. See /healthz.\n");
    const h = await get("/healthz");
    expect(h.status).toBe(200);
    expect(await h.text()).toBe('{"protocol":1,"status":"ok"}');
    expect((await get("/nope")).status).toBe(404);
    expect((await worker.fetch(new Request("http://relay.test/healthz", { method: "POST" }))).status).toBe(405);
    const ws = await get("/v1/ws");
    expect(ws.status).toBe(400);
  });

  it("needs the metrics token", async () => {
    const none = await get("/metrics");
    expect(none.status).toBe(401);
    expect(none.headers.get("www-authenticate")).toBe("Bearer");
    expect((await get("/metrics", { authorization: "Bearer wrong" })).status).toBe(401);
    const ok = await get("/metrics", { authorization: "bearer test-token" });
    expect(ok.status).toBe(200);
    expect(ok.headers.get("content-type")).toBe("text/plain; version=0.0.4");
    const body = await ok.text();
    expect(body).toContain("# TYPE birdsong_relay_frames_in_total counter\n");
    expect(body).toContain("# TYPE birdsong_relay_sessions gauge\n");
  });
});

describe("login", () => {
  it("logs in with a valid signature and refuses bad ones", async () => {
    const a = await identity();
    const { client, queued } = await login(a);
    expect(queued).toBe(0);
    client.close();

    const { client: c, nonce } = await connect();
    const auth = await authFor(a, nonce);
    auth.signature = b64encode(new Uint8Array(64));
    c.send(auth);
    expect(await c.json()).toEqual({ t: "error", code: "auth_failed", message: "bad signature" });
    expect((await c.closedWith()).close).toBe(1005);
  });

  it("pins the device key", async () => {
    const a = await identity();
    const b = await identity();
    const stub = deviceStub(a);
    const now = Math.floor(Date.now() / 1000);
    expect((await stub.login(a.hex, "aa", now, "s1", true)).status).toBe("ok");
    expect((await stub.login(a.hex, "bb", now, "s2", true)).status).toBe("mismatch");
    expect((await deviceStub(b).login(b.hex, "aa", now, "s3", false)).status).toBe("unknown");
  });

  it("closes a login that does not finish", async () => {
    const { client } = await connect();
    const ids = await listDurableObjectIds(testEnv.SESSIONS);
    // Run every session's alarm after its deadline.
    for (const id of ids) {
      const stub = testEnv.SESSIONS.get(id);
      await runInDurableObject(stub, (_o: Session, state) => {
        const d = state.storage.kv.get<number>("login_deadline");
        if (d !== undefined) state.storage.kv.put("login_deadline", Date.now() - 1);
      });
      await runDurableObjectAlarm(stub);
    }
    expect((await client.closedWith()).close).toBe(1005);
  });

  it("limits new device registrations per address", async () => {
    const ip = freshIp();
    for (let i = 0; i < 6; i++) (await login(await identity(), ip)).client.close();
    const { client, nonce } = await connect(ip);
    client.send(await authFor(await identity(), nonce));
    expect(await client.json()).toEqual({ t: "error", code: "rate_limited", message: "too many new devices from this address" });
  });
});

async function pair(): Promise<{ hubId: Awaited<ReturnType<typeof identity>>; phoneId: Awaited<ReturnType<typeof identity>>; hub: Client; phone: Client }> {
  const [hubId, phoneId] = [await identity(), await identity()];
  const hub = (await login(hubId)).client;
  const phone = (await login(phoneId)).client;
  await link(hubId, hub, phoneId, phone);
  return { hubId, phoneId, hub, phone };
}

describe("mailboxes", () => {
  it("stores frames until the recipient connects and acks", async () => {
    const { hubId, phoneId, hub, phone } = await pair();
    phone.close();
    await eventually("phone offline", async () => (await runInDurableObject(deviceStub(phoneId), (_o: Device, s) => s.storage.kv.get("session"))) === undefined);
    for (let n = 1; n <= 3; n++) hub.send(frame(3, hubId, phoneId, n));
    await sync(hub);

    const again = await login(phoneId);
    expect(again.queued).toBe(3);
    const got = [await again.client.delivery(), await again.client.delivery(), await again.client.delivery()];
    expect(got.map((d) => new DataView(d.frame.buffer, d.frame.byteOffset).getBigUint64(34))).toEqual([1n, 2n, 3n]);
    // Not acked: a new connection gets them again.
    again.client.close();
    const third = await login(phoneId);
    expect(third.queued).toBe(3);
    const ids = [(await third.client.delivery()).id, (await third.client.delivery()).id, (await third.client.delivery()).id];
    expect(ids).toEqual(got.map((d) => d.id));
    third.client.send({ t: "ack", ids });
    await sync(third.client);
    expect(await deviceStub(phoneId).queued()).toBe(0);
  });

  it("delivers at once to a connected recipient", async () => {
    const { hubId, phoneId, hub, phone } = await pair();
    hub.send(frame(3, hubId, phoneId, 9));
    const d = await phone.delivery();
    expect(d.frame).toEqual(frame(3, hubId, phoneId, 9));
  });

  it("refuses unpaired, forged and oversized frames", async () => {
    const [a, b, c] = [await identity(), await identity(), await identity()];
    const { client } = await login(a);
    client.send(frame(3, a, b, 1));
    expect(await client.json()).toEqual({ t: "error", code: "not_authorized", message: "not paired with that device", to: b.hex });
    client.send({ t: "grant", peer: b.hex });
    expect(await client.json()).toEqual({ t: "error", code: "not_authorized", message: "no pair request from that device", to: b.hex });
    client.send(frame(3, c, b, 1));
    expect((await client.json()).message).toBe("frame sender must be this device");
    client.send(frame(3, a, b, 1, 4096));
    expect(await client.json()).toEqual({ t: "error", code: "too_large", message: "frame too large" });
    client.send(new Uint8Array(4096 + 64 * 1024 + 1));
    expect((await client.closedWith()).close).toBe(1009);
  });

  it("enforces the mailbox quota", async () => {
    const { hubId, phoneId, hub, phone } = await pair();
    phone.close();
    await eventually("phone offline", async () => (await runInDurableObject(deviceStub(phoneId), (_o: Device, s) => s.storage.kv.get("session"))) === undefined);
    for (let n = 1; n <= 6; n++) hub.send(frame(3, hubId, phoneId, n));
    expect(await hub.json()).toEqual({ t: "error", code: "quota_exceeded", message: "recipient's mailbox is full", to: phoneId.hex });
    expect(await deviceStub(phoneId).queued()).toBe(5);
  });

  it("revoke cuts the link and drops waiting frames", async () => {
    const { hubId, phoneId, hub, phone } = await pair();
    hub.close();
    await eventually("hub offline", async () => (await runInDurableObject(deviceStub(hubId), (_o: Device, s) => s.storage.kv.get("session"))) === undefined);
    phone.send(frame(3, phoneId, hubId, 1));
    await sync(phone);
    expect(await deviceStub(hubId).queued()).toBe(1);
    const h = await login(hubId);
    await h.client.delivery();
    h.client.send({ t: "revoke", peer: phoneId.hex });
    await sync(h.client);
    expect(await deviceStub(hubId).queued()).toBe(0);
    phone.send(frame(3, phoneId, hubId, 2));
    expect((await phone.json()).code).toBe("not_authorized");
    h.client.send(frame(3, hubId, phoneId, 2));
    expect((await h.client.json()).code).toBe("not_authorized");
  });

  it("deletes frames when their TTL alarm fires", async () => {
    const [a, b] = [await identity(), await identity()];
    const stub = deviceStub(b);
    await stub.addGrant(a.hex, 0);
    const before = metric(await metricsText(), "swept_frames_total");
    const longAgo = Math.floor(Date.now() / 1000) - 31 * 86_400;
    // Stored 31 days ago with a 30-day TTL: expired. One fresh frame stays.
    expect(await stub.enqueue(a.hex, frame(3, a, b, 1), longAgo)).toBe("ok");
    expect(await stub.enqueue(a.hex, frame(3, a, b, 2), Math.floor(Date.now() / 1000))).toBe("ok");
    // The alarm is due at once (miniflare may already have run it).
    await runDurableObjectAlarm(stub);
    expect(await stub.queued()).toBe(1);
    // The next alarm is the fresh frame's expiry, 30 days out.
    const next = await runInDurableObject(stub, (_o: Device, s) => s.storage.getAlarm());
    const expiry = await runInDurableObject(stub, (_o: Device, s) => s.storage.sql.exec<{ m: number }>("SELECT MIN(expires_at) AS m FROM mailbox").one().m);
    expect(next).not.toBeNull();
    expect(next!).toBeLessThanOrEqual((expiry + 1) * 1000);
    expect(expiry).toBeGreaterThan(Date.now() / 1000 + 29 * 86_400);
    await eventually("swept metric", async () => metric(await metricsText(), "swept_frames_total") >= before + 1);
  });

  it("forgets idle devices with no grants and no frames", async () => {
    const a = await identity();
    const { client } = await login(a);
    client.close();
    const stub = deviceStub(a);
    await runInDurableObject(stub, (_o: Device, s) => {
      const rec = s.storage.kv.get<{ lastSeen: number }>("device")!;
      rec.lastSeen -= 181 * 86_400;
      s.storage.kv.put("device", rec);
    });
    await runDurableObjectAlarm(stub);
    expect(await runInDurableObject(stub, (_o: Device, s) => s.storage.kv.get("device"))).toBeUndefined();
  });
});

describe("pairing slots", () => {
  it("allow at most 8 open slots and 5 uses each", async () => {
    const [hubId, phoneId] = [await identity(), await identity()];
    const hub = (await login(hubId)).client;
    const phone = (await login(phoneId)).client;
    const token = new Uint8Array(32).fill(5);
    const exp = Math.floor(Date.now() / 1000) + 300;
    for (let i = 0; i < 8; i++) {
      hub.send({ t: "pair_open", token_hash: b64encode(i === 0 ? await sha256(token) : new Uint8Array(32).fill(i + 100)), expires_at: exp });
    }
    hub.send({ t: "pair_open", token_hash: b64encode(new Uint8Array(32).fill(99)), expires_at: exp });
    expect(await hub.json()).toEqual({ t: "error", code: "quota_exceeded", message: "too many open pairing codes" });
    for (let i = 0; i < 5; i++) {
      phone.send({ t: "pair_post", token: b64encode(token), frame: b64encode(frame(1, phoneId, hubId, i + 1)) });
    }
    await sync(phone);
    phone.send({ t: "pair_post", token: b64encode(token), frame: b64encode(frame(1, phoneId, hubId, 6)) });
    expect(await phone.json()).toEqual({ t: "error", code: "not_authorized", message: "unknown or expired pairing code" });
    for (let i = 0; i < 5; i++) await hub.delivery();
  });

  it("clamps slots to one hour and expires them", async () => {
    const hubId = await identity();
    const hub = (await login(hubId)).client;
    const token = new Uint8Array(32).fill(6);
    const hash = await sha256(token);
    hub.send({ t: "pair_open", token_hash: b64encode(hash), expires_at: 2 ** 40 });
    await sync(hub);
    const hex = [...hash].map((x) => x.toString(16).padStart(2, "0")).join("");
    const slot = testEnv.SLOTS.get(testEnv.SLOTS.idFromName(hex));
    const at = await runInDurableObject(slot, (_o, s) => s.storage.kv.get<{ expiresAt: number }>("slot")!.expiresAt);
    expect(at).toBeLessThanOrEqual(Math.floor(Date.now() / 1000) + 3600);
    await runInDurableObject(slot, (_o, s) => s.storage.kv.put("slot", { owner: hubId.hex, expiresAt: 1, uses: 0 }));
    await runDurableObjectAlarm(slot);
    expect(await runInDurableObject(slot, (_o, s) => s.storage.kv.get("slot"))).toBeUndefined();
  });
});

describe("sessions", () => {
  it("survive hibernation", async () => {
    const { hubId, phoneId, hub, phone } = await pair();
    for (const id of await listDurableObjectIds(testEnv.SESSIONS)) {
      await evictDurableObject(testEnv.SESSIONS.get(id)).catch(() => {});
    }
    hub.send(frame(3, hubId, phoneId, 7));
    const d = await phone.delivery();
    phone.send({ t: "ack", ids: [d.id] });
    await sync(phone);
    await sync(hub);
    expect(await deviceStub(phoneId).queued()).toBe(0);
  });

  it("a newer login replaces the older one", async () => {
    const a = await identity();
    const first = (await login(a)).client;
    const second = (await login(a)).client;
    expect((await first.closedWith()).close).toBe(1000);
    await sync(second);
  });

  it("are rate limited and capped per address", async () => {
    const ip = freshIp();
    const open4: Client[] = [];
    for (let i = 0; i < 4; i++) open4.push((await connect(ip)).client);
    const fifth = await open(ip);
    expect((fifth as Response).status).toBe(503);
    expect((fifth as Response).headers.get("retry-after")).toBe("30");
    open4[0]!.close();
    await eventually("slot released", async () => {
      const r = await open(ip);
      if (r instanceof Response) return false;
      open4.push(r);
      return true;
    });
    for (const c of open4) c.close();
    // 20 per minute: the rest of the budget, then 429.
    let status = 0;
    for (let i = 0; i < 30 && status === 0; i++) {
      const r = await open(ip);
      if (r instanceof Response) status = r.status;
      else r.close();
    }
    expect(status).toBe(429);
  });

  it("count sessions, logins and frames in the metrics", async () => {
    const before = await metricsText();
    const { hubId, phoneId, hub } = await pair();
    hub.send(frame(3, hubId, phoneId, 1));
    await eventually("metrics flushed", async () => {
      const m = await metricsText();
      return (
        metric(m, "logins_total") >= metric(before, "logins_total") + 2 &&
        metric(m, "frames_in_total") >= metric(before, "frames_in_total") + 2 &&
        metric(m, "sessions") >= 2
      );
    });
  });
});
