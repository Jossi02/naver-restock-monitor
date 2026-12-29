"use strict";
const $ = id => document.getElementById(id);
const invoke = (name, args) => window.__TAURI__.core.invoke(name, args);
const icons = {
  refresh: "M20 11a8 8 0 1 0-2 6M20 4v7h-6",
  play: "M6 4L20 12 6 20Z", stop: "M5 5H19V19H5Z",
  search: "M16 16l5 5M18 10.5a7.5 7.5 0 1 1-15 0 7.5 7.5 0 0 1 15 0",
  plus: "M12 5v14M5 12h14",
  gear: "M10 2h4l.7 2.5 2 .9 2.3-1.1 2.3 3.8-1.9 2v3.8l1.9 2-2.3 3.8-2.3-1.1-2 .9L14 22h-4l-.7-2.5-2-.9L5 19.7l-2.3-3.8 1.9-2v-3.8l-1.9-2L5 4.3l2.3 1.1 2-.9Z M15.5 12a3.5 3.5 0 1 1-7 0 3.5 3.5 0 0 1 7 0",
  link: "M10 13a5 5 0 0 0 7 0l3-3a5 5 0 0 0-7-7l-2 2M14 11a5 5 0 0 0-7 0l-3 3a5 5 0 0 0 7 7l2-2",
  trash: "M3 6h18M9 6V3h6v3M6 6l1 15h10l1-15M10 10v7M14 10v7",
  bell: "M5 10a7 7 0 0 1 14 0v4l2 4H3l2-4ZM10 21h4"
};
function icon(name) {
  const holder = document.createElement("i");
  // Only constant, bundled icon paths are inserted as markup.
  holder.innerHTML = '<svg viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="'+icons[name]+'"/></svg>';
  return holder;
}
document.querySelectorAll("[data-icon]").forEach(i => i.replaceWith(icon(i.dataset.icon)));
function el(tag, text, cls) {
  const node = document.createElement(tag);
  if (text !== undefined) node.textContent = text;
  if (cls) node.className = cls;
  return node;
}
for (const n of [1,2,3,4,10,20]) {
  const label = el("label");
  const radio = Object.assign(el("input"), {type:"radio",name:"concurrency",value:n});
  label.append(radio,el("span",n+"개"));
  $("caps").append(label);
}
let data, filter = "all", pending = "", error = null, removeKey, timer, version = 0;
const availability = x => x.available === null ? "unknown" : x.available ? "yes" : "no";
const states = {unknown:"미확인",yes:"판매 중",no:"품절"};
const stamp = (ms, seconds = false) => ms ? new Date(ms).toLocaleString("ko-KR", {
  month:"2-digit",day:"2-digit",hour:"2-digit",minute:"2-digit",hour12:false,
  second:seconds ? "2-digit" : undefined
}) : "—";
function toast(text) {
  clearTimeout(timer);
  $("toast").textContent = text;
  $("toast").hidden = false;
  timer = setTimeout(() => $("toast").hidden = true, 3400);
}
function warn(text) {
  $("warning").hidden = !text;
  $("warning").textContent = text || "";
}
function showLog(open) {
  $("watch").setAttribute("aria-pressed",String(!open));
  $("log").setAttribute("aria-pressed",String(open));
  $("products").hidden = open;
  $("activity").hidden = !open;
}
$("watch").onclick = () => showLog(false);
$("log").onclick = () => showLog(true);
let variantKey;
function renderVariants() {
  const row = data.rows.find(item => item.key === variantKey);
  if (!row) return $("variants").close();
  $("variantName").textContent = row.name;
  const term = $("variantQuery").value.trim().toLowerCase();
  const items = row.variants.filter(v => v.label.toLowerCase().includes(term));
  const available = items.filter(v => v.available).length;
  $("variantCount").textContent = row.variants.length
    ? "조회 결과 "+items.length+"개  ·  판매 중 "+available+"개  ·  품절 "+(items.length-available)+"개"
    : "현재 옵션 상태를 확인할 수 없습니다.";
  $("variantList").replaceChildren(...items.map(v => {
    const li = el("li");
    const stock = availability(v);
    li.append(el("strong",v.label),el("span",states[stock],"stock "+stock));
    return li;
  }));
}
$("variantQuery").oninput = renderVariants;
function renderRows() {
  if (!data) return;
  const counts = {all:data.rows.length, yes:0, no:0, unknown:0};
  const term = $("query").value.trim().toLowerCase();
  const nodes = [];
  for (const row of data.rows) {
    const stock = availability(row);
    counts[stock]++;
    if (filter !== "all" && stock !== filter) continue;
    const variants = row.variants || [];
    const match = (row.name+" "+row.url).toLowerCase().includes(term);
    if (!match && !variants.some(v => v.label.toLowerCase().includes(term))) continue;
    const tr = el("tr");
    const detail = tr.insertCell();
    const name = el("strong",row.name);
    name.title = row.name;
    const link = new URL(row.url);
    detail.append(name,el("small",link.pathname.split("/")[1]+" · "+row.key.split("/")[1]));
    if (variants.length) {
      const count = variants.filter(v => v.available).length;
      const button = el("button","옵션 "+count+" / "+variants.length+"개 판매 중 ›","variantButton");
      button.onclick = () => {
        variantKey=row.key;
        $("variantQuery").value = match ? "" : term;
        renderVariants();
        $("variants").showModal();
        $("variantList").scrollTop=0;
      };
      detail.append(button);
    }
    tr.insertCell().append(el("span",states[stock],"stock "+stock));
    tr.insertCell().append(el("time",stamp(row.checked)));
    const del = el("button",undefined,"plain");
    del.title = row.name+" 삭제";
    del.setAttribute("aria-label",del.title);
    del.append(icon("trash"));
    del.disabled = !!(pending || data.phase);
    del.onclick = () => {
      removeKey = row.key;
      $("removeName").textContent = row.name;
      $("confirm").showModal();
    };
    tr.insertCell().append(del);
    nodes.push(tr);
  }
  for (const btn of $("filters").children) {
    btn.setAttribute("aria-pressed",String(btn.dataset.filter === filter));
    btn.querySelector("b").textContent = counts[btn.dataset.filter];
  }
  $("empty").hidden = counts.all > 0;
  $("nothing").hidden = !counts.all || nodes.length > 0;
  $("table").hidden = !nodes.length;
  $("rows").replaceChildren(...nodes);
}
$("query").oninput = renderRows;
$("filters").onclick = e => {
  const btn = e.target.closest("button");
  if (btn) { filter = btn.dataset.filter; renderRows(); }
};
$("reset").onclick = () => { filter = "all"; $("query").value = ""; renderRows(); };
function draw() {
  if (!data) return;
  const {phase,paused_until:until,settings,rows,history} = data;
  const paused = until > Date.now();
  const locked = !!(pending || phase);
  const adding = pending === "add_product";
  const status = $("status");
  const labels = {checking:"확인 중",running:"모니터링 중",stopping:"중지 중"};
  status.textContent = paused ? "조회 대기" : adding ? "등록 중" : labels[phase] || "중지됨";
  status.className = "badge" + (paused ? " paused" : (phase || adding) ? " on" : "");
  const providers = ["PC",settings.discord && "Discord",settings.telegram && "Telegram"].filter(Boolean);
  const limit = settings.page_options ? "옵션별 순차 조회" : data.effective < settings.concurrency
    ? "자동 조절 "+data.effective+"개 / 상한 "+settings.concurrency+"개"
    : "최대 "+settings.concurrency+"개씩 조회";
  const browser = settings.background_chrome ? "백그라운드 Chrome  ·  " : "";
  $("summary").textContent = browser+limit+"  ·  "+(paused
    ? stamp(Math.ceil(until / 1000) * 1000, true)+" 이후 조회 가능"
    : "5~10분 간격  ·  "+providers.join(", ")+" 알림");
  $("url").disabled = $("add").disabled = locked || paused;
  $("preferences").disabled = locked;
  $("once").disabled = locked || !rows.length || paused;
  $("toggle").disabled = !!pending || phase === "stopping" || !rows.length || (paused && !phase);
  $("toggle").firstElementChild.replaceWith(icon(phase ? "stop" : "play"));
  $("toggle").lastElementChild.textContent = phase ? "중지" : "모니터 시작";
  $("add").lastElementChild.textContent = adding ? "확인 중…" : "상품 등록";
  $("hint").hidden = !(adding || phase);
  $("hint").textContent = adding ? "Chrome에서 상품명과 첫 재고를 확인하고 있습니다." :
      "상품을 추가하거나 삭제하려면 모니터를 중지하세요.";
  warn(error?.message || data.issue);
  renderRows();
  if ($("variants").open) renderVariants();
  $("noHistory").hidden = !!history.length;
  $("events").replaceChildren(...history.map(([,name,ms]) => {
    const li=el("li");
    li.append(icon("bell"),el("strong",name),el("time",stamp(ms)));
    return li;
  }));
}
async function refresh() {
  const id = ++version;
  try {
    const next=await invoke("snapshot");
    if (id !== version) return;
    const changed = JSON.stringify(data) !== JSON.stringify(next);
    const wasPaused = $("status").classList.contains("paused") && next.paused_until <= Date.now();
    if (wasPaused && error?.cmd === "add_product") error=null;
    data=next;
    if (changed || wasPaused || error) draw();
  } catch (e) { warn(String(e)); }
}
async function act(cmd,args,done) {
  if (pending) return;
  pending=cmd;
  error=null;
  version++;
  draw();
  try { const value=await invoke(cmd,args); if (done) done(value); }
  catch (e) {
    if (cmd === "configure") $("settingError").textContent=String(e);
    else error={cmd,message:String(e)};
  } finally {
    pending="";
    await refresh();
    draw();
  }
}
$("register").onsubmit = e => {
  e.preventDefault();
  act("add_product",{url:$("url").value.trim()},name => {
    $("url").value="";
    $("reset").click();
    toast(name+" 등록 완료");
  });
};
$("url").oninput = () => {error=null;warn("");};
$("toggle").onclick = () => data.phase ? act("stop") : act("start",{once:false});
$("once").onclick = () => act("start",{once:true});
$("back").onclick = () => $("confirm").close();
$("remove").onclick = () => {
  $("confirm").close();
  act("remove_product",{key:removeKey},() => toast("상품을 삭제했습니다."));
};
$("preferences").onclick = () => {
  if (!data) return;
  const s=data.settings;
  $("browserMode").hidden=!data.supports_background_chrome;
  $("backgroundChrome").checked=!!s.background_chrome;
  $("pageOptions").checked=!!s.page_options;
  $("parallel").hidden=!!s.page_options;
  $("options").elements.concurrency.value=String(s.concurrency);
  $("discord").checked=s.discord;
  $("telegram").checked=s.telegram;
  $("settingError").textContent="";
  $("settings").showModal();
};
$("pageOptions").onchange=() => $("parallel").hidden=$("pageOptions").checked;
$("cancelSettings").onclick = () => $("settings").close();
$("options").onsubmit = e => {
  e.preventDefault();
  const settings={concurrency:Number($("options").elements.concurrency.value),
    background_chrome:!!data.supports_background_chrome && $("backgroundChrome").checked,
    page_options:$("pageOptions").checked,discord:$("discord").checked,telegram:$("telegram").checked};
  act("configure",{settings},() => {
    $("settings").close();
    toast("설정을 저장했습니다.");
  });
};
async function sync() {
  if (!pending) await refresh();
  setTimeout(sync,1600);
}
sync();
