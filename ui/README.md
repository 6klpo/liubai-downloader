# UI 层（可整体替换）

界面全部在这个目录（`ui.html` 单文件），与核心下载逻辑（`src/lib.rs`）分离：
核心只提供本地 HTTP API（`/api/tasks`、`/api/add`、`/api/settings`、`/api/clipboard` 等），
UI 通过 fetch 调用。后期换自己的 UI 时，整体替换本目录即可，核心不用动。

当前 UI 布局参考 FluxDown 手机版的路子（吞吐卡、状态标签、底部悬浮导航等），
代码为本项目自写。按用户决定，仓库许可证为 AGPL-3.0；换回自有 UI 后再评估许可证。
