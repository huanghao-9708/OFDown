"use strict";
const webext = globalThis.browser ?? globalThis.chrome;
if (!globalThis.ofdownRules && typeof importScripts === "function") {
  importScripts("rules.js");
}
const policy = globalThis.ofdownRules;

const menuId = "ofdown-send-link";
const host = "org.ofdown.bridge";
const messages = {
  accepted: "已发送，请在 OFDown 确认下载。",
  started: "已接管并加入 OFDown 下载队列。",
  opened: "已接管，请在 OFDown 确认下载。",
  rejected: "OFDown 未能建立任务，已保留浏览器原下载。",
  busy: "OFDown 正在编辑任务或响应超时，已保留浏览器原下载。",
  invalid: "请使用不带账号密码的 HTTP(S) 直链。",
  offline: "请先打开 OFDown 桌面版，再重新发送。",
  missing: "无法连接本机组件，请按说明注册浏览器连接。",
};

let cachedRules = null;
const handledDownloads = new Set();
const pendingDownloads = new Map();
const recentAutoKeys = new Map();

async function loadRules() {
  if (!webext.storage?.local || !policy) return null;
  try {
    const data = await webext.storage.local.get(policy.key);
    cachedRules = policy.parse(data?.[policy.key]);
  } catch {
    cachedRules = policy.parse({});
  }
  return cachedRules;
}

if (webext.storage?.onChanged) {
  webext.storage.onChanged.addListener((changes, area) => {
    if (area !== "local" || !policy || !Object.hasOwn(changes, policy.key)) return;
    try {
      cachedRules = policy.parse(changes[policy.key].newValue);
    } catch {
      cachedRules = null;
    }
  });
}

function rememberHandled(id) {
  handledDownloads.add(id);
  if (handledDownloads.size > 512) {
    const oldest = handledDownloads.values().next().value;
    handledDownloads.delete(oldest);
  }
}

function clearPending(id) {
  const timer = pendingDownloads.get(id);
  if (timer) {
    clearTimeout(timer);
    pendingDownloads.delete(id);
  }
}

webext.runtime.onInstalled.addListener(() => {
  webext.contextMenus.create({
    id: menuId,
    title: "发送链接到 OFDown",
    contexts: ["link"],
    targetUrlPatterns: ["http://*/*", "https://*/*"],
  });
});

async function forward(raw, meta = null) {
  if (typeof raw !== "string" || !/^https?:\/\//i.test(raw) ||
      /[\s\u0000-\u001f\u007f]/.test(raw) || raw.length > 16384) return { status: "invalid", taskId: null };
  let url;
  try {
    url = new URL(raw);
  } catch {
    return { status: "invalid", taskId: null };
  }
  if (url.username || url.password || !url.hostname) return { status: "invalid", taskId: null };
  url.hash = "";
  if (url.href.length > 16384) return { status: "invalid", taskId: null };
  const payload = { url: url.href };
  if (meta) {
    if (meta.filename) payload.filename = meta.filename;
    if (meta.referrer) payload.referrer = meta.referrer;
    if (meta.mime) payload.mime = meta.mime;
    if (Number.isSafeInteger(meta.fileSize) && meta.fileSize > 0) payload.fileSize = meta.fileSize;
    if (meta.autoStart === true) payload.autoStart = true;
  }
  try {
    const reply = await webext.runtime.sendNativeMessage(host, payload);
    const status = Object.hasOwn(messages, reply?.status) ? reply.status : "missing";
    const taskId = typeof reply?.taskId === "string" && reply.taskId.length > 0 ? reply.taskId : null;
    return { status, taskId };
  } catch {
    return { status: "missing", taskId: null };
  }
}

async function sendLink(url, meta = null) {
  const { status, taskId } = await forward(url, meta);
  const created = status === "accepted" && meta?.autoStart && Boolean(taskId);
  const message = created ? messages.started : (status === "accepted" && meta?.autoStart ? messages.rejected : messages[status]);
  const badgeOk = created || (status === "accepted" && !meta?.autoStart) || status === "opened";
  await Promise.allSettled([
    webext.action.setBadgeBackgroundColor({ color: "#141414" }),
    webext.action.setBadgeText({ text: badgeOk ? "✓" : "!" }),
    webext.action.setTitle({ title: message }),
  ]);
  return { status, taskId, message };
}

function buildMeta(item, rules) {
  const filename = policy.sanitizeFilename(item.filename);
  const referrerUrl = policy.webUrl(item.referrer);
  const mime = typeof item.mime === "string" ? item.mime.trim() : "";
  const fileSize = Number.isSafeInteger(item.totalBytes) && item.totalBytes > 0
    ? item.totalBytes
    : (Number.isSafeInteger(item.fileSize) && item.fileSize > 0 ? item.fileSize : 0);
  const meta = {};
  if (filename) meta.filename = filename;
  if (referrerUrl) meta.referrer = referrerUrl.href;
  if (mime && mime.length <= 128 && !/[\u0000-\u001f\u007f]/.test(mime)) meta.mime = mime;
  if (fileSize > 0) meta.fileSize = fileSize;
  if (rules.options.autoStart) meta.autoStart = true;
  return Object.keys(meta).length ? meta : null;
}

function isDuplicateAuto(key) {
  const now = Date.now();
  for (const [k, at] of recentAutoKeys) {
    if (now - at > 3000) recentAutoKeys.delete(k);
  }
  if (recentAutoKeys.has(key)) return true;
  recentAutoKeys.set(key, now);
  return false;
}

async function takeoverDownload(item, allowPending, deferSuggest = false, lease = null) {
  if (!webext.downloads || !policy || !item || !Number.isInteger(item.id)) return false;
  if (handledDownloads.has(item.id) || item.state === "complete" || item.state === "interrupted") {
    clearPending(item.id);
    return false;
  }
  const rules = cachedRules ?? await loadRules();
  if (lease?.released) return false;
  if (!rules?.options?.autoCapture) {
    clearPending(item.id);
    return false;
  }
  const decision = policy.matchDownload(rules, item, allowPending);
  if (decision === "pending") {
    if (!pendingDownloads.has(item.id)) {
      const timer = setTimeout(async () => {
        pendingDownloads.delete(item.id);
        try {
          const [latest] = await webext.downloads.search({ id: item.id });
          if (latest) await takeoverDownload(latest, false);
        } catch { /* 下载项可能已被移除 */ }
      }, 1500);
      pendingDownloads.set(item.id, timer);
    }
    return false;
  }
  clearPending(item.id);
  if (decision !== "eligible") return false;
  const targetUrl = policy.webUrl(item.finalUrl)?.href || policy.webUrl(item.url)?.href;
  if (!targetUrl) return false;
  const meta = buildMeta(item, rules);
  const dedupeKey = `${targetUrl}\n${meta?.filename || ""}\n${meta?.referrer || ""}`;
  if (meta?.autoStart && isDuplicateAuto(dedupeKey)) return false;
  rememberHandled(item.id);
  // Chromium 延迟 suggest 期间下载处于确定目标阶段，不会弹「另存为」框也不会落盘
  if (!deferSuggest) {
    try {
      await webext.downloads.pause(item.id);
    } catch { /* 部分浏览器状态不允许暂停，后续仍会安全校验 */ }
  }
  if (lease?.released) return false;
  const result = await sendLink(targetUrl, meta);
  // 共享截止时间检查：若放行定时器已经触发，严禁迟到回执取消或擦除浏览器原下载。
  if (lease?.released) return false;
  // 自动开始模式必须收到真实 taskId（确认已写入桌面任务库）才取消浏览器下载；
  // 确认模式在桌面端明确打开下载确认窗口后即取消浏览器下载，避免浏览器继续弹出「另存为」保存框。
  const confirmedCreated = meta?.autoStart === true && result.status === "accepted" && Boolean(result.taskId);
  const confirmedOpened = !meta?.autoStart && (result.status === "opened" || result.status === "accepted");
  if (confirmedCreated || confirmedOpened) {
    try {
      const [latest] = await webext.downloads.search({ id: item.id });
      if (lease?.released) return false;
      if (!latest) return true;
      if (latest.state !== "complete") {
        await webext.downloads.cancel(item.id);
        try {
          await webext.downloads.erase({ id: item.id });
        } catch { /* 清理浏览器下载记录失败不影响已取消状态 */ }
        return true;
      }
    } catch { /* 若下载已自然完成或已被用户删除，绝不误删文件 */ }
    return false;
  }
  if (!deferSuggest) {
    try {
      await webext.downloads.resume(item.id);
    } catch { /* 未完成自动建任务时交还浏览器继续下载 */ }
  }
  return false;
}

if (webext.downloads) {
  if (webext.downloads.onDeterminingFilename) {
    webext.downloads.onDeterminingFilename.addListener((item, suggest) => {
      const lease = { finished: false, released: false };
      const finish = () => {
        if (lease.finished) return;
        lease.finished = true;
        lease.released = true;
        clearTimeout(guard);
        try { suggest(); } catch { /* 下载可能已取消 */ }
      };
      // 极端异常情况下兜底放行，并与异步接管共享 lease 避免迟到取消。
      const guard = setTimeout(finish, 2500);
      takeoverDownload(item, false, true, lease).then(
        cancelled => {
          clearTimeout(guard);
          if (cancelled && !lease.released) {
            lease.finished = true;
            return;
          }
          finish();
        },
        finish
      );
      return true;
    });
  } else {
    if (webext.downloads.onCreated) {
      webext.downloads.onCreated.addListener(item => {
        takeoverDownload(item, true);
      });
    }
    if (webext.downloads.onChanged) {
      webext.downloads.onChanged.addListener(async delta => {
        if (!pendingDownloads.has(delta.id)) return;
        if (delta.state?.current === "complete" || delta.state?.current === "interrupted") {
          clearPending(delta.id);
          return;
        }
        if (delta.filename || delta.mime || delta.totalBytes || delta.url || delta.finalUrl) {
          try {
            const [latest] = await webext.downloads.search({ id: delta.id });
            if (latest) await takeoverDownload(latest, true);
          } catch {
            clearPending(delta.id);
          }
        }
      });
    }
  }
}

async function probeConnection() {
  let status;
  try { status = (await webext.runtime.sendNativeMessage(host, { probe: true }))?.status; }
  catch { return { status: "missing", message: messages.missing }; }
  const result = {
    ready: "本机组件已注册，OFDown 正在运行。",
    offline: "本机组件已注册，请启动 OFDown 1.4.0 或更新版本。",
    busy: "本机组件已注册，OFDown 正在处理请求。",
    invalid: "已连接旧版本机组件，请重新注册当前版本。",
  };
  return { status, message: Object.hasOwn(result, status) ? result[status] : messages.missing };
}

webext.contextMenus.onClicked.addListener(info => {
  if (info.menuItemId === menuId) return sendLink(info.linkUrl);
});

webext.runtime.onMessage.addListener((request, sender, respond) => {
  if (sender.id !== webext.runtime.id) return false;
  if (sender.url === webext.runtime.getURL("options.html") && request?.type === "probe") {
    probeConnection().then(respond);
    return true;
  }
  const popup = sender.url === webext.runtime.getURL("popup.html");
  const clicked = request?.type === "capture" && Number.isInteger(sender.tab?.id) &&
    sender.frameId === 0 && /^https?:\/\//i.test(sender.url);
  if (!popup && !clicked) return false;
  sendLink(request?.url).then(respond, () => respond({ status: "missing", message: messages.missing }));
  return true;
});
