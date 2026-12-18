// Run with playwright-core and a Chromium executable that loads unpacked extensions.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");
const { chromium } = require("playwright-core");

async function test() {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), "ofdown-browser-ui-"));
  const folder = path.join(temp, "extension");
  fs.cpSync(path.resolve(__dirname, "../browser/extension"), folder, {recursive:true});
  const config = path.join(folder, "manifest.json");
  const manifest = JSON.parse(fs.readFileSync(config, "utf8"));
  // This temporary fixture can trigger injection without clicking the browser toolbar.
  manifest.host_permissions = ["http://127.0.0.1/*"];
  fs.writeFileSync(config, JSON.stringify(manifest));
  const requests = [];
  const server = http.createServer((request, response) => {
    if (request.url === "/") {
      response.writeHead(200, {"Content-Type":"text/html;charset=utf-8", "Set-Cookie":"fixture=browser-only; SameSite=Strict"});
      response.end('<a id="large" href="/large.zip" download>Large file</a> <a id="small" href="/small.zip" download>Small file</a>');
      return;
    }
    if (!["/large.zip","/small.zip"].includes(request.url)) { response.writeHead(404).end(); return; }
    requests.push({method:request.method,url:request.url,cookie:request.headers.cookie});
    const body = Buffer.alloc(request.url === "/large.zip" ? 2 * 1048576 : 64, 5);
    response.writeHead(200, {"Content-Length":body.length,"Content-Type":"application/zip","Content-Disposition":"attachment"});
    response.end(request.method === "HEAD" ? undefined : body);
  });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  const origin = `http://127.0.0.1:${server.address().port}`;
  const bin = process.env.OFDOWN_BROWSER || (process.platform === "win32"
    ? path.join(process.env["ProgramFiles(x86)"], "Microsoft/Edge/Application/msedge.exe")
    : "/usr/bin/chromium");
  let context;
  try {
    context = await chromium.launchPersistentContext(path.join(temp,"profile"),{
      executablePath:bin,headless:true,ignoreDefaultArgs:["--disable-extensions"],
      args:[`--disable-extensions-except=${folder}`,`--load-extension=${folder}`,"--no-first-run","--disable-background-networking"],
    });
    context.setDefaultTimeout(8000);
    const worker = context.serviceWorkers()[0] ?? await context.waitForEvent("serviceworker");
    await worker.evaluate(() => {
      globalThis.testMessages = [];
      chrome.runtime.sendNativeMessage = async (_host, message) => {
        testMessages.push(message);
        return {status:message.probe ? "ready" : "offline"};
      };
    });
    const page = await context.newPage();
    const options = await context.newPage();
    const extension = worker.url().replace(/\/worker\.js$/, "");
    await options.goto(`${extension}/options.html`);
    await options.click("#probe");
    await options.locator("#connection").filter({hasText:"正在运行"}).waitFor();
    await options.fill("#suffixes","zip");
    await options.fill("#minimumMiB","1");
    await options.fill("#types","application/zip");
    await options.click("button[type=submit]");
    await options.locator("#status").filter({hasText:"已保存"}).waitFor();
    await options.reload();
    await options.waitForFunction(() => document.querySelector("#minimumMiB").value === "1");
    assert.equal(await options.inputValue("#suffixes"),"zip");
    await options.fill("#link",`${origin}/large.zip`);
    await options.fill("#page",origin);
    await options.click("#preview");
    await options.locator("#match").filter({hasText:"初步匹配"}).waitFor();
    if (process.env.OFDOWN_SCREENSHOTS) {
      await options.setViewportSize({width:900,height:1000});
      await options.screenshot({path:"target/http-browser-rules.png",fullPage:true});
    }
    await page.goto(origin);
    const enabled = await worker.evaluate(async testOrigin => {
      const [tab] = await chrome.tabs.query({url:testOrigin+"/*"});
      const target = {tabId:tab.id};
      await chrome.scripting.executeScript({target,files:["rules.js"]});
      return (await chrome.scripting.executeScript({target,files:["capture.js"]}))[0].result;
    },origin);
    assert.equal(enabled,true);
    const download = async (id, modifiers=[]) => {
      const event = page.waitForEvent("download");
      await page.click(id,{modifiers});
      assert.equal(await (await event).failure(),null);
    };
    await download("#small");
    assert.deepEqual(await worker.evaluate(()=>testMessages),[{probe:true}]);
    await download("#large");
    assert.deepEqual(await worker.evaluate(()=>testMessages),[{probe:true},{url:origin+"/large.zip"}]);
    await download("#large", ["Shift"]);
    assert.equal(requests.filter(r=>r.method==="HEAD").length,2);
    assert.ok(requests.filter(r=>r.method==="HEAD").every(r=>!r.cookie));
    assert.ok(requests.filter(r=>r.method==="GET").every(r=>r.cookie === "fixture=browser-only"));
    await options.fill("#domains","127.0.0.1");
    await options.click("#preview");
    await options.locator("#match").filter({hasText:"命中排除域名"}).waitFor();
    await options.click("button[type=submit]");
    await options.locator("#status").filter({hasText:"已保存"}).waitFor();
    await download("#large");
    assert.equal(requests.filter(r=>r.method==="HEAD").length,2);
    assert.equal(requests.filter(r=>r.method==="GET").length,4);
    assert.equal((await worker.evaluate(()=>testMessages)).length,2);
    console.log("Options persistence, connection status, preview, same-origin HEAD, cookies, Shift and browser fallback OK");
  } finally {
    if (context) await context.close();
    await new Promise(resolve => server.close(resolve));
    fs.rmSync(temp,{recursive:true,force:true,maxRetries:3});
  }
}

test().catch(error => {console.error(error);process.exitCode=1;});
