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

const capture = document.querySelector("#capture");
document.querySelector("#options").addEventListener("click", () => webext.runtime.openOptionsPage());
function showCapture(enabled) {
  capture.setAttribute("aria-pressed", String(enabled));
  capture.textContent = enabled ? "停止本页接管" : "接管本页下载链接";
}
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
