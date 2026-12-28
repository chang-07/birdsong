import { describe, expect, it } from "vitest";

import { isSmallOrder, verifyEd25519 } from "../src/crypto";
import { RateLimit } from "../src/limits";
import { b64decode, b64encode, joinDelivery, parseClientMsg, parseFrameHeader, toHex } from "../src/proto";
import { frame, identity, sign } from "./helpers";

describe("base64url like birdsong_sync::b64", () => {
  it("round-trips and accepts trailing padding", () => {
    for (let n = 0; n < 40; n++) {
      const b = crypto.getRandomValues(new Uint8Array(n));
      const s = b64encode(b);
      expect(s).not.toMatch(/[=+/]/);
      expect(b64decode(s)).toEqual(b);
      expect(b64decode(`${s}==`)).toEqual(b);
    }
  });

  it("refuses what the base64 crate refuses", () => {
    expect(b64decode("ab+/")).toBeNull(); // standard alphabet
    expect(b64decode("abcde")).toBeNull(); // impossible length
    expect(b64decode("AB")).toBeNull(); // stray bits in the last symbol
    expect(b64decode("AA")).toEqual(new Uint8Array([0]));
  });
});

describe("client messages like serde's ClientMsg", () => {
  it("parses every kind", () => {
    const k = b64encode(new Uint8Array(32));
    expect(parseClientMsg('{"t":"ping"}')).toEqual({ t: "ping" });
    expect(parseClientMsg('{"t":"ack","ids":[1,2]}')).toEqual({ t: "ack", ids: [1, 2] });
    expect(parseClientMsg(`{"t":"grant","peer":"${"AB".repeat(16)}"}`)).toEqual({ t: "grant", peer: "ab".repeat(16) });
    expect(parseClientMsg(`{"t":"pair_open","token_hash":"${k}","expires_at":5}`)).toMatchObject({ t: "pair_open", expiresAt: 5 });
    expect(parseClientMsg('{"t":"push_token"}')).toEqual({ t: "push_token", token: null });
    expect(parseClientMsg('{"t":"push_token","token":null}')).toEqual({ t: "push_token", token: null });
    expect(parseClientMsg('{"t":"push_token","token":"ab"}')).toEqual({ t: "push_token", token: "ab" });
    expect(parseClientMsg('{"extra":1,"t":"ping"}')).toEqual({ t: "ping" });
  });

  it("refuses wrong types, missing fields and unknown kinds", () => {
    for (const bad of [
      "",
      "[]",
      '"ping"',
      '{"t":"Ping"}',
      '{"t":"ack"}',
      '{"t":"ack","ids":[-1]}',
      '{"t":"ack","ids":[1.5]}',
      '{"t":"grant","peer":"abc"}',
      '{"t":"pair_open","token_hash":"AAAA","expires_at":1}',
      '{"t":"push_token","token":5}',
      '{"t":"auth","proto":70000,"device":"00000000000000000000000000000000","public_key":"","signature":""}',
    ]) {
      expect(parseClientMsg(bad), bad).toBeNull();
    }
  });
});

describe("frames like birdsong_sync::frame", () => {
  it("parses the header and checks sizes, version and kind", async () => {
    const [a, b] = [await identity(), await identity()];
    const f = frame(3, a, b, 42);
    expect(parseFrameHeader(f)).toEqual({ kind: 3, sender: a.hex, recipient: b.hex, counter: 42n });
    expect(parseFrameHeader(f.subarray(0, 81))).toBeNull();
    const v2 = f.slice();
    v2[0] = 2;
    expect(parseFrameHeader(v2)).toBeNull();
    const k4 = f.slice();
    k4[1] = 4;
    expect(parseFrameHeader(k4)).toBeNull();
    expect(parseFrameHeader(new Uint8Array(1024 * 1024 + 1).fill(1))).toBeNull();
  });

  it("prefixes deliveries with a big-endian id", () => {
    expect(toHex(joinDelivery(258, new Uint8Array([9])))).toBe("000000000000010209");
  });
});

describe("Ed25519 like verify_strict", () => {
  it("verifies and refuses tampering", async () => {
    const a = await identity();
    const msg = new TextEncoder().encode("hello");
    const sig = await sign(a, msg);
    expect(await verifyEd25519(a.publicKey, msg, sig)).toBe(true);
    sig[0]! ^= 1;
    expect(await verifyEd25519(a.publicKey, msg, sig)).toBe(false);
    expect(await verifyEd25519(a.publicKey, msg, sig.subarray(0, 63))).toBe(false);
  });

  it("knows the small-order points", async () => {
    const identityPoint = new Uint8Array(32);
    identityPoint[0] = 1;
    const minusOne = new Uint8Array(32).fill(0xff);
    minusOne[0] = 0xec;
    minusOne[31] = 0x7f;
    const order8 = Uint8Array.from([
      0x26, 0xe8, 0x95, 0x8f, 0xc2, 0xb2, 0x27, 0xb0, 0x45, 0xc3, 0xf4, 0x89, 0xf2, 0xef, 0x98, 0xf0, 0xd5, 0xdf, 0xac, 0x05, 0xd3,
      0xc6, 0x33, 0x39, 0xb1, 0x38, 0x02, 0x88, 0x6d, 0x53, 0xfc, 0x05,
    ]);
    for (const p of [identityPoint, minusOne, order8, new Uint8Array(32)]) expect(isSmallOrder(p)).toBe(true);
    expect(isSmallOrder((await identity()).publicKey)).toBe(false);
    // A small-order key never verifies, even with a "signature" that would pass the
    // cofactorless equation.
    expect(await verifyEd25519(identityPoint, new Uint8Array(), new Uint8Array(64))).toBe(false);
  });
});

describe("token buckets like limits.rs", () => {
  it("refill at the rate, up to the burst", () => {
    const l = new RateLimit(10, 3);
    let b;
    for (let i = 0; i < 3; i++) {
      const r = l.check(b, 1, 0);
      expect(r.ok).toBe(true);
      b = r.bucket;
    }
    expect(l.check(b, 1, 0).ok).toBe(false);
    expect(l.check(b, 1, 150).ok).toBe(true);
    expect(l.check(b, 5, 10_000).ok).toBe(false);
  });
});
