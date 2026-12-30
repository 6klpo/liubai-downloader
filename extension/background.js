// BlankDown 浏览器接管（协议 v1）
// 铁律：未配对/已关闭绝不暂停浏览器下载；探测 5 秒超时放行；
// core token 永不进扩展，只用配对换来的 scoped 令牌（核心只准 probe/add/hello，
// 且绑扩展 Origin，见 src/lib.rs ext_scope_allowed / ext_token_ok）。
// 能下才接管：probe 返回 take=true 且 add 返回 ok=true 才取消浏览器那份；
// 其余任何失败（未配对、401/403、超时、核心没开、add 失败）一律 resume 放行。
const PROTOCOL = 1;
const DEFAULT_API = "http://127.0.0.1:17890";
const SMALL_BYTES = 1024 * 1024;
const FETCH_TIMEOUT_MS = 5000;

// api 只允许本机回环+端口：storage 被改坏/改恶意时令牌也不会被发到远程。
function sanitizeApi(api) {
  if (typeof api === "string" && /^http:\/\/127\.0\.0\.1:\d{1,5}$/.test(api)) {
    const port = Number(api.split(":")[2]);
    if (port >= 1 && port <= 65535) return api;
  }
  return DEFAULT_API;
}

async function cfg() {
  const d = await chrome.storage.local.get(["enabled", "token", "api"]);
  return { enabled: d.enabled !== false, token: d.token || "", api: sanitizeApi(d.api) };
}

// cfg 内存缓存：onCreated 时不用等 storage 读完才暂停，少让浏览器多下几截；
// 缓存靠 storage.onChanged 保持新鲜，冷启动没缓存时回落到读 storage。
let cfgCache = null;
cfg().then((c) => { cfgCache = c; }).catch(() => {});
chrome.storage.onChanged.addListener(() => {
  cfg().then((c) => { cfgCache = c; updateBadge(); }).catch(() => {});
});

async function updateBadge(authFailed) {
  try {
    const { enabled, token } = cfgCache || (await cfg());
    if (!token || authFailed) {
      await chrome.action.setBadgeText({ text: "!" });
      await chrome.action.setTitle({
        title: authFailed
          ? "BlankDown 接管：配对失效，点图标重新配对（下载不会被拦截）"
          : "BlankDown 接管：未配对，点图标配对（下载不会被拦截）"
      });
    } else {
      await chrome.action.setBadgeText({ text: "" });
      await chrome.action.setTitle({
        title: enabled ? "BlankDown 接管：开" : "BlankDown 接管：关"
      });
    }
  } catch (e) { /* 角标失败不影响接管逻辑 */ }
}

// 带 scoped 令牌的本机接口调用。失败抛带 status 的 Error，调用方据此放行/提示。
async function apiFetch(path, body, method) {
  const { token, api } = await cfg();
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), FETCH_TIMEOUT_MS);
  try {
    const resp = await fetch(api + path, {
      method: method || "POST",
      headers: { "Content-Type": "application/json", "X-BlankDown-Ext-Token": token },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: ctrl.signal
    });
    let data = null;
    try { data = await resp.json(); } catch (e) { /* 非 JSON 按失败处理 */ }
    if (!resp.ok) {
      const err = new Error("http " + resp.status);
      err.status = resp.status;
      err.data = data;
      throw err;
    }
    if (!data || typeof data !== "object") throw new Error("核心返回了看不懂的内容");
    return data;
  } finally {
    clearTimeout(timer);
  }
}

function basename(p) {
  if (!p) return "";
  const parts = String(p).split(/[\\/]/);
  return parts[parts.length - 1] || "";
}

async function collectHeaders(url, referrer) {
  const headers = {};
  if (referrer) headers["Referer"] = referrer;
  headers["User-Agent"] = navigator.userAgent;
  try {
    // cookies 读取设 2 秒上限：此时浏览器下载已被暂停，挂住等于把
    // 用户的下载无限期扣住；超时就无 Cookie 继续 probe（失败会放行）。
    const cookies = await Promise.race([
      chrome.cookies.getAll({ url }),
      new Promise((res) => setTimeout(() => res([]), 2000))
    ]);
    if (cookies.length) {
      headers["Cookie"] = cookies.map((c) => `${c.name}=${c.value}`).join("; ");
    }
  } catch (e) { /* 没 cookie 也能试 */ }
  return headers;
}

chrome.runtime.onInstalled.addListener(() => {
  // 右键菜单只在安装/更新时建一次，顶层 create 会在每次 SW 重启时报重复 id。
  chrome.contextMenus?.removeAll(() => {
    chrome.contextMenus?.create({
      id: "blankdown-link", title: "用 BlankDown 下载此链接", contexts: ["link"]
    });
  });
  updateBadge();
});
chrome.runtime.onStartup?.addListener(() => updateBadge());

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  (async () => {
    if (msg.type === "pair") {
      const code = String(msg.code || "").trim();
      // 格式不对本地就拦，别白烧核心「错 5 次作废」的尝试次数。
      if (!/^\d{6}$/.test(code)) {
        sendResponse({ ok: false, error: "配对码是桌面端显示的 6 位数字。" });
        return;
      }
      const { api } = await cfg();
      const ctrl = new AbortController();
      const timer = setTimeout(() => ctrl.abort(), FETCH_TIMEOUT_MS);
      try {
        const resp = await fetch(api + "/api/pair/claim", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ code, name: "浏览器扩展" }),
          signal: ctrl.signal
        });
        let r = null;
        try { r = await resp.json(); } catch (e) { /* 落到下面统一报错 */ }
        if (resp.ok && r && r.ok && r.token) {
          if (r.protocol !== undefined && r.protocol !== PROTOCOL) {
            sendResponse({ ok: false, error: "下载器版本与扩展协议对不上，先更新两边。" });
            return;
          }
          await chrome.storage.local.set({ token: r.token, pairedAt: Date.now() });
          cfgCache = await cfg();
          updateBadge();
          sendResponse({ ok: true });
        } else {
          sendResponse({ ok: false, error: (r && r.error) || "配对失败，重新生成一个码再试。" });
        }
      } catch (e) {
        sendResponse({ ok: false, error: "连不上下载器，先打开 BlankDown 再配对。" });
      } finally {
        clearTimeout(timer);
      }
    } else if (msg.type === "hello") {
      try {
        const r = await apiFetch("/api/ext/hello", undefined, "GET");
        updateBadge();
        sendResponse(r);
      } catch (e) {
        const auth = e.status === 401 || e.status === 403;
        if (auth) updateBadge(true);
        sendResponse({ ok: false, auth });
      }
    } else if (msg.type === "unpair") {
      await chrome.storage.local.remove(["token", "pairedAt"]);
      cfgCache = await cfg();
      updateBadge();
      sendResponse({ ok: true });
    } else if (msg.type === "setPort") {
      const port = Number(msg.port);
      if (!Number.isInteger(port) || port < 1 || port > 65535) {
        sendResponse({ ok: false, error: "端口要是 1–65535 的数字。" });
        return;
      }
      await chrome.storage.local.set({ api: `http://127.0.0.1:${port}` });
      cfgCache = await cfg();
      sendResponse({ ok: true });
    }
  })();
  return true;
});

chrome.contextMenus?.onClicked.addListener(async (info) => {
  const { enabled, token } = cfgCache || (await cfg());
  if (!enabled || !token || !info.linkUrl || !/^https?:/i.test(info.linkUrl)) return;
  try {
    const headers = await collectHeaders(info.linkUrl, info.pageUrl);
    await apiFetch("/api/add", { url: info.linkUrl, headers, protocol: PROTOCOL });
  } catch (e) {
    if (e.status === 401 || e.status === 403) updateBadge(true);
    /* 其余失败桌面端没开就算了，不打扰 */
  }
});

// onDeterminingFilename 只当「文件名/元信息补正」用，不当拦截闸门：
// 它触发时 MIME 与暂定文件名已定（Content-Disposition 改名、中文名都已落定），
// 比 onCreated 时刻准。监听器同步立刻 suggest() 放行原名、绝不扣留
// （扣住 suggest 拖不住已开始的传输，还会与其它改名扩展冲突；
// 且 suggest 必须恰好调用一次，异步等待中 SW 被回收容易漏调）。
// 只把更准的文件名/mime/大小暂存，onCreated 发 probe/add 时优先采用。
// 两事件先后顺序不假设，暂存 30 秒过期清理。
const filenameHints = new Map();
const HINT_TTL_MS = 30000;
function pruneHints(now) {
  for (const [id, hint] of filenameHints) {
    if (now - hint.at > HINT_TTL_MS) filenameHints.delete(id);
  }
}
chrome.downloads.onDeterminingFilename?.addListener((item, suggest) => {
  suggest(); // 同步放行原名，未配对/关闭时也一样，不给任何下载加延迟
  const now = Date.now();
  pruneHints(now);
  const name = basename(item.filename);
  if (name) {
    filenameHints.set(item.id, {
      filename: name, mime: item.mime || "",
      totalBytes: item.totalBytes || 0, at: now
    });
  }
});

const inFlight = new Set();
chrome.downloads.onCreated.addListener(async (item) => {
  // 自己发起的下载不接管（防自循环）；无痕下载不接管（转交桌面端会留痕）。
  if (item.byExtensionId && item.byExtensionId === chrome.runtime.id) return;
  if (item.incognito) return;
  const { enabled, token } = cfgCache || (await cfg());
  if (!enabled) return;
  if (!token) return; // 未配对：直接放行，绝不暂停
  const url = item.finalUrl || item.url;
  if (!url || !/^https?:/i.test(url)) return;
  pruneHints(Date.now());
  const hint = filenameHints.get(item.id);
  const totalBytes = (hint && hint.totalBytes > 0) ? hint.totalBytes : item.totalBytes;
  if (totalBytes > 0 && totalBytes < SMALL_BYTES) return;
  if (inFlight.has(item.id)) return;
  inFlight.add(item.id);
  let takenOver = false;
  let paused = false;

  try {
    try { await chrome.downloads.pause(item.id); paused = true; } catch (e) { return; }

    const headers = await collectHeaders(url, item.referrer);
    // 文件名优先用 onDeterminingFilename 暂存的更准版本（改名/中文名已落定），
    // 没有暂存（事件还没到/已过期）回落 onCreated 的暂定名。
    // 两事件先后不假设：这里再读一次暂存，onCreated 之后才到的补正也能用上。
    pruneHints(Date.now());
    const freshHint = filenameHints.get(item.id) || hint;
    const meta = { filename: (freshHint && freshHint.filename) || basename(item.filename),
                   mime: (freshHint && freshHint.mime) || item.mime || "",
                   total_bytes: totalBytes || 0, protocol: PROTOCOL };

    let verdict;
    try {
      verdict = await apiFetch("/api/probe", { url, headers, ...meta });
    } catch (e) {
      if (e.status === 401 || e.status === 403) updateBadge(true);
      return; // finally 里 resume 放行（令牌不自动删，可能是核心重启换了记录）
    }

    if (verdict.take === true) {
      try {
        const r = await apiFetch("/api/add", { url, headers, ...meta });
        if (r.ok === true) {
          takenOver = true;
          // add 已确认建任务才取消浏览器那份；cancel/erase 各自兜底，
          // erase 失败只留一条已取消记录，不能反过来把浏览器下载恢复成双下。
          try { await chrome.downloads.cancel(item.id); } catch (e) { /* 已完成/已取消 */ }
          try { await chrome.downloads.erase({ id: item.id }); } catch (e) { /* 留记录无妨 */ }
          return;
        }
      } catch (e) {
        if (e.status === 401 || e.status === 403) updateBadge(true);
        /* 落到 finally 恢复浏览器下载 */
      }
    }
  } finally {
    inFlight.delete(item.id);
    filenameHints.delete(item.id);
    // 已接管取消的绝不再 resume（防把已取消的浏览器下载又拉起来双下）。
    if (paused && !takenOver) {
      try { await chrome.downloads.resume(item.id); } catch (e) { /* 没暂停住/已完成 */ }
    }
  }
});
