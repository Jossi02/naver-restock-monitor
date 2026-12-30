import { buildPushPayload } from "@block65/webcrypto-web-push";

export function publicKey(env) {
  return (env.VAPID_PRIVATE && env.VAPID_SUBJECT && env.VAPID_PUBLIC) || null;
}

// Only browser push providers may receive encrypted deliveries, never a product URL.
function allowed(endpoint) {
  if (typeof endpoint !== "string" || endpoint.length > 2048) return false;
  return /^https:\/\/(?:fcm\.googleapis\.com\/(?:fcm\/send|wp)\/|updates\.push\.services\.mozilla\.com\/wpush\/v[12]\/|web\.push\.apple\.com\/)[\w:-]+$/.test(
    endpoint,
  );
}

export async function device(request, env, email) {
  const input = await request.json().catch(() => null);
  if (input?.remove === true) {
    await env.DB.prepare("DELETE FROM devices WHERE email=?").bind(email).run();
    return Response.json({ ok: true });
  }
  const { endpoint, keys } = input || {};
  if (!allowed(endpoint) || !/^[\w-]{87}$/.test(keys?.p256dh) || !/^[\w-]{22}$/.test(keys?.auth))
    return Response.json({ error: "지원하지 않는 푸시 구독입니다." }, { status: 400 });
  const result = await env.DB.prepare(
    "INSERT OR IGNORE INTO devices(email,endpoint,p256dh,auth) VALUES(?,?,?,?) " +
      "ON CONFLICT(email) DO UPDATE SET endpoint=excluded.endpoint,p256dh=excluded.p256dh,auth=excluded.auth",
  )
    .bind(email, endpoint, keys.p256dh, keys.auth)
    .run();
  return result.meta.changes
    ? Response.json({ ok: true })
    : Response.json({ error: "이 기기는 다른 계정에 등록되어 있습니다." }, { status: 409 });
}

export async function drain(env) {
  const db = env.DB;
  // Claim in one write. A concurrent delivery or retry cannot claim the same revision twice.
  const { results } = await db
    .prepare(
      `
    UPDATE alerts SET attempts=attempts+1,
      due=CASE WHEN attempts<2 THEN unixepoch()+120 ELSE NULL END
    WHERE watch IN (SELECT watch FROM alerts WHERE due<=unixepoch() ORDER BY due LIMIT 4)
    RETURNING watch,revision,attempts,created`,
    )
    .all();
  for (const job of results) {
    const { watch, revision, attempts } = job;
    const done = () =>
      db
        .prepare("UPDATE alerts SET due=NULL WHERE watch=? AND revision=? AND attempts=?")
        .bind(watch, revision, attempts)
        .run();
    if (job.created < Date.now() / 1000 - 900) {
      await done();
      continue;
    }
    const d = await db
      .prepare(
        `
      SELECT d.* FROM devices d JOIN watches w ON w.email=d.email
      JOIN alerts a ON w.id=a.watch JOIN targets t ON t.id=w.target
      WHERE w.id=? AND a.revision=? AND a.seen=0 AND w.muted=0 AND t.state='in'`,
      )
      .bind(watch, revision)
      .first();
    if (!d || !allowed(d.endpoint)) {
      await done();
      continue;
    }
    try {
      const payload = await buildPushPayload(
        { data: { tag: "restock-" + watch + "-" + revision }, options: { ttl: 60, urgency: "high" } },
        { endpoint: d.endpoint, keys: { p256dh: d.p256dh, auth: d.auth } },
        { publicKey: publicKey(env), privateKey: env.VAPID_PRIVATE, subject: env.VAPID_SUBJECT },
      );
      const res = await fetch(d.endpoint, {
        ...payload,
        redirect: "manual",
        signal: AbortSignal.timeout(4000),
      });
      await res.body?.cancel();
      if (res.status === 404 || res.status === 410)
        await db
          .prepare("DELETE FROM devices WHERE email=? AND endpoint=?")
          .bind(d.email, d.endpoint)
          .run();
      if (res.ok || (res.status < 500 && res.status !== 429)) await done();
    } catch {
      // Network failure or invalid key. The bounded retry is already scheduled.
    }
  }
}
