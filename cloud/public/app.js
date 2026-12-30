const byId = (id) => document.getElementById(id);
const states = { unknown: "미확인", out: "품절", in: "구매 가능" };
let model;
let busy = false;
let tab = "list";

function el(tag, text, cls) {
  const node = document.createElement(tag);
  if (text) node.textContent = text;
  if (cls) node.className = cls;
  return node;
}

function button(text, action, cls) {
  const node = el("button", text, cls);
  node.onclick = action;
  return node;
}

function time(seconds) {
  return seconds
    ? new Date(seconds * 1000).toLocaleString("ko-KR", { dateStyle: "medium", timeStyle: "short" })
    : "확인 전";
}

async function api(input, path = "/api/dashboard") {
  const res = await fetch(path, {
    method: input ? "POST" : "GET",
    headers: { "Content-Type": "application/json", "X-Restock": "1" },
    body: input ? JSON.stringify(input) : undefined,
    redirect: "manual",
  });
  const data = await res.json().catch(() => null);
  if (!data || [401, 403].includes(res.status)) {
    byId("content").hidden = true;
    byId("account").disabled = true;
    document.querySelector("dialog[open]")?.close();
    throw Error(data?.error || "로그인이 만료되었습니다. 페이지를 다시 여세요.");
  }
  if (!res.ok) throw Error(data.error);
  return data;
}

async function run(task) {
  if (busy) return;
  busy = true;
  byId("notice").textContent = "";
  try {
    await task();
  } catch (err) {
    const open = document.querySelector("dialog[open]");
    if (open) alert(err.message);
    else {
      byId("notice").textContent = err.message;
      window.scrollTo(0, 0);
    }
  } finally {
    busy = false;
  }
}

function show(name) {
  tab = name;
  document.querySelectorAll("[data-tab]").forEach((item) => {
    const current = name === item.dataset.tab;
    item.setAttribute("aria-pressed", String(current));
    byId(item.dataset.tab).hidden = !current;
  });
}

function cards(id, items, render, empty) {
  byId(id).replaceChildren(...(items.length ? items.map(render) : [el("div", empty, "empty")]));
}

function change(input) {
  return run(async () => {
    await api(input);
    await load();
  });
}

function card(row, mode) {
  const article = el("article");
  const line = el("div", "", "flex");
  const link = el("a", row.label || row.url.split("/")[3] + " · " + row.url.split("/").at(-1));
  link.href = row.url;
  link.target = "_blank";
  link.rel = "noopener noreferrer";
  line.append(link, el("span", states[row.state], "badge " + row.state));
  const actions = el("div", "", "actions");
  const id = row.id;
  article.append(line, el("p", row.variant));
  if (mode === "stock") {
    article.append(el("time", time(row.checked)));
    for (const state of ["out", "in", "unknown"]) {
      actions.append(
        button(
          states[state],
          () => {
            if (
              state === "in" &&
              !confirm(
                "이 옵션이 실제 구매 가능한지 확인했나요? 재입고 시 구독자에게 알림이 발송됩니다.",
              )
            )
              return;
            change({ action: "report", id, state, revision: row.revision });
          },
          state === "in" ? "primary" : "",
        ),
      );
    }
  } else if (mode === "inbox") {
    actions.append(el("time", "재입고 기록 · " + time(row.alert_at)));
    if (!row.seen)
      actions.append(button("읽음", () => change({ action: "read", id, revision: row.alert_revision })));
  } else {
    actions.append(
      el("time", time(row.checked)),
      button(row.muted ? "알림 켜기" : "알림 끄기", () =>
        change({ action: "mute", id, muted: !row.muted }),
      ),
      button(
        "삭제",
        () => {
          if (confirm("이 옵션과 내 알림 기록을 삭제할까요?")) change({ action: "remove", id });
        },
        "danger",
      ),
    );
  }
  article.append(actions);
  return article;
}

function targets() {
  const q = byId("query").value.toLowerCase().trim();
  cards(
    "targets",
    model.targets.filter((r) => (r.url + " " + r.variant).toLowerCase().includes(q)),
    (r) => card(r, "stock"),
    "해당하는 옵션이 없습니다.",
  );
}

async function load() {
  model = await api();
  const { email, admin, watches, members, pushKey, pushEnabled } = model;
  byId("account").disabled = false;
  byId("email").textContent = email + (admin ? " · 운영자" : " · 초대 회원");
  byId("total").textContent = watches.length;
  byId("capacity").textContent = watches.length + " / 20";
  byId("available").textContent = watches.filter((r) => r.state === "in").length;
  byId("unread").textContent = watches.filter((r) => r.alert_at && !r.seen).length;
  byId("add").disabled = watches.length >= 20;
  cards(
    "watches",
    watches,
    (r) => card(r, "list"),
    "관심 상품을 등록하면 이곳에서 옵션별 상태를 볼 수 있습니다.",
  );
  cards(
    "alerts",
    watches.filter((r) => r.alert_at).sort((a, b) => b.alert_at - a.alert_at),
    (r) => card(r, "inbox"),
    "아직 재입고 알림이 없습니다.",
  );
  for (const name of ["stock", "access"])
    document.querySelector('[data-tab="' + name + '"]').hidden = !admin;
  if (admin) {
    targets();
    byId("seats").textContent = members.length + 1 + " / 20명";
    cards(
      "members",
      members,
      (m) => {
        const item = el("article", "", "flex");
        item.append(
          el("span", m.email),
          button(
            "초대 취소",
            () => {
              if (confirm(m.email + "님의 접속 권한과 구독, 알림을 모두 삭제할까요?"))
                change({ action: "revoke", email: m.email });
            },
            "danger",
          ),
        );
        return item;
      },
      "운영자 외에 등록된 회원이 없습니다.",
    );
  } else {
    byId("members").replaceChildren();
    byId("targets").replaceChildren();
    if (["access", "stock"].includes(tab)) show("list");
  }
  const supported = "serviceWorker" in navigator && "PushManager" in window && "Notification" in window;
  byId("device").textContent = !pushKey
    ? "서버 푸시 설정 전입니다. 알림함을 이용하세요."
    : !supported
      ? "이 환경에서는 푸시를 지원하지 않습니다. iPhone은 홈 화면에 추가 후 열어 주세요."
      : pushEnabled
        ? "계정에 기기 한 대가 등록돼 있습니다. 새로 등록하면 이전 기기를 대체합니다."
        : "한 계정에 기기 한 대를 등록할 수 있습니다.";
  byId("subscribe").disabled = !pushKey || !supported;
  byId("unsubscribe").disabled = !pushEnabled;
  byId("content").hidden = false;
}

byId("refresh").onclick = () => run(load);
byId("query").oninput = targets;
byId("add").onclick = () => byId("new").showModal();
byId("account").onclick = () => byId("settings").showModal();
document
  .querySelectorAll("[data-close]")
  .forEach((b) => (b.onclick = () => b.closest("dialog").close()));
document.querySelectorAll("[data-tab]").forEach((b) => (b.onclick = () => show(b.dataset.tab)));

for (const [id, action] of [
  ["register", "watch"],
  ["invite", "invite"],
]) {
  byId(id).onsubmit = (event) => {
    event.preventDefault();
    const form = event.target;
    run(async () => {
      await api({ action, ...Object.fromEntries(new FormData(form)) });
      form.reset();
      form.closest("dialog")?.close();
      await load();
    });
  };
}

byId("subscribe").onclick = () =>
  run(async () => {
    if ((await Notification.requestPermission()) !== "granted")
      throw Error("알림 권한을 허용해 주세요.");
    await navigator.serviceWorker.register("/sw.js");
    const { pushManager } = await navigator.serviceWorker.ready;
    const sub = await pushManager.subscribe({
      userVisibleOnly: true,
      applicationServerKey: model.pushKey,
    });
    await api(sub.toJSON(), "/api/device");
    await load();
  });
byId("unsubscribe").onclick = () =>
  run(async () => {
    await api({ remove: true }, "/api/device");
    await load();
  });
navigator.serviceWorker?.addEventListener("message", () => run(load));
window.addEventListener("pageshow", (e) => {
  if (e.persisted) location.reload();
});
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "visible" && model && !document.querySelector("dialog[open]"))
    run(load);
});
if (location.hash === "#inbox") show("inbox");
run(load);
