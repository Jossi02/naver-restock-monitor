// Run locally once per installation. Pipe to wrangler secret bulk, never to logs.
import { generateKeyPairSync } from "node:crypto";
if (process.stdout.isTTY || !/^mailto:[^\s@]+@[^\s@]+$/.test(process.argv[2] || "")) {
  throw new Error("Usage: node vapid.mjs mailto:admin@example.org | npx wrangler secret bulk");
}
const { privateKey } = generateKeyPairSync("ec", { namedCurve: "prime256v1" });
const { x, y, d } = privateKey.export({ format: "jwk" });
const point = Buffer.concat([
  Buffer.from([4]),
  Buffer.from(x, "base64url"),
  Buffer.from(y, "base64url"),
]);
process.stdout.write(
  JSON.stringify({
    VAPID_PUBLIC: point.toString("base64url"),
    VAPID_PRIVATE: d,
    VAPID_SUBJECT: process.argv[2],
  }),
);
