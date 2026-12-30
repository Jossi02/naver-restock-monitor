import { createRemoteJWKSet, jwtVerify } from "jose";
import { initSync, fetch as route } from "./pkg/restock_worker.js";
import module from "./pkg/restock_worker_bg.wasm";
import { device, drain, publicKey } from "./push.js";
initSync({ module });

let jwks, issuer;
const error = (status, message) => Response.json({ error: message }, { status });

async function identity(request, env) {
  const token = request.headers.get("Cf-Access-Jwt-Assertion");
  if (!token || token.length > 16384) return null;
  const team = "https://" + env.ACCESS_TEAM + ".cloudflareaccess.com";
  if (issuer !== team) {
    jwks = createRemoteJWKSet(new URL(team + "/cdn-cgi/access/certs"));
    issuer = team;
  }
  const { payload } = await jwtVerify(token, jwks, {
    issuer: team,
    audience: env.ACCESS_AUD,
    algorithms: ["RS256"],
    requiredClaims: ["exp", "email", "sub"],
  });
  if (
    typeof payload.sub !== "string" ||
    !payload.sub ||
    typeof payload.email !== "string" ||
    !/^[!-~]+@[!-~]+$/.test(payload.email)
  )
    return null;
  return { email: payload.email.toLowerCase(), id: payload.sub };
}

async function handle(request, env, ctx) {
  if (!/^[a-z0-9-]{1,63}$/.test(env.ACCESS_TEAM || "") || !env.ACCESS_AUD || !env.OWNER_EMAIL)
    return error(503, "관리자가 Access 설정을 완료해야 합니다.");
  const user = await identity(request, env).catch(() => null);
  if (!user) return error(401, "Cloudflare Access 로그인이 필요합니다.");
  const { email } = user;
  const admin = email === env.OWNER_EMAIL.trim().toLowerCase();
  const url = new URL(request.url);
  if (url.pathname.startsWith("/api/") && !(await env.LIMIT.limit({ key: user.id })).success)
    return error(429, "잠시 후 다시 시도하세요. 계정당 분당 60회까지 요청할 수 있습니다.");
  const write = request.method === "POST";
  if (write) {
    if (request.headers.get("origin") !== url.origin || request.headers.get("x-restock") !== "1")
      return error(403, "같은 사이트에서 다시 시도하세요.");
    if (request.headers.get("content-type")?.split(";")[0] !== "application/json")
      return error(415, "JSON 요청만 지원합니다.");
    if (Number(request.headers.get("content-length") ?? Infinity) > 4096)
      return error(413, "요청 크기를 확인하세요.");
  } else if (request.method !== "GET") return error(405, "지원하지 않는 요청입니다.");

  const member = await env.DB.prepare("SELECT 1 AS ok FROM members WHERE email=?").bind(email).first();
  if (!member) {
    if (!admin) return error(403, "초대받은 이메일로 로그인하세요.");
    await env.DB.prepare("INSERT OR IGNORE INTO members(email) VALUES(?)").bind(email).run();
  }

  if (url.pathname === "/api/device") {
    if (!write || !publicKey(env)) return error(400, "웹 푸시 설정을 확인하세요.");
    return device(request, env, email);
  }
  if (url.pathname !== "/api/dashboard") {
    if (write || url.pathname.startsWith("/api/")) return error(404, "경로를 확인하세요.");
    return env.ASSETS.fetch(request);
  }
  // Do not forward client-provided identity or role headers into Wasm.
  const headers = {
    "x-member": email,
    "x-role": admin ? "admin" : "member",
    "content-type": "application/json",
  };
  const body = write ? await request.text() : undefined;
  const response = await route(new Request(url, { headers, method: request.method, body }), env, ctx);
  if (write) {
    if (admin && response.ok && response.headers.has("x-drain-push") && publicKey(env))
      ctx.waitUntil(drain(env));
    return response;
  }
  if (!response.ok) return error(500, "목록을 불러오지 못했습니다.");
  const data = await response.json();
  data.pushKey = publicKey(env);
  data.pushEnabled = !!(await env.DB.prepare("SELECT 1 FROM devices WHERE email=?").bind(email).first());
  return Response.json(data);
}

export default {
  async fetch(request, env, ctx) {
    const result = await handle(request, env, ctx).catch(() =>
      error(500, "요청을 처리하지 못했습니다."),
    );
    const response = new Response(result.body, result);
    response.headers.set("Cache-Control", "private, no-store");
    response.headers.set(
      "Content-Security-Policy",
      "default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
    );
    response.headers.set("Referrer-Policy", "no-referrer");
    response.headers.set("X-Content-Type-Options", "nosniff");
    return response;
  },
  async scheduled(_controller, env) {
    if (publicKey(env)) await drain(env);
  },
};
