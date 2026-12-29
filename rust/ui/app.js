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
const selection = new Map();
function updateSelection() {
  const custom = $("selectedAlerts").checked;
  $("selectionCount").textContent = custom ? selection.size+"개 선택" : "모든 옵션 알림";
  $("saveVariants").disabled = !!(pending || data.phase || (custom && !selection.size));
}
function renderVariants() {
  const row = data.rows.find(item => item.key === variantKey);
  if (!row) return $("variants").close();
  const locked = !!(pending || data.phase);
  const custom = $("selectedAlerts").checked;
  const current = new Map(row.variants.map(v => [v.id,v.label]));
  const missing = Object.entries(row.selected || {}).filter(([id,label]) => current.get(id) !== label);
  // A refresh while the monitor is active can replace or remove options.
  if (!$("variants").open || data.phase || ($("alertScope").disabled && !locked)) {
    selection.clear();
    for (const [id,label] of current) {
      if (row.selected?.[id] === label) selection.set(id,label);
    }
  }
  $("alertScope").disabled = locked;
  $("selectedAlerts").disabled = !row.variants.length;
  $("closeVariants").disabled = pending === "set_variant_alerts";
  $("variantName").textContent = row.name;
  $("variantHint").textContent = data.phase ? "알림 범위를 변경하려면 조회를 중지하세요." :
    !data.settings.page_options ? (custom ? "옵션 알림이 일시 중지됐습니다. 설정에서 옵션별 재고 확인을 켜세요." : "저장하면 상품 전체가 재입고될 때 알립니다.") :
    !custom ? "새로 추가되는 옵션을 포함해 모든 옵션의 재입고를 알립니다." :
    missing.length ? "확인되지 않은 선택 항목 "+missing.map(([,label]) => label).join(", ")+". 다시 저장하면 체크한 옵션만 남습니다." :
    "알림을 받을 색상과 사이즈를 선택하세요. 여러 개를 고를 수 있습니다.";
  const terms = $("variantQuery").value.trim().toLowerCase().split(/\s+/);
  const items = row.variants.filter(v => terms.every(t => v.label.toLowerCase().includes(t)));
  $("variantQuery").disabled = !row.variants.length;
  const available = items.filter(v => v.available).length;
  $("variantCount").textContent = row.variants.length
    ? "조회 결과 "+items.length+"개  ·  판매 중 "+available+"개  ·  품절 "+(items.length-available)+"개"
    : "현재 옵션 상태를 확인할 수 없습니다.";
  $("variantList").replaceChildren(...items.map(v => {
    const li = el("li");
    const stock = availability(v);
    const label = el("label");
    if (custom) {
      const box = Object.assign(el("input"), {
        type:"checkbox", value:v.id, checked:selection.get(v.id) === v.label, disabled:locked
      });
      box.onchange = () => {
        if (box.checked) selection.set(v.id, v.label);
        else selection.delete(v.id);
        updateSelection();
      };
      label.append(box);
    }
    label.append(el("strong",v.label),el("span",states[stock],"stock "+stock));
    li.append(label);
    return li;
  }));
  updateSelection();
}
$("variantQuery").oninput = renderVariants;
$("alertScope").onchange = renderVariants;
$("closeVariants").onclick = () => $("variants").close();
$("saveVariants").onclick = () => {
  const selected = $("selectedAlerts").checked ? Object.fromEntries(selection) : null;
  $("variantError").textContent="";
  act("set_variant_alerts",{key:variantKey,selected},() => {
    $("variants").close();
    toast(selected ? selection.size+"개 옵션의 재입고 알림을 설정했습니다." : "모든 옵션의 재입고 알림을 설정했습니다.");
  });
};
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
    if (variants.length || row.selected) {
      const count = variants.filter(v => v.available).length;
      const summary = variants.length ? "옵션 "+count+" / "+variants.length+"개 판매 중" : "옵션 미확인";
      const scope = row.selected
        ? (data.settings.page_options ? Object.keys(row.selected).length+"개 알림" : "알림 일시 중지")
        : "전체 알림";
      const button = el("button",summary+" · "+scope+" ›","variantButton");
      button.onclick = () => {
        variantKey=row.key;
        $("allAlerts").checked = !row.selected;
        $("selectedAlerts").checked = !!row.selected;
        $("variantError").textContent="";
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
function intervalText(min,max) {
  const scale = min%3600===0 && max%3600===0 ? 3600 : min%60===0 && max%60===0 ? 60 : 1;
  return (min===max ? min/scale : min/scale+"~"+max/scale)+(scale===3600 ? "시간" : scale===60 ? "분" : "초");
}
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
  const {min_seconds:min,max_seconds:max} = settings.interval;
  const {next_check_ms:next,failures} = data.schedule;
  $("summary").textContent = browser+limit+"  ·  "+(paused
    ? stamp(Math.ceil(until / 1000) * 1000, true)+" 이후 조회 가능"
    : "조회 후 "+intervalText(min,max)+" 대기  ·  "+providers.join(", ")+" 알림");
  $("url").disabled = $("add").disabled = locked || paused;
  $("preferences").disabled = locked;
  $("once").disabled = locked || !rows.length || paused;
  $("toggle").disabled = !!pending || phase === "stopping" || !rows.length || (paused && !phase);
  $("toggle").firstElementChild.replaceWith(icon(phase ? "stop" : "play"));
  $("toggle").lastElementChild.textContent = phase ? "중지" : "모니터 시작";
  $("add").lastElementChild.textContent = adding ? "확인 중…" : "상품 등록";
  $("hint").hidden = !(adding || phase);
  const recovery = failures ? "조회 실패 "+failures+"회 · " : "";
  $("hint").textContent = adding ? "Chrome에서 상품명과 첫 재고를 확인하고 있습니다." :
    phase==="stopping" ? "브라우저를 정리하고 있습니다." :
    paused ? recovery+"대기가 끝나면 다시 확인합니다." :
    next ? recovery+"다음 조회 예정 "+stamp(next,true) :
    failures ? "조회 재시도 중입니다." : "상품 목록과 설정을 변경하려면 모니터를 중지하세요.";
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
    else if (cmd === "set_variant_alerts") $("variantError").textContent=String(e);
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
const intervalMin=$("intervalMin"), intervalMax=$("intervalMax");
function showInterval() {
  const min=intervalMin.valueAsNumber, max=intervalMax.valueAsNumber;
  intervalMax.setCustomValidity(min>max ? "최대 시간은 최소 시간보다 크거나 같아야 합니다." : "");
  for (const b of $("presets").children) {
    b.setAttribute("aria-pressed",String(min===Number(b.dataset.min) && max===Number(b.dataset.max || b.dataset.min)));
  }
  const valid = intervalMin.validity.valid && intervalMax.validity.valid;
  $("intervalHelp").textContent = valid
    ? "전체 조회가 끝나면 "+intervalText(min,max)+" 기다립니다. 같은 값을 입력하면 고정됩니다."
    : min>max ? "최소 시간이 최대 시간보다 큽니다." : "20~31,536,000 사이의 정수로 입력하세요.";
  $("intervalHelp").classList.toggle("error",!valid);
  $("save").disabled=!valid;
}
function setIntervalFields(min,max) {
  intervalMin.value=min;
  intervalMax.value=max;
  showInterval();
}
intervalMin.oninput=intervalMax.oninput=showInterval;
$("presets").onclick=e=>{
  const {min,max}=e.target.dataset;
  if (min) setIntervalFields(min,max || min);
};
$("preferences").onclick = () => {
  if (!data) return;
  const s=data.settings;
  setIntervalFields(s.interval.min_seconds,s.interval.max_seconds);
  $("browserMode").hidden=!data.supports_background_chrome;
  $("backgroundChrome").checked=!!s.background_chrome;
  $("pageOptions").checked=!!s.page_options;
  $("parallel").hidden=!!s.page_options;
  $("options").elements.concurrency.value=String(s.concurrency);
  $("discord").checked=s.discord;
  $("telegram").checked=s.telegram;
  $("settingError").textContent="";
  $("settings").showModal();
  $("settingsBody").scrollTop=0;
};
$("pageOptions").onchange=() => $("parallel").hidden=$("pageOptions").checked;
$("cancelSettings").onclick = () => $("settings").close();
$("options").onsubmit = e => {
  e.preventDefault();
  const settings={concurrency:Number($("options").elements.concurrency.value),
    interval:{min_seconds:intervalMin.valueAsNumber,max_seconds:intervalMax.valueAsNumber},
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
