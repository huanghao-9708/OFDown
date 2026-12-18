// Generate the self-contained, offline reader. Inputs are trusted repository docs.
// Node 22.15+, marked 18.4.1. Only development needs the Markdown parser.
const fs = require("node:fs");
const path = require("node:path");
const { marked } = require("marked");
const root = path.resolve(__dirname, "..");
const dir = path.join(root, "doc/v1");
const sections = [
  ["product", "产品", "产品文档"],
  ["design", "设计", "设计文档"],
  ["technical", "技术", "技术文档"],
  ["guide", "使用", "使用指南"],
  ["browser", "浏览器", "浏览器连接"],
  ["verification", "验收", "验证报告"]
];
const read = p => fs.readFileSync(p, "utf8").replace(/^\uFEFF/, "");
const pad = n => String(n).padStart(2, "0");
const nav = [];
const bodies = [];
const images = new Map();
const version = read(path.join(root, "Cargo.toml")).match(/^version = "([^"]+)"/m)[1];
for (const [index, [slug, label, title]] of sections.entries()) {
  const src = slug === "browser" ? path.join(root, "browser/README.md") : path.join(dir, slug + ".md");
  const md = read(src);
  const links = new Map(sections.map(([key]) => [key + ".md", key]));
  links.set("../../browser/README.md", "browser");
  let anchor = 0;
  let html = marked.parse(md, { gfm: true, async: false })
    .replace(/<h1>[^<]*<\/h1>/, "<h1 tabindex=\"-1\">" + title + "</h1>")
    .replace(/<h2>(.*?)<\/h2>/g, (_, s) => {
      anchor += 1;
      return '<h2 id="' + slug + '-' + anchor + '" tabindex="-1"><span>' + pad(anchor) +
        '</span>' + s.replace(/^\d\d\s+/, "") + '</h2>';
    })
    .replace(/<a href="([^"]+)">([^<]+)<\/a>/g, (_, href, text) => {
      if (links.has(href)) return '<a href="#' + links.get(href) + '">' + text + '</a>';
      if (href === "../product.md" || href === "../v2/product.md")
        return '<span title="源码中的 ' + href.replace("../","doc/") + '">' + text + '</span>';
      if (!href.startsWith("https://")) throw new Error("Unexpected link " + href);
      return '<a target="_blank" rel="noopener noreferrer" href="' + href + '">' + text + ' ↗</a>';
    })
    .replace(/<table>/g, '<div class="table-wrap" tabindex="0"><table>')
    .replace(/<\/table>/g, "</table></div>")
    .replace(/<p><img src="\.\.\/demo\/([A-Za-z0-9-]+\.png)" alt="([^"]*)"\s*\/?><\/p>/g,
      (_, name, alt) => {
        const png = fs.readFileSync(path.join(dir, "../demo", name));
        if (!images.has(name)) images.set(name, "data:image/png;base64," + png.toString("base64"));
        const w = png.readUInt32BE(16), h = png.readUInt32BE(20);
        return '<figure><button type="button" class="shot" aria-label="放大图像 ' + alt + '">' +
          '<img data-shot="' + name + '" width="' + w + '" height="' + h + '" alt="' + alt +
          '"></button><figcaption>' + alt + '<span aria-hidden="true">放大 ↗</span></figcaption></figure>';
      });
  if (html.includes('<img src=') || /<script\b/i.test(html) || !html.includes("<h1") || anchor === 0)
    throw new Error("Check headings, images or raw HTML in " + src);
  nav.push('<a href="#' + slug + '">' + label + '</a>');
  const [next, , nextTitle] = sections[(index + 1) % sections.length];
  bodies.push('<article id="' + slug + '" data-label="' + title + '">' +
    '<div class="index-line">OFDOWN &nbsp; / &nbsp; ' + version + ' <span>' +
    pad(index + 1) + ' &nbsp; / &nbsp; ' + pad(sections.length) + '</span></div>' + html +
    '<div class="next"><a href="#' + slug + '">返回页首 ↑</a><a href="#' + next + '">' +
    nextTitle + ' &nbsp; →</a></div></article>');
}
const template = read(path.join(__dirname, "review-template.html"));
const output = template
  .replace("<!--NAV-->", () => nav.join(""))
  .replace("<!--DOCS-->", () => bodies.join("\n"))
  .replace("/*IMAGES*/{}", () => JSON.stringify(Object.fromEntries(images)))
  .replaceAll("{{VERSION}}", version);
fs.writeFileSync(path.join(dir, "review.html"), output);
console.log("Reader:", sections.length, "documents,", images.size, "offline screenshots,", Buffer.byteLength(output), "bytes");
