# BlankDown v0.2.13-beta 复测报告（2026-12-29）

APK：`~/workspace/your_files/liubai-downloader-v0.2.13-beta.apk`，5,588,181 字节，
sha256 `8ec8fcc2b839b6950cc3496be91831f1489652701b348ca3b988a65eb281bfd8`，
versionCode 17 / versionName 0.2.13（output-metadata.json 核对），R8 开启
（dex 2,454,740 字节，dex 内 nativeStart 与 .so 符号
Java_com_liubai_downloader_MainActivity_nativeStart 对齐）。
本地包未含分段新配色；代码走云端构建验证，未发 Release，等用户批准。

## 9 条逐条

1. **剪贴板重复识别**：根源是决策顺序「已经下过了」排在「忽略过」前面，
   点完「知道了」下次读到同一链接还弹；且已处理标记只存内存，界面重建就忘。
   改：忽略判断提前且静默（ClipboardLogic.decide）；提示一出就记忽略
   （单链接+多链接，MainActivity）；剪贴板内容指纹持久化
   （ClipboardGuard.saveClipFingerprint，只存哈希+长度），重建/重启认出同一份不重复弹。
   提示卡底色随第 9 条加实，不再与页面文字重叠看不清。
   证据：Kotlin 单测 10/10（含新增「已下过且提示过静默」用例）。待真机验：复制已下过链接多次不再弹。
2. **分段颜色**：用户定版灰色未下载（#9CA3AF）/ 浅蓝色下载中（#38BDF8，
   未下部分淡蓝底）/ 深蓝色下载完（#1D4ED8）（SegmentUi.kt，图例同步），
   分隔线改文字色 35% 更明显。此配色在本地 APK 构建后改定，本地包仍是旧配色，
   云端构建包含新配色。待真机看观感。
3. **暂停图标不变**：根源详情页按钮图标写死 Pause（文字随状态变、图标不变）。
   改：详情页图标随状态（done 文件 / paused,error 播放三角 / 其他暂停），
   乐观更新改 state 后图标同步变（MainActivity 详情页）。列表页原本就随状态。
4. **通知整块**：删通知单独页和入口，通知开关（常驻进度/完成/失败/提示音/震动）
   + 自动打开/自动安装全部并入「系统与后台」（SettingsUi SystemPage），
   系统页加通知权限状态行+「允许通知」按钮（未允许时应用内请求权限）。
5. **保活没反应条目删**：删纯文字没按钮的「最近任务加锁」「休眠保持网络」两步；
   应用启动管理组件 resolveActivity 探不到就不显示（鸿蒙 7 无此入口、不跳节电助手）；
   通知按钮归位到通知权限步骤下（旧版在五步最底下）；电池优化按钮常显。
   只留：启动管理（探到才有）/ 电池优化 / 通知设置 / 应用详情（纯血鸿蒙）四个真跳转。
   待真机验：四个按钮在卓易通容器里真跳。
6. **通知完全没出来**：代码层证据链修复——
   ① 渠道旧 IMPORTANCE_LOW 可能被折叠进静默区且创建后改不了重要性，
      换新渠道 ID download_progress_v2 + IMPORTANCE_DEFAULT（无声无震）；
   ② startForeground/ensureRunning 失败旧版全静默，现在记日志且带类型失败退无类型重试；
   ③ 界面旧版只在任务集合变化时拉服务，服务中途死了拉不回来，
      现在服务心跳（lastLoopAt）过期+有活跃任务界面自动重拉；
   ④ 通知权限未允许时系统页有状态+授权按钮（见第 4 条）。
   待真机验：通知栏真出常驻进度+完成通知；若还不出，导出日志看
   「前台服务已启动/启动失败」记录定位是权限、容器还是系统拦。
7. **自动打开/安装没触发**：根源两处——① 自动安装没给「安装未知应用」权限时
   direct 路径静默返回，用户只看到没触发；现在明确跳授权页+记日志，
   且打开自动安装开关时就查权限当场引导。② 完成检测只靠服务轮询，
   服务死了就不触发；现在界面刷新也做完成检测（与服务共用去重表，
   checkTransitions 加 @Synchronized 防双弹/双跳）。
   前台才跳、后台通知动作、不静默安装规则不变。
   证据：核心设置 auto_open/auto_install 往返真测通过。待真机验：前台下完真跳打开/安装器。
8. **锁屏下载没反应**：根源唤醒锁被「保持唤醒」开关门控且默认关，锁屏 CPU 休眠就停。
   改：只要有活跃任务服务就持有 partial wake lock + WiFi 锁（ACCESS_WIFI_STATE 权限已加），
   无活跃立刻释放；「保持唤醒」开关改名「下载时保持屏幕常亮」只管屏幕。
   与第 6 条同源部分（服务被杀/拉不回来）一并修。待真机验：锁屏长下载真续。
9. **字看不清、泛光**：去掉文字大模糊泛光阴影（LocalTextStyle 不再带 shadow）；
   卡片局部底加实（浅背景白 0.62 / 深背景黑 0.55，chip 0.72/0.62），
   小字 sub 色加深；吞吐卡局部底 0.18→0.80 白字可读。
   不整屏遮罩：卡片之间和边缘背景仍露得出来（用户明确不能全遮住）。
   待真机看：字清不清、背景遮得过不过。

## 自测证据

- Kotlin 单测：ClipboardLogicTest 10/10 OK；SegmentCellsLogicTest+SecretVaultTest 11/11 OK
  （Gradle compileDebugUnitTestKotlin 编译 + JUnitCore 手动跑）。
- Rust 单测：40 passed。
- 核心功能真测（桌面核心同代码，本地 Range HTTP 服务）：7/7——
  无 token 401 / 带 token 200；自动打开+自动安装设置往返；
  单文件下载完成 SHA-256 一致；第二文件完成；
  20 任务压力：21/21 完成（20 条里 f00 与先前重复被去重，含先前共 21 任务），
  21/21 哈希一致，总耗时 14.14s（本地回环）。
- 构建：assembleRelease 成功（R8 minifyReleaseWithR8 执行），
  首次构建被服务重启打断后重跑成功。

## 待真机验（没测到，不装已验证）

通知栏真出常驻进度/完成通知、锁屏长下载真续、自动打开/安装真跳、
保活四按钮真跳、剪贴板同一链接不再重复弹、分段三色观感、
卡片底色与背景遮挡平衡、暂停图标手感、种子公网。

## 上午功课四件并入（2026-12-29 13:39 用户「做到功课全用上」）

版本仍 0.2.13 / versionCode 17，R8 始终开，未发预发布，这批并进同一版走云端构建。

1. **startForeground 排核心启动前**：`DownloadService.onStartCommand` 第一件事建占位通知
   并 startForeground（带类型失败退无类型、失败日志保留），挂稳后再
   `CoreBootstrap.ensureStarted`。防进程被杀后 START_STICKY 拉起时 nativeStart
   跟约 5 秒死线赛跑被系统杀。
2. **通知自检行**：设置「系统与后台」通知区加自检行，查 `areNotificationsEnabled()`
   + `download_progress_v2` 渠道重要性（每 2 秒刷新）；应用级/渠道级被关显示
   「通知被系统关了」并给直达按钮（渠道级 `ACTION_CHANNEL_NOTIFICATION_SETTINGS`，
   应用级 `ACTION_APP_NOTIFICATION_SETTINGS`，打不开逐级退）。判定纯逻辑在 GuardLogic。
3. **onTaskRemoved 拉回**：重写，轮询维护的活跃标记为真时用
   `setAndAllowWhileIdle` 约 1 秒闹钟拉回前台服务（不用精确闹钟权限、不加新权限）；
   无活跃不拉。闹钟 PendingIntent 固定一个防叠加，拉回走 ensureRunning，
   与界面心跳重拉同路不打架。
4. **自动打开补跳**：跳过必记日志（开关未开/文件不在/设置未加载/多任务只开最后一个）；
   条件齐但不在前台记「待自动打开」（持久化、只记最后一个），1 分钟内回前台
   （onResume 或轮询发现已前台）补跳，超时作废记日志；消费先清后跳防双跳；
   后台期间只靠完成通知动作按钮规矩不变，不静默安装不变。

自测：Kotlin 单测 31/31（新增 GuardLogicTest 10 + 剪贴板 10 + 分段/密钥 11，
Gradle 测试执行器被本机网络策略拦，改编译后 JUnitCore 手动跑）；
Rust 单测 40 passed；核心真测本地 Range 服务 2MB 下载完成 SHA-256 一致、
无 token 401/带 token 200。
测不了（真机待验）：被杀后服务拉起不崩、通知自检行在真机渠道被关时显示与直达、
划掉应用后闹钟真拉回（卓易通容器）、下完瞬间切界面回前台真补跳、超时不跳。

## 下午功课并入（2026-12-29 17:01 用户「这版一起做，功课全用上」）

续传校验器（简报 HOMEWORK-20261229-AFTERNOON.md），版本仍 0.2.13 / versionCode 17：

1. **存校验器**：探测（HEAD/Range 0-0）与首段响应读强 ETag 存任务持久化记录
   （SavedTask validator 字段 + sidecar 同步存），无强 ETag 存 Last-Modified，
   弱 ETag（W/）绝不用、都无记无校验器维持现状靠总长。已有字节时不补存
   不同来源的校验器（等于没校验），后续不同强 ETag 是换版证据不默默覆盖。
2. **If-Range**：带 Range 的请求都带保存的校验器；带 If-Range 回 200 =
   文件变了（或服务器不认 Range），旧字节全作废整份顺序重下不留前缀；
   没带 If-Range 回 200 维持降级保留连续前缀。
3. **响应 ETag 对不上不写盘**：206/200 写盘前过校验器检查，不一致停全部
   worker 按换版处理（防服务器忽略 If-Range 回 206 新版尾巴拼坏）。
   总长变化（206 Content-Range 总长/顺序 200 整文件大小对不上）同按换版整份重下。
4. **只自动重下一次**：换版整份重下 + 任务可见提示「服务器文件已更新，
   已重新下载」+ 日志；第二次再变停下报错防无限重下烧流量，报错后用户
   点继续才恢复额度（暂停再继续不清额度）。
5. 顺带修既有竞态：暂停收尾中点继续时 resume 处理已清 paused，收尾却只看
   paused 走到完成判定把未下完误报「下载中断」；改先认 resume_pending 重跑。

自测（本地可控 Range 服务 + 真核心二进制，简报 7 条逐条）：
1. 同大小换内容+换 ETag，暂停后继续 → 整份重下，哈希=新版，提示在，If-Range 已发。PASS
2. 服务器忽略 If-Range 回 206 新版尾巴（带新 ETag）→ 拦下不写盘整份重下，哈希=新版。PASS
3. ETag 不变续传 → 带 If-Range 206 续上，续传后服务端发出约 2.98MB（未整份重下），无换版提示。PASS
4. 弱 ETag → 不发 If-Range，行为同现状，下完哈希一致。PASS
5. 无 ETag 有 Last-Modified → 日期版 If-Range，换版整份重下哈希=新版
   （同秒换文件查不出是已知局限）。PASS
6. 多段下载中途换版 → 停全部 worker 整份重下一次+提示；重下中暂停再换
   第二次继续 → 停下报错「服务器文件又更新了」，不无限重下。PASS
7. 重启核心后恢复任务续传 → 校验器从持久化记录回来（tasks.json 含
   validator_value），同大小换版仍拦下整份重下哈希=新版。PASS
单测：Rust 42 passed（新增校验器判定 2 条）；Kotlin 31/31；
:app:compileReleaseKotlin + compileDebugUnitTestKotlin BUILD SUCCESSFUL。
测不了（真机待验）：真服务器/CDN 的 ETag/If-Range 实际行为、换版提示在
真机界面显示、顺序重下速度观感。
