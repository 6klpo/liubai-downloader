# BlankDown 构建笔记（踩过的坑，防重犯）

## 发版前必测（用户 2026-12-27 立规矩，试不过不交付）
构建成功 ≠ 能用。每次交付/发版前必须真试并留证据：
1. 本地起核心服务（`LIUBAI_DATA_DIR=/tmp/... ./target/debug/liubai-downloader --no-open`，
   注意清掉 http_proxy/ALL_PROXY 等环境代理，否则回环下载被代理吞）。
2. 带 token curl 测 `/api/tasks`（无 token 应 401、带 token 200）。
3. `/api/add` 真加一个小文件下载，轮询 `/api/tasks` 确认进度到完成、文件 cmp 一致。
4. 能用安卓模拟器就装 APK 点开加链接测；不能就明说没测到哪一层。
只做 cargo test + 构建 + 符号对照不算试过（v0.2.5 就这么翻的车）。

## 自死锁事故（v0.2.4/v0.2.5 核心没响应）
- `snapshot_saved_tasks` 组装 SavedTask 时同一表达式里对 `t.path` 锁了两次
  （path 字段 + part_path 字段）。临时 MutexGuard 活到整个结构体表达式结束，
  第二次 lock 永远等自己 → 加任务卡死在 save_tasks，界面报「下载核心没响应」，
  4 个处理线程逐个被占满后整个核心假死（Tracker 先点还能用、点完加任务就死）。
- 修法：组装前先把锁字段克隆成局部变量。task_json 同理预绑定。
- 回归测试 `snapshot_saved_tasks_no_self_deadlock`。
- 顺带修：无 Range 服务器下满后重试 pos>=total 直接算完成，不再报错空转；
  17890 被占时核心随机端口并写 core-port.txt，安卓侧跟随读。

## 安卓核心 .so 交叉编译
- 命令：`cargo build --release --lib --target aarch64-linux-android`，产物拷到 `android/app/src/main/jniLibs/arm64-v8a/`。
- **错误**：`cc-rs: failed to find tool "aarch64-linux-android-clang"`。
  原因：NDK 的 llvm bin 目录不在 PATH，cc-rs 找不带 API 后缀的 clang。
  修法：把 `$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin` 加进 PATH，并设
  `CC_aarch64_linux_android=$NDK/.../aarch64-linux-android26-clang`、
  `AR_aarch64_linux_android=$NDK/.../llvm-ar`。`.cargo/config.toml` 里 linker/ar 已指向 NDK。
- 工具链都在持久目录 `~/workspace/tools/`（rust/jdk/gradle/android NDK+SDK），系统目录重启会丢，不要装系统目录。

## Gradle 打 APK
- 命令：`cd android && gradle assembleRelease`（或 `bash build-apk.sh`），签名复用 `android/debug.keystore`（不进仓库），保证覆盖升级。
- **错误**：`Could not dispatch a message to the daemon`。
  原因：本机网络策略拦进程间连接，Gradle daemon 起不来/连不上；`org.gradle.jvmargs` 与启动 JVM 参数不一致时还会 fork 单次 daemon，同样被拦。
  修法：`gradle --stop` 后用 `--no-daemon`，且 `GRADLE_OPTS` 的 JVM 参数与项目 `org.gradle.jvmargs` 保持一致
  （`-Xmx2G -Xms512M -XX:+UseG1GC -XX:MaxGCPauseMillis=200 -Djava.net.preferIPv4Stack=true`），
  命令行再带 `-Djava.net.preferIPv4Stack=true`（不加 daemon 连接会失败）。
- Java 直连外网被网络策略拦（SSL 报错）：依赖下载走本地代理 `~/workspace/tools/local-proxy.py`（127.0.0.1:18080）
  + 自定义 truststore `~/workspace/tools/gradle-home/cacerts`，配置在 `GRADLE_USER_HOME=~/workspace/tools/gradle-home/gradle.properties`，不要改仓库文件放本地配置。
- configuration-cache 与部分插件不兼容，已在 gradle-home 关掉；parallel + build-cache 已开。

## Rust 核心编译
- **错误**：`temporary value dropped while borrowed`（`app().settings.lock()` 临时 Arc 提前释放）。
  修法：先 `let a = app();` 再 lock，或用 `current_settings()` 拿克隆。
- **错误**：`800 * attempt` 类型不匹配（attempt 改 u32 后）。
  修法：`800 * attempt as u64`。
- ureq 默认会读环境变量代理；设置里代理留空 = 跟随系统，不要强行 `proxy(None)`，否则本机/用户开魔法时直连失败。
- 安卓上种子不用 aws-lc（交叉编译难），librqbit 关默认特性，HTTPS tracker 不可用（DHT/HTTP tracker 可用）。

## 界面/数据
- JSONObject 的 null 用 `optString` 会变成字符串 `"null"`：必须先判 `isNull`（v0.2.1 剪贴板 null 反复弹的根源）。
- 任务历史存 `liubai-tasks.json`（data_dir），设置存 `liubai-settings.json`；新设置字段必须带 `#[serde(default)]`，否则旧设置文件解析失败被重置。
- JNI `nativeStart` 传的默认下载目录只在没保存过可用目录时才用，否则用户改的目录重启被覆盖。
- 同签名覆盖升级：keystore 必须保留复用，丢了就只能卸载重装（历史和设置全丢）。

## 版本
- 发版三处同步改版本号：`Cargo.toml`、`android/app/build.gradle.kts`（versionCode +1 / versionName）、README 与关于页文案。
- compileSdk 37.2 / targetSdk 35 / minSdk 26（安卓 8.0 起，鸿蒙卓易通可装；卓易通早期底层安卓 12、鸿蒙 7 上安卓 16）。

## v0.2.5 备注
- **事故**：v0.2.4 真机打开空白闪退。根因 `internal external fun nativeStart` 被 Kotlin 改名为 `nativeStart$app`，与 Rust JNI 符号 `Java_com_liubai_downloader_MainActivity_nativeStart` 对不上，onCreate 调 native 即 UnsatisfiedLinkError。external 方法禁止加 internal；发版前 strings 查 dex 方法名与 nm -D 查 .so 符号必须一致。
- 启动兜底：loadLibrary/nativeStart/UiPrefs.load 全接 Throwable，核心失败进界面横幅报错，不空白闪退。

## v0.2.4 备注
- 本机控制接口加 token 鉴权（core-token.txt，桌面 ui.html 从 URL 取 token 带请求头），CORS 收紧；重复 nativeStart 防重入。
- Kotlin 局部函数前向引用会编译失败：局部函数须先声明后使用，或改成 lambda/成员函数。
- 种子单任务限速运行时改仍下次入引擎生效（librqbit 8.1 无接口）；精确闹钟需用户系统授权，未授权定时可能晚几分钟。
- release 仍共用 debug.keystore 保证覆盖升级，正式版前再换独立签名。

## v0.2.3 备注
- librqbit 8.1 无连接数上限接口（SessionOptions/PeerConnectionOptions 只有超时与初始化并发），不要加假开关；种子单任务限速运行时改不了，下次入引擎生效；DHT/Tracker 改设置需新会话。
- 前台服务 dataSync 类型需 FOREGROUND_SERVICE + FOREGROUND_SERVICE_DATA_SYNC 权限；安卓 14+ dataSync 有时长限制，超长下载待真机看。
- SHA-256 自写实现（无新依赖），有标准向量测试。

## v0.2.7 备注
- Tracker 更新两源并行竞速（jsDelivr+GitHub，单源连接5s总15s），界面该接口 readTimeout 60s 并区分拉取超时/核心没响应。
- 智能分段去封顶：初始 min(线程,大小/256KB)，desired 不再被段数封顶，+1 备用 worker 偷段/慢段救援；爬坡滑动平均。
- 停滞 10s、429/503 并发减半记域名上限24h、慢段救援（<中位数40%且拖尾>10s）、尾段64KB拆分。
- UA 测速选最快可选开关默认关（5标识并行256KB，记住7天，小文件<8MB不测）。
- 全功能真测发现暂停/继续竞态：调度循环暂停后继续 respawn worker、状态迟迟不变、收尾中点继续被丢。修：暂停立刻标 Paused、调度循环暂停即停派工、resume_pending 收尾后重跑。
- 本地真测注意：核心跟随系统代理环境变量，测 127.0.0.1 必须清 *_PROXY 否则本地地址被代理劫持超时。

## v0.2.8 备注
- 智能分段活跃连接保底 8 条：floor=min(8,线程上限)，初始放行改保底数（旧 min(threads,4)）；
  平台期/掉速回收不低于保底，涨速仍按 +一半节奏爬上限；+1 备用 worker 偷段保留，活跃显示 8~9 正常。
- 例外：429/503 域名 conn_cap 压保底（min(floor,conn_cap)）；重试报错可临时降，错误消失后
  smart_next_allowed 无条件托回保底（平台期/零速也托回），不会永久停低位；无 Range 单连接；
  尾段剩余切不出段自然减少。
- 逻辑抽 smart_floor/smart_next_allowed 并有单元测试覆盖上限32→8、上限4→4、conn_cap3→3、报错降与恢复托回。

## v0.2.9 备注
- Tracker 更新根因：主源 cdn.jsdelivr.net 实测 403。改六镜像并行竞速，校验含 /announce
  且 5–200 条才替换，失败留旧；成功报来源/时间/新增/移除/保留，失败逐源报真实原因。
  本地带代理真拉：新增15移除11保留5，第二次报已是最新。
- 彩虹主题选项与流彩逻辑全删，旧存档自动回默认；UA 删测速单开开关，智能适配内置
  测速选最快、记域名 7 天，手动选择尊重手动。
- 自写 NiceSlider（细轨道 6dp、圆滑块 20dp、按下弹簧放大、去刻度、48dp 热区）17 处全换。
- 线程智能选择默认开：4 起步爬坡、上限 16、保底 8、涨不动回收、429/503 降并发；
  限速服务器本地真测活跃峰值 18 下载完成。
- 卡片平时亚克力，上传背景后 alpha 0 全透明、遮罩降至 0.12/0.08、全局文字阴影。
- 活跃轮询 350ms；实时吞吐卡点开看活跃连接/分段/每任务速度/连接/剩余；
  暂停/继续/全部暂停/继续乐观更新；剪贴板先提示后探测、onWindowFocusChanged
  回前台即认、界面 300ms 轮询。
- 构建证据：Gradle assembleRelease 成功，核心单测 34 passed，dex/.so 符号对齐；
  APK 13,564,344 字节。未真机验：滑杆手感、卡片透明可读、按钮/剪贴板即时感、
  通知保活、种子真实网络、Windows exe。

## v0.2.10 备注
- 剪贴板根因：不在监视扩展名内的链接被静默丢弃。改纯决策逻辑，每种结果有去向
  （正常提示/已下过轻提示/类型不在范围轻提示+仍然下载/忽略过重复制轻提示）。
- 背景文字：透明保留+强阴影+淡衬底只衬文字区+按背景明暗自动切字色；吞吐卡跟随
  透明，底部导航衬底。分段进度改一格一段三色，段多自动合并。
- 种子监听端口 16881..16891 整段被占换段，UPnP 关；本地闭环做种 uploaded 正好
  等于载荷。安卓15 前台服务 onTimeout 暂停+落盘+通知；鸿蒙保活引导页。
- localhost 永远直连认 NO_PROXY；Range 回200 降级单连接、206 严格校验、403 分
  限连接与真拒绝；代理密码 Keystore AES-256-GCM；限速运行时改下限钳 16KiB/s；
  慢连接剔除+尾部抢占；分享入口 ACTION_SEND。
- 构建证据：assembleRelease 成功，核心单测 39 passed，APK 13,614,196 字节。
  未真机验：剪贴板、背景文字、分段格子、鸿蒙引导、Keystore 往返、分享入口、
  种子公网、通知保活、Windows exe。

## R8 试验（2026-12-28，v0.2.11 底，只开优化未推送）
- release 开 isMinifyEnabled+isShrinkResources，新增 android/app/proguard-rules.pro 保 MainActivity.nativeStart（JNI 名字，dex strings 与 .so 符号核对一致）。
- 包 13,616,992 -> 5,578,361 字节（dex 25.6MB->2.4MB，resources.arsc 500KB->101KB），同签名可覆盖升级。
- 坑：R8 触发新依赖 compose-group-mapping，本地代理 TLS 证书校验失败下不来；curl 预下载到 ~/workspace/tools/m2 + gradle-home/init.d/local-m2.gradle 本地仓库，构建加 --offline。junit/hamcrest 同法预下载。
- Gradle 单测执行器在本机崩（worker TCP 被拦同类），单测改手动 java JUnitCore 跑：20 tests OK。
- 真机未验：启动/设置/剪贴板 UI 观感与按钮手感（无模拟器），用户装试验版验。

## v0.2.13 备注
- 真机九条：剪贴板重复弹（决策顺序已下过在忽略前+标记只存内存）、分段色太接近、
  详情页暂停图标写死、通知页合并、保活没反应条目删、通知栏没通知、
  自动打开/安装没触发、锁屏没动静、字泛光看不清。
- 根源记录：唤醒锁被默认关的 keepAwake 门控（锁屏停）；通知渠道 IMPORTANCE_LOW
  创建后改不了重要性，换渠道 ID download_progress_v2+DEFAULT；服务只在任务集合
  变化时被界面拉起，中途死了拉不回来，加心跳 lastLoopAt 过期重拉；
  自动安装无权限 direct 静默返回，改明确引导；完成检测界面+服务双路共用去重表加锁。
- 卡片底白0.62/黑0.55 局部加实、去文字泛光阴影，不整屏遮背景（用户明确）。
- 分段颜色用户定版：灰色未下载 / 浅蓝色下载中 / 深蓝色下载完（本地包构建后改定，云端构建含新配色）。
- 构建证据：assembleRelease 成功 R8 开，APK 5,588,181 字节 versionCode17；
  Kotlin 单测 10+11 OK，Rust 40 passed，功能真测 7/7，20 任务压力 21/21 哈希一致。
  代码推送走云端构建验证，未发 Release，等用户批准。真机待验通知/锁屏/自动打开/保活跳转。

## v0.2.14 备注
- 图标：推送通道只走文本、PNG 二进制进不了仓库，CI 占位图标即由此而来。
  改矢量前景 drawable/ic_launcher_foreground.xml + adaptive icon（minSdk 26 全覆盖），
  本地 mipmap PNG 不再是必需。workflow「Generate launcher icon if missing」留着无害，
  图标 XML 存在时不生成占位；删该 step 需浏览器改 workflow。
- 远程日志客户端已做（默认开、脱敏、本地队列），ENDPOINT 空占位只入队不上传，
  通道待 Cloudflare 账号开通后填地址补传。
- 自测：Rust 49、Kotlin 35、核心矩阵 16/16、assembleRelease 成功。真机待验开魔法下载/通知/锁屏/图标/首次弹窗。

## v0.2.15 备注
- 远程日志通道开通：Cloudflare Worker blankdown-log + KV blankdown-logs（绑定 LOGS），
  地址 https://blankdown-log.liubai2337.workers.dev 已填 ENDPOINT。服务端：POST NDJSON、
  64KB/50 行封顶、字段白名单+再脱敏、IP 限流 30 次/60 秒、一批一键 30 天过期、
  额度满 503、X-Batch-Id 内容哈希拼键去重。实测 POST 返回 stored 1、去重生效。
  坑：Worker 代码逐字输入把 batch 打成 bat、expirationTtl 少个 0，POST 1101，
  查日志定位后修正。workers.dev 国内直连是否通待真机验，不通则开魔法补传。
- 日志审查 12 条全修（毒丸/删队列竞态/最后一批补发/退避分状态码持久化/批次号/
  关开关删队列/5 分钟节奏/异步入队/原子写/脱敏补漏/app_log 合并），单测 41/41。
- 全面测试 2 bug 并入：429 首请求 cap=1 不落盘、远程日志不带文件名。
