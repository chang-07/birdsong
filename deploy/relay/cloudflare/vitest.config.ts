import { generateKeyPairSync } from "node:crypto";

import { cloudflareTest } from "@cloudflare/vitest-plugin";
import { defineConfig } from "vitest/config";

// A throwaway APNs key for each run: the tests check the provider token's
// signature with its public half. No real key is ever in the repository.
const { privateKey, publicKey } = generateKeyPairSync("ec", { namedCurve: "prime256v1" });

export default defineConfig({
  plugins: [
    cloudflareTest({
      wrangler: { configPath: "./wrangler.jsonc" },
      miniflare: {
        bindings: {
          // Small limits so the tests can reach them.
          BIRDSONG_RELAY_MAX_FRAME_BYTES: "4096",
          BIRDSONG_RELAY_MAILBOX_FRAMES: "5",
          BIRDSONG_RELAY_CONNECTS_PER_MINUTE: "20",
          BIRDSONG_RELAY_MAX_CONNECTIONS_PER_IP: "4",
          BIRDSONG_RELAY_REGISTRATIONS_PER_HOUR: "6",
          BIRDSONG_RELAY_METRICS_TOKEN: "test-token",
          BIRDSONG_RELAY_APNS_KEY: privateKey.export({ type: "pkcs8", format: "pem" }).toString(),
          BIRDSONG_RELAY_APNS_KEY_ID: "KEYID12345",
          BIRDSONG_RELAY_APNS_TEAM_ID: "TEAMID1234",
          BIRDSONG_RELAY_APNS_BASE_URL: "https://apns.test",
          TEST_APNS_PUBLIC_JWK: JSON.stringify(publicKey.export({ format: "jwk" })),
        },
      },
    }),
  ],
  test: {
    testTimeout: 20_000,
  },
});
