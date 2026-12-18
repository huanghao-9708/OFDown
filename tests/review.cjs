// Optional browser check of the generated offline documentation.
// Set OFDOWN_BROWSER to a Chromium-compatible executable if Edge is unavailable.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { pathToFileURL } = require("node:url");
const { chromium } = require("playwright-core");

(async () => {
  const bin = process.env.OFDOWN_BROWSER || (process.platform === "win32"
    ? path.join(process.env["ProgramFiles(x86)"], "Microsoft/Edge/Application/msedge.exe")
    : "/usr/bin/chromium");
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), "ofdown-reader-"));
  const file = path.join(temp, "offline.html");
  fs.copyFileSync(path.resolve(__dirname, "../doc/v1/review.html"), file);
  const url = pathToFileURL(file).href;
  let browser;
  try {
    browser = await chromium.launch({executablePath: bin, headless: true});
    const page = await browser.newPage({offline: true});
    const errors = [];
    page.setDefaultTimeout(7000);
    page.on("pageerror", error => errors.push(error.message));
    page.on("console", message => {
      if (message.type() === "error") errors.push(message.text());
    });
    page.on("request", request => {
      if (!request.url().startsWith("file:") && !request.url().startsWith("data:"))
        errors.push(request.url());
    });
    for (const width of [1440, 970, 881, 768, 390, 320]) {
      await page.setViewportSize({width, height: width > 880 ? 960 : 844});
      await page.goto(url);
      const buttons = await page.locator("nav a").all();
      assert.equal(buttons.length, 6);
      for (const button of buttons) {
        await button.click();
        const key = await button.getAttribute("href");
        await page.waitForSelector(key + ":visible");
        await page.locator("article:visible img").evaluateAll(images => Promise.all(images.map(i => i.decode())));
        const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
        assert.ok(overflow <= 1, key + " at " + width + " overflow px=" + overflow);
        if (process.env.OFDOWN_SCREENSHOTS && (width === 1440 || width === 390) && key === "#product") {
          await page.screenshot({path: "target/doc-" + width + ".png"});
        }
        if (width < 881) await page.locator("#toc-head").click();
        const first = page.locator("#toc a").first();
        const destination = await first.getAttribute("href");
        await first.click();
        await page.waitForURL(url + destination);
        const y = await page.locator(destination).evaluate(h =>
          h.getBoundingClientRect().top - document.querySelector("header").getBoundingClientRect().bottom);
        assert.ok(y > -2 && y < 55, key + " section underneath nav " + y);
      }
      console.log("Offline navigation, images, section anchors", width, "px OK");
    }
    await page.locator('nav a[href="#design"]').click();
    await page.waitForSelector("#design:visible");
    await page.locator("#design .shot").first().click();
    await page.waitForSelector("#preview[open] img");
    await page.locator("#zoom").click();
    assert.ok(await page.locator("#stage").evaluate(el=>el.scrollWidth > el.clientWidth));
    await page.locator("#zoom").click();
    assert.ok(await page.locator("#stage").evaluate(el=>el.scrollWidth <= el.clientWidth + 1));
    await page.keyboard.press("Escape");
    await page.keyboard.press("Control+k");
    await page.fill("#query", "BitTorrent");
    await page.keyboard.press("Enter");
    await page.waitForSelector("#technical:visible");
    await page.locator("#theme").click();
    assert.equal(await page.locator("html.dark").count(), 1);
    await page.keyboard.press("Control+k");
    await page.fill("#query", "fixture-does-not-match");
    assert.equal(await page.locator("#matches a").count(), 0);
    await page.keyboard.press("Escape");
    await page.waitForSelector("dialog[open]", {state: "detached"});
    await page.emulateMedia({media: "print"});
    assert.equal(await page.locator("article:visible").count(), 1);
    assert.equal(await page.locator("header:visible").count(), 0);
    const pdf = await page.pdf({format:"A4", margin:{top:"15mm",right:"15mm",bottom:"15mm",left:"15mm"}});
    assert.ok(pdf.length > 20000);
    if (process.env.OFDOWN_SCREENSHOTS) fs.writeFileSync("target/doc-print.pdf",pdf);
    assert.deepEqual(errors, []);
    console.log("Zoom, full-text search, theme, print, no external requests OK");
  } finally {
    await browser?.close();
    fs.rmSync(file, {force: true});
    fs.rmdirSync(temp);
  }
})().catch(e => { console.error(e); process.exitCode = 1; });
