// node background.test.mjs —— mock chrome/fetch 驱动真实 background.js 的监听器。
// 验的是接管铁律：未配对/关闭绝不暂停；能下才接管；其余失败一律 resume 放行。
import { readFileSync } from "node:fs";
import vm from "node:vm";
import assert from "node:assert";

const SRC = readFileSync(new URL("./background.js", import.meta.url), "utf8");
let passed = 0;
function ok(name, cond) {
  assert(cond, name);
  passed++;
  console.log("ok -", name);
}

function makeEnv({ store = {}, fetchImpl, cookiesImpl }) {
  const calls = { pause: [], resume: [], cancel: [], erase: [], fetch: [], badge: [], removed: [] };
  const listeners = {};
  const chrome = {
    storage: {
      local: {
        get: async (keys) => {
          const out = {};
          for (const k of Array.isArray(keys) ? keys : [keys]) if (k in store) out[k] = store[k];
          return out;
        },
        set: async (obj) => Object.assign(store, obj),
        remove: async (keys) => { for (const k of [].concat(keys)) { delete store[k]; calls.removed.push(k); } }
      },
      onChanged: { addListener: (fn) => { listeners.storageChanged = fn; } }
    },
    action: {
      setBadgeText: async ({ text }) => calls.badge.push(text),
      setTitle: async () => {}
    },
    runtime: {
      id: "blankdown-ext-id",
      onMessage: { addListener: (fn) => { listeners.message = fn; } },
      onInstalled: { addListener: (fn) => { listeners.installed = fn; } },
      onStartup: { addListener: () => {} }
    },
    contextMenus: {
      create: () => {}, removeAll: (cb) => cb && cb(),
      onClicked: { addListener: (fn) => { listeners.menu = fn; } }
    },
    cookies: { getAll: cookiesImpl || (async () => [{ name: "sid", value: "abc" }]) },
    downloads: {
      onCreated: { addListener: (fn) => { listeners.created = fn; } },
      onDeterminingFilename: { addListener: (fn) => { listeners.determiningFilename = fn; } },
      pause: async (id) => calls.pause.push(id),
      resume: async (id) => calls.resume.push(id),
      cancel: async (id) => calls.cancel.push(id),
      erase: async ({ id }) => calls.erase.push(id)
    }
  };
  const fetch = async (url, opts = {}) => {
    calls.fetch.push({ url, opts });
    return fetchImpl(url, opts);
  };
  const ctx = vm.createContext({
    chrome, fetch, navigator: { userAgent: "TestUA/1.0" },
    AbortController, setTimeout, clearTimeout, console, Date, Number, String, Set, Promise, Error
  });
  vm.runInContext(SRC, ctx);
  const send = (msg) => new Promise((res) => listeners.message(msg, {}, res));
  return { calls, listeners, store, send };
}

const json = (status, body) => ({ ok: status >= 200 && status < 300, status, json: async () => body });
const item = (over = {}) => ({
  id: 7, url: "https://example.com/big.iso", finalUrl: "https://example.com/big.iso",
  referrer: "https://example.com/", filename: "/home/u/Downloads/big.iso",
  mime: "application/octet-stream", totalBytes: 2 * 1024 * 1024 * 1024, ...over
});
const settle = () => new Promise((r) => setTimeout(r, 30));

// 1. 未配对：绝不暂停、不发请求
{
  const env = makeEnv({ store: {}, fetchImpl: async () => json(200, {}) });
  await settle();
  await env.listeners.created(item());
  ok("未配对不暂停不请求", env.calls.pause.length === 0 && env.calls.fetch.length === 0);
}
// 2. 已关闭：同上
{
  const env = makeEnv({ store: { enabled: false, token: "t" }, fetchImpl: async () => json(200, {}) });
  await settle();
  await env.listeners.created(item());
  ok("关闭接管不暂停", env.calls.pause.length === 0 && env.calls.fetch.length === 0);
}
// 3. 小文件：不暂停
{
  const env = makeEnv({ store: { token: "t" }, fetchImpl: async () => json(200, {}) });
  await settle();
  await env.listeners.created(item({ totalBytes: 500 * 1024 }));
  ok("小文件不暂停", env.calls.pause.length === 0);
}
// 4. probe take=false：暂停后恢复，不 add；令牌头+Cookie/Referer/UA 齐全
{
  const env = makeEnv({
    store: { token: "ext-token-1" },
    fetchImpl: async () => json(200, { take: false, reason: "网页" })
  });
  await settle();
  await env.listeners.created(item());
  const f = env.calls.fetch[0];
  const body = JSON.parse(f.opts.body);
  ok("probe 不接管则 resume 且不 add",
    env.calls.pause.length === 1 && env.calls.resume.length === 1 &&
    env.calls.cancel.length === 0 && env.calls.fetch.length === 1);
  ok("probe 带 scoped 令牌头（不是 core token 头）",
    f.opts.headers["X-BlankDown-Ext-Token"] === "ext-token-1" &&
    !("X-BlankDown-Token" in f.opts.headers) && f.url === "http://127.0.0.1:17890/api/probe");
  ok("probe 带 Cookie/Referer/UA/文件名",
    body.headers.Cookie === "sid=abc" && body.headers.Referer === "https://example.com/" &&
    body.headers["User-Agent"] === "TestUA/1.0" && body.filename === "big.iso");
}
// 5. take=true 且 add ok：cancel+erase，绝不 resume
{
  const env = makeEnv({
    store: { token: "t" },
    fetchImpl: async (url) => url.endsWith("/api/probe")
      ? json(200, { take: true }) : json(200, { ok: true, id: 42 })
  });
  await settle();
  await env.listeners.created(item());
  ok("能下才接管：cancel+erase 不 resume",
    env.calls.cancel.length === 1 && env.calls.erase.length === 1 && env.calls.resume.length === 0);
}
// 6. take=true 但 add ok=false：resume，不 cancel
{
  const env = makeEnv({
    store: { token: "t" },
    fetchImpl: async (url) => url.endsWith("/api/probe")
      ? json(200, { take: true }) : json(200, { ok: false, error: "重复" })
  });
  await settle();
  await env.listeners.created(item());
  ok("add 失败放行浏览器", env.calls.resume.length === 1 && env.calls.cancel.length === 0);
}
// 7. probe 401：resume、角标 !、令牌不自动删
{
  const env = makeEnv({ store: { token: "t" }, fetchImpl: async () => json(401, { ok: false }) });
  await settle();
  await env.listeners.created(item());
  ok("401 放行+角标提示+不删令牌",
    env.calls.resume.length === 1 && env.calls.badge.includes("!") && env.store.token === "t");
}
// 8. probe 挂住：5 秒超时后 resume（真等 5 秒）
{
  const env = makeEnv({
    store: { token: "t" },
    fetchImpl: (url, opts) => new Promise((_, rej) =>
      opts.signal.addEventListener("abort", () => rej(new Error("aborted"))))
  });
  await settle();
  const t0 = Date.now();
  await env.listeners.created(item());
  const dt = Date.now() - t0;
  ok(`核心挂住 5s 超时放行（实测 ${dt}ms）`, env.calls.resume.length === 1 && dt >= 4900 && dt < 7000);
}
// 9. 配对：格式不对本地拦（不发请求不烧次数）；成功存 token
{
  const env = makeEnv({
    store: {},
    fetchImpl: async () => json(200, { ok: true, token: "new-token", protocol: 1 })
  });
  await settle();
  const bad = await env.send({ type: "pair", code: "12" });
  ok("配对码格式不对不发请求", bad.ok === false && env.calls.fetch.length === 0);
  const good = await env.send({ type: "pair", code: "123456" });
  ok("配对成功存 scoped 令牌", good.ok === true && env.store.token === "new-token" &&
    env.calls.fetch[0].url.endsWith("/api/pair/claim"));
}
// 10. storage 里 api 被改成远程：回落本机，令牌不外发
{
  const env = makeEnv({
    store: { token: "t", api: "https://evil.example.com" },
    fetchImpl: async () => json(200, { ok: true, protocol: 1 })
  });
  await settle();
  await env.send({ type: "hello" });
  ok("api 被改远程时回落 127.0.0.1", env.calls.fetch[0].url === "http://127.0.0.1:17890/api/ext/hello");
}
// 11. setPort 只认合法端口并拼本机地址；hello 401 标 auth
{
  const env = makeEnv({ store: { token: "t" }, fetchImpl: async () => json(401, { ok: false }) });
  await settle();
  const badPort = await env.send({ type: "setPort", port: "99999" });
  const goodPort = await env.send({ type: "setPort", port: "18001" });
  const hello = await env.send({ type: "hello" });
  ok("端口校验+本机拼接", badPort.ok === false && goodPort.ok === true &&
    env.store.api === "http://127.0.0.1:18001" &&
    env.calls.fetch[0].url === "http://127.0.0.1:18001/api/ext/hello");
  ok("hello 401 标 auth 供 popup 提示重配", hello.ok === false && hello.auth === true);
}

// 12. onDeterminingFilename：同步 suggest() 恰好一次（配对/未配对都一样），
//     暂存的更准文件名（Content-Disposition 改名）被 probe 采用
{
  const env = makeEnv({
    store: { token: "t" },
    fetchImpl: async () => json(200, { take: false })
  });
  await settle();
  let suggests = 0;
  env.listeners.determiningFilename(
    item({ filename: "/home/u/Downloads/中文改名文件.iso", mime: "application/x-iso9660-image" }),
    () => { suggests++; });
  ok("suggest 同步恰好调用一次", suggests === 1);
  await env.listeners.created(item());
  const body = JSON.parse(env.calls.fetch[0].opts.body);
  ok("probe 采用补正后的文件名/mime",
    body.filename === "中文改名文件.iso" && body.mime === "application/x-iso9660-image");
}
{
  const env = makeEnv({ store: {}, fetchImpl: async () => json(200, {}) });
  await settle();
  let suggests = 0;
  env.listeners.determiningFilename(item(), () => { suggests++; });
  await env.listeners.created(item());
  ok("未配对时 suggest 照常一次且不暂停", suggests === 1 && env.calls.pause.length === 0);
}
// 13. 暂存过期（>30s）不用旧文件名；onCreated 后才到的补正也能用上
{
  const env = makeEnv({
    store: { token: "t" },
    fetchImpl: async () => json(200, { take: false })
  });
  await settle();
  const realNow = Date.now;
  Date.now = () => realNow() - 31000;
  env.listeners.determiningFilename(item({ filename: "/x/过期名.iso" }), () => {});
  Date.now = realNow;
  await env.listeners.created(item());
  const body = JSON.parse(env.calls.fetch[0].opts.body);
  ok("过期暂存不采用，回落暂定名", body.filename === "big.iso");
}
// 14. 自己发起的下载 / 无痕下载：不接管不暂停
{
  const env = makeEnv({ store: { token: "t" }, fetchImpl: async () => json(200, { take: true }) });
  await settle();
  await env.listeners.created(item({ byExtensionId: "blankdown-ext-id" }));
  await env.listeners.created(item({ id: 8, incognito: true }));
  ok("byExtensionId 与无痕下载放行", env.calls.pause.length === 0 && env.calls.fetch.length === 0);
}

// 15. cookies 读取挂住：2 秒超时无 Cookie 继续 probe，不把已暂停下载扣死
{
  const env = makeEnv({
    store: { token: "t" },
    fetchImpl: async () => json(200, { take: false }),
    cookiesImpl: () => new Promise(() => {})
  });
  await settle();
  const t0 = Date.now();
  await env.listeners.created(item());
  const dt = Date.now() - t0;
  const body = JSON.parse(env.calls.fetch[0].opts.body);
  ok(`cookies 挂住 2s 超时放行（实测 ${dt}ms）`,
    env.calls.resume.length === 1 && dt >= 1900 && dt < 4000 && !body.headers.Cookie);
}

console.log(`\n全部 ${passed} 项通过`);
