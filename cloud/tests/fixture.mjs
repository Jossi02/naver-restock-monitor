import { Miniflare, Response } from "miniflare";
import { readFile } from "node:fs/promises";
import { generateKeyPairSync, createECDH, randomBytes } from "node:crypto";
import { SignJWT } from "jose";

export const owner = "owner@example.com";
export const origin = "https://restock.test";
const team = "https://fixture.cloudflareaccess.com";
const { privateKey, publicKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
export const token = (email, aud = "test-app", exp = "10m") =>
  new SignJWT({ email })
    .setProtectedHeader({ alg: "RS256", kid: "fixture" })
    .setIssuer(team)
    .setAudience(aud)
    .setSubject(email)
    .setExpirationTime(exp)
    .sign(privateKey);

export function subscription() {
  const client = createECDH("prime256v1");
  return {
    endpoint: "https://fcm.googleapis.com/fcm/send/" + randomBytes(24).toString("base64url"),
    keys: { p256dh: client.generateKeys("base64url"), auth: randomBytes(16).toString("base64url") },
  };
}

export async function fixture(options = {}) {
  const vapid = createECDH("prime256v1");
  const sent = [];
  const bindings = {
    ACCESS_TEAM: "fixture",
    ACCESS_AUD: "test-app",
    OWNER_EMAIL: owner,
    VAPID_PUBLIC: vapid.generateKeys("base64url"),
    VAPID_PRIVATE: vapid.getPrivateKey("hex").padStart(64, "0"),
    VAPID_SUBJECT: "mailto:" + owner,
    ...options.bindings,
  };
  bindings.VAPID_PRIVATE = Buffer.from(bindings.VAPID_PRIVATE, "hex").toString("base64url");
  const code = await readFile(".wrangler/build/worker.js", "utf8");
  const wasm = code.match(/"\.\/([\w-]+\.wasm)"/)[1];
  const mf = new Miniflare({
    cf: false,
    workers: [
      {
        config: {
          name: "restock",
          compatibilityDate: "2026-06-01",
          manifest: {
            mainModule: "worker.js",
            modulesRoot: process.cwd(),
            modules: {
              "worker.js": { type: "esm", contents: code },
              [wasm]: { type: "wasm", contents: await readFile(".wrangler/build/" + wasm) },
            },
          },
          env: {
            ...Object.fromEntries(
              Object.entries(bindings).map(([k, value]) => [k, { type: "text", value }]),
            ),
            DB: { type: "d1", id: "DB" },
            LIMIT: {
              type: "rate-limit",
              namespace: "728451",
              simple: { limit: options.limit || 60, period: 60 },
            },
            ASSETS: {
              type: "fetcher",
              handler: options.assets || (() => new Response("private asset")),
            },
          },
        },
        dev: {
          rootPath: process.cwd(),
          outboundService: {
            type: "fetcher",
            handler: async (req) => {
              if (req.url === team + "/cdn-cgi/access/certs")
                return Response.json({
                  keys: [{ kid: "fixture", alg: "RS256", ...publicKey.export({ format: "jwk" }) }],
                });
              const body = await req.arrayBuffer();
              sent.push({
                url: req.url,
                bytes: body.byteLength,
                encoding: req.headers.get("content-encoding"),
              });
              return new Response(null, { status: options.status || 201 });
            },
          },
        },
      },
    ],
  });
  try {
    const db = await mf.getD1Database("DB");
    const sql = await readFile("migrations/0001_monitor.sql", "utf8");
    const statements = sql
      .split(/;[ \t]*(?=\r?\n(?:\s*--[^\n]*\n)*\s*CREATE |\s*$)/)
      .filter((s) => s.trim());
    await db.batch(statements.map((s) => db.prepare(s)));
    const call = async (email, input, path = "/api/dashboard", headers = {}) => {
      const response = await mf.dispatchFetch(origin + path, {
        method: input ? "POST" : "GET",
        headers: {
          "Cf-Access-Jwt-Assertion": email ? await token(email) : "",
          "x-restock": "1",
          "content-type": "application/json",
          origin,
          ...headers,
        },
        body: input ? JSON.stringify(input) : undefined,
      });
      const body = await response.text();
      return { status: response.status, data: body.startsWith("{") ? JSON.parse(body) : body };
    };
    return { mf, db, call, sent };
  } catch (err) {
    await mf.dispose();
    throw err;
  }
}
