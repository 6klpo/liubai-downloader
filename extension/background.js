// 智能接管：浏览器开始下载 -> 先暂停 -> 把 URL/Cookie/Referer 发给本地下载器探测
// 能下（支持断点续传/大小明确/不是网页）才接管并取消浏览器下载；
// 不能下就恢复浏览器下载，绝不像 IDM 那样抢过来又报错。
const API = "http://127.0.0.1:17890";

chrome.action.onClicked.addListener(async () => {
  const { enabled = true } = await chrome.storage.local.get("enabled");
  await chrome.storage.local.set({ enabled: !enabled });
  chrome.action.setBadgeText({ text: !enabled ? "" : "关" });
});

chrome.downloads.onCreated.addListener(async (item) => {
  const { enabled = true } = await chrome.storage.local.get("enabled");
  if (!enabled) return;
  const url = item.finalUrl || item.url;
  if (!url || !/^https?:/i.test(url)) return;
  if (item.fileSize > 0 && item.fileSize < 1024 * 1024) return; // 小文件不接管

  // 先暂停浏览器下载，给探测留时间；探测失败就恢复
  try { await chrome.downloads.pause(item.id); } catch (e) { return; }

  const headers = {};
  if (item.referrer) headers["Referer"] = item.referrer;
  try {
    const cookies = await chrome.cookies.getAll({ url });
    if (cookies.length) {
      headers["Cookie"] = cookies.map(c => `${c.name}=${c.value}`).join("; ");
    }
  } catch (e) { /* 没 cookie 也能试 */ }

  let verdict;
  try {
    const resp = await fetch(API + "/api/probe", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ url, headers })
    });
    verdict = await resp.json();
  } catch (e) {
    // 下载器没开：放行
    try { await chrome.downloads.resume(item.id); } catch (_) {}
    return;
  }

  if (verdict.take) {
    try {
      const resp = await fetch(API + "/api/add", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ url, headers })
      });
      const r = await resp.json();
      if (r.ok) {
        await chrome.downloads.cancel(item.id);
        await chrome.downloads.erase({ id: item.id });
        return;
      }
    } catch (e) { /* 落到下面恢复 */ }
  }
  // 不接管：让浏览器自己下
  try { await chrome.downloads.resume(item.id); } catch (_) {}
});
