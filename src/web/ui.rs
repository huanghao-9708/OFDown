//! 内置黑白极简响应式 Web 管理单页前端（无外链、严防 XSS，通过 textContent 安全渲染）。
pub(super) const HTML: &str = r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="color-scheme" content="light dark">
<link rel="icon" type="image/svg+xml" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 30 30'%3E%3Crect width='30' height='30' rx='4' fill='%23121212'/%3E%3Cpath d='M15 5v15M8 14l7 7 7-7M7 25h16' fill='none' stroke='%23ffffff' stroke-width='2'/%3E%3C/svg%3E">
<title>OFDown · Web 管理</title>
<style>
:root{--bg:#ffffff;--fg:#121212;--muted:#595959;--line:#dedede;--soft:#f4f4f4;--err:#b91c1c}
@media(prefers-color-scheme:dark){:root{--bg:#151515;--fg:#fafafa;--muted:#bcbcbc;--line:#404040;--soft:#242424;--err:#f87171}}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--fg);font:14px/1.6 "Segoe UI","Microsoft YaHei UI",sans-serif;font-variant-numeric:tabular-nums}
.wrap{max-width:1040px;margin:0 auto;padding:24px 18px 48px}
header{display:flex;align-items:center;gap:12px;border-bottom:1px solid var(--fg);padding-bottom:14px;margin-bottom:20px;flex-wrap:wrap}
.brand{display:flex;align-items:center;gap:8px;font:800 22px Arial,sans-serif;letter-spacing:-.5px}
.brand svg{background:var(--fg);color:var(--bg);border-radius:3px}
.meta{color:var(--muted);font-size:13px}
.grow{margin-left:auto}
button,input,select{font:inherit;color:var(--fg);background:var(--bg);border:1px solid var(--line);border-radius:3px;padding:7px 12px}
button{cursor:pointer}
button:hover:not(:disabled){background:var(--soft)}
button.primary{background:var(--fg);color:var(--bg);border-color:var(--fg);font-weight:600}
button:disabled{opacity:.45;cursor:not-allowed}
.card{border:1px solid var(--line);border-radius:4px;padding:20px;max-width:420px;margin:48px auto;background:var(--bg)}
.card h2{margin:0 0 8px;font-size:18px}
.row{display:flex;gap:8px;align-items:center;flex-wrap:wrap}
.col{display:flex;flex-direction:column;gap:10px}
.msg{min-height:20px;color:var(--muted);font-size:13px}
.msg.err{color:var(--err)}
.toolbar{display:grid;grid-template-columns:1fr auto;gap:10px;margin-bottom:14px}
.filters{display:flex;gap:6px;flex-wrap:wrap;margin-bottom:14px}
.filters button[aria-pressed="true"]{background:var(--fg);color:var(--bg);border-color:var(--fg)}
.add-box{border:1px solid var(--line);border-radius:4px;padding:12px;margin-bottom:18px;display:flex;gap:8px;flex-wrap:wrap;align-items:center}
.add-box input[type="text"]{flex:1;min-width:220px}
.list{border-top:1px solid var(--line)}
.item{display:grid;grid-template-columns:minmax(200px,1.7fr) 120px 140px auto;gap:12px;align-items:center;padding:12px 4px;border-bottom:1px solid var(--line)}
.title{font-weight:600;overflow-wrap:anywhere}
.sub{font-size:12px;color:var(--muted);overflow-wrap:anywhere}
.bar{height:4px;background:var(--line);border-radius:2px;margin-top:6px;overflow:hidden}
.bar i{display:block;height:100%;background:var(--fg)}
.actions{display:flex;gap:6px;flex-wrap:wrap;justify-content:flex-end}
.actions button{padding:5px 9px;font-size:12px}
.empty{padding:36px 0;text-align:center;color:var(--muted)}
[hidden]{display:none!important}
@media(max-width:740px){.item{grid-template-columns:1fr;gap:8px}.actions{justify-content:flex-start}.toolbar{grid-template-columns:1fr}}
</style>
</head>
<body>
<div class="wrap">
  <header>
    <div class="brand">
      <svg aria-hidden="true" width="26" height="26" viewBox="0 0 30 30"><path d="M15 5v15M8 14l7 7 7-7M7 25h16" fill="none" stroke="currentColor" stroke-width="1.8"/></svg>
      <span>OFDown</span>
    </div>
    <span class="meta" id="ver">Web 管理</span>
    <span class="meta grow" id="authBadge"></span>
    <button id="refreshBtn" hidden>刷新</button>
    <button id="logoutBtn" hidden>退出登录</button>
  </header>

  <section id="loginView" class="card" hidden>
    <h2>登录 OFDown Web 管理</h2>
    <p class="meta">传输与历史仅输出脱敏摘要。连续登录失败将临时封禁来源 IP。</p>
    <form id="loginForm" class="col" style="margin-top:14px">
      <input id="loginUser" type="text" autocomplete="username" placeholder="用户名" required>
      <input id="loginPass" type="password" autocomplete="current-password" placeholder="密码" required>
      <button type="submit" class="primary">登录</button>
      <div id="loginMsg" class="msg"></div>
    </form>
  </section>

  <main id="appView" hidden>
    <form id="addForm" class="add-box">
      <input id="addUrl" type="text" placeholder="添加 HTTP(S)、FTP、HLS 或磁力链接（保存至默认目录）">
      <label class="row" style="font-size:13px"><input id="addSingle" type="checkbox">单流</label>
      <button type="submit" class="primary">加入队列</button>
    </form>

    <div class="toolbar">
      <input id="query" type="search" placeholder="筛选任务名称或主机…">
      <span class="meta" id="summary"></span>
    </div>
    <div class="filters" id="filterBar"></div>
    <div id="statusMsg" class="msg" style="margin-bottom:8px"></div>
    <div id="taskList" class="list"></div>
    <div id="emptyHint" class="empty" hidden>暂无符合条件的任务</div>
    <div id="pager" class="row" style="justify-content:center;margin-top:16px" hidden>
      <button id="prevPage" type="button">上一页</button>
      <span class="meta" id="pageInfo"></span>
      <button id="nextPage" type="button">下一页</button>
    </div>
  </main>
</div>

<script>
"use strict";
const $ = id => document.getElementById(id);
let csrfToken = "";
let currentGroup = 0;
let currentPage = 0;
let totalPages = 1;
let pollTimer = null;
let bypassMode = false;

const GROUPS = [
  [0, "全部任务"],
  [1, "进行中"],
  [2, "已暂停"],
  [3, "需处理"],
  [4, "已完成"],
];

function fmtBytes(n) {
  if (n < 1000) return n + " B";
  if (n < 1e6) return (n / 1000).toFixed(1) + " KB";
  if (n < 1e9) return (n / 1e6).toFixed(2) + " MB";
  return (n / 1e9).toFixed(2) + " GB";
}

function showMsg(el, text, isErr) {
  el.textContent = text || "";
  el.className = isErr ? "msg err" : "msg";
}

async function api(path, opts = {}) {
  const headers = Object.assign({}, opts.headers || {});
  if (opts.method && opts.method !== "GET" && csrfToken) {
    headers["X-OFDown-CSRF"] = csrfToken;
  }
  const resp = await fetch(path, Object.assign({ credentials: "same-origin" }, opts, { headers }));
  const data = await resp.json().catch(() => ({}));
  if (!resp.ok) {
    const err = new Error(data.error || ("HTTP " + resp.status));
    err.status = resp.status;
    throw err;
  }
  return data;
}

function buildFilters() {
  const bar = $("filterBar");
  bar.replaceChildren();
  for (const [id, label] of GROUPS) {
    const b = document.createElement("button");
    b.type = "button";
    b.textContent = label;
    b.setAttribute("aria-pressed", String(currentGroup === id));
    b.onclick = () => {
      currentGroup = id;
      currentPage = 0;
      buildFilters();
      loadTasks(true);
    };
    bar.append(b);
  }
}

function renderTasks(data) {
  const list = $("taskList");
  const tasks = data.tasks || [];
  currentPage = data.page || 0;
  totalPages = Math.max(1, data.pages || 1);
  $("summary").textContent = "本页 " + tasks.length + " 项（活跃 " + (data.active || 0) + " / 总已完成历史 " + (data.history_total || 0) + "）";
  const showPager = (currentGroup === 0 || currentGroup === 4) && totalPages > 1;
  $("pager").hidden = !showPager;
  $("pageInfo").textContent = "历史第 " + (currentPage + 1) + " / " + totalPages + " 页";
  $("prevPage").disabled = currentPage <= 0;
  $("nextPage").disabled = currentPage + 1 >= totalPages;
  list.replaceChildren();
  $("emptyHint").hidden = tasks.length !== 0;
  for (const t of tasks) {
    const row = document.createElement("div");
    row.className = "item";

    const info = document.createElement("div");
    const title = document.createElement("div");
    title.className = "title";
    title.textContent = t.name;
    const sub = document.createElement("div");
    sub.className = "sub";
    sub.textContent = t.protocol + " · " + t.host + (t.message ? " · " + t.message : "");
    const bar = document.createElement("div");
    bar.className = "bar";
    const fill = document.createElement("i");
    fill.style.width = Math.max(0, Math.min(100, Math.round((t.ratio || 0) * 100))) + "%";
    bar.append(fill);
    info.append(title, sub, bar);

    const prog = document.createElement("div");
    prog.innerText = t.percent + "\n" + fmtBytes(t.bytes) + (t.total != null ? " / " + fmtBytes(t.total) : "");

    const spd = document.createElement("div");
    spd.className = "sub";
    spd.innerText = t.state + "\n" + (t.bytes_per_second > 0 ? fmtBytes(t.bytes_per_second) + "/s" : "—");

    const ops = document.createElement("div");
    ops.className = "actions";
    const addBtn = (text, fn) => {
      const b = document.createElement("button");
      b.type = "button";
      b.textContent = text;
      b.onclick = fn;
      ops.append(b);
    };
    if (t.can_pause) {
      addBtn("暂停", () => act(t.id, "pause"));
    } else if (t.pause_reason) {
      const b = document.createElement("button");
      b.type = "button";
      b.textContent = "暂停";
      b.disabled = true;
      b.title = t.pause_reason;
      const hint = document.createElement("span");
      hint.className = "sub";
      hint.textContent = t.pause_reason;
      ops.append(b, hint);
    }
    if (t.can_resume) addBtn("继续", () => act(t.id, "resume"));
    if (t.can_prioritize) addBtn("优先", () => act(t.id, "prioritize"));
    if (t.group !== 1) addBtn(t.group === 4 ? "删记录" : "取消", () => act(t.id, "remove"));

    row.append(info, prog, spd, ops);
    list.append(row);
  }
}

async function loadTasks(clearMsg = false) {
  try {
    const q = encodeURIComponent($("query").value.trim());
    const data = await api("/api/tasks?group=" + currentGroup + "&page=" + currentPage + "&q=" + q);
    renderTasks(data);
    if (clearMsg) showMsg($("statusMsg"), "", false);
  } catch (e) {
    if (e.status === 401) {
      enterLoggedOut();
      return;
    }
    showMsg($("statusMsg"), e.message, true);
  }
}

async function act(id, op) {
  try {
    await api("/api/tasks/" + encodeURIComponent(id) + "/" + op, { method: "POST" });
    await loadTasks(true);
  } catch (e) {
    if (e.status === 401) enterLoggedOut();
    else showMsg($("statusMsg"), e.message, true);
  }
}

function enterLoggedIn() {
  $("loginView").hidden = true;
  $("appView").hidden = false;
  $("refreshBtn").hidden = false;
  $("logoutBtn").hidden = bypassMode;
  buildFilters();
  loadTasks(true);
  if (pollTimer) clearInterval(pollTimer);
  pollTimer = setInterval(() => loadTasks(false), 2000);
}

function enterLoggedOut() {
  if (pollTimer) { clearInterval(pollTimer); pollTimer = null; }
  $("appView").hidden = true;
  $("refreshBtn").hidden = true;
  $("logoutBtn").hidden = true;
  $("loginView").hidden = false;
}

async function boot() {
  try {
    const s = await api("/api/session");
    csrfToken = s.csrf_token || "";
    bypassMode = !!s.auth_bypass;
    $("ver").textContent = "Web 管理 · " + (s.version || "");
    $("authBadge").textContent = bypassMode ? "免验证直连模式（谨慎）" : (s.username || "");
    if (s.authenticated) enterLoggedIn();
    else enterLoggedOut();
  } catch (e) {
    showMsg($("loginMsg"), e.message, true);
    enterLoggedOut();
  }
}

$("loginForm").onsubmit = async e => {
  e.preventDefault();
  showMsg($("loginMsg"), "正在验证…", false);
  try {
    const data = await api("/api/login", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ username: $("loginUser").value, password: $("loginPass").value })
    });
    csrfToken = data.csrf_token || "";
    bypassMode = false;
    $("loginPass").value = "";
    $("authBadge").textContent = data.username || $("loginUser").value;
    showMsg($("loginMsg"), "", false);
    enterLoggedIn();
  } catch (err) {
    showMsg($("loginMsg"), err.message, true);
  }
};

$("addForm").onsubmit = async e => {
  e.preventDefault();
  const url = $("addUrl").value.trim();
  if (!url) return;
  try {
    await api("/api/tasks/add", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ url, single: $("addSingle").checked })
    });
    $("addUrl").value = "";
    showMsg($("statusMsg"), "任务已加入默认下载队列", false);
    await loadTasks(false);
  } catch (err) {
    if (err.status === 401) enterLoggedOut();
    else showMsg($("statusMsg"), err.message, true);
  }
};

$("refreshBtn").onclick = () => loadTasks(true);
$("query").oninput = () => { currentPage = 0; loadTasks(true); };
$("prevPage").onclick = () => { if (currentPage > 0) { currentPage--; loadTasks(true); } };
$("nextPage").onclick = () => { if (currentPage + 1 < totalPages) { currentPage++; loadTasks(true); } };
$("logoutBtn").onclick = async () => {
  try { await api("/api/logout", { method: "POST" }); } catch (_) {}
  csrfToken = "";
  enterLoggedOut();
};

boot();
</script>
</body>
</html>
"#;
