// Shared by the options page and the isolated click handler.
globalThis.ofdownRules = (() => {
  "use strict";
  const key = "captureRules";
  const defaults = Object.freeze({
    suffixes: "zip 7z rar gz xz bz2 tgz tar iso msi exe dmg pkg deb rpm apk pdf epub mp4 mov mkv webm mp3 flac wav m3u8",
    download: true,
    excludeDomains: true,
    domains: "",
    minimumMiB: 0,
    types: "",
  });
  const tokens = text => [...new Set(text.trim().toLowerCase().split(/[\s,，]+/).filter(Boolean))];
  const validType = /^[a-z0-9!#$&^_.+-]+\/(?:[a-z0-9!#$&^_.+-]+|\*)$/;

  function parse(raw) {
    const options = { ...defaults, ...raw };
    const { suffixes, download, excludeDomains, domains, minimumMiB, types } = options;
    if (![suffixes, domains, types].every(value => typeof value === "string" && value.length <= 2048) ||
        typeof download !== "boolean" || typeof excludeDomains !== "boolean") {
      throw new Error("规则格式有误，文本每项最多 2048 个字符。");
    }
    if (!Number.isInteger(minimumMiB) || minimumMiB < 0 || minimumMiB > 1048576) {
      throw new Error("最小大小需为 0–1048576 MiB 的整数。");
    }
    const extensions = tokens(suffixes).map(suffix => suffix.replace(/^\./, ""));
    if (extensions.some(suffix => !/^[a-z0-9]+(?:[._-][a-z0-9]+)*$/.test(suffix))) {
      throw new Error("后缀仅填写文件扩展名，例如 zip 或 tar.gz。");
    }
    const hosts = tokens(domains).map(domain => {
      const invalid = "排除列表只填写域名，例如 example.org，可匹配其子域名。";
      if (/[\/:@?#%*\\]/.test(domain)) throw new Error(invalid);
      let host;
      try { host = new URL(`https://${domain}/`).hostname.replace(/\.$/, ""); }
      catch { throw new Error(invalid); }
      if (!/^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)*$/.test(host)) {
        throw new Error(invalid);
      }
      return host;
    });
    const contentTypes = tokens(types);
    if (contentTypes.some(type => !validType.test(type))) {
      throw new Error("内容类型格式示例为 application/zip 或 video/*。");
    }
    return {
      options: { suffixes, download, excludeDomains, domains, minimumMiB, types },
      extensions, hosts, contentTypes, minimumBytes: minimumMiB * 1048576,
    };
  }

  function webUrl(raw) {
    if (typeof raw !== "string" || !/^https?:\/\//i.test(raw) || raw.length > 16384 || /[\s\u0000-\u001f\u007f]/.test(raw)) return null;
    try {
      const url = new URL(raw);
      if (!url.hostname || url.username || url.password) return null;
      url.hash = "";
      return url.href.length <= 16384 ? url : null;
    } catch { return null; }
  }

  function match(rules, url, page, download) {
    const excluded = candidate => {
      const hostname = candidate?.hostname.replace(/\.$/, "");
      return rules.hosts.some(host => hostname === host || hostname?.endsWith(`.${host}`));
    };
    if (rules.options.excludeDomains && (excluded(url) || excluded(page))) return "excluded";
    let name = url.pathname.slice(url.pathname.lastIndexOf("/") + 1);
    try { name = decodeURIComponent(name); } catch { /* Match the URL spelling. */ }
    const suffixMatch = rules.extensions.some(suffix => name.toLowerCase().endsWith(`.${suffix}`));
    if (!suffixMatch && !(download && rules.options.download)) return "unmatched";
    if (!rules.minimumBytes && !rules.contentTypes.length) return "eligible";
    return page?.origin === url.origin ? "metadata" : "unknown";
  }

  function matchHeaders(rules, headers) {
    if (rules.minimumBytes) {
      const encoding = headers.get("content-encoding");
      const length = headers.get("content-length");
      if (encoding && encoding.toLowerCase() !== "identity" || !/^\d+$/.test(length ?? "")) return false;
      const bytes = Number(length);
      if (!Number.isSafeInteger(bytes) || bytes < rules.minimumBytes) return false;
    }
    if (rules.contentTypes.length) {
      const type = headers.get("content-type")?.split(";", 1)[0].trim().toLowerCase();
      if (!type || !validType.test(type) || type.includes("*")) return false;
      return rules.contentTypes.some(pattern => type === pattern ||
        (pattern.endsWith("/*") && type.startsWith(pattern.slice(0, -1))));
    }
    return true;
  }

  return { key, defaults, parse, webUrl, match, matchHeaders };
})();
