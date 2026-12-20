// Offline acceptance checks for scripts/roadmap.py, using the same runner as review.cjs.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { pathToFileURL } = require("node:url");
const { chromium } = require("playwright-core");
(async () => {
  const bin = process.env.OFDOWN_BROWSER || (process.platform === "win32"
    ? path.join(process.env["ProgramFiles(x86)"], "Microsoft/Edge/Application/msedge.exe")
    : "/usr/bin/chromium");
  const browser = await chromium.launch({executablePath:bin, headless:true});
  const page = await browser.newPage({offline:true, acceptDownloads:true});
  page.setDefaultTimeout(6000);
  const errors=[];
  page.on("pageerror",e=>errors.push(e.message));
  page.on("console",m=>{if(m.type()==="error")errors.push(m.text());});
  page.on("request",r=>{if(!/^(file|data|blob):/.test(r.url()))errors.push(r.url());});
  const url=pathToFileURL(path.resolve(__dirname,"../doc/roadmap/index.html")).href;
  try {
    for(const width of [1440,1100,970,820,390,320]){
      await page.setViewportSize({width,height:width>840?980:844});
      await page.goto(url+"#S01");
      await page.waitForSelector("details");
      const count=()=>page.locator("details").count();
      const wide=width>840;
      const stage=key=>wide?page.click('[data-stage="'+key+'"]'):page.selectOption("#stage",key);
      const fit=async()=>assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1),"overflow at "+width);
      assert.equal(await count(),11);
      await fit();
      if(process.env.OFDOWN_SCREENSHOTS&&(width===1440||width===390))
        await page.screenshot({path:"target/roadmap-"+width+".png"});
      await page.click("#trace-open");
      const time=()=>page.textContent("#elapsed");
      assert.equal(await time(),"10.511");
      assert.equal(await page.textContent("#activity"),"等待数据");
      assert.equal(await page.textContent("#speed"),"0.0");
      assert.equal(await page.textContent("#verified"),"4.00");
      assert.equal(await page.textContent("#received"),"5.34");
      assert.ok(await page.locator("#trace").evaluate(d=>d.scrollWidth<=d.clientWidth+1));
      if(process.env.OFDOWN_SCREENSHOTS&&(width===1440||width===390))
        await page.screenshot({path:"target/trace-"+width+".png"});
      await page.locator("#sample").press("ArrowRight");
      assert.equal(await time(),"10.806");
      await page.getByRole("button",{name:"恢复接收",exact:true}).click();
      assert.equal(await time(),"14.111");
      assert.equal(await page.textContent("#speed"),"216.0");
      const box=await page.locator("#plot").boundingBox();
      await page.mouse.move(box.x+10,box.y+15);
      await page.mouse.down();
      await page.mouse.move(box.x+box.width-0.5,box.y+15,{steps:5});
      await page.mouse.up();
      assert.equal(await time(),"23.185");
      const saved=page.waitForEvent("download");
      await page.click("#save-trace");
      const transfer=fs.readFileSync(path.resolve(__dirname,"../doc/roadmap/transfer.csv"),"utf8");
      assert.equal(fs.readFileSync(await (await saved).path(),"utf8"),transfer.replaceAll("\r\n","\n"));
      await page.keyboard.press("Escape");
      assert.equal(await page.locator("#screens .screenshot").count(),5);
      for(const button of await page.locator("#screens .screenshot").all()){
        await button.click();
        await page.locator("dialog img").evaluate(img=>img.decode());
        await page.keyboard.press("Escape");
      }
      await stage("S02");
      assert.equal(await count(),8);
      assert.match(await page.textContent("#status"),/1\.2\.0/);
      await page.getByRole("button",{name:"种子文件选择 ↗",exact:true}).click();
      await page.locator("#preview img").evaluate(img=>img.decode());
      await page.keyboard.press("Escape");
      await page.locator("summary").first().click();
      assert.equal(await page.locator("details[open]").count(),1);
      await fit();
      await page.click("#reset");
      assert.equal(await count(),258);
      await fit();
      if(width===1440){
        const parseCsv = text => {
          const clean = text.replace(/^\uFEFF/, "").replaceAll("\r\n", "\n");
          const rows = [];
          let row = [], cell = "", quoted = false;
          for (let i = 0; i < clean.length; i++) {
            const ch = clean[i];
            if (quoted) {
              if (ch === '"' && clean[i + 1] === '"') { cell += '"'; i++; }
              else if (ch === '"') quoted = false;
              else cell += ch;
            } else if (ch === '"') quoted = true;
            else if (ch === ',') { row.push(cell); cell = ""; }
            else if (ch === '\n') { row.push(cell); rows.push(row); row = []; cell = ""; }
            else cell += ch;
          }
          if (cell.length || row.length) { row.push(cell); rows.push(row); }
          return rows.filter(r => r.some(c => c.length));
        };
        const all=page.waitForEvent("download");
        await page.click("#export");
        const original=fs.readFileSync(path.resolve(__dirname,"../doc/roadmap/backlog.csv"),"utf8");
        const exported=fs.readFileSync(await (await all).path(),"utf8");
        assert.ok(exported.startsWith("\uFEFF"), "exported CSV should include UTF-8 BOM for Excel");
        assert.deepEqual(parseCsv(exported), parseCsv(original));
        await page.keyboard.press("Control+k");
        assert.equal(await page.evaluate(()=>document.activeElement.id),"search");
        await page.fill("#search","PeX XD-06.02");
        assert.equal(await count(),1);
        await page.fill("#search","");
        await page.goBack();
        assert.equal(await count(),8);
        await page.goForward();
        assert.equal(await count(),258);
      }
      await page.selectOption("#priority","P0");
      assert.equal(await count(),19);
      await page.fill("#search","XD-06.02");
      assert.equal(await count(),1);
      const pending=page.waitForEvent("download");
      await page.click("#export");
      const csv=fs.readFileSync(await (await pending).path(),"utf8");
      assert.ok(csv.startsWith("\uFEFF")&&csv.includes("XD-06.02")&&csv.includes("PeX")&&!csv.includes("XD-06.03"));
      await page.selectOption("#page","行为");
      assert.equal(await count(),0);
      assert.ok(await page.locator("#export").isDisabled());
      await stage("S03");
      assert.equal(await count(),15);
      assert.match(await page.textContent("#status"),/1\.3\.0/);
      for(const button of await page.locator("#screens .screenshot").all()){
        await button.click();
        await page.locator("#preview img").evaluate(img=>img.decode());
        await page.keyboard.press("Escape");
      }
      await fit();
      await stage("S04");
      assert.equal(await count(),15);
      assert.match(await page.textContent("#status"),/1\.4\.0/);
      assert.equal(await page.locator("#screens .screenshot").count(),2);
      for(const button of await page.locator("#screens .screenshot").all()){
        await button.click();
        await page.locator("#preview img").evaluate(img=>img.decode());
        await page.keyboard.press("Escape");
      }
      await fit();
      await stage("S05");
      assert.equal(await count(),39);
      assert.match(await page.textContent("#status"),/1\.5\.0/);
      assert.equal(await page.locator("#screens .screenshot").count(),3);
      for(const button of await page.locator("#screens .screenshot").all()){
        await button.click();
        await page.locator("#preview img").evaluate(img=>img.decode());
        await page.keyboard.press("Escape");
      }
      await fit();
      await stage("S06");
      assert.equal(await count(),65);
      assert.match(await page.textContent("#status"),/1\.6\.0/);
      assert.equal(await page.locator("#screens .screenshot").count(),3);
      for(const button of await page.locator("#screens .screenshot").all()){
        await button.click();
        await page.locator("#preview img").evaluate(img=>img.decode());
        await page.keyboard.press("Escape");
      }
      await fit();
      await stage("S07");
      assert.equal(await count(),46);
      assert.match(await page.textContent("#status"),/1\.7\.0/);
      assert.equal(await page.locator("#screens .screenshot").count(),3);
      for(const button of await page.locator("#screens .screenshot").all()){
        await button.click();
        await page.locator("#preview img").evaluate(img=>img.decode());
        await page.keyboard.press("Escape");
      }
      await fit();
      await stage("S08");
      assert.equal(await count(),31);
      assert.match(await page.textContent("#status"),/1\.8\.0/);
      assert.equal(await page.locator("#screens .screenshot").count(),2);
      for(const button of await page.locator("#screens .screenshot").all()){
        await button.click();
        await page.locator("#preview img").evaluate(img=>img.decode());
        await page.keyboard.press("Escape");
      }
      await fit();
      await stage("S09");
      assert.equal(await count(),28);
      assert.match(await page.textContent("#status"),/1\.9\.0/);
      assert.equal(await page.locator("#screens .screenshot").count(),1);
      for(const button of await page.locator("#screens .screenshot").all()){
        await button.click();
        await page.locator("#preview img").evaluate(img=>img.decode());
        await page.keyboard.press("Escape");
      }
      await fit();
      console.log("Stage selection, summary, 22 images, filters, trace, CSV and layout OK",width);
    }
    assert.deepEqual(errors,[]);
  } finally {await browser.close();}
})().catch(e=>{console.error(e);process.exitCode=1;});
