# 留白下载器

直链多线程 + 种子/磁力，两种合一的下载器。用 Rust 写的，Windows 和安卓（鸿蒙手机用卓易通装普通 APK）都能用，核心下载逻辑共用。

界面是深色毛玻璃风格的本地网页：打开程序自动在浏览器打开，粘贴链接、点下载、看进度，就这么简单。

## 功能

- **直链下载**：多线程分段下载，动态切分（像 IDM 那样，哪个线程先下完，就把剩下最大的一段再切一半给它，大文件分段数能动态涨到几十上百段）；断点续传（关掉程序、断网都能接着下）；显示进度、速度、剩余时间。
- **种子/磁力下载**：基于开源库 librqbit，支持磁力链接和 .torrent 文件链接，下完显示做种（上传）速度。
- **剪贴板识别**：复制了下载链接/磁力链接时自动提示添加。只识别像链接的内容，不看其他剪贴板内容，可在设置里关。
- **自动分类**：按视频/音频/图片/文档/压缩包/程序/其他自动分文件夹，可在设置里关。
- **线程数可调**：默认 8 线程，最高 32。再高对服务器不友好、收益也递减；小文件自动少分段（3~4 段），不用硬切 32 段。
- **浏览器智能接管**（Chrome/Edge 扩展，`extension/` 目录）：浏览器开始下载时先暂停，把链接发给下载器探测（查文件大小、是否支持断点续传、是不是网页），**能下才接管，不能下就放行让浏览器自己下**，不像 IDM 那样抢过来又报错。带 Cookie/Referer，需要登录的文件也能接。
- **失败友好处理**：直链失败自动重试、换浏览器标识、单线程降级；服务器不支持多段（如网盘直链限速）时明确提示是服务器限制，不是下载器的问题。不做绕过付费/破解限速的事。

## 用法

### Windows
双击 `liubai-downloader.exe`，浏览器会自动打开界面。粘贴链接点「下载」。
浏览器接管扩展：Chrome/Edge 打开扩展管理页，开启开发者模式，「加载已解压的扩展程序」选 `extension` 文件夹。

### 安卓 / 鸿蒙
安装普通 APK（不是 XAPK），打开就是界面。其他应用里分享链接到「留白下载器」也能直接添加；复制下载链接后切回应用会提示添加。下载文件在 `Download/LiubaiDownloads`，按类型分好文件夹。

## 构建

需要 Rust（stable）。

```bash
# 本机版
cargo build --release

# Windows 版（在 Linux 上交叉编译，需要 llvm-mingw + nasm，配置见 .cargo/config.toml）
cargo build --release --target x86_64-pc-windows-gnu

# 安卓核心库（需要 Android NDK）
cargo build --release --lib --target aarch64-linux-android
# APK 打包脚本（需要 Android SDK platform-34 + build-tools 34）
./android/build-apk.sh
```

## 借鉴说明

功能思路参考了 IDM（动态分段、剪贴板识别）、aria2（断点续传）、Motrix（简洁界面）、Free Download Manager（自动分类）、qBittorrent（做种信息）。只借鉴思路，代码全部自己写；种子协议用开源库 librqbit（MIT/Apache-2.0）。

## 许可证

MIT，见 [LICENSE](LICENSE)。
