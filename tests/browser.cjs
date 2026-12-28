// Run with node --test tests/browser.cjs. No browser account or installation needed.
const {test} = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const crypto = require("node:crypto");
const folder = path.join(__dirname, "../browser");
const read = name => fs.readFileSync(path.join(folder, name), "utf8");
const manifest = JSON.parse(read("extension/manifest.json"));
const firefox = JSON.parse(read("firefox-manifest.json"));
const native = JSON.parse(read("org.ofdown.bridge.json"));
const ffNative = JSON.parse(read("org.ofdown.bridge.firefox.json"));

test("package IDs, least privileges and native host agree", () => {
  const id = crypto.createHash("sha256").update(Buffer.from(manifest.key, "base64"))
    .digest("hex").slice(0, 32).replace(/./g, ch => String.fromCharCode(97 + parseInt(ch,16)));
  assert.deepEqual(native.allowed_origins, ["chrome-extension://" + id + "/"]);
  assert.deepEqual(ffNative.allowed_extensions, [firefox.browser_specific_settings.gecko.id]);
  for (const origin of [...native.allowed_origins, ...ffNative.allowed_extensions]) {
    assert.ok(read("../src/bridge.rs").includes(origin));
  }
  for (const m of [manifest,firefox]) {
    assert.deepEqual(m.permissions, ["contextMenus","nativeMessaging","activeTab","scripting","storage","downloads"]);
    assert.equal(m.host_permissions, undefined);
    assert.equal(m.content_scripts, undefined);
    assert.equal(m.options_ui.page, "options.html");
    assert.equal(m.version, read("../Cargo.toml").match(/^version = "(.+)"/m)[1]);
  }
  assert.deepEqual(firefox.background.scripts, ["rules.js","worker.js"]);
});

function setup(browser, reply) {
  const calls = [], events = {}, ui = {};
  const listen = name => ({addListener: fn => events[name] = fn});
  const api = {
    runtime: {
      id:"ofdown",
      getURL: name => "app://" + name,
      onInstalled:listen("installed"),
      onMessage:listen("message"),
      sendNativeMessage:async (host, msg) => {calls.push({host, ...msg}); return reply();},
    },
    contextMenus: {create: spec=>ui.spec=spec, onClicked:listen("click")},
    action:{
      setTitle:async ({title})=>ui.title=title,
      setBadgeText:async ({text})=>ui.badge=text,
      setBadgeBackgroundColor:async () => {},
    },
  };
  vm.runInNewContext(read("extension/worker.js"),{[browser]:api,URL});
  events.installed();
  return {ui,calls,events};
}

for (const browser of ["chrome","browser"]) {
  test(browser + " forwards just the selected link", async () => {
    const {ui,calls,events} = setup(browser, () => ({status:"accepted"}));
    assert.equal(ui.spec.contexts.join(","),"link");
    assert.deepEqual(Array.from(ui.spec.targetUrlPatterns), ["http://*/*","https://*/*"]);
    await events.click({menuItemId:"other",linkUrl:"https://example.org/file"});
    assert.equal(calls.length,0);
    await events.click({menuItemId:ui.spec.id,linkUrl:"https://example.org/file?key=Q+%2F#section",
      pageUrl:"https://private.example/",selectionText:"private"});
    assert.deepEqual(calls,[{host:native.name,url:"https://example.org/file?key=Q+%2F"}]);
    assert.equal(ui.badge,"✓");
    assert.ok(!ui.title.includes("example.org"));
  });
  test(browser + " rejects non-web sources and handles unavailable desktop", async () => {
    const {ui,calls,events} = setup(browser, () => {throw new Error("unregistered");});
    for (const linkUrl of ["magnet:?xt=x", "ftp://x/f","javascript:alert(1)","https://x\n/f",
      "https://user:p@host/f","file:///tmp/test.torrent","https://x/" + "a".repeat(17000)]) {
      await events.click({menuItemId:ui.spec.id,linkUrl});
    }
    assert.equal(calls.length,0);
    assert.equal(ui.badge,"!");
    assert.equal(events.message({url:"https://x/"},{url:"https://other/",id:"ofdown"},()=>{}),false);
    const r = await new Promise(resolve => events.message({url:"https://example.org/"},
       {url:"app://popup.html",id:"ofdown"},resolve));
    assert.equal(r.status,"missing");
    assert.equal(calls.length,1);
  });
}

test("only trusted top-level extension contexts may forward page clicks", async () => {
  const {events,calls}=setup("chrome",()=>({status:"accepted"}));
  const linked={id:"ofdown",tab:{id:7},frameId:0,url:"https://page.example/"};
  const req={type:"capture",url:"https://example.org/large.zip"};
  for (const sender of [{...linked,id:"other"},{...linked,frameId:2},{...linked,url:"file:///local"}]) {
    assert.equal(events.message(req,sender,()=>{}),false);
  }
  assert.equal(events.message({url:req.url},linked,()=>{}),false);
  const answer=await new Promise(resolve=>events.message(req,linked,resolve));
  assert.equal(answer.status,"accepted");
  assert.equal(calls.length,1);
});

test("connection check is read-only and restricted to options", async () => {
  for (const status of ["ready", "offline", "busy", "invalid", "missing"]) {
    const {events,calls,ui} = setup("chrome", () => {
      if (status === "missing") throw new Error("not registered");
      return {status};
    });
    const request = {type:"probe"};
    assert.equal(events.message(request,{url:"https://x/",id:"ofdown"},()=>{}),false);
    const answer = await new Promise(resolve => events.message(request,{url:"app://options.html",id:"ofdown"},resolve));
    assert.equal(answer.status,status);
    assert.ok(answer.message);
    assert.deepEqual(calls,[{host:native.name,probe:true}]);
    assert.equal(ui.badge,undefined);
  }
});

function pageCapture() {
  class Link {
    href="https://downloads.example/file.zip?x=1";
    isConnected=true;
    count=0;
    attrs=new Set();
    hasAttribute(name){return this.attrs.has(name)}
    click(){this.count++}
  }
  const handlers={},requests=[];
  const head = [];
  const settings = {};
  let reply = async () => ({status:"accepted"});
  let response = async () => ({status:200,headers:new Headers({"content-length":"1048576","content-type":"video/mp4"})});
  const emitter={
    addEventListener:(name,fn)=>{handlers[name]=fn;},
    removeEventListener:(name,fn)=>{assert.equal(handlers[name],fn);delete handlers[name];},
  };
  const ctx=vm.createContext({
    document:emitter,window:emitter,URL,HTMLAnchorElement:Link,AbortSignal,
    location:{href:"https://downloads.example/page"},
    fetch:async (url, options)=>{head.push({url,...options});return response();},
    browser:{
      storage:{local:{get:async key=>({[key]:settings[key]})},onChanged:{
        addListener:fn=>handlers.changed=fn,removeListener:()=>delete handlers.changed}},
      runtime:{id:"ofdown",onMessage:{addListener:fn=>handlers.query=fn,removeListener:()=>delete handlers.query},
        sendMessage:async msg=>{requests.push(msg.url);return reply();}}
    }
  });
  vm.runInContext(read("extension/rules.js"),ctx);
  const toggle=()=>vm.runInContext(read("extension/capture.js"),ctx);
  const link=new Link();
  const click=options=>{
    let blocked=false;
    const done = handlers.click({isTrusted:true,cancelable:true,button:0,composedPath:()=>[{},link],
      preventDefault:()=>blocked=true,stopImmediatePropagation(){},...options});
    return {done,blocked};
  };
  return {ctx,requests,head,handlers,link,toggle,click,settings,
    setReply:fn=>reply=fn,setResponse:fn=>response=fn};
}

test("per-page takeover ignores navigation and synthetic clicks, falls back once and unloads",async()=>{
  const {link,toggle,click,handlers,requests,head,setReply}=pageCapture();
  assert.equal(await toggle(),true);
  const run = async options => {
    const event = click(options);
    await event.done;
    return event.blocked;
  };
  for(const ev of [{isTrusted:false},{defaultPrevented:true},{shiftKey:true},{altKey:true},{ctrlKey:true},{metaKey:true},{button:1},{cancelable:false}]){
    assert.equal(await run(ev),false);
  }
  assert.equal(requests.length,0);
  assert.equal(await run(),true);
  assert.equal(link.count,0);
  assert.equal(await run(),true);
  assert.equal(requests.length,1);
  link.href="https://downloads.example/offline.zip";
  setReply(async()=>({status:"offline"}));
  assert.equal(await run(),true);
  assert.equal(link.count,1);
  for(const url of ["https://downloads.example/blog","https://a:b@host/file.zip","blob:http://test/123.zip"]){
    link.href=url;
    assert.equal(await run(),false);
  }
  link.href="https://downloads.example/noextension";
  link.attrs.add("download");
  assert.equal(await run(),true);
  assert.equal(link.count,2);
  assert.equal(head.length,0);
  assert.equal(await toggle(),false);
  assert.equal(Object.keys(handlers).length,0);
  assert.equal(await toggle(),true);
  handlers.pagehide();
  assert.equal(Object.keys(handlers).length,0);
});

test("domain rules apply at hostname boundaries and preview never needs a network request", () => {
  const {ctx} = pageCapture();
  const policy = ctx.ofdownRules;
  const rules = policy.parse({domains:"Blocked.Example.，例子.测试", suffixes:".tar.gz MP4"});
  const check = (href,page,marked=false) => policy.match(rules,policy.webUrl(href),policy.webUrl(page),marked);
  assert.equal(check("https://cdn.blocked.example/f.tar.gz"),"excluded");
  assert.equal(check("https://notblocked.example/f.%74ar.gz", "https://例子.测试/"),"excluded");
  assert.equal(check("https://notblocked.example/f.%74ar.gz"),"eligible");
  assert.equal(check("https://notblocked.example/f.html?file=.mp4"),"unmatched");
  assert.equal(check("https://notblocked.example/f",undefined,true),"eligible");
  for (const change of [{domains:"https://x/"},{domains:"*.x"},{suffixes:"[zip]"},{minimumMiB:-1},{types:"video"}]) {
    assert.throws(() => policy.parse(change));
  }
});

test("HEAD filters require observed same-origin size and type, with one fallback for rapid repeats", async () => {
  const {link,toggle,click,handlers,requests,head,setReply,setResponse,settings} = pageCapture();
  settings.captureRules = {minimumMiB:1,types:"video/*"};
  await toggle();
  let answer;
  setReply(()=>new Promise(resolve=>{answer=resolve;}));
  const first=click();
  assert.equal(first.blocked,true);
  assert.equal(click().blocked,true);
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(head.length,1);
  assert.deepEqual(Object.fromEntries(Object.entries(head[0]).filter(([key])=>key!=="signal")),{
    url:link.href,method:"HEAD",mode:"same-origin",credentials:"omit",cache:"no-store",redirect:"error",referrerPolicy:"no-referrer"
  });
  assert.equal(requests.length,1);
  answer({status:"busy"});
  await first.done;
  assert.equal(link.count,1);
  for (const headers of [{"content-type":"video/mp4"},{"content-length":"1","content-type":"video/mp4"},
    {"content-length":"1048576","content-type":"text/html"},{"content-length":"1048576","content-type":"video/mp4","content-encoding":"gzip"}]) {
    setResponse(async()=>({status:200,headers:new Headers(headers)}));
    await click().done;
  }
  setResponse(async()=>{throw new Error("timed out or redirected");});
  await click().done;
  assert.equal(link.count,6);
  assert.equal(requests.length,1);
  link.href="https://cross.example/f.zip";
  assert.equal(click().blocked,false);
  assert.equal(head.length,6);
  handlers.changed({captureRules:{newValue:{excludeDomains:true,domains:"cross.example"}}},"local");
  assert.equal(click().blocked,false);
});

function setupDownloads(browser, { chromiumStyle = true, initialRules = {}, nativeReply = () => ({ status: "accepted" }), searchItem = null } = {}) {
  const calls = [], events = {}, dlActions = [], ui = {}, storage = { captureRules: initialRules };
  const listen = name => ({ addListener: fn => events[name] = fn });
  const downloads = {
    pause: async id => { dlActions.push(["pause", id]); },
    resume: async id => { dlActions.push(["resume", id]); },
    cancel: async id => { dlActions.push(["cancel", id]); },
    erase: async ({ id }) => { dlActions.push(["erase", id]); },
    search: async ({ id }) => {
      if (typeof searchItem === "function") return searchItem(id);
      return searchItem ? [searchItem] : [{ id, state: "in_progress" }];
    },
  };
  if (chromiumStyle) {
    downloads.onDeterminingFilename = listen("determining");
  } else {
    downloads.onCreated = listen("created");
    downloads.onChanged = listen("changed");
  }
  const api = {
    runtime: {
      id: "ofdown",
      getURL: name => "app://" + name,
      onInstalled: listen("installed"),
      onMessage: listen("message"),
      sendNativeMessage: async (host, msg) => { calls.push({ host, ...msg }); return nativeReply(msg); },
    },
    storage: {
      local: { get: async key => ({ [key]: storage[key] }) },
      onChanged: listen("storageChanged"),
    },
    contextMenus: { create: spec => ui.spec = spec, onClicked: listen("click") },
    action: {
      setTitle: async ({ title }) => ui.title = title,
      setBadgeText: async ({ text }) => ui.badge = text,
      setBadgeBackgroundColor: async () => {},
    },
    downloads,
  };
  const ctx = vm.createContext({ [browser]: api, URL, setTimeout, clearTimeout });
  vm.runInContext(read("extension/rules.js"), ctx);
  vm.runInContext(read("extension/worker.js"), ctx);
  events.installed();
  return { ctx, ui, calls, events, dlActions, storage };
}

test("download takeover rules match metadata, filename, referrer and boundaries", () => {
  const { ctx } = setupDownloads("chrome");
  const policy = ctx.ofdownRules;
  assert.equal(policy.sanitizeFilename("C:\\Users\\demo\\archive.zip"), "archive.zip");
  assert.equal(policy.sanitizeFilename("../evil.exe"), "");
  assert.equal(policy.sanitizeFilename("file\u0000.zip"), "");
  const off = policy.parse({});
  assert.equal(policy.matchDownload(off, { id: 1, url: "https://a.example/x.zip" }), "disabled");
  const rules = policy.parse({ autoCapture: true, domains: "skip.example", minimumMiB: 2, types: "application/zip" });
  assert.equal(policy.matchDownload(rules, {
    id: 1, url: "https://cdn.example/dl?id=1", finalUrl: "https://cdn.example/pkg.zip",
    filename: "C:\\Downloads\\pkg.zip", referrer: "https://app.example/dl", mime: "application/zip", totalBytes: 3 * 1048576,
  }), "eligible");
  assert.equal(policy.matchDownload(rules, {
    id: 2, url: "https://cdn.example/pkg.zip", referrer: "https://sub.skip.example/", mime: "application/zip", totalBytes: 3 * 1048576,
  }), "excluded");
  assert.equal(policy.matchDownload(rules, {
    id: 3, byExtensionId: "other", url: "https://cdn.example/pkg.zip", mime: "application/zip", totalBytes: 3 * 1048576,
  }), "excluded");
  assert.equal(policy.matchDownload(rules, {
    id: 4, url: "https://cdn.example/pkg.zip", totalBytes: 1024, mime: "application/zip",
  }), "unmatched");
  assert.equal(policy.matchDownload(rules, {
    id: 5, url: "https://cdn.example/pkg.zip", totalBytes: -1, mime: "",
  }, true), "pending");
  assert.equal(policy.matchDownload(rules, {
    id: 6, url: "https://cdn.example/pkg.zip", totalBytes: -1, mime: "",
  }, false), "unmatched");
  const sizeOnly = policy.parse({ autoCapture: true, suffixes: "", minimumMiB: 1 });
  assert.equal(policy.matchDownload(sizeOnly, { id: 7, url: "https://cdn.example/blob", totalBytes: 2 * 1048576 }), "eligible");
});

test("chromium onDeterminingFilename forwards metadata without cookies and cleans accepted download", async () => {
  const { events, calls, dlActions, ui } = setupDownloads("chrome", {
    chromiumStyle: true,
    initialRules: { autoCapture: true, autoStart: true },
    nativeReply: () => ({ status: "accepted", taskId: "task-42" }),
  });
  let suggested = false;
  const asyncWait = events.determining({
    id: 42,
    state: "in_progress",
    url: "https://origin.example/redir",
    finalUrl: "https://cdn.example/release.zip#frag",
    filename: "C:\\Users\\hao\\Downloads\\release.zip",
    referrer: "https://origin.example/page#section",
    mime: "application/zip",
    totalBytes: 4096,
  }, () => { suggested = true; });
  assert.equal(asyncWait, true);
  assert.equal(suggested, false);
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.deepEqual(calls, [{
    host: native.name,
    url: "https://cdn.example/release.zip",
    filename: "release.zip",
    referrer: "https://origin.example/page",
    mime: "application/zip",
    fileSize: 4096,
    autoStart: true,
  }]);
  // 已接管并取消时不得调用 suggest，避免 Chrome 弹出「另存为」对话框
  assert.equal(suggested, false);
  assert.deepEqual(dlActions, [["cancel", 42], ["erase", 42]]);
  assert.equal(ui.badge, "✓");
});

test("chromium resumes browser download via suggest when desktop rejects and never erases completed files", async () => {
  let busySuggested = false;
  const busy = setupDownloads("chrome", {
    chromiumStyle: true,
    initialRules: { autoCapture: true },
    nativeReply: () => ({ status: "offline" }),
  });
  assert.equal(busy.events.determining({
    id: 7, state: "in_progress", url: "https://cdn.example/a.zip", filename: "a.zip",
  }, () => { busySuggested = true; }), true);
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(busySuggested, true);
  assert.deepEqual(busy.dlActions, []);
  assert.equal(busy.ui.badge, "!");

  let doneSuggested = false;
  const done = setupDownloads("chrome", {
    chromiumStyle: true,
    initialRules: { autoCapture: true },
    searchItem: { id: 8, state: "complete" },
  });
  assert.equal(done.events.determining({
    id: 8, state: "in_progress", url: "https://cdn.example/tiny.zip", filename: "tiny.zip",
  }, () => { doneSuggested = true; }), true);
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(doneSuggested, true);
  assert.deepEqual(done.dlActions, []);
});

test("firefox waits on onCreated/onChanged until metadata resolves before takeover", async () => {
  const resolved = {
    id: 19,
    state: "in_progress",
    url: "https://origin.example/download",
    finalUrl: "https://cdn.example/setup.exe",
    filename: "/tmp/setup.exe",
    mime: "application/octet-stream",
    totalBytes: 5 * 1048576,
  };
  const { events, calls, dlActions } = setupDownloads("browser", {
    chromiumStyle: false,
    initialRules: { autoCapture: true, autoStart: true, minimumMiB: 1 },
    nativeReply: () => ({ status: "accepted", taskId: "task-19" }),
    searchItem: () => [resolved],
  });
  events.created({ id: 19, state: "in_progress", url: "https://origin.example/download", filename: "", totalBytes: -1 });
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(calls.length, 0);
  events.changed({ id: 19, filename: { current: "/tmp/setup.exe" }, totalBytes: { current: 5 * 1048576 } });
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "https://cdn.example/setup.exe");
  assert.equal(calls[0].filename, "setup.exe");
  assert.deepEqual(dlActions, [["pause", 19], ["cancel", 19], ["erase", 19]]);
});

test("confirm mode cancels browser download once dialog opens, while failures and late replies fall back safely", async () => {
  // 1. 确认模式返回 opened：OFDown 已弹出确认窗口，应取消并清理浏览器下载且不得调用 suggest（防止弹保存文件框）
  let openedSuggested = false;
  const opened = setupDownloads("chrome", {
    chromiumStyle: true,
    initialRules: { autoCapture: true, autoStart: false },
    nativeReply: () => ({ status: "opened" }),
  });
  opened.events.determining({
    id: 101, state: "in_progress", url: "https://cdn.example/confirm.zip", filename: "confirm.zip",
  }, () => { openedSuggested = true; });
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(openedSuggested, false);
  assert.deepEqual(opened.dlActions, [["cancel", 101], ["erase", 101]]);
  assert.equal(opened.ui.badge, "✓");

  // 1b. 确认模式下桌面繁忙或拒绝：放行交还浏览器原下载
  let confirmBusySuggested = false;
  const confirmBusy = setupDownloads("chrome", {
    chromiumStyle: true,
    initialRules: { autoCapture: true, autoStart: false },
    nativeReply: () => ({ status: "busy" }),
  });
  confirmBusy.events.determining({
    id: 103, state: "in_progress", url: "https://cdn.example/busy.zip", filename: "busy.zip",
  }, () => { confirmBusySuggested = true; });
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(confirmBusySuggested, true);
  assert.deepEqual(confirmBusy.dlActions, []);

  // 1c. Firefox 确认模式返回 opened：先 pause，确认弹窗打开后 cancel 并 erase
  const ffConfirm = setupDownloads("browser", {
    chromiumStyle: false,
    initialRules: { autoCapture: true, autoStart: false },
    nativeReply: () => ({ status: "opened" }),
  });
  ffConfirm.events.created({
    id: 104, state: "in_progress", url: "https://cdn.example/ff.zip", filename: "/tmp/ff.zip",
  });
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.deepEqual(ffConfirm.dlActions, [["pause", 104], ["cancel", 104], ["erase", 104]]);

  // 2. 自动模式缺少 taskId 的 accepted：严禁取消浏览器原下载
  let noIdSuggested = false;
  const noId = setupDownloads("chrome", {
    chromiumStyle: true,
    initialRules: { autoCapture: true, autoStart: true },
    nativeReply: () => ({ status: "accepted" }),
  });
  noId.events.determining({
    id: 102, state: "in_progress", url: "https://cdn.example/noid.zip", filename: "noid.zip",
  }, () => { noIdSuggested = true; });
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(noIdSuggested, true);
  assert.deepEqual(noId.dlActions, []);

  // 3. 重复投递自动接管只发送一次宿主请求
  const dup = setupDownloads("chrome", {
    chromiumStyle: true,
    initialRules: { autoCapture: true, autoStart: true },
    nativeReply: () => ({ status: "accepted", taskId: "task-dup" }),
  });
  dup.events.determining({
    id: 201, state: "in_progress", url: "https://cdn.example/dup.zip", filename: "dup.zip",
  }, () => {});
  await new Promise(resolve => setTimeout(resolve, 20));
  let dupSuggested = false;
  dup.events.determining({
    id: 202, state: "in_progress", url: "https://cdn.example/dup.zip", filename: "dup.zip",
  }, () => { dupSuggested = true; });
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(dup.calls.length, 1);
  assert.equal(dupSuggested, true);

  // 4. 宿主迟到回执（超过 2.5s 放行窗口）不得取消已放行下载
  let lateSuggested = false;
  const late = setupDownloads("chrome", {
    chromiumStyle: true,
    initialRules: { autoCapture: true, autoStart: true },
    nativeReply: () => new Promise(resolve => setTimeout(() => resolve({ status: "accepted", taskId: "late-1" }), 2700)),
  });
  late.events.determining({
    id: 301, state: "in_progress", url: "https://cdn.example/late.zip", filename: "late.zip",
  }, () => { lateSuggested = true; });
  await new Promise(resolve => setTimeout(resolve, 2900));
  assert.equal(lateSuggested, true);
  assert.deepEqual(late.dlActions, []);
});
