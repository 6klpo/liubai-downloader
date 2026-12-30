const $ = (id) => document.getElementById(id);

async function refresh() {
  const d = await chrome.storage.local.get(["enabled", "token", "api"]);
  const m = /^http:\/\/127\.0\.0\.1:(\d{1,5})$/.exec(d.api || "");
  $("port").value = m ? m[1] : "17890";
  $("toggle").textContent = d.enabled === false ? "开启接管" : "关闭接管";
  $("unpair").disabled = !d.token;
  if (!d.token) {
    $("state").textContent = "未配对（下载不会被拦截）";
    return;
  }
  const hello = await chrome.runtime.sendMessage({ type: "hello" }).catch(() => ({ ok: false }));
  $("state").textContent = hello && hello.ok
    ? `已配对 · 接管${d.enabled === false ? "关" : "开"}${hello.version ? ` · 下载器 ${hello.version}` : ""}`
    : hello && hello.auth
      ? "配对失效（可能被桌面端撤销），重新生成配对码配一次"
      : "已配对但连不上下载器（先打开 BlankDown）";
}

async function doPair() {
  const code = $("code").value.trim();
  if (!/^\d{6}$/.test(code)) {
    $("msg").textContent = "配对码是桌面端显示的 6 位数字。";
    return;
  }
  $("pair").disabled = true;
  try {
    const r = await chrome.runtime.sendMessage({ type: "pair", code });
    $("msg").textContent = r && r.ok ? "配对成功" : ((r && r.error) || "配对失败");
    if (r && r.ok) $("code").value = "";
  } catch (e) {
    $("msg").textContent = "配对失败，重新打开这个小窗再试。";
  } finally {
    $("pair").disabled = false;
    refresh();
  }
}

$("pair").onclick = doPair;
$("code").addEventListener("keydown", (e) => { if (e.key === "Enter") doPair(); });
$("toggle").onclick = async () => {
  const d = await chrome.storage.local.get("enabled");
  await chrome.storage.local.set({ enabled: d.enabled === false });
  refresh();
};
$("unpair").onclick = async () => {
  await chrome.runtime.sendMessage({ type: "unpair" });
  $("msg").textContent = "已解除配对";
  refresh();
};
$("savePort").onclick = async () => {
  const r = await chrome.runtime.sendMessage({ type: "setPort", port: $("port").value.trim() });
  $("msg").textContent = r && r.ok ? "端口已保存" : ((r && r.error) || "端口不对");
  refresh();
};
refresh();
