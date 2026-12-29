// Runs only in the temporary Chrome session, never inside the Tauri webview.
const [origin, slug, id] = arguments;
const status = performance.getEntriesByType("navigation")[0]?.responseStatus;
const denied = [401, 403, 419, 429, 503];
if (location.origin === origin && denied.includes(status)) {
    return {blocked: status, document: true};
}
const here = location.pathname.replace(/\/+$/, "");
if (location.origin !== origin || here !== "/" + slug + "/products/" + id) {
    return {error: "redirect"};
}
const channels = new Set();
const resources = performance.getEntriesByType("resource");
let blocked, blockedPath;
for (const resource of resources) {
    const url = new URL(resource.name, location.href);
    if (url.origin !== origin) continue;
    const match = /^\/n\/v2\/channels\/([a-zA-Z0-9_-]+)\/products\/(\d+)\/?$/.exec(url.pathname);
    if (!match || match[2] !== id) continue;
    if (blocked !== 429 && denied.includes(resource.responseStatus)) {
        blocked = resource.responseStatus;
        blockedPath = url.pathname;
    }
    if (!resource.responseStatus || resource.responseStatus === 200) channels.add(match[1]);
}
if (denied.includes(blocked)) return {blocked, blockedPath};
let title = document.querySelector('meta[property="og:title"]')?.content || "";
// Server-rendered pages need not have requested the product again. Accept only
// metadata attached to this product, never identifiers on recommended items.
if (!channels.size) {
    const state = window.__PRELOADED_STATE__;
    const candidates = [state?.product?.A, state?.product, state?.productDetail?.A,
        state?.productDetail, state?.product?.detail];
    for (const p of candidates) {
        if (!p || String(p.id ?? p.productNo ?? p.productId) !== id) continue;
        const uid = p.channel?.channelUid ?? p.channelUid ?? p.channel?.channelId ?? p.channelId;
        if (typeof uid === "string" && /^[a-zA-Z0-9_-]+$/.test(uid)) channels.add(uid);
        if (!title && typeof p.name === "string") title = p.name;
    }
}
if (channels.size !== 1) return {error: channels.size ? "ambiguous" : "missing"};
return {channel: [...channels][0], title: (title || document.title).trim()};
