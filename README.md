# BlankDown（留白下载器）

直链多线程 + 种子/磁力，两种合一的下载器。用 Rust 写的，Windows 和安卓（鸿蒙手机用卓易通装普通 APK）都能用，核心下载逻辑共用。

安卓版是原生界面（Kotlin + Jetpack Compose，不是网页套壳）：浅色大圆角卡片、蓝色主色可切深色，底部悬浮导航分「下载 / 设置」加蓝色新建按钮，下载页有实时吞吐大卡、状态标签、分类标签，任务详情分常规/速度曲线/高级，设置分组子页。Windows 版打开程序自动在浏览器打开界面。

## 下载与校验

> ⚠️ 当前是**测试版**（beta）：功能可用但未经充分真机验证，重要文件下载请留意完整性。安卓 8.0（API 26）起、仅 arm64；鸿蒙手机用卓易通装普通 APK。

- 下载：[GitHub Releases](https://github.com/6klpo/liubai-downloader/releases) 里最新预发布的 `liubai-downloader.apk`（固定资产名，每版只挂这一个 APK）。
- 校验和：同版 Release 附 `liubai-downloader.apk.sha256`，下载后核对（Windows：`certutil -hashfile liubai-downloader.apk SHA256`；Linux/macOS：`sha256sum -c liubai-downloader.apk.sha256`）。对不上就不要装。
- 构建证明：`gh attestation verify liubai-downloader.apk --repo 6klpo/liubai-downloader` 可验证该包确实由本仓库源码在 GitHub Actions 构建。
- 签名证书 SHA-256 指纹（长期不变，换签名会在更新日志里加粗公告）：`6e625896e01c6459fe846cd64741d05deafd4e4feb87084a6d4a9a7992bb6816`。指纹对不上的包不是官方包，不要装。

### 用 Obtainium 自动更新（进阶用户）

装了 [Obtainium](https://github.com/ImranR98/Obtainium) 的可以一键添加（带全部设置）：[添加到 Obtainium](https://apps.obtainium.imranr.dev/redirect?r=obtainium%3A%2F%2Fapp%2F%7B%22id%22%3A%22com.liubai.downloader%22%2C%22url%22%3A%22https%3A%2F%2Fgithub.com%2F6klpo%2Fliubai-downloader%22%2C%22author%22%3A%226klpo%22%2C%22name%22%3A%22BlankDown%22%2C%22additionalSettings%22%3A%22%7B%5C%22includePrereleases%5C%22%3Atrue%2C%5C%22verifyLatestTag%5C%22%3Afalse%2C%5C%22fallbackToOlderReleases%5C%22%3Atrue%2C%5C%22apkFilterRegEx%5C%22%3A%5C%22%5Eliubai-downloader%5C%5C%5C%5C.apk%24%5C%22%2C%5C%22versionExtractionRegEx%5C%22%3A%5C%22%5Ev%28.%2B%3F%29%28%3F%3A-beta%29%3F%24%5C%22%2C%5C%22matchGroupToUse%5C%22%3A%5C%221%5C%22%2C%5C%22autoApkFilterByArch%5C%22%3Atrue%2C%5C%22allowedSigningCertHashes%5C%22%3A%5C%226E625896E01C6459FE846CD64741D05DEAFD4E4FEB87084A6D4A9A7992BB6816%5C%22%7D%22%7D)

手动配置要点：来源填本仓库地址；**必须打开「包含预发布」（includePrereleases）**，现在全是预发布版，不开永远查不到新版；「验证最新标签」（verifyLatestTag）保持关；APK 过滤正则 `^liubai-downloader\.apk$`；版本提取正则 `^v(.+?)(?:-beta)?$`、匹配组 1；期望签名证书填上面那个指纹（不符拒绝安装）。同一配置的 JSON（Obtainium 导入用）：

```json
{"apps":[{"id":"com.liubai.downloader","url":"https://github.com/6klpo/liubai-downloader","author":"6klpo","name":"BlankDown","additionalSettings":"{\"includePrereleases\":true,\"verifyLatestTag\":false,\"fallbackToOlderReleases\":true,\"apkFilterRegEx\":\"^liubai-downloader\\\\.apk$\",\"versionExtractionRegEx\":\"^v(.+?)(?:-beta)?$\",\"matchGroupToUse\":\"1\",\"autoApkFilterByArch\":true,\"allowedSigningCertHashes\":\"6E625896E01C6459FE846CD64741D05DEAFD4E4FEB87084A6D4A9A7992BB6816\"}"}]}
```

## 功能

每版改了什么见 [CHANGELOG.md](CHANGELOG.md)（单一源）与各版 `RELEASE-v*.md`，正文不再堆版本日志。

- **直链下载**：多线程分段下载，动态切分（像 IDM 那样，哪个线程先下完，就把剩下最大的一段再切一半给它，大文件分段数能动态涨到几十上百段）；断点续传（关掉程序、断网都能接着下）；显示进度、速度、剩余时间。
- **种子/磁力下载**：基于开源库 librqbit，支持磁力链接和 .torrent 文件链接，下完显示做种（上传）速度。
- **剪贴板识别**：复制了下载链接/磁力链接时自动提示添加。只识别像链接的内容，不看其他剪贴板内容，可在设置里关。
- **自动分类**：按视频/音频/图片/文档/压缩包/程序/其他自动分文件夹，可在设置里关。
- **线程数可调**：1–128，默认智能自适应（加连接涨速才继续加，不涨或报错就回收，不盲目全开）；分段可选智能/极速/固定段数。
- **浏览器智能接管**（Chrome/Edge 扩展，`extension/` 目录）：浏览器开始下载时先暂停，把链接发给下载器探测（查文件大小、是否支持断点续传、是不是网页），**能下才接管，不能下就放行让浏览器自己下**，不像 IDM 那样抢过来又报错。带 Cookie/Referer，需要登录的文件也能接。
- **失败友好处理**：直链失败自动重试、换浏览器标识、单线程降级；服务器不支持多段（如网盘直链限速）时明确提示是服务器限制，不是下载器的问题。不做绕过付费/破解限速的事。

## 用法

### Windows
双击 `liubai-downloader.exe`，浏览器会自动打开界面。粘贴链接点「下载」。
浏览器接管扩展：Chrome/Edge 打开扩展管理页，开启开发者模式，「加载已解压的扩展程序」选 `extension` 文件夹。

### 安卓 / 鸿蒙
安装普通 APK（不是 XAPK），打开就是界面。其他应用里分享链接到「BlankDown」也能直接添加；复制下载链接后切回应用会提示添加。下载文件在 `Download/LiubaiDownloads`，按类型分好文件夹。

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

当前版本（过渡版）的界面布局参考了 FluxDown 手机版的 UI 路子（实时吞吐卡、状态标签、底部悬浮导航等），界面代码自写并与核心下载逻辑分离存放（`ui/` 目录），后期将整体替换为自有 UI。功能思路参考 IDM（动态分段、剪贴板识别）、aria2（断点续传）、Motrix、Free Download Manager（自动分类）、qBittorrent（做种信息）；种子协议用开源库 librqbit。

核心体验：点下载立刻开始下，信息探测在后台同时补全——先显示粗略文件名开始流式下载，准确大小/分段/分类随后逐步补上，不等探测完才开始。

## 隐私与远程日志

BlankDown 没有账号系统、没有广告、没有第三方统计/广告 SDK。完整说明见 [PRIVACY.md](PRIVACY.md)，应用内在「设置 → 关于 BlankDown」也能离线查看。

**远程日志默认开启**（开发者拍板：需要大量真实下载日志来改进下载成功率和速度）。首次启动会先弹窗说明，同意开启后才开始记录和上传；暂不开启照常使用全部下载功能。

- **记什么**：每次下载的关键事件（探测/下载中/暂停/完成/失败）、链接的**域名**（只记域名，磁力只记「magnet」）、文件大小、已下载量、速度、分段与连接数、用时、脱敏后的失败原因与运行日志，以及应用版本、安卓版本、手机品牌（不记具体机型）。
- **不记什么**：完整链接和参数、文件名、磁力哈希、账号密码、代理密码、Cookie/请求头、通行证/令牌、手机号、设备唯一标识。
- **脱敏**：错误文本和运行日志上传前先过一遍脱敏——其中的链接换成域名，磁力、本地路径、文件名、邮箱、裸哈希、代理凭据、令牌、手机号整段抹除。日志经 Cloudflare 中转按批保存并自动过期（设计 30 天，实际期限待核实）；上传请求的 IP 会被 Cloudflare 为限流和安全处理，日志正文不写 IP，本项目不承诺「不收集 IP」。
- **怎么关**：「设置 → 系统与后台 → 远程日志」，关掉立刻停止记录和上传，本地未上传的队列一并删除。

另外两件下载器特有的事，政策里写清了：剪贴板识别默认开（只在应用前台认链接，识别到直链会先向服务器发一次探测请求，可在「设置 → 剪贴板识别」关）；种子/磁力下载和做种时，同一资源的参与者、Tracker 和 DHT 节点能看到你的 IP，这是 BitTorrent 协议本身的工作方式，任何种子下载器都一样。

## 关于

- 开发者：留白（6klpo）
- 项目地址：https://github.com/6klpo/liubai-downloader
- 版本：0.2.17（测试版）
- 参考声明：当前版本（过渡版）界面布局参考 FluxDown 手机版的路子，界面与下载核心代码自写，后期将整体替换为自有 UI。
- 反馈与参与：[CONTRIBUTING.md](CONTRIBUTING.md)（提 Issue 前先看，链接只写域名）；安全漏洞走 [SECURITY.md](SECURITY.md) 私密通道，不要开公开 Issue。

## 许可证

AGPL-3.0-only，见 [LICENSE](LICENSE)。后期换回自有 UI 后再评估许可证。
