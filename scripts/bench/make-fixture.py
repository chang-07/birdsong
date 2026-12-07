#!/usr/bin/env python3
"""Writes a throwaway Birdsong data dir for benchmarks: config.json and avatars.

    make-fixture.py <home-dir>

The message store itself comes from `cargo run --example perf` with PERF_DB (see
scripts/bench-m2.sh). Avatars are sized like a real data dir (half small, a tenth
800x800), registered through avatars/sources.json under the handles the perf seed uses,
and stored as cache files named the way the Matrix avatar cache names them.
"""
import hashlib, json, os, random, sys
from PIL import Image

home = sys.argv[1]
os.makedirs(os.path.join(home, "avatars"), exist_ok=True)
config = {"accounts": [
    {"id": "demo-mail", "kind": "demo", "label": "Mail", "address": "me@demo-mail", "presentsAs": "email", "liveInterval": 4},
    {"id": "demo-chat", "kind": "demo", "label": "iMessage", "address": "me@demo-chat", "presentsAs": "matrix", "liveInterval": 3},
    {"id": "demo-beeper", "kind": "demo", "label": "Beeper", "address": "me@demo-beeper", "presentsAs": "matrix", "liveInterval": 5},
]}
with open(os.path.join(home, "config.json"), "w") as f:
    json.dump(config, f)

rng = random.Random(7)
sources = {}
n = 0
for c in range(300):
    for k in range(3):
        handle = f"person{c}-{k}@x"
        url = f"https://avatars.bench.invalid/{handle}.jpg"
        r = rng.random()
        side = 256 if r < 0.5 else 640 if r < 0.9 else 800
        base = Image.new("RGB", (side, side), (rng.randrange(256), rng.randrange(256), rng.randrange(256)))
        noise = Image.effect_noise((side, side), 40).convert("RGB")
        img = Image.blend(base, noise, 0.35)
        img.save(os.path.join(home, "avatars", hashlib.sha1(url.encode()).hexdigest()), "JPEG", quality=85)
        sources[handle] = url
        n += 1
with open(os.path.join(home, "avatars", "sources.json"), "w") as f:
    json.dump(sources, f)
print(f"wrote config and {n} avatars to {home}")
