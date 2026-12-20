"use strict";
const webext = globalThis.browser ?? globalThis.chrome;
const policy = globalThis.ofdownRules;
const element = id => document.getElementById(id);
const form = element("rules");
const statusLine = element("status");
const save = form.querySelector("button[type=submit]");

function show(options) {
  for (const key of Object.keys(policy.defaults)) {
    const field = element(key);
    if (field.type === "checkbox") field.checked = options[key];
    else field.value = options[key];
  }
}
function formRules() {
  return policy.parse({
    autoCapture: element("autoCapture").checked,
    autoStart: element("autoStart").checked,
    suffixes: element("suffixes").value,
    download: element("download").checked,
    excludeDomains: element("excludeDomains").checked,
    domains: element("domains").value,
    minimumMiB: element("minimumMiB").valueAsNumber,
    types: element("types").value,
  });
}

save.disabled = true;
show(policy.defaults);
webext.storage.local.get(policy.key).then(data => {
  show(policy.parse(data[policy.key]).options);
}).catch(() => { statusLine.textContent = "规则读取失败，可以保存当前设置以恢复。"; })
  .finally(() => { save.disabled = false; });
form.addEventListener("submit", async event => {
  event.preventDefault();
  statusLine.textContent = "";
  let options;
  try { options = formRules().options; }
  catch (error) { statusLine.textContent = error.message; return; }
  save.disabled = true;
  try {
    await webext.storage.local.set({ [policy.key]: options });
    statusLine.textContent = "规则已保存。";
  } catch { statusLine.textContent = "规则保存失败，请重试。"; }
  finally { save.disabled = false; }
});
element("reset").addEventListener("click", () => {
  show(policy.defaults);
  statusLine.textContent = "已填入默认值，保存后生效。";
});
element("preview").addEventListener("click", () => {
  const output = element("match");
  const link = policy.webUrl(element("link").value.trim());
  const rawPage = element("page").value.trim();
  const page = policy.webUrl(rawPage);
  if (!link || rawPage && !page) {
    output.textContent = "请输入有效的 HTTP(S) 链接。";
    return;
  }
  const descriptions = {
    excluded: "命中排除域名，交由浏览器处理。",
    unmatched: "文件后缀和 download 标记均未匹配。",
    eligible: "匹配。开启本页接管后，可发送到桌面版确认。",
    metadata: "初步匹配。实际点击时还需核对服务器响应头。",
    unknown: "需要同源响应头。跨源链接交由浏览器处理，未填页面时可补充后再检查。",
  };
  try {
    const rules = formRules();
    output.textContent = descriptions[policy.match(rules, link, page, element("marked").checked)];
  } catch (error) { output.textContent = error.message; }
});
element("extensionId").textContent = webext.runtime.id;
element("probe").addEventListener("click", async event => {
  const button = event.currentTarget;
  const output = element("connection");
  button.disabled = true;
  output.textContent = "正在检查…";
  try { output.textContent = (await webext.runtime.sendMessage({ type: "probe" })).message; }
  catch { output.textContent = "连接检查失败，请重新打开扩展设置。"; }
  finally { button.disabled = false; }
});
