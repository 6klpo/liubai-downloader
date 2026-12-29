# BlankDown 上午功课简报（2026-12-29）

## 选题理由

不重复已有功课：保活类型/6 小时上限（HOMEWORK-20261228）、按钮乐观更新（晚间）、自动打开设计（夜间）都查过了。v0.2.13 已按真机反馈修了通知、锁屏、自动打开三件（见 TEST-v0.2.13-RECHECK），但都还没真机验。这轮做的是**真机验之前的预检**：对着当前代码和官方规则，找这三件修完仍可能翻车的地方，并给一套下课真机测时能直接用的判读顺序。只查资料、读代码，没改代码。

## 1.【直接用】startForeground 必须排在核心启动前面——现在顺序反了

现状（`DownloadService.onStartCommand`）：先 `CoreBootstrap.ensureStarted(this)`（拉起 Rust 核心 `nativeStart`），再建通知、`startForeground`。

官方规则：`startForegroundService()` 之后服务只有几秒（约 5 秒）必须调 `startForeground()`，超时系统抛 `ForegroundServiceDidNotStartInTimeException` 直接杀进程；而且 catch 住异常、提前 `stopSelf()` 都不算履行这个约定，照样崩。来源：https://developer.android.com/develop/background-work/services/fgs/troubleshooting

为什么这条对我们要紧：平时界面先拉核心、服务后起，`ensureStarted` 直接返回，没事；但**进程被系统杀掉后服务被 START_STICKY 拉起时，核心不在，`nativeStart` 是最慢的一次**，恰好这时又在跟 5 秒死线赛跑。锁屏长下载被杀后能不能自己爬起来，就卡在这里。卓易通容器里冷启动更慢，风险只高不低。

改法：`onStartCommand` 第一件事就是建占位通知（「准备中…」现成的）并 `startForeground`，然后再 `ensureStarted`。通知文案不需要核心数据，本来就能先挂。顺带：现在带类型失败退无类型重试、两次都失败 `stopSelf` 的写法只能记日志救不了崩溃，真正的保护是让第一次 `startForeground` 就成功——类型和权限清单里都声明齐了（dataSync + FOREGROUND_SERVICE_DATA_SYNC），顺序调对后这条路是通的。

## 2.【直接用】「通知没出来」先分三支，别混着查

官方口径：安卓 13+ 没给通知权限，**前台服务照常跑**，只是常驻通知不进通知栏（只在系统任务管理器里露面）；完成通知则完全发不出。来源：https://developer.android.com/develop/ui/compose/notifications/notification-permission

所以真机测时先看锁屏下载续不续，就能分流：

- **下载续、通知栏没通知** → 服务活着，是通知可见性问题：查通知权限给了没（系统页已有状态行和授权按钮）。
- **下载也停、通知也没有** → 服务/进程被杀或没拉起来：导出日志看「前台服务已启动」在不在、「拉起前台服务失败/启动失败」记的什么异常。
- **权限给了、日志说已启动、通知栏还是没有** → 大概率渠道被用户侧关了。这一支现在代码查不出来：全工程没有 `areNotificationsEnabled()`、也没有查渠道重要性。用户在系统设置里关掉某个通知渠道后，`createNotificationChannel` 再调也不会把它打开，用户设置优先。补一个自检行：`areNotificationsEnabled()` 为假或 `download_progress_v2` 渠道重要性为 NONE，就显示「通知被系统关了」并给直达通知设置的按钮（`ACTION_APP_NOTIFICATION_SETTINGS`，渠道级用 `ACTION_CHANNEL_NOTIFICATION_SETTINGS`）。小活，但能把「查半天不知道卡哪」变成一眼看清。

## 3. 锁屏长下载：唤醒锁之外还有两道

v0.2.13 已改成有活跃任务就持 partial wake lock + WiFi 锁，这条对。但官方 Doze 规则是：设备长时间静置熄屏进 Doze 后，**系统会忽略唤醒锁、暂停网络**，只有电池优化白名单里的应用能在 Doze 里保住网络和唤醒锁。来源：https://androidzhibinw.github.io/androiddoc/training/monitoring-device-state/doze-standby.html （官方 Doze 文档镜像）

- 【直接用】电池优化放行（`isIgnoringBatteryOptimizations` 状态检测和引导按钮代码里已有）是锁屏长下载的关键一步，不只是「保活建议」。而且它还有第二个作用：安卓 12+ 后台不能随便拉前台服务，但**关掉电池优化的应用在豁免名单里**，服务被杀后后台重拉、定时闹钟拉服务都更容易成。来源：https://developer.android.com/develop/background-work/services/fgs/restrictions-bg-start
- 【改轻用】`onTaskRemoved` 现在没重写：用户从最近任务划掉 BlankDown，很多系统/容器会连进程一起清，前台服务也保不住。成熟做法是重写它，有活跃任务时用短延时精确闹钟把服务拉回来（精确闹钟触发用户请求的动作也在后台拉服务的豁免名单里）。排在真机验之后：先确认划掉到底杀不杀，杀了再加，别预先堆机制。

## 4.【改轻用】自动打开有一个静默吞掉的边角

现状：完成跃迁只触发一次、去重表随即记成 done；自动打开要求 `MainActivity.isForeground` 为真，而它在 `onPause` 就置假。也就是说：**下完那一刻用户正好下拉通知栏、弹了权限框、或切去别的界面一秒**，自动打开被跳过，且去重已消费，回到前台也不会补跳；如果通知权限又没给，完成通知的「打开/安装」按钮也不存在——两条路一起没，用户只看到「开关开了但没反应」，和 v0.2.12 的反馈长得一模一样。

改法两件小事：①跳过时记日志写清原因（不在前台/文件不在/开关关），下次反馈能直接定位；②记一笔「待自动打开」，用户在比如 1 分钟内回到前台就补跳，超时作废（隔太久突然跳界面比不跳更吓人）。后台下完只给通知动作的规矩不变，这只是补「前台但被打断一瞬」的缝。

## 【不适合】别碰的保活野路子

- 悬浮窗权限（SYSTEM_ALERT_WINDOW）换后台拉服务豁免：权限吓人，安卓 15+ 还要求真有可见悬浮窗才算数，下载器没理由要这个。
- 双进程互拉、1 像素悬浮窗：安卓 8/9 起就被系统封死，卓易通容器里更没戏，还显得像流氓软件。
- 冒充 mediaPlayback 等其他前台服务类型绕限制：上一轮功课已否，结论不变。

## 下课真机测判读顺序（配合 v0.2.13 待验项）

1. 开下载 → 拉通知栏：有常驻进度 = 通知链通；没有但下载在跑 = 查通知权限/渠道（第 2 节）；下载也不跑 = 导出日志看服务启动记录。
2. 锁屏 5 分钟以上 → 解锁看进度涨没涨；没涨先确认电池优化放行开没开，再看日志服务死没死。
3. 前台盯着下完一个小文件、一个 APK：自动打开/安装器跳没跳；再试下完瞬间下拉通知栏，看是不是被第 4 节的边角吞了。
4. 从最近任务划掉应用（下载中）：通知和下载还在不在——决定要不要做 `onTaskRemoved` 拉回。

## 一句话总结

v0.2.13 三件修复方向都对，真机验前最值得先补的是把 `startForeground` 提到核心启动前面（防被杀后拉不起来还崩）、通知渠道自检行（把「没通知」一眼定位），自动打开补跳过日志；锁屏长下载的成败一半在电池优化放行开没开。
