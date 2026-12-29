// Run from rust/ with Node 20+, OpenSSL, Cargo and a matching ChromeDriver.
// The same Rust test drives both protocols. Only a temporary loopback certificate
// is trusted, in the disposable Chrome profile of the ignored test.
import assert from "node:assert/strict";
import { execFileSync, execFile } from "node:child_process";
import { createHash, createPublicKey } from "node:crypto";
import { once } from "node:events";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { createSecureServer } from "node:http2";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";

const count = 40, rounds = 7;
const dir = mkdtempSync(join(tmpdir(), "restock-local-"));
const path = join(dir, "config.yaml");
const key = join(dir, "key.pem"), cert = join(dir, "cert.pem");
function credentials() {
  execFileSync(process.env.OPENSSL || "openssl", [
    "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
    "-nodes", "-days", "1", "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1",
    "-keyout", key, "-out", cert,
  ], {stdio: ["ignore","ignore","pipe"]});
  const pub = createPublicKey(readFileSync(cert)).export({type: "spki",format: "der"});
  const pin = createHash("sha256").update(pub).digest("base64");
  return {key: readFileSync(key), cert: readFileSync(cert), pin};
}

async function run(tls, cap, adaptive = false) {
  let active = 0, peak = 0;
  const seen = [];
  const handler = (req,res) => {
    const m = /^\/n\/v2\/channels\/A\/products\/(\d+)\?withWindow=false$/.exec(req.url);
    if (!m) {
      res.writeHead(200, {"content-type":"text/html"});
      res.end("<!doctype html>");
      return;
    }
    assert.equal(req.httpVersionMajor, tls ? 2 : 1);
    const id = Number(m[1]);
    seen.push(id);
    peak = Math.max(peak, ++active);
    const limited = adaptive && seen.length <= 30 && [1,2,21].includes(id);
    const soldout = id % 2 === 0;
    setTimeout(() => {
      active--;
      res.setHeader("cache-control", "no-store");
      res.setHeader("content-type", "application/json");
      if (limited) res.setHeader("retry-after", id === 2 ? "7200" : "3600");
      res.statusCode = limited ? 429 : 200;
      res.end(JSON.stringify({soldout, productStatusType:soldout?"OUTOFSTOCK":"SALE"}));
    }, 80 + (id % 3) * 5);
  };
  const server = tls ? createSecureServer(tls,handler) : createServer(handler);
  server.listen(0,"127.0.0.1");
  await once(server,"listening");
  try {
    const ids = Array.from({length:count}, (_,i)=>i+1);
    writeFileSync(path,JSON.stringify({
      store:{slug:"fixture",channel_id:"A"},
      products:ids.map(id=>({id:String(id), name:"example "+id})),
      monitor:{concurrency:cap, session_setup_wait_seconds:0,
        between_products_min_seconds:0, between_products_max_seconds:0},
      notifications:{discord_enabled:true}
    }));
    const {stdout} = await promisify(execFile)("cargo",[
      "test","--lib","--release","--locked","local_benchmark","--","--ignored","--nocapture"
    ],{env:{...process.env, NO_PROXY:"127.0.0.1,localhost",
      DISCORD_WEBHOOK_URL:"https://discord.com/api/webhooks/123/fixture",
      RESTOCK_TEST_CONFIG:path, RESTOCK_TEST_PORT:String(server.address().port),
      RESTOCK_TEST_PIN:tls?.pin ?? "", RESTOCK_TEST_ROUNDS:String(rounds),
      RESTOCK_TEST_MODE:adaptive?"adaptive":"wide"}});
    assert.match(stdout,/1 passed/);
    assert.ok(peak <= cap);
    if (tls) assert.equal(peak,cap);
    const sorted = a=>a.slice().sort((a,b)=>a-b);
    if (adaptive) {
      assert.deepEqual(sorted(seen.slice(0,20)),ids.slice(0,20));
      assert.deepEqual(sorted(seen.slice(20,30)),ids.slice(20,30));
      assert.deepEqual(sorted(seen.slice(30,35)),ids.slice(30,35));
      assert.equal(seen.length,30+3*count);
      for (let i=30;i<seen.length;i+=count) assert.deepEqual(sorted(seen.slice(i,i+count)),ids);
      console.log("429: 20 -> 10 -> 5 -> 6, persisted cooldown, resume order and complete coverage passed");
      return;
    }
    assert.equal(seen.length,count*(rounds+1));
    for (let i=0;i<seen.length;i+=count) assert.deepEqual(sorted(seen.slice(i,i+count)),ids);
    const times = [...stdout.matchAll(/CYCLE_MS ([\d.]+)/g)].map(m=>Number(m[1]));
    assert.equal(times.length,rounds);
    console.log(JSON.stringify({http:tls?"2":"1.1",cap,peak,count,median:sorted(times)[3],times}));
  } finally {
    server.close();
  }
}

try {
  const tls=credentials();
  for (const transport of [null,tls]) {
    for (const cap of [4,10,20]) await run(transport,cap);
  }
  await run(tls,20,true);
} finally {
  rmSync(dir,{recursive:true,force:true});
}
