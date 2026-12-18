"use strict";
const webext = globalThis.browser ?? globalThis.chrome;

const menuId = "ofdown-send-link";
const host = "org.ofdown.bridge";
const messages = {
  accepted: "已发送，请在 OFDown 确认下载。",
  busy: "OFDown 正在编辑任务，请关闭弹窗后重试。",
  invalid: "请使用不带账号密码的 HTTP(S) 直链。",
  offline: "请先打开 OFDown 桌面版，再重新发送。",
  missing: "无法连接本机组件，请按说明注册浏览器连接。",
};

webext.runtime.onInstalled.addListener(() => {
  webext.contextMenus.create({
    id: menuId,
    title: "发送链接到 OFDown",
    contexts: ["link"],
    targetUrlPatterns: ["http://*/*", "https://*/*"],
  });
});

async function forward(raw) {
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
  try {
    const reply = await webext.runtime.sendNativeMessage(host, { url: url.href });
    return Object.hasOwn(messages, reply?.status) ? reply.status : "missing";
  } catch {
    return "missing";
  }
}

async function sendLink(url) {
  const status = await forward(url);
  const message = messages[status];
  await Promise.allSettled([
    webext.action.setBadgeBackgroundColor({ color: "#141414" }),
    webext.action.setBadgeText({ text: status === "accepted" ? "✓" : "!" }),
    webext.action.setTitle({ title: message }),
  ]);
  return { status, message };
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
