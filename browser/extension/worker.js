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
  started: "已接管并直接加入 OFDown 下载队列。",
  busy: "OFDown 正在编辑任务，请关闭弹窗后重试。",
  invalid: "请使用不带账号密码的 HTTP(S) 直链。",
  offline: "请先打开 OFDown 桌面版，再重新发送。",
  missing: "无法连接本机组件，请按说明注册浏览器连接。",
};

let cachedRules = null;
const handledDownloads = new Set();
const pendingDownloads = new Map();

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
      /[\s\u0000-\u001f\u007f]/.test(raw) || raw.length > 16384) return "invalid";
  let url;
  try {
    url = new URL(raw);
  } catch {
    return "invalid";
  }
  if (url.username || url.password || !url.hostname) return "invalid";
  url.hash = "";
  if (url.href.length > 16384) return "invalid";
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
    return Object.hasOwn(messages, reply?.status) ? reply.status : "missing";
  } catch {
    return "missing";
  }
}

async function sendLink(url, meta = null) {
  const status = await forward(url, meta);
  const message = status === "accepted" && meta?.autoStart ? messages.started : messages[status];
  await Promise.allSettled([
    webext.action.setBadgeBackgroundColor({ color: "#141414" }),
    webext.action.setBadgeText({ text: status === "accepted" ? "✓" : "!" }),
    webext.action.setTitle({ title: message }),
  ]);
  return { status, message };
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

async function takeoverDownload(item, allowPending, deferSuggest = false) {
  if (!webext.downloads || !policy || !item || !Number.isInteger(item.id)) return false;
  if (handledDownloads.has(item.id) || item.state === "complete" || item.state === "interrupted") {
    clearPending(item.id);
    return false;
  }
  const rules = cachedRules ?? await loadRules();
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
  rememberHandled(item.id);
  const targetUrl = policy.webUrl(item.finalUrl)?.href || policy.webUrl(item.url)?.href;
  if (!targetUrl) return false;
  // Chromium 延迟 suggest 期间下载处于确定目标阶段，不会弹「另存为」框也不会落盘
  if (!deferSuggest) {
    try {
      await webext.downloads.pause(item.id);
    } catch { /* 部分浏览器状态不允许暂停，后续仍会安全校验 */ }
  }
  const meta = buildMeta(item, rules);
  const result = await sendLink(targetUrl, meta);
  if (result.status === "accepted") {
    try {
      const [latest] = await webext.downloads.search({ id: item.id });
      if (latest && latest.state !== "complete") {
        await webext.downloads.cancel(item.id);
        await webext.downloads.erase({ id: item.id });
        return true;
      }
      return !latest;
    } catch { /* 若下载已自然完成或已被用户删除，绝不误删文件 */ }
    return false;
  }
  if (!deferSuggest) {
    try {
      await webext.downloads.resume(item.id);
    } catch { /* 桌面端未接收时尽力交还浏览器继续下载 */ }
  }
  return false;
}

if (webext.downloads) {
  if (webext.downloads.onDeterminingFilename) {
    webext.downloads.onDeterminingFilename.addListener((item, suggest) => {
      let finished = false;
      const finish = () => {
        if (finished) return;
        finished = true;
        clearTimeout(guard);
        try { suggest(); } catch { /* 下载可能已取消 */ }
      };
      // 极端异常情况下兜底放行，避免阻塞浏览器后续下载队列
      const guard = setTimeout(finish, 2500);
      takeoverDownload(item, false, true).then(
        cancelled => {
          clearTimeout(guard);
          if (cancelled) {
            finished = true;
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
