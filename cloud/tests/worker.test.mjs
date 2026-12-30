import { test } from "node:test";
import assert from "node:assert/strict";
import { setTimeout as pause } from "node:timers/promises";
import { fixture, owner, token, subscription } from "./fixture.mjs";

const alice = "alice@example.com",
  bob = "bob@example.com";
const watch = {
  action: "watch",
  url: "https://m.brand.naver.com/shop/products/42?x=1",
  variant: "Black 270",
  label: "Private",
};
const invite = (email) => ({ action: "invite", email });
const report = (id, revision, state) => ({ action: "report", id, revision, state });

test("per-user API budget does not block other members", async (t) => {
  const { call, ok } = await setup(t, { limit: 2 });
  await ok(owner, invite(alice));
  await ok(owner);
  assert.equal((await call(owner)).status, 429);
  await ok(alice);
});

test("fail closed on missing configuration and malformed submissions", async (t) => {
  const f = await setup(t, { bindings: { ACCESS_AUD: "" } });
  assert.equal((await f.call(owner)).status, 503);
  const { call } = await setup(t);
  for (const url of ["https://invalid.test/shop/products/42", "http://brand.naver.com/x/products/2"]) {
    assert.equal((await call(owner, { ...watch, url })).status, 400);
  }
  assert.equal((await call(owner, { ...watch, email: alice })).status, 400);
  assert.equal((await call(owner, { ...watch, label: "x".repeat(5000) })).status, 413);
  assert.equal((await call(owner, invite("bad"))).status, 400);
  assert.equal((await call(owner, watch, undefined, { "x-restock": "" })).status, 403);
});

test("20 watch and member caps hold at contention without orphan targets", async (t) => {
  const { call, ok } = await setup(t);
  for (let i = 1; i <= 19; i++) {
    await ok(owner, { ...watch, variant: String(i) });
    await ok(owner, invite("guest" + i + "@example.com"));
  }
  assert.equal((await call(owner, invite(alice))).status, 409);
  const both = await Promise.all(["20", "21"].map((variant) => call(owner, { ...watch, variant })));
  assert.deepEqual(both.map((r) => r.status).sort(), [200, 409]);
  const data = await ok(owner);
  assert.equal(data.watches.length, 20);
  assert.equal(data.targets.length, 20);
});

// The HTTP response can precede completion of background waitUntil work.
async function eventually(condition) {
  const deadline = Date.now() + 5000;
  while (!(await condition())) {
    assert.ok(Date.now() < deadline, "background delivery did not finish");
    await pause(20);
  }
}

test("encrypted push is sent only for a new restock and only to the subscriber", async (t) => {
  const { call, ok, sent } = await setup(t);
  await ok(owner, invite(alice));
  await ok(alice, watch);
  const sub = subscription();
  for (const host of [
    "example.com",
    "fcm.googleapis.com.example.com",
    "fcm.googleapis.com@other.test",
  ]) {
    assert.equal(
      (await call(alice, { ...sub, endpoint: "https://" + host + "/fcm/send/test" }, "/api/device"))
        .status,
      400,
    );
  }
  await ok(alice, sub, "/api/device");
  assert.equal((await call(owner, sub, "/api/device")).status, 409);
  await ok(owner, report(1, 0, "out"));
  await ok(owner, report(1, 1, "in"));
  await ok(owner, report(1, 2, "in"));
  await eventually(() => sent.length >= 1);
  assert.deepEqual(sent, [{ url: sub.endpoint, bytes: 4096, encoding: "aes128gcm" }]);
  await ok(alice, { remove: true }, "/api/device");
  await ok(owner, report(1, 3, "out"));
  await ok(owner, report(1, 4, "in"));
  assert.equal(sent.length, 1);
});

test("one shared report fans out in bounded batches without repeating a delivered alert", async (t) => {
  const { ok, sent, mf, db } = await setup(t);
  const expected = [];
  for (let i = 0; i < 7; i++) {
    const email = "watch" + i + "@example.com";
    await ok(owner, invite(email));
    await ok(email, watch);
    const sub = subscription();
    await ok(email, sub, "/api/device");
    if (i === 6) await ok(email, { action: "mute", id: (await ok(email)).watches[0].id, muted: true });
    else expected.push(sub.endpoint);
  }
  await ok(owner, report(1, 0, "out"));
  await ok(owner, report(1, 1, "in"));
  await eventually(
    async () => (await db.prepare("SELECT count(*) AS n FROM alerts WHERE due IS NULL").first()).n === 4,
  );
  assert.equal(sent.length, 4);
  const worker = await mf.getWorker();
  await worker.scheduled();
  await worker.scheduled();
  assert.deepEqual(sent.map((s) => s.url).sort(), expected.sort());
});

test("retry queue honors revocation and discards expired endpoints", async (t) => {
  const opts = { status: 503 };
  const { ok, db, sent, mf } = await setup(t, opts);
  await ok(owner, invite(alice));
  await ok(alice, watch);
  await ok(alice, subscription(), "/api/device");
  await ok(owner, report(1, 0, "out"));
  await ok(owner, report(1, 1, "in"));
  const tick = async () => {
    await db.prepare("UPDATE alerts SET due=0 WHERE due IS NOT NULL").run();
    await (await mf.getWorker()).scheduled();
  };
  await eventually(() => sent.length === 1);
  await tick();
  assert.equal(sent.length, 2);
  await ok(owner, { action: "revoke", email: alice });
  await tick();
  assert.equal(sent.length, 2);
  await ok(owner, watch);
  await ok(owner, subscription(), "/api/device");
  opts.status = 410;
  await ok(owner, report(2, 0, "out"));
  await ok(owner, report(2, 1, "in"));
  await eventually(async () => (await db.prepare("SELECT COUNT(*) AS n FROM devices").first()).n === 0);
  assert.equal(sent.length, 3);
});

async function setup(t, options) {
  const f = await fixture(options);
  t.after(() => f.mf.dispose());
  f.ok = async (...args) => {
    const result = await f.call(...args);
    assert.equal(result.status, 200, JSON.stringify(result));
    return result.data;
  };
  return f;
}

test("Access verifies signature, audience, expiration and invitations even on assets", async (t) => {
  const { call, ok } = await setup(t);
  assert.equal((await call(null)).status, 401);
  for (const jwt of ["fake", await token(owner, "wrong"), await token(owner, "test-app", 1)]) {
    assert.equal(
      (await call(owner, null, "/api/dashboard", { "cf-access-jwt-assertion": jwt })).status,
      401,
    );
  }
  assert.equal((await call(alice, null, "/")).status, 403);
  const admin = await ok(owner);
  assert.equal(admin.admin, true);
  assert.equal(
    (await call(owner, invite(alice), undefined, { origin: "https://wrong.test" })).status,
    403,
  );
  await ok(owner, invite(alice.toUpperCase()));
  assert.equal(await ok(alice, null, "/"), "private asset");
  assert.equal(
    (await call(alice, invite(bob), undefined, { "x-role": "admin", "x-member": owner })).status,
    403,
  );
  assert.equal((await call(alice, report(1, 0, "in"))).status, 403);
  assert.equal((await call(owner, { action: "revoke", email: owner })).status, 409);
});

test("shared variants, private subscriptions, atomic transitions and revocation", async (t) => {
  const { call, ok, db } = await setup(t);
  for (const user of [alice, bob]) {
    await ok(owner, invite(user));
    await ok(user, { ...watch, label: user });
  }
  await ok(bob, { ...watch, variant: "White 270" });
  assert.equal((await call(alice, watch)).status, 409);
  const a = await ok(alice);
  assert.deepEqual(
    a.watches.map((w) => w.label),
    [alice],
  );
  assert.equal(a.watches[0].url, "https://brand.naver.com/shop/products/42");
  assert(!a.members && !a.targets);
  const id = a.watches[0].id;
  for (const action of ["remove", "mute", "read"]) {
    const input =
      action === "mute"
        ? { action, id, muted: true }
        : action === "read"
          ? { action, id, revision: 1 }
          : { action, id };
    assert.equal((await call(bob, input)).status, 409);
  }
  const targets = (await ok(owner)).targets;
  assert.equal(targets.length, 2);
  const target = targets.find((r) => r.variant === watch.variant).id;
  const muted = (await ok(bob)).watches.find((w) => w.variant === watch.variant).id;
  await ok(bob, { action: "mute", id: muted, muted: true });
  await ok(owner, report(target, 0, "in"));
  assert.equal((await ok(alice)).watches[0].alert_at, null);
  await ok(owner, report(target, 1, "out"));
  await ok(owner, report(target, 2, "unknown"));
  const result = await Promise.all([
    call(owner, report(target, 3, "in")),
    call(owner, report(target, 3, "in")),
  ]);
  assert.deepEqual(result.map((r) => r.status).sort(), [200, 409]);
  assert.equal((await ok(alice)).watches[0].seen, 0);
  assert((await ok(bob)).watches.every((w) => !w.alert_at));
  assert.equal((await call(alice, { action: "read", id, revision: 3 })).status, 409);
  await ok(alice, { action: "read", id, revision: 4 });
  await ok(owner, report(target, 4, "in"));
  assert.equal((await ok(alice)).watches[0].seen, 1);
  await ok(owner, { action: "revoke", email: alice });
  assert.equal((await call(alice)).status, 403);
  assert.equal((await db.prepare("SELECT COUNT(*) AS n FROM alerts").first()).n, 0);
  await ok(owner, invite(alice));
  assert.equal((await ok(alice)).watches.length, 0);
  await ok(bob, { action: "remove", id: muted });
  assert.equal((await ok(owner)).targets.length, 1);
});
