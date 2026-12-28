// Executed in the temporary Chrome session. No cookies leave the browser.
const [paths, timeoutMs, origin, done] = arguments;
async function check(path) {
    if (location.origin !== origin) return {status: 403};
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), timeoutMs);
    try {
        const response = await fetch(path, {
            credentials: "include",
            mode: "same-origin",
            redirect: "error",
            cache: "no-store",
            headers: {
                "Accept": "application/json, text/plain, */*",
                "Accept-Language": "ko-KR,ko;q=0.9"
            },
            signal: controller.signal
        });
        const result = {status: response.status, retry: response.headers.get("Retry-After")};
        if (response.ok) {
            const data = await response.json().catch(() => null);
            result.soldout = data?.soldout;
            result.productStatusType = data?.productStatusType;
        }
        return result;
    } catch {
        return {status: 0};
    } finally {
        clearTimeout(timer);
    }
}
// Promise.all preserves the input order even if responses arrive out of order.
Promise.all(paths.map(check)).then(done);
