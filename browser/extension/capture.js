// Injected only by the user's page-specific popup button, in the isolated
// extension world. This file is not registered as a persistent content script.
(async () => {
  "use strict";
  const webext = globalThis.browser ?? globalThis.chrome;
  const state = "__ofdownPageCapture";
  if (globalThis[state]) {
    globalThis[state].stop();
    return false;
  }
  const policy = globalThis.ofdownRules;
  const stored = await webext.storage.local.get(policy.key);
  let rules = policy.parse(stored[policy.key]);
  let active = true;
  const pending = new Set();
  let lastAccepted = "";
  let acceptedAt = 0;
  const update = (changes, area) => {
    if (area !== "local" || !Object.hasOwn(changes, policy.key)) return;
    try { rules = policy.parse(changes[policy.key].newValue); }
    catch { rules = null; }
  };
  const query = (message, sender, reply) => {
    if (sender.id === webext.runtime.id && message?.type === "capture-status") {
      reply({ enabled: true });
    }
    return false;
  };
  async function intercept(event) {
    if (!rules || !event.isTrusted || event.defaultPrevented || event.button !== 0 || event.ctrlKey ||
        event.shiftKey || event.metaKey || event.altKey || !event.cancelable) return;
    const link = event.composedPath().find(el => el instanceof HTMLAnchorElement);
    if (!link?.href || link.hasAttribute("onclick") || link.hasAttribute("ping")) return;
    const href = link.href;
    const url = policy.webUrl(href);
    if (!url) return;
    const current = rules;
    const decision = policy.match(current, url, policy.webUrl(location.href), link.hasAttribute("download"));
    if (decision !== "eligible" && decision !== "metadata") return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (pending.has(url.href) || url.href === lastAccepted && Date.now() - acceptedAt < 800) return;
    pending.add(url.href);
    let accepted = false;
    try {
      if (decision === "metadata") {
        const res = await fetch(url.href, {
          method: "HEAD", mode: "same-origin", credentials: "omit", cache: "no-store",
          redirect: "error", referrerPolicy: "no-referrer", signal: AbortSignal.timeout(1800),
        });
        if (res.status !== 200 || !policy.matchHeaders(current, res.headers)) return;
      }
      if (!active || current !== rules || link.href !== href || !link.isConnected) return;
      const reply = await webext.runtime.sendMessage({ type: "capture", url: url.href });
      accepted = reply?.status === "accepted";
      if (accepted) {
        lastAccepted = url.href;
        acceptedAt = Date.now();
      }
    } catch { /* The original link can still run. */ }
    finally {
      pending.delete(url.href);
      // A synthetic click cannot enter the trusted handler a second time.
      if (!accepted && link.isConnected && link.href === href) link.click();
    }
  }
  function stop() {
    active = false;
    document.removeEventListener("click", intercept, true);
    window.removeEventListener("pagehide", stop);
    webext.runtime.onMessage.removeListener(query);
    webext.storage.onChanged.removeListener(update);
    delete globalThis[state];
  }
  document.addEventListener("click", intercept, true);
  window.addEventListener("pagehide", stop, { once: true });
  webext.runtime.onMessage.addListener(query);
  webext.storage.onChanged.addListener(update);
  globalThis[state] = { stop };
  return true;
})();
