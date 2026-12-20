"use strict";
const webext = globalThis.browser ?? globalThis.chrome;

const statusLine = document.querySelector("output");
const field = document.querySelector("input");
const button = document.querySelector("button");
webext.action.getTitle({}).then(title => {
  if (title && title !== webext.runtime.getManifest().action.default_title && !field.value) {
    statusLine.textContent = title;
  }
});

const policy = globalThis.ofdownRules;
const autoCapture = document.querySelector("#auto-capture");
const autoStart = document.querySelector("#auto-start");
const capture = document.querySelector("#capture");
document.querySelector("#options").addEventListener("click", () => webext.runtime.openOptionsPage());
function showAutoCapture(enabled) {
  autoCapture.setAttribute("aria-pressed", String(enabled));
  autoCapture.textContent = enabled ? "已开启全局自动接管（点击暂停）" : "开启全局自动接管下载";
}
function showCapture(enabled) {
  capture.setAttribute("aria-pressed", String(enabled));
  capture.textContent = enabled ? "停止本页接管" : "接管本页下载链接";
}
async function readOptions() {
  const data = await webext.storage.local.get(policy.key);
  return policy.parse(data?.[policy.key]).options;
}
async function updateOptions(patch) {
  const current = await readOptions();
  const next = { ...current, ...patch };
  await webext.storage.local.set({ [policy.key]: next });
  return next;
}
readOptions().then(options => {
  showAutoCapture(options.autoCapture);
  autoStart.checked = options.autoStart;
}).catch(() => {});
autoCapture.addEventListener("click", async () => {
  autoCapture.disabled = true;
  try {
    const enabled = autoCapture.getAttribute("aria-pressed") !== "true";
    await updateOptions({ autoCapture: enabled });
    showAutoCapture(enabled);
    statusLine.textContent = enabled ? "已开启全局下载接管，匹配规则的下载将转交 OFDown。" : "已暂停全局下载接管，恢复由浏览器下载。";
  } catch {
    statusLine.textContent = "保存设置失败，请打开接管规则页重试。";
  } finally {
    autoCapture.disabled = false;
  }
});
autoStart.addEventListener("change", async () => {
  autoStart.disabled = true;
  try {
    const direct = autoStart.checked;
    await updateOptions({ autoStart: direct });
    statusLine.textContent = direct ? "接管后将直接加入 OFDown 下载队列。" : "接管后将在 OFDown 弹出确认框。";
  } catch {
    autoStart.checked = !autoStart.checked;
    statusLine.textContent = "保存设置失败，请重试。";
  } finally {
    autoStart.disabled = false;
  }
});
async function activeTab() {
  const [tab] = await webext.tabs.query({ active: true, currentWindow: true });
  if (!Number.isInteger(tab?.id) || !/^https?:\/\//i.test(tab.url)) throw new Error();
  return tab.id;
}
activeTab().then(tabId => webext.tabs.sendMessage(tabId, { type:"capture-status" }, {frameId:0}))
  .then(state => showCapture(Boolean(state?.enabled))).catch(() => {});
capture.addEventListener("click", async () => {
  capture.disabled = true;
  try {
    const tabId = await activeTab();
    const target = { tabId };
    await webext.scripting.executeScript({ target, files: ["rules.js"] });
    const [execution] = await webext.scripting.executeScript({ target, files: ["capture.js"] });
    if (typeof execution?.result !== "boolean") throw new Error();
    showCapture(execution.result);
    statusLine.textContent = execution.result ? "已开启，下载需在桌面版确认。" : "已恢复由浏览器处理下载。";
  } catch {
    statusLine.textContent = "当前页面不支持接管，可右键发送链接。";
  } finally {
    capture.disabled = false;
  }
});
webext.action.setBadgeText({ text: "" });

document.querySelector("form").addEventListener("submit", async event => {
  event.preventDefault();
  button.disabled = true;
  field.readOnly = true;
  statusLine.textContent = "正在发送…";
  try {
    const reply = await webext.runtime.sendMessage({ url: field.value.trim() });
    statusLine.textContent = reply.message;
    if (reply.status === "accepted") field.value = "";
  } catch {
    statusLine.textContent = "发送失败，请重新打开扩展。";
  } finally {
    button.disabled = false;
    field.readOnly = false;
  }
});
