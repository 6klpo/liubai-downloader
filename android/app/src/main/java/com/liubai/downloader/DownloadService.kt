package com.liubai.downloader

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.media.RingtoneManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.BatteryManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.PowerManager
import android.os.IBinder
import android.os.Looper
import android.widget.Toast
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/** 常驻通知上该挂哪个批量动作（A14）：有活跃/做种挂暂停，只有可继续的挂继续。 */
enum class ProgressNotifAction { NONE, PAUSE_ALL, RESUME_ALL }

/** 完成通知「打开/安装」按钮的去向（见 NotificationLogic.notifOpenRoute）。 */
enum class NotifOpenRoute { DIRECT_OPEN, DIRECT_INSTALL, OPEN_APP }

/**
 * 通知纯逻辑（A14/C1，可单测，不碰安卓 API）：
 * - requestCode 用「任务 id + 动作名」哈希散开到独立区间，不再用
 *   notifId+7/+11/+13（A 的 +7 可能撞上 B 的本体，FLAG_UPDATE_CURRENT
 *   会把别人的 PendingIntent 覆盖成自己的，点 B 的目录打开 A 的文件）；
 *   同时每个动作 intent 带唯一 data URI，PendingIntent 判等看
 *   action/data/component 不看 extras，requestCode 真撞了也不串。
 * - 常驻通知更新节流：同一条通知（固定 NOTIF_PROGRESS 原地更新）
 *   1 秒内只发一次，期间的新内容合并成待发，间隔到点补发最新一份，
 *   不丢最后一帧；内容没变直接跳过。
 * - 完成/失败通知同任务同内容 1 秒内重复触发合并成一条（哈希不一致
 *   这类内容变了的更新签名不同，不会被合并吞掉）。
 * - 完成/失败通知主版本与锁屏公开版都不带文件名/原始失败原因
 *   （error 里可能嵌文件名/路径；VISIBILITY_PRIVATE 只在用户开了
 *   锁屏「隐藏敏感内容」时才换公开版，默认锁屏露主通知原文，
 *   与常驻通知 progressTitle 同理，主版本本身就不能带）。
 *   文件名/失败原因只在应用内任务列表/详情看。
 */
object NotificationLogic {
    const val MIN_UPDATE_INTERVAL_MS = 1000L

    fun progressAction(hasActiveOrSeeding: Boolean, hasResumable: Boolean): ProgressNotifAction = when {
        hasActiveOrSeeding -> ProgressNotifAction.PAUSE_ALL
        hasResumable -> ProgressNotifAction.RESUME_ALL
        else -> ProgressNotifAction.NONE
    }

    /** requestCode：任务 id 与动作名一起哈希，落在 100 万起的独立区间。 */
    fun requestCodeFor(taskId: Long, action: String): Int {
        var h = taskId xor (taskId ushr 32)
        h = h * 31 + action.hashCode().toLong()
        h = h xor (h ushr 16)
        h *= 0x45d9f3bL
        h = h xor (h ushr 16)
        return 1_000_000 + (h and 0x3FFFFFFF).toInt()
    }

    /** 动作 intent 的唯一 data URI（判等用，不指向真实资源）。 */
    fun dataUriFor(taskId: Long, action: String): String = "blankdown://notif/$taskId/$action"

    /** 锁屏公开版正文：只报状态和百分比，绝不带文件名。 */
    fun publicProgressText(action: ProgressNotifAction, percent: Int): String = when (action) {
        ProgressNotifAction.PAUSE_ALL ->
            if (percent in 0..100) "下载中 · $percent%" else "下载中"
        ProgressNotifAction.RESUME_ALL -> "已暂停，解锁后可继续"
        ProgressNotifAction.NONE -> "打开应用查看"
    }

    /** 完成/失败通知主版本文案（标题/正文/展开大字/Toast 四处共用一份）。 */
    data class TaskEventText(
        val title: String,
        val text: String,
        val bigText: String,
        val toast: String,
    )

    /**
     * 完成/失败通知主版本文案（v0.2.21）：只报状态，一律不带文件名、
     * 不带原始失败原因（error 里可能嵌文件名/路径），细节引导回应用看。
     * 入参故意不收任务名/error——结构上就漏不出去，不靠调用方记得剥；
     * 隐私显示开关也不再影响通知文案（开不开都一样干净）。
     * 哈希不一致保留「文件可能坏了/建议重新下载」的处置提示，
     * 那是状态不是文件名，锁屏露出来也无妨。
     */
    fun taskEventText(done: Boolean, hashOk: Boolean?): TaskEventText = when {
        done && hashOk == false -> TaskEventText(
            title = "哈希不一致，文件可能坏了",
            text = "SHA-256 与期望对不上，建议重新下载，打开应用查看",
            bigText = "SHA-256 与期望对不上，建议重新下载\n打开应用查看",
            toast = "哈希不一致，文件可能坏了，打开应用查看",
        )
        done -> TaskEventText(
            title = "下载完成",
            text = "打开应用查看",
            bigText = "打开应用查看",
            toast = "下载完成，打开应用查看",
        )
        else -> TaskEventText(
            title = "下载失败",
            text = "打开应用查看",
            bigText = "打开应用查看",
            toast = "下载失败，打开应用查看",
        )
    }

    /** 完成/失败渠道 id（v2 起渠道锁屏可见性私有，旧渠道改不了故换名）。 */
    fun eventChannelId(sound: Boolean, vibrate: Boolean): String =
        "download_event_v2_${if (sound) "s" else "n"}${if (vibrate) "v" else "n"}"

    /** 完成/失败通知的分组键：逐任务通知都挂这个组，配一张汇总通知。 */
    const val EVENT_GROUP = "blankdown_download_events"

    /** 汇总通知固定 id（常驻进度 1001、超时提醒 1002，汇总用 1003）。 */
    const val EVENT_SUMMARY_ID = 1003

    /** 逐任务通知 extras 里标记完成/失败的键，汇总计数时从系统现存通知读。 */
    const val EXTRA_EVENT_DONE = "blankdown_event_done"

    /** 汇总通知文案（标题/正文/InboxStyle 行）：只有数量，不带文件名。 */
    data class EventSummaryText(
        val title: String,
        val text: String,
        val lines: List<String>,
    )

    /**
     * 完成/失败汇总文案：锁屏和展开态都只显数量（与逐任务通知同口径，
     * 文件名/失败原因不进通知）。哪类为 0 就不出现那一行。
     */
    fun eventSummaryText(doneCount: Int, failedCount: Int): EventSummaryText {
        val done = doneCount.coerceAtLeast(0)
        val failed = failedCount.coerceAtLeast(0)
        val parts = listOfNotNull(
            if (done > 0) "下载完成 $done 个" else null,
            if (failed > 0) "下载失败 $failed 个" else null,
        )
        return EventSummaryText(
            title = "BlankDown 下载动态",
            text = parts.joinToString(" · ").ifEmpty { "打开应用查看" },
            lines = parts.ifEmpty { listOf("打开应用查看") },
        )
    }

    /**
     * 常驻通知标题（v0.2.20 真机修复）：永远不带文件名。
     * VISIBILITY_PRIVATE + publicVersion 只在用户开了锁屏「隐藏敏感内容」
     * 时才换成公开版；系统默认允许锁屏显示私有通知原文，鸿蒙真机上
     * 锁屏直接露主通知标题，旧版单任务标题=文件名就这么漏出去的。
     * 想锁屏只见状态/百分比，主通知本身就不能带文件名，公开版只是第二层。
     */
    fun progressTitle(activeCount: Int): String = when {
        activeCount <= 0 -> "BlankDown"
        activeCount == 1 -> "BlankDown 下载中"
        else -> "$activeCount 个任务下载中"
    }

    /**
     * 折叠态小字提示（v0.2.20）：安卓/鸿蒙折叠态不渲染 action 按钮，
     * 按钮只在展开态出现；subText 在折叠态头部可见，先告诉用户展开有按钮，
     * 免得看着像没按钮。无动作时不挂提示。
     */
    fun progressActionHint(action: ProgressNotifAction): String? = when (action) {
        ProgressNotifAction.PAUSE_ALL -> "展开可全部暂停"
        ProgressNotifAction.RESUME_ALL -> "展开可全部继续"
        ProgressNotifAction.NONE -> null
    }

    /**
     * 完成通知「打开/安装」去向（v0.2.20，下午功课指出安装按钮是更新
     * 验包旁路）：直达系统安装器只许两种情况——第三方 APK（更新验包的
     * 包名/签名口径不适用），或本应用更新包且已真验通过
     * （ToolsLogic.verifyDownloadedUpdate 返回 null，调用方算好传入）。
     * 本应用更新包没验/验不过、或期望哈希还没算完（hashOk=null 且给了
     * 期望值）一律回应用处理，不直达安装/打开。哈希明确对不上
     * （hashOk=false）由调用方直接不挂按钮，不进这里。
     */
    fun notifOpenRoute(
        isApk: Boolean,
        isOwnPackage: Boolean,
        hasExpectedHash: Boolean,
        hashOk: Boolean?,
        ownPackageVerified: Boolean,
    ): NotifOpenRoute = when {
        hasExpectedHash && hashOk == null -> NotifOpenRoute.OPEN_APP
        !isApk -> NotifOpenRoute.DIRECT_OPEN
        isOwnPackage && !ownPackageVerified -> NotifOpenRoute.OPEN_APP
        else -> NotifOpenRoute.DIRECT_INSTALL
    }

    /** 单条通知的更新节流（常驻进度用）：1 秒内合并，待发内容到点补发。 */
    class Throttle(private val minIntervalMs: Long = MIN_UPDATE_INTERVAL_MS) {
        enum class Decision { EMIT, SKIP_UNCHANGED, DEFER }

        private var lastEmitAtMs: Long? = null
        private var lastKey: String? = null
        private var pendingKey: String? = null

        @Synchronized
        fun decide(key: String, nowMs: Long, force: Boolean = false): Decision {
            if (!force && key == lastKey) {
                pendingKey = null
                return Decision.SKIP_UNCHANGED
            }
            val last = lastEmitAtMs
            val elapsed = if (last == null) Long.MAX_VALUE else nowMs - last
            // 时钟回拨（elapsed<0）不卡死，直接发
            if (!force && elapsed in 0 until minIntervalMs) {
                pendingKey = key
                return Decision.DEFER
            }
            lastEmitAtMs = nowMs
            lastKey = key
            pendingKey = null
            return Decision.EMIT
        }

        /** 有待发内容时还要等多久（毫秒）；没有待发返回 null。 */
        @Synchronized
        fun pendingDelayMs(nowMs: Long): Long? {
            if (pendingKey == null) return null
            val last = lastEmitAtMs ?: return 0L
            return (minIntervalMs - (nowMs - last)).coerceIn(0L, minIntervalMs)
        }
    }

    /** 同键重复窗口：窗口内同键第二次起算重复（完成/失败通知合并用）。 */
    class DuplicateWindow(private val windowMs: Long = MIN_UPDATE_INTERVAL_MS) {
        private val seenAt = mutableMapOf<String, Long>()

        @Synchronized
        fun isDuplicate(key: String, nowMs: Long): Boolean {
            // 顺手清过期键，表不无限涨
            val it = seenAt.entries.iterator()
            while (it.hasNext()) {
                if (nowMs - it.next().value >= windowMs) it.remove()
            }
            val prev = seenAt[key]
            if (prev != null && nowMs - prev in 0 until windowMs) return true
            seenAt[key] = nowMs
            return false
        }
    }
}

/**
 * 下载前台服务（dataSync 类型）：
 * - 下载中常驻通知显示总进度百分比 + 速度，点开回应用；无下载且无待办自动停。
 * - 完成/失败通知由服务侧轮询核心状态发出，不依赖界面在前台轮询。
 * - 仅 WiFi / 低电量守护：条件不满足暂停活跃任务，恢复后只继续被守护暂停的；
 *   用户手动暂停/继续过的任务守护不再覆盖。
 * - 定时下载以核心 scheduled_at 为准，AlarmManager 到点唤醒本服务拉起核心；
 *   本地遗留定时条目到点由服务添加。
 * - 服务被系统重启（START_STICKY）时先把核心拉起来再轮询。
 * 核心本身跑在本进程里，前台服务保活进程，后台下载才不会被系统杀掉。
 */
class DownloadService : Service() {
    @Volatile private var running = false
    private var worker: Thread? = null

    // 网络变化即时唤醒轮询（批A P0-15）：切到计费网络不用等下一轮轮询才停做种，
    // NetworkCallback 通知后立刻重判守护。回调只唤醒，不直接动任务。
    private val wakeLockObj = java.lang.Object()
    @Volatile private var netCallbackRegistered = false
    private val netCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = wakeLoop()
        override fun onLost(network: Network) = wakeLoop()
        override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) = wakeLoop()
    }

    private fun wakeLoop() {
        synchronized(wakeLockObj) { wakeLockObj.notifyAll() }
    }

    private fun registerNetCallback() {
        if (netCallbackRegistered) return
        try {
            getSystemService(ConnectivityManager::class.java)
                ?.registerDefaultNetworkCallback(netCallback)
            netCallbackRegistered = true
        } catch (e: Exception) {
            logLine(this, "网络变化监听注册失败，守护退回轮询判定：${e.javaClass.simpleName}")
        }
    }

    private fun unregisterNetCallback() {
        if (!netCallbackRegistered) return
        try {
            getSystemService(ConnectivityManager::class.java)
                ?.unregisterNetworkCallback(netCallback)
        } catch (e: Exception) { }
        netCallbackRegistered = false
    }

    // 轮询线程代次：旧线程退出时的收尾（停前台/停服务）只能作用于自己那一代。
    // 旧版没有代次：服务自然停的收尾和新一次 ensureRunning 撞上时，旧线程的
    // stopForeground/stopSelf 会把刚拉起的新服务一起停掉，通知/保活闪断。
    private val loopGen = java.util.concurrent.atomic.AtomicInteger(0)

    // 通知动作（暂停/继续/重试）执行中计数：动作走后台线程调核心，
    // 完成前轮询不许因「暂时没活跃任务」把服务停掉（重试拉起服务时
    // 任务还没从 error 变 downloading，停了就白重试）。
    private val notifActionsInFlight = java.util.concurrent.atomic.AtomicInteger(0)

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // 功课第 1 件（2026-12-29）：startForeground 必须排在核心启动前面。
        // startForegroundService 后约 5 秒内没调 startForeground，系统直接杀进程，
        // catch/stopSelf 都救不了；进程被杀后 START_STICKY 拉起时 nativeStart 最慢，
        // 恰好跟死线赛跑。占位通知不依赖核心数据，第一件事先挂上，再拉核心。
        ensureChannels(this)
        forceNotifRefresh = true // 占位通知挂过后，轮询下一轮要把真进度发上去
        // 服务已在跑时 ensureRunning 也会走到这里：复用上一条真进度通知
        // （带全部暂停/继续按钮）挂前台，别用无按钮占位把用户正看的那条
        // 顶掉（v0.2.20 真机「通知没按钮」的一条来源）。缓存只在服务存活
        // 期间有效，停服即清（见 loop 收尾/onDestroy/handleTimeout）。
        val notif = lastProgressNotification
            ?: buildProgressNotification(this, "BlankDown 正在下载", "准备中…", -1)
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                startForeground(NOTIF_PROGRESS, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
            } else {
                startForeground(NOTIF_PROGRESS, notif)
            }
        } catch (e: Exception) {
            // v0.2.13 不再静默失败：记日志，并退一步不带类型再试（部分容器对
            // dataSync 类型校验异常）；两次都失败才停，日志里能查到原因。
            logLine(this, "前台服务启动失败（带类型）：${e.javaClass.simpleName} ${e.message ?: ""}")
            try {
                startForeground(NOTIF_PROGRESS, notif)
            } catch (e2: Exception) {
                logLine(this, "前台服务启动失败（无类型）：${e2.javaClass.simpleName} ${e2.message ?: ""}")
                stopSelf()
                return START_NOT_STICKY
            }
        }
        registerNetCallback()
        // 通知挂稳了再拉核心（服务重启时核心不在，轮询前必须起好）
        CoreBootstrap.ensureStarted(this)
        if (!running) {
            running = true
            val gen = loopGen.incrementAndGet()
            logLine(this, "前台服务已启动，常驻通知已挂")
            worker = Thread { loop(gen, startId) }.apply { isDaemon = true; start() }
        }
        // 通知按钮动作（A14）：暂停/继续/重试走服务 action，不拉界面；
        // 核心调用是网络 IO，放后台线程，别堵主线程的 onStartCommand。
        handleNotificationAction(intent)
        return START_STICKY
    }

    /**
     * 通知动作执行（A14）：全部暂停/继续走核心批量端点（与界面按钮
     * 同一条路，批量端点没响应退回逐个 taskAction）；失败重试走
     * taskAction(id,"resume")（与界面对 error 任务的「继续」同义）。
     * 手动操作先摘守护名单（manualTouch），守护不覆盖用户刚点的动作；
     * 继续/重试记 override，计费网络下也不会被守护立刻再暂停。
     */
    private fun handleNotificationAction(intent: Intent?) {
        val action = intent?.action ?: return
        if (action != ACTION_PAUSE_ALL && action != ACTION_RESUME_ALL &&
            action != ACTION_RETRY_TASK
        ) return
        val taskId = intent.getLongExtra(EXTRA_NOTIF_TASK_ID, -1L)
        notifActionsInFlight.incrementAndGet()
        Thread {
            try {
                CoreApi.init(this)
                when (action) {
                    ACTION_PAUSE_ALL -> {
                        val ids = CoreApi.fetchTasks(light = true)
                            ?.filter { it.active || it.seeding || it.state == "scheduled" }
                            ?.map { it.id } ?: emptyList()
                        ids.forEach { GuardStore.manualTouch(this, it, resumed = false) }
                        var count = CoreApi.pauseAll()
                        if (count < 0 && ids.isNotEmpty()) {
                            count = ids.count { CoreApi.taskAction(it, "pause") }
                        }
                        logLine(this, "通知全部暂停：实际停了 $count 个")
                        toast(
                            when {
                                count > 0 -> "已暂停 $count 个任务"
                                count == 0 -> "没有正在下载的任务"
                                else -> "全部暂停没成功，核心可能没响应"
                            },
                        )
                    }
                    ACTION_RESUME_ALL -> {
                        val ids = CoreApi.fetchTasks(light = true)
                            ?.filter { it.state == "paused" || it.state == "error" }
                            ?.map { it.id } ?: emptyList()
                        ids.forEach { GuardStore.manualTouch(this, it, resumed = true) }
                        var count = CoreApi.resumeAll()
                        if (count < 0 && ids.isNotEmpty()) {
                            count = ids.count { CoreApi.taskAction(it, "resume") }
                        }
                        logLine(this, "通知全部继续：实际继续了 $count 个")
                        toast(
                            when {
                                count > 0 -> "已继续 $count 个任务"
                                count == 0 -> "没有可继续的任务"
                                else -> "全部继续没成功，核心可能没响应"
                            },
                        )
                    }
                    ACTION_RETRY_TASK -> {
                        if (taskId > 0) {
                            GuardStore.manualTouch(this, taskId, resumed = true)
                            val ok = CoreApi.taskAction(taskId, "resume")
                            if (ok) {
                                // 重试已开始，失败通知撤掉，免得用户对着旧通知再点
                                try {
                                    getSystemService(NotificationManager::class.java)
                                        ?.cancel(notificationIdFor(taskId, done = false))
                                } catch (e: Exception) { }
                                logLine(this, "通知重试任务 $taskId：已继续", remoteMsg = "通知重试：已继续")
                                toast("已重新开始下载")
                            } else {
                                logLine(this, "通知重试任务 $taskId：核心没响应", remoteMsg = "通知重试：核心没响应")
                                toast("重试没成功，核心可能没响应")
                            }
                        }
                    }
                }
            } catch (e: Exception) {
                logLine(this, "通知动作执行失败：${e.javaClass.simpleName}")
                toast("操作没成功，核心可能没响应")
            } finally {
                notifActionsInFlight.decrementAndGet()
                forceNotifRefresh = true // 按钮文案（暂停↔继续）立刻翻面
                wakeLoop()
            }
        }.apply { isDaemon = true; start() }
    }

    override fun onDestroy() {
        loopGen.incrementAndGet() // 作废旧轮询线程的收尾，别让它停掉新服务
        running = false
        lastProgressNotification = null
        unregisterNetCallback()
        wakeLoop()
        worker?.interrupt()
        hasActiveTasks = false
        releaseWakeLock()
        super.onDestroy()
    }

    /**
     * 功课第 3 件（2026-12-29）：用户从最近任务划掉应用，很多系统/容器连进程一起清，
     * 前台服务也保不住。有活跃任务时用短延时普通闹钟（setAndAllowWhileIdle，
     * 不用精确闹钟权限、不加新权限）约 1 秒后把服务拉回来；没活跃任务不拉，
     * 划掉就是真退出。闹钟 PendingIntent 固定一个，重复划只替换不叠加；
     * 拉回走 ensureRunning，服务还活着时 onStartCommand 不重复起轮询线程，
     * 与界面心跳重拉共用同一条路，不会打架/双拉。
     */
    override fun onTaskRemoved(rootIntent: Intent?) {
        if (shouldRestartAfterTaskRemoved(hasActiveTasks)) {
            logLine(this, "应用被划掉且有活跃任务，1 秒后闹钟拉回前台服务")
            TaskRemovedRestart.schedule(this)
        } else {
            logLine(this, "应用被划掉且无活跃任务，不拉回服务")
        }
        super.onTaskRemoved(rootIntent)
    }

    /**
     * 安卓 15+ dataSync 前台服务 24 小时累计 6 小时上限到点，系统回调这里，
     * 几秒内不 stopSelf 会被强停/抛异常崩溃（v0.2.10 兜底，旧版没重写）。
     * 做法：先发「已暂停，打开应用继续」通知，立刻 stopSelf 满足系统时限；
     * 暂停任务放后台线程做（核心每 3 秒落盘 + 暂停即落盘，进度不丢），
     * 暂停的任务记进守护名单，用户打开应用时服务拉起会自动继续。
     */
    override fun onTimeout(startId: Int, fgsType: Int) {
        handleTimeout()
    }

    @Deprecated("安卓 15 起用带 fgsType 的重载，这个留作兼容")
    override fun onTimeout(startId: Int) {
        handleTimeout()
    }

    private fun handleTimeout() {
        loopGen.incrementAndGet()
        running = false
        lastProgressNotification = null
        worker?.interrupt()
        releaseWakeLock()
        notifyPausedByTimeout(this)
        Thread {
            try {
                CoreApi.init(this)
                val active = CoreApi.fetchTasks(light = true)?.filter { it.active } ?: emptyList()
                if (active.isNotEmpty()) {
                    GuardStore.add(this, active.map { it.id })
                    active.forEach { CoreApi.taskAction(it.id, "pause") }
                    logLine(this, "前台服务超时兜底：暂停 ${active.size} 个任务")
                }
            } catch (e: Exception) {
                // 核心没响应也别崩：任务状态核心侧有落盘，打开应用可继续
            }
        }.apply { isDaemon = true; start() }
        try { stopForeground(STOP_FOREGROUND_REMOVE) } catch (e: Exception) { }
        stopSelf()
    }

    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null

    /**
     * v0.2.13 锁屏下载没反应根源之一：旧版唤醒锁被「保持唤醒」开关门控且默认关，
     * 锁屏后 CPU 休眠下载就停。现在只要有活跃任务就持有 partial wake lock + WiFi 锁
     * （下载器标准做法），无活跃任务立刻释放；「保持唤醒」开关只管屏幕常亮。
     */
    private fun updateWakeLock(hasActive: Boolean) {
        try {
            if (hasActive) {
                // 锁对象建一次反复用，不每轮新建；6 小时超时防泄漏，
                // 超长下载超时后下一轮 isHeld 为假会自动重新获取。
                if (wakeLock == null) {
                    val pm = getSystemService(PowerManager::class.java)
                    wakeLock = pm?.newWakeLock(
                        PowerManager.PARTIAL_WAKE_LOCK, "BlankDown:download",
                    )?.apply { setReferenceCounted(false) }
                }
                if (wakeLock?.isHeld != true) wakeLock?.acquire(6 * 60 * 60 * 1000L)
                if (wifiLock == null) {
                    val wm = applicationContext.getSystemService(WifiManager::class.java)
                    @Suppress("DEPRECATION")
                    wifiLock = wm?.createWifiLock(
                        WifiManager.WIFI_MODE_FULL_HIGH_PERF, "BlankDown:download",
                    )?.apply { setReferenceCounted(false) }
                }
                // WifiLock 没有带超时的 acquire，靠无活跃任务/onDestroy/超时
                // 兜底三条释放路径（releaseWakeLock）保证不漏
                if (wifiLock?.isHeld != true) wifiLock?.acquire()
            } else {
                releaseWakeLock()
            }
        } catch (e: Exception) {
            logLine(this, "唤醒锁获取失败：${e.javaClass.simpleName} ${e.message ?: ""}")
        }
    }

    private fun releaseWakeLock() {
        try {
            if (wakeLock?.isHeld == true) wakeLock?.release()
        } catch (e: Exception) { }
        try {
            if (wifiLock?.isHeld == true) wifiLock?.release()
        } catch (e: Exception) { }
        // 锁对象留着复用（setReferenceCounted(false)，释放后可再次 acquire）
    }

    // 常驻通知更新节流（C1）：固定 NOTIF_PROGRESS 一条原地更新，
    // 内容没变不重复 notify，1 秒内多次变化合并、到点补发最新一份
    // （切网唤醒轮询可能远快于 1 秒一轮，旧版每轮都重建通知走系统
    // 通知服务，浪费还可能被系统限流）。下载中正常 1 秒一轮不受影响。
    private val progressNotifThrottle = NotificationLogic.Throttle()
    // 批5：网络恢复防抖 + 低电量迟滞 + 字节增长唤醒锁判定
    private val netDebounce = GuardNetworkLogic.GuardDebounce()
    private val batteryGuard = GuardNetworkLogic.LowBatteryGuard()
    private var lastBytesTotal = -1L
    private var lastGrowthAt = 0L
    private var lastGuardReason: String? = null
    private var lastBadVerdict: GuardNetworkLogic.NetVerdict? = null
    // 计费做种阻断状态：计费→无网过渡期保持阻断，防移动数据接上先烧一轮
    private var seedBlockedState = false
    private var lastAutoCleanAt = 0L
    @Volatile private var forceNotifRefresh = true
    private val scheduledFmt by lazy { SimpleDateFormat("MM-dd HH:mm", Locale.getDefault()) }

    private fun loop(gen: Int, startId: Int) {
        UiPrefs.load(this)
        CoreApi.init(this)
        var idleRounds = 0
        var round = 0
        // 设置保留上一份：设置很少变，不用每秒拉一遍（旧版每秒 fetchSettings
        // 全量解析分类表+代理保险柜）。每 3 轮（约 3 秒）刷新一次，拉不到
        // 就继续用旧的，守护/通知开关最多晚 3 秒生效；任务列表仍每秒拉，
        // 进度通知和完成检测不打折。
        var settings: CoreApi.Settings? = null
        while (running && gen == loopGen.get()) {
            lastLoopAt = System.currentTimeMillis()
            var sleepMs = 1000L
            try {
                if (settings == null || round % 3 == 0) {
                    val fresh = CoreApi.fetchSettings()
                    if (fresh != null) {
                        settings = fresh
                        ClipboardGuard.syncFromSettings(this, fresh)
                    }
                }
                round++
                val fetchedTasks = CoreApi.fetchTasks(light = true)
                val tasks = fetchedTasks ?: emptyList()
                val active = tasks.filter { it.active }
                val seeding = tasks.filter { it.seeding }
                hasActiveTasks = active.isNotEmpty() || seeding.isNotEmpty()
                val scheduled = ScheduledStore.list(this)
                // 完成/失败通知：服务侧轮询发出（界面不在前台也不漏），与界面共用去重表
                // 核心没响应时不碰通知/守护状态表，避免把历史状态误清后补弹
                val curSettings = settings
                if (curSettings != null && fetchedTasks != null) {
                    notifyTransitions(this, tasks, curSettings)
                }
                // 唤醒锁按字节增长判（批5 P1-28）：排队/无源种子零增长 10 分钟放锁，
                // 靠周期唤醒不整夜持锁；做种上传也算增长。
                val bytesTotal = tasks.sumOf { it.downloaded + it.uploaded }
                if (bytesTotal != lastBytesTotal) {
                    if (lastBytesTotal >= 0 && bytesTotal > lastBytesTotal) {
                        lastGrowthAt = System.currentTimeMillis()
                    }
                    lastBytesTotal = bytesTotal
                }
                updateWakeLock(
                    GuardNetworkLogic.shouldHoldWakeLock(
                        active.isNotEmpty() || seeding.isNotEmpty(),
                        lastGrowthAt, System.currentTimeMillis(),
                    ),
                )
                // 自动清理记录（批7 P1-21）：每小时查一次，只删记录不删文件，
                // 做种/哈希不一致/老记录首次起算都不清。
                val autoCleanDays = curSettings?.autoCleanDoneDays ?: 0
                if (autoCleanDays > 0 && fetchedTasks != null &&
                    System.currentTimeMillis() - lastAutoCleanAt > 3600_000L
                ) {
                    lastAutoCleanAt = System.currentTimeMillis()
                    val eligible = tasks.filter {
                        TaskUiLogic.autoCleanEligible(
                            it.state, it.seeding, it.hashOk, it.finishedAt,
                            autoCleanDays, System.currentTimeMillis(),
                        )
                    }
                    if (eligible.isNotEmpty()) {
                        var cleaned = 0
                        eligible.forEach {
                            if (CoreApi.deleteTask(it.id, false)) cleaned++
                        }
                        if (cleaned > 0) {
                            logLine(this, "自动清理 $cleaned 条过期记录（文件保留）")
                        }
                    }
                }
                // 定时闹钟跟核心 scheduled_at + 本地遗留条目对齐
                // （ScheduleAlarm 内部缓存，同一个闹钟不重复设）
                if (fetchedTasks != null) {
                    ScheduleAlarm.scheduleNext(
                        this, tasks.map { it.scheduledAtMillis }.filter { it > 0 },
                    )
                }

                // 定时下载到点添加（核心没响应时不取，免得取走又加不上丢任务）
                val due = if (fetchedTasks != null) ScheduledStore.takeDue(this) else emptyList()
                for (item in due) {
                    val err = CoreApi.add(item.url)
                    toast(if (err == null) "定时下载已开始" else "定时下载添加失败：$err")
                    logLine(this, "定时下载触发 ${item.url} -> ${err ?: "ok"}")
                }

                // 守护判定（批A P0-15）：两条独立口径——
                // ① downloadBlocked：仅 WiFi 开着且网络不合规，或低电量，停下载+做种；
                // ② seedBlocked：计费网络默认暂停做种（不依赖仅 WiFi 开关），只停做种。
                // 网络判定每轮都跑（做种口径要），恢复防抖 2.5 秒共用一份。
                var guardReason: String? = null
                var downloadBlocked = false
                var seedBlocked = false
                if (curSettings != null) {
                    val verdict = GuardNetworkLogic.netVerdict(defaultNetCaps(this))
                    if (verdict != GuardNetworkLogic.NetVerdict.OK) lastBadVerdict = verdict
                    val netPaused = netDebounce.update(verdict, System.currentTimeMillis())
                    seedBlockedState = GuardNetworkLogic.seedBlockedNext(
                        seedBlockedState, verdict, netPaused,
                    )
                    seedBlocked = seedBlockedState
                    if (curSettings.wifiOnly && netPaused) {
                        downloadBlocked = true
                        guardReason = when (verdict) {
                            GuardNetworkLogic.NetVerdict.METERED_PAUSE ->
                                "仅 WiFi 下载：当前是计费网络，已暂停（连回不计费网络自动继续）"
                            GuardNetworkLogic.NetVerdict.OFFLINE_WAIT ->
                                "仅 WiFi 下载：当前网络连不上外网，已暂停等待"
                            GuardNetworkLogic.NetVerdict.OK ->
                                lastGuardReason ?: "仅 WiFi 下载：网络刚恢复，稳定后自动继续"
                        }
                    }
                    if (!downloadBlocked && curSettings.lowBatteryPercent > 0) {
                        val (pct, charging) = batteryState(this)
                        if (batteryGuard.update(pct, charging, curSettings.lowBatteryPercent)) {
                            downloadBlocked = true
                            guardReason = "电量 $pct% 低于 ${curSettings.lowBatteryPercent}%，已暂停下载（充电或涨到 ${curSettings.lowBatteryPercent + 5}% 恢复）"
                        }
                    } else if (curSettings.lowBatteryPercent <= 0) {
                        batteryGuard.update(-1, false, 0)
                    }
                    if (guardReason == null && seedBlocked) {
                        guardReason = "计费网络：已暂停做种省流量（连回不计费网络自动继续做种）"
                    }
                }
                lastGuardReason = guardReason
                // 守护名单先清理过期项（任务已删/已完成/已失败的不再管）
                if (fetchedTasks != null) GuardStore.prune(this, tasks)
                val guardPaused = GuardStore.ids(this)
                var guardWaiting = guardPaused.isNotEmpty()
                if (fetchedTasks != null && curSettings != null) {
                    val plan = GuardNetworkLogic.guardPlan(
                        tasks.map {
                            GuardNetworkLogic.GuardTaskSnap(it.id, it.state, it.seeding, it.active)
                        },
                        guardPaused, GuardStore.overrideIds(this),
                        downloadBlocked, seedBlocked,
                    )
                    if (plan.pauseIds.isNotEmpty()) {
                        // 只记真暂停成功的：失败的留在名单外下一轮重试，
                        // 旧版无条件入名单，暂停失败的做种在计费网络上一直烧
                        // 且永不重试（guardPlan 排除已在名单里的）。
                        val pausedOk = plan.pauseIds.filter { CoreApi.taskAction(it, "pause") }
                        if (pausedOk.isNotEmpty()) {
                            GuardStore.add(this, pausedOk)
                            guardWaiting = true
                            toast(guardReason ?: "已暂停")
                            logLine(this, "守护暂停 ${pausedOk.size} 个任务：$guardReason")
                        }
                        if (pausedOk.size < plan.pauseIds.size) {
                            logLine(this, "守护暂停失败 ${plan.pauseIds.size - pausedOk.size} 个，下一轮重试")
                        }
                    }
                    if (plan.clearOverrides) GuardStore.clearOverrides(this)
                    if (plan.resumeIds.isNotEmpty()) {
                        // 只摘真恢复成功的；失败的留在名单里下一轮重试，
                        // 计费仍挡着的做种也留在名单里等网络恢复
                        val resumedOk = plan.resumeIds.filter { CoreApi.taskAction(it, "resume") }
                        if (resumedOk.isNotEmpty()) {
                            GuardStore.remove(this, resumedOk)
                            toast("网络/电量已恢复，继续 ${resumedOk.size} 个任务")
                            logLine(this, "守护恢复 ${resumedOk.size} 个任务")
                        }
                        guardWaiting = GuardStore.ids(this).isNotEmpty()
                    }
                }

                // 定时任务远在未来时不用常驻，AlarmManager 到点唤醒；临近（2 分钟内）才守着。
                // keepAlive 看 active 本身：守护期间用户手动继续的任务还在下，
                // 旧版按「守护中活跃算空」判断会把服务停掉，下载失去保活。
                val nextDueAt = listOfNotNull(
                    scheduled.map { it.atMillis }.minOrNull(),
                    tasks.map { it.scheduledAtMillis }.filter { it > 0 }.minOrNull(),
                ).minOrNull()
                val scheduledSoon = nextDueAt != null &&
                    nextDueAt - System.currentTimeMillis() <= 2 * 60_000L
                val keepAlive = GuardNetworkLogic.keepAlive(
                    active.isNotEmpty(), seeding.isNotEmpty(), guardWaiting,
                    scheduledSoon || due.isNotEmpty(),
                ) || notifActionsInFlight.get() > 0
                // 关常驻进度只影响通知长相，不停服务：完成/失败通知与守护还要靠服务轮询
                if (keepAlive) {
                    idleRounds = 0
                    val showProgress = curSettings?.notifyProgress ?: true
                    val (title, text, percent) = if (showProgress) {
                        progressContent(active, guardReason, guardWaiting, scheduled, seeding)
                    } else {
                        Triple("BlankDown", "下载中（常驻进度已关，系统保活通知）", -1)
                    }
                    // 按钮随状态翻面（A14）：有活跃/做种挂「全部暂停」，
                    // 只剩已暂停/失败/守护等待挂「全部继续」
                    val notifAction = NotificationLogic.progressAction(
                        hasActiveOrSeeding = active.isNotEmpty() || seeding.isNotEmpty(),
                        hasResumable = guardWaiting ||
                            tasks.any { it.state == "paused" || it.state == "error" },
                    )
                    val key = "$title|$text|$percent|$showProgress|$notifAction"
                    val nowMs = System.currentTimeMillis()
                    when (progressNotifThrottle.decide(key, nowMs, forceNotifRefresh)) {
                        NotificationLogic.Throttle.Decision.EMIT -> {
                            forceNotifRefresh = false
                            val built = buildProgressNotification(
                                this, title, text, percent, notifAction,
                            )
                            lastProgressNotification = built
                            getSystemService(NotificationManager::class.java)
                                ?.notify(NOTIF_PROGRESS, built)
                        }
                        NotificationLogic.Throttle.Decision.DEFER -> {
                            // 1 秒窗口内合并：这一轮先不发，睡到窗口结束
                            // 立刻补发最新内容，不等满下一轮轮询
                            val delay = progressNotifThrottle.pendingDelayMs(nowMs) ?: 0L
                            if (delay > 0) sleepMs = minOf(sleepMs, maxOf(delay, 50L))
                        }
                        NotificationLogic.Throttle.Decision.SKIP_UNCHANGED -> Unit
                    }
                } else {
                    idleRounds++
                    if (idleRounds >= 2) break // 无下载自动停（连看两轮防抖动）
                }
                // 没活跃任务时轮询放慢到 2 秒（守护恢复/定时临近晚 1 秒无感），
                // 心跳阈值界面那边是 6 秒，不会误判服务死了。下载中保持 1 秒。
                // 节流待发已把 sleepMs 压到 1 秒内时不许这里再拉长，
                // 否则合并的最新进度要多等一轮才补发
                if (active.isEmpty() && seeding.isEmpty() && due.isEmpty() && sleepMs >= 1000L) {
                    sleepMs = 2000L
                }
            } catch (e: Exception) {
                // 单轮失败不退出，下一轮再看
            }
            // 可被 NetworkCallback 唤醒的等待：切网立刻重判守护，不等满一轮
            try {
                synchronized(wakeLockObj) { wakeLockObj.wait(sleepMs) }
            } catch (e: InterruptedException) { break }
        }
        // 只有自己这一代还算数时才收尾停服务；已被新一代接管就什么都不碰
        if (gen == loopGen.get()) {
            running = false
            hasActiveTasks = false
            lastProgressNotification = null
            releaseWakeLock()
            try { stopForeground(STOP_FOREGROUND_REMOVE) } catch (e: Exception) { }
            stopSelf(startId)
        }
    }

    /** 常驻通知的标题/正文/百分比（先算内容再决定要不要真的发，见 lastNotifKey）。 */
    private fun progressContent(
        active: List<CoreApi.Task>,
        guardReason: String?,
        guardWaiting: Boolean,
        scheduled: List<ScheduledItem>,
        seeding: List<CoreApi.Task> = emptyList(),
    ): Triple<String, String, Int> {
        if (active.isEmpty() && seeding.isNotEmpty() && guardReason == null && !guardWaiting) {
            val up = seeding.sumOf { it.upSpeed }
            return Triple(
                "BlankDown 做种中",
                "${seeding.size} 个任务做种 · 上传 ${fmtSpeedText(up)}",
                -1,
            )
        }
        if (active.isEmpty()) {
            val text = when {
                guardReason != null -> guardReason
                guardWaiting -> "已暂停，条件恢复后自动继续"
                scheduled.isNotEmpty() -> {
                    val next = scheduled.minOf { it.atMillis }
                    "定时下载等待中，下一个 ${scheduledFmt.format(Date(next))} 开始"
                }
                else -> "没有正在下载的任务"
            }
            return Triple("BlankDown", text, -1)
        }
        val totalBytes = active.sumOf { it.total }
        val doneBytes = active.sumOf { it.downloaded }
        val percent = if (totalBytes > 0) (doneBytes * 100 / totalBytes).toInt().coerceIn(0, 100) else -1
        val speed = active.sumOf { it.speed }
        // 标题永远不带文件名（v0.2.20）：锁屏默认显示主通知原文，
        // publicVersion 挡不住，单任务旧版标题=文件名直接漏到锁屏。
        // 文件名回应用里看，通知只报状态/百分比/速度/大小。
        val title = NotificationLogic.progressTitle(active.size)
        val text = buildString {
            if (percent >= 0) append("$percent% · ")
            append(fmtSpeedText(speed))
            if (totalBytes > 0) append(" · ${fmtSizeText(doneBytes)} / ${fmtSizeText(totalBytes)}")
        }
        return Triple(title, text, percent)
    }


    private fun toast(msg: String) {
        Handler(Looper.getMainLooper()).post {
            try { Toast.makeText(this, msg, Toast.LENGTH_LONG).show() } catch (e: Exception) { }
        }
    }

    companion object {
        const val NOTIF_PROGRESS = 1001

        // 通知按钮动作（A14）：PendingIntent.getForegroundService 指向本服务，
        // onStartCommand 按 action 分发；不新增权限（前台服务权限已有，
        // 按钮点击本身是系统给的拉起豁免，服务停着也能把重试拉起来）。
        const val ACTION_PAUSE_ALL = "com.liubai.downloader.NOTIF_PAUSE_ALL"
        const val ACTION_RESUME_ALL = "com.liubai.downloader.NOTIF_RESUME_ALL"
        const val ACTION_RETRY_TASK = "com.liubai.downloader.NOTIF_RETRY_TASK"
        const val EXTRA_NOTIF_TASK_ID = "notif_task_id"

        /** 通知动作 PendingIntent：requestCode 哈希 + 唯一 data URI 双防撞。 */
        fun serviceActionPendingIntent(
            context: Context,
            action: String,
            taskId: Long = 0L,
        ): PendingIntent {
            val intent = Intent(context, DownloadService::class.java).apply {
                this.action = action
                data = Uri.parse(NotificationLogic.dataUriFor(taskId, action))
                if (taskId > 0) putExtra(EXTRA_NOTIF_TASK_ID, taskId)
            }
            return PendingIntent.getForegroundService(
                context,
                NotificationLogic.requestCodeFor(taskId, action),
                intent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
        }
        // v0.2.13 换新渠道 ID：旧渠道 IMPORTANCE_LOW 在部分系统/容器里被折叠进
        // 静默区甚至通知栏看不见，且渠道重要性创建后改不了，只能换 ID 重建。
        const val CHANNEL_PROGRESS = "download_progress_v3"

        /** 服务轮询心跳（同进程）：界面发现心跳过期且有活跃任务就重新拉起服务。 */
        @Volatile var lastLoopAt: Long = 0L

        /** 最近一轮轮询看到的活跃任务状态，onTaskRemoved 据此决定拉不拉回。 */
        @Volatile var hasActiveTasks: Boolean = false

        /**
         * 上一条真进度通知（带按钮），服务存活期间 onStartCommand 复用它
         * 挂前台，不拿无按钮占位顶掉；停服路径负责清掉防过期复用。
         */
        @Volatile var lastProgressNotification: Notification? = null

        /** 有活跃任务/守护待办/定时待办时由界面或设置页拉起；重复调用无害。 */
        fun ensureRunning(context: Context) {
            try {
                ContextCompat.startForegroundService(
                    context, Intent(context, DownloadService::class.java),
                )
            } catch (e: Exception) {
                // v0.2.13 不再静默：记日志，界面轮询发现心跳过期会再拉
                logLine(context, "拉起前台服务失败：${e.javaClass.simpleName} ${e.message ?: ""}")
            }
        }

        // 渠道建一次就够：旧版每次构建常驻通知（每秒）都调
        // createNotificationChannel 走一遍系统服务。渠道重要性用户改过后
        // 重建也不会覆盖，所以缓存无副作用；进程重启后自然重建一次。
        @Volatile private var channelsEnsured = false

        fun ensureChannels(context: Context) {
            if (channelsEnsured || Build.VERSION.SDK_INT < 26) return
            val nm = context.getSystemService(NotificationManager::class.java) ?: return
            nm.createNotificationChannel(
                NotificationChannel(CHANNEL_PROGRESS, "下载进度", NotificationManager.IMPORTANCE_DEFAULT).apply {
                    description = "下载中常驻显示进度和速度"
                    setShowBadge(false)
                    setSound(null, null) // 重要性保可见，声音/震动关掉不吵人
                    enableVibration(false)
                    // 锁屏只露 publicVersion（状态/百分比，不带文件名）；
                    // 渠道默认 PUBLIC 会绕过通知的 VISIBILITY_PRIVATE，
                    // 鸿蒙真机锁屏直接露主通知。旧渠道此项改不了，故换 v3。
                    lockscreenVisibility = Notification.VISIBILITY_PRIVATE
                },
            )
            channelsEnsured = true
        }

        /** 全部暂停/继续按钮：主通知与锁屏公开版共用同一挂法，随状态翻面。 */
        private fun addProgressAction(
            builder: NotificationCompat.Builder,
            context: Context,
            action: ProgressNotifAction,
        ) {
            when (action) {
                ProgressNotifAction.PAUSE_ALL -> builder.addAction(
                    android.R.drawable.ic_media_pause, "全部暂停",
                    serviceActionPendingIntent(context, ACTION_PAUSE_ALL),
                )
                ProgressNotifAction.RESUME_ALL -> builder.addAction(
                    android.R.drawable.ic_media_play, "全部继续",
                    serviceActionPendingIntent(context, ACTION_RESUME_ALL),
                )
                ProgressNotifAction.NONE -> Unit
            }
        }

        fun buildProgressNotification(
            context: Context,
            title: String,
            text: String,
            percent: Int,
            action: ProgressNotifAction = ProgressNotifAction.NONE,
        ): Notification {
            ensureChannels(context)
            val launch = Intent(context, MainActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
                .setData(Uri.parse(NotificationLogic.dataUriFor(0L, "progress-content")))
            val pending = PendingIntent.getActivity(
                context,
                NotificationLogic.requestCodeFor(0L, "progress-content"),
                launch,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            // 锁屏公开版（A14 复查 + v0.2.20）：不带文件名，只报状态/百分比。
            // 注意它只在用户开了锁屏「隐藏敏感内容」时才被系统采用，默认
            // 锁屏显示主通知原文——所以主通知标题/正文同样不带文件名
            // （progressContent 已保证），公开版是第二层。公开版也挂同一
            // 个暂停/继续按钮和进度条：旧版公开版没按钮，锁屏真走公开版
            // 时反而点不了暂停（真机「没按钮」的另一条来源）。
            val publicText = NotificationLogic.publicProgressText(action, percent)
            val publicBuilder = NotificationCompat.Builder(context, CHANNEL_PROGRESS)
                .setSmallIcon(android.R.drawable.stat_sys_download)
                .setContentTitle("BlankDown")
                .setContentText(publicText)
                .setStyle(NotificationCompat.BigTextStyle().bigText(publicText))
                .setContentIntent(pending)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setCategory(NotificationCompat.CATEGORY_PROGRESS)
            addProgressAction(publicBuilder, context, action)
            if (percent in 0..100) publicBuilder.setProgress(100, percent, false)
            else publicBuilder.setProgress(0, 0, true)
            val builder = NotificationCompat.Builder(context, CHANNEL_PROGRESS)
                .setSmallIcon(android.R.drawable.stat_sys_download)
                .setContentTitle(title)
                .setContentText(text)
                // BigTextStyle 让通知明确可展开：action 按钮只在展开态
                // 渲染（安卓/鸿蒙折叠态都不显示），没样式时鸿蒙把常驻
                // 通知折叠收起、连展开入口都不明显，看着就是没按钮。
                .setStyle(
                    NotificationCompat.BigTextStyle()
                        .bigText(text)
                        .setBigContentTitle(title),
                )
                .setContentIntent(pending)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setPriority(NotificationCompat.PRIORITY_DEFAULT)
                .setCategory(NotificationCompat.CATEGORY_PROGRESS)
                .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
                .setPublicVersion(publicBuilder.build())
                .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            // 折叠态头部小字提示展开有按钮（按钮本身折叠态不渲染）
            NotificationLogic.progressActionHint(action)?.let { builder.setSubText(it) }
            addProgressAction(builder, context, action)
            if (percent in 0..100) builder.setProgress(100, percent, false)
            else builder.setProgress(0, 0, true)
            return builder.build()
        }

        /**
         * 默认网络能力快照（批5 P0-16）：只看系统默认网络（activeNetwork），
         * 不再遍历 allNetworks 任一 WiFi 就算——无外网 WiFi+移动数据时默认网络
         * 是计费的，必须暂停。VPN 时默认网络是 VPN，其计费标记跟随底层。
         */
        fun defaultNetCaps(context: Context): GuardNetworkLogic.NetCaps? {
            return try {
                val cm = context.getSystemService(ConnectivityManager::class.java) ?: return null
                val network = cm.activeNetwork ?: return null
                val caps = cm.getNetworkCapabilities(network) ?: return null
                GuardNetworkLogic.NetCaps(
                    hasInternet = caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET),
                    validated = caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED),
                    notMetered = caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED),
                    captivePortal = caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_CAPTIVE_PORTAL),
                    isVpn = caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN),
                    hasWifiOrEthernet = caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                        caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET),
                )
            } catch (e: Exception) {
                null
            }
        }

        /** 当前是否走 VPN（魔法引导用，批6 P1-11）；读不到返回 null 不瞎猜。 */
        fun isVpnActive(context: Context): Boolean? = defaultNetCaps(context)?.isVpn

        /** 兼容旧调用：计费口径下能下才算「在 WiFi」。 */
        fun isOnWifi(context: Context): Boolean =
            GuardNetworkLogic.netVerdict(defaultNetCaps(context)) == GuardNetworkLogic.NetVerdict.OK

        /** 电量百分比 + 是否充电，一次读完粘性广播（守护每轮都要看）。 */
        fun batteryState(context: Context): Pair<Int, Boolean> {
            return try {
                val intent = context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
                val level = intent?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1
                val scale = intent?.getIntExtra(BatteryManager.EXTRA_SCALE, -1) ?: -1
                val pct = if (level >= 0 && scale > 0) level * 100 / scale else -1
                val status = intent?.getIntExtra(BatteryManager.EXTRA_STATUS, -1) ?: -1
                pct to (status == BatteryManager.BATTERY_STATUS_CHARGING ||
                    status == BatteryManager.BATTERY_STATUS_FULL)
            } catch (e: Exception) {
                -1 to false
            }
        }
    }
}

/**
 * 被仅WiFi/低电量守护暂停的任务 id，持久化，进程被杀重启后也能只恢复这些。
 * overrideIds：守护期间用户手动继续过的任务，守护不再覆盖，直到条件恢复清掉。
 * 用户手动暂停/继续任何任务时调 manualTouch，把它从守护名单摘掉。
 */
object GuardStore {
    private const val KEY = "guard_paused_ids"
    private const val KEY_OVERRIDE = "guard_override_ids"

    private fun read(context: Context, key: String): Set<Long> {
        val raw = context.getSharedPreferences("blankdown", Context.MODE_PRIVATE)
            .getString(key, "") ?: ""
        return raw.split(',').mapNotNull { it.trim().toLongOrNull() }.toSet()
    }

    private fun write(context: Context, key: String, ids: Set<Long>) {
        // 内容没变不写盘：守护每轮都会 clearOverrides，旧版每秒 apply 一次
        // SharedPreferences（异步落盘也是真写文件）。名单真变化才写。
        val prefs = context.getSharedPreferences("blankdown", Context.MODE_PRIVATE)
        val raw = ids.joinToString(",")
        if ((prefs.getString(key, "") ?: "") == raw) return
        prefs.edit().putString(key, raw).apply()
    }

    fun ids(context: Context): Set<Long> = read(context, KEY)

    fun overrideIds(context: Context): Set<Long> = read(context, KEY_OVERRIDE)

    fun add(context: Context, newIds: Collection<Long>) = write(context, KEY, ids(context) + newIds)

    fun clear(context: Context) = write(context, KEY, emptySet())

    fun remove(context: Context, goneIds: Collection<Long>) =
        write(context, KEY, ids(context) - goneIds.toSet())

    fun clearOverrides(context: Context) = write(context, KEY_OVERRIDE, emptySet())

    /** 用户手动操作任务：守护名单摘掉；若守护条件还不满足时手动继续，记 override 防再暂停。 */
    fun manualTouch(context: Context, id: Long, resumed: Boolean) {
        write(context, KEY, ids(context) - id)
        if (resumed) write(context, KEY_OVERRIDE, overrideIds(context) + id)
    }

    /** 清理过期守护项：任务不存在/已完成/已失败的摘掉，名单不无限积压。 */
    fun prune(context: Context, tasks: List<CoreApi.Task>) {
        // 做种中的 done 和守护名单里的 done 不摘（批5 P0-15），否则恢复时找不到
        val guardIds = ids(context)
        val alive = tasks.filter {
            it.state != "error" && (it.state != "done" || it.seeding || it.id in guardIds)
        }.map { it.id }.toSet()
        val cur = ids(context)
        val next = cur.intersect(alive)
        if (next != cur) write(context, KEY, next)
        val curOv = overrideIds(context)
        val nextOv = curOv.intersect(alive)
        if (nextOv != curOv) write(context, KEY_OVERRIDE, nextOv)
    }
}

/**
 * 哈希待判自动打开名单（P0-10 门禁）：给了期望哈希的任务下完时核心
 * 还在异步算哈希，先记下 id，等 hashOk 出结果再判自动打开/安装；
 * 对不上绝不跳。10 分钟没结果（核心算哈希失败静默）过期作废记日志。
 */
object HashPendingStore {
    private const val KEY = "hash_pending_auto_open"
    private const val TTL_MS = 10 * 60_000L

    private fun read(context: Context): Map<Long, Long> =
        (context.getSharedPreferences("blankdown", Context.MODE_PRIVATE)
            .getString(KEY, "") ?: "")
            .split(',').mapNotNull {
                val p = it.split(':')
                if (p.size == 2) {
                    val id = p[0].toLongOrNull(); val ts = p[1].toLongOrNull()
                    if (id != null && ts != null) id to ts else null
                } else null
            }.toMap()

    private fun write(context: Context, map: Map<Long, Long>) {
        context.getSharedPreferences("blankdown", Context.MODE_PRIVATE).edit()
            .putString(KEY, map.entries.joinToString(",") { "${it.key}:${it.value}" })
            .apply()
    }

    @Synchronized
    fun add(context: Context, id: Long) {
        val cur = read(context)
        if (id !in cur) write(context, cur + (id to System.currentTimeMillis()))
    }

    /** 返回仍在等哈希的 id；顺手清掉过期与任务已不存在的。 */
    @Synchronized
    fun pendingIds(context: Context, aliveIds: Set<Long>): Set<Long> {
        val now = System.currentTimeMillis()
        val cur = read(context)
        val keep = cur.filter { (id, ts) -> id in aliveIds && now - ts <= TTL_MS }
        if (keep.size != cur.size) {
            write(context, keep)
            val expired = cur.keys - keep.keys - (cur.keys - aliveIds)
            if (expired.isNotEmpty()) {
                logLine(context, "哈希校验超时未出结果，${expired.size} 个任务不再自动打开（文件保留，可手动打开）")
            }
        }
        return keep.keys
    }

    @Synchronized
    fun remove(context: Context, ids: Collection<Long>) {
        val cur = read(context)
        val next = cur - ids.toSet()
        if (next.size != cur.size) write(context, next)
    }
}

/**
 * 完成/失败通知去重表（持久化）：记录每个任务上次见到的状态，
 * 服务轮询与界面共用，避免重复弹、也避免历史任务重启后补弹一堆。
 * 首次运行只播种不通知；之后新出现且已完成/失败的任务照常通知。
 */
object NotifyStateStore {
    private const val KEY = "notify_last_states"
    private const val KEY_SEEDED = "notify_seeded"

    // 上次处理过的状态签名（内存）：服务每秒 + 界面每 350ms 都调
    // checkTransitions，状态没变时旧版照样解析去重表并 apply 写盘一遍。
    // 签名没变 = 没有新跃迁，直接跳过（待自动打开补跳除外，见下面）。
    @Volatile private var lastSig: String? = null

    @Synchronized
    fun checkTransitions(
        context: Context,
        tasks: List<CoreApi.Task>,
        notifyComplete: Boolean,
        notifyError: Boolean,
        settings: CoreApi.Settings? = null,
    ) {
        RemoteLog.progressHeartbeat(context, tasks)
        // 签名带 hashOk：哈希异步算完时状态不变也要进来判门禁/补自动打开
        val nextSig = tasks.joinToString(";") { "${it.id}:${it.state}:${it.hashOk}" }
        if (nextSig == lastSig) {
            // 状态没变没有新跃迁；但待自动打开可能刚满足回前台条件，补跳照查
            if (settings != null && MainActivity.isForeground) {
                PendingAutoOpenStore.consumeAndOpen(context)
            }
            return
        }
        val prefs = context.getSharedPreferences("blankdown", Context.MODE_PRIVATE)
        val raw = prefs.getString(KEY, "") ?: ""
        val prev = raw.split(';').mapNotNull {
            val parts = it.split(':')
            if (parts.size >= 2) parts[0].toLongOrNull()?.let { id -> id to parts[1] } else null
        }.toMap()
        val seeded = prefs.getBoolean(KEY_SEEDED, false)
        if (seeded) {
            val newlyDone = mutableListOf<CoreApi.Task>()
            for (task in tasks) {
                val before = prev[task.id]
                // 远程日志：每次状态跃迁都记（探测/下载/完成/失败+分段速度），脱敏在 RemoteLog 内
                if (before != task.state) RemoteLog.taskTransition(context, task, before)
                when {
                    task.state == "done" && before != "done" -> {
                        newlyDone += task
                        scanMediaFile(context, task) // 让文件管理器/图库能看见（鸿蒙容器尤其需要）
                        if (notifyComplete) notifyTaskEvent(context, task, done = true)
                        // 哈希门禁：有期望值还没算完，先记待判，算完再判自动打开
                        if (!task.expectedSha256.isNullOrEmpty() && task.hashOk == null) {
                            HashPendingStore.add(context, task.id)
                        }
                    }
                    task.state == "error" && before != "error" && notifyError ->
                        notifyTaskEvent(context, task, done = false)
                }
            }
            // 自动打开/安装（功课第 4 件）：只认状态跃迁、只触发一次、多任务只跳最后一个；
            // 前台才跳，后台靠通知动作按钮（不硬拉界面、不静默安装）。
            // 跳过必记日志写清原因；不在前台但条件齐的记「待自动打开」，
            // 1 分钟内回前台补跳、超时作废——补「前台但被打断一瞬」的缝，
            // 不再静默吞掉（旧版去重一消费，回前台也不补，和没触发长得一模一样）。
            if (settings == null) {
                if (newlyDone.isNotEmpty()) {
                    logLine(context, "自动打开跳过：设置未加载，${newlyDone.size} 个刚完成任务未处理")
                }
            } else {
                // 哈希刚算完的待判任务与刚下完的一起判（门禁结果这轮才知道）
                val newlyIds = newlyDone.map { it.id }.toSet()
                val hashPending = HashPendingStore.pendingIds(
                    context, tasks.map { it.id }.toSet(),
                )
                val hashResolved = tasks.filter {
                    it.state == "done" && it.id !in newlyIds && it.hashOk != null &&
                        it.id in hashPending
                }
                if (hashResolved.isNotEmpty()) {
                    HashPendingStore.remove(context, hashResolved.map { it.id })
                    // 对不上的把完成通知换成哈希不一致提醒，不让用户以为下好了
                    hashResolved.filter { it.hashOk == false }.forEach {
                        if (notifyComplete) notifyTaskEvent(context, it, done = true)
                    }
                }
                val openNow = mutableListOf<CoreApi.Task>()
                for (task in newlyDone + hashResolved) {
                    val f = task.path?.takeIf { it.isNotEmpty() && it != "null" }
                        ?.let { java.io.File(it) }
                    val fileOk = f != null && f.isFile && f.length() > 0
                    val isApk = f?.extension?.lowercase() == "apk" ||
                        task.name.lowercase().endsWith(".apk")
                    when (decideAutoOpen(
                        isApk = isApk,
                        autoOpenOnComplete = settings.autoOpenOnComplete,
                        autoInstallApk = settings.autoInstallApk,
                        fileOk = fileOk,
                        isForeground = MainActivity.isForeground,
                        hasExpectedHash = !task.expectedSha256.isNullOrEmpty(),
                        hashOk = task.hashOk,
                    )) {
                        AutoOpenDecision.OPEN_NOW -> openNow += task
                        AutoOpenDecision.PENDING -> {
                            PendingAutoOpenStore.save(context, task)
                            logLine(
                                context,
                                "自动打开待补跳：${task.name} 下完时不在前台，" +
                                    "1 分钟内回前台补跳，后台先靠通知按钮",
                                remoteMsg = "自动打开待补跳：下完时不在前台，1 分钟内回前台补跳",
                            )
                        }
                        AutoOpenDecision.SKIP_SWITCH_OFF -> logLine(
                            context,
                            "自动打开跳过：${task.name} 对应开关未开" +
                                if (isApk) "（APK 自动安装）" else "（下完自动打开）",
                            remoteMsg = "自动打开跳过：对应开关未开" +
                                if (isApk) "（APK 自动安装）" else "（下完自动打开）",
                        )
                        AutoOpenDecision.SKIP_FILE_MISSING -> logLine(
                            context, "自动打开跳过：${task.name} 文件不在或为空",
                            remoteMsg = "自动打开跳过：文件不在或为空",
                        )
                        AutoOpenDecision.SKIP_HASH_PENDING -> logLine(
                            context, "自动打开等哈希校验：${task.name} 算完对上了再判",
                            remoteMsg = "自动打开等哈希校验",
                        )
                        AutoOpenDecision.SKIP_HASH_MISMATCH -> logLine(
                            context, "自动打开拦截：${task.name} 哈希与期望不一致，不自动打开/安装",
                            remoteMsg = "自动打开拦截：哈希不一致",
                        )
                    }
                }
                openNow.lastOrNull()?.let { task ->
                    if (openNow.size > 1) {
                        logLine(context, "自动打开：${openNow.size} 个同时完成，只打开最后一个 ${task.name}", remoteMsg = "自动打开：${openNow.size} 个同时完成，只打开最后一个")
                    }
                    // 打开动作切主线程：Toast/拉界面在服务轮询线程上不可靠
                    Handler(Looper.getMainLooper()).post {
                        openTaskFile(context, task, direct = true)
                    }
                }
                // 之前记的待自动打开：这轮已在前台就顺手补跳（与 onResume 共用消费口防双跳）
                if (MainActivity.isForeground) PendingAutoOpenStore.consumeAndOpen(context)
            }
        }
        if (nextSig != raw || !seeded) {
            prefs.edit().putString(KEY, nextSig).putBoolean(KEY_SEEDED, true).apply()
        }
        lastSig = nextSig
    }
}

/**
 * 待自动打开（功课第 4 件）：下完时不在前台但开关/文件都齐，先记一笔，
 * 1 分钟内回前台补跳、超时作废并记日志。只记最后一个（多任务同完成与直跳规则一致），
 * 持久化防进程被杀后回来认不出；消费口 synchronized 先清后跳，防 onResume 与
 * 轮询两条路双跳。后台期间不跳，完成通知的「打开/安装」按钮照常可用。
 */
object PendingAutoOpenStore {
    private const val KEY_PATH = "pending_auto_open_path"
    private const val KEY_NAME = "pending_auto_open_name"
    private const val KEY_EXPIRES = "pending_auto_open_expires"

    @Synchronized
    fun save(context: Context, task: CoreApi.Task) {
        val path = task.path?.takeIf { it.isNotEmpty() && it != "null" } ?: return
        context.getSharedPreferences("blankdown", Context.MODE_PRIVATE).edit()
            .putString(KEY_PATH, path)
            .putString(KEY_NAME, task.name)
            .putLong(KEY_EXPIRES, System.currentTimeMillis() + PENDING_AUTO_OPEN_WINDOW_MS)
            .apply()
    }

    /** 回前台时调用：有效期内补跳一次，超时作废记日志；没有待办直接返回。 */
    @Synchronized
    fun consumeAndOpen(context: Context) {
        val prefs = context.getSharedPreferences("blankdown", Context.MODE_PRIVATE)
        val path = prefs.getString(KEY_PATH, null) ?: return
        val name = prefs.getString(KEY_NAME, "") ?: ""
        val expires = prefs.getLong(KEY_EXPIRES, 0L)
        // 先清再跳：打开的应用切回来触发 onResume 时不会再跳第二次
        prefs.edit().remove(KEY_PATH).remove(KEY_NAME).remove(KEY_EXPIRES).apply()
        if (!isPendingAutoOpenValid(System.currentTimeMillis(), expires)) {
            logLine(context, "待自动打开已超时作废：$name（超过 1 分钟才回前台）", remoteMsg = "待自动打开已超时作废（超过 1 分钟才回前台）")
            return
        }
        val f = java.io.File(path)
        if (!f.isFile || f.length() == 0L) {
            logLine(context, "待自动打开补跳失败：$name 文件不在或为空", remoteMsg = "待自动打开补跳失败：文件不在或为空")
            return
        }
        logLine(context, "待自动打开补跳：$name", remoteMsg = "待自动打开补跳")
        Handler(Looper.getMainLooper()).post { openFileByPath(context, path, direct = true) }
    }
}

/** 服务侧轮询调用：按设置开关发完成/失败通知。 */
fun notifyTransitions(context: Context, tasks: List<CoreApi.Task>, settings: CoreApi.Settings) {
    NotifyStateStore.checkTransitions(
        context, tasks, settings.notifyOnComplete, settings.notifyOnError, settings,
    )
}

// 日志脱敏正则/时间格式只建一次（旧版每写一行日志重编译两个正则）；
private val logMagnetRegex = Regex("magnet:\\?[^\\s]+")
private val logUrlRegex = Regex("https?://[^\\s]+")
private val logTimeFmt = SimpleDateFormat("yyyy-MM-dd HH:mm:ss", Locale.getDefault())
private val logLock = Any()

/**
 * 简单运行日志（导出日志分享用），只记安卓层事件，滚动保留最近约 200KB。
 * [remoteMsg] 是同步给远程日志的版本：msg 里带任务名/文件名时必须传不带名的
 * 版本（远程日志承诺文件名不上传，v0.2.14 全面测试抓到 logLine 带名漏出）；
 * 不传则用脱敏后的 msg。
 */
fun logLine(context: Context, msg: String, remoteMsg: String? = null, category: String = "系统") {
    // 多线程（服务/界面/闹钟）同时写日志要串行；SimpleDateFormat 也不是线程安全的。
    synchronized(logLock) {
        try {
            // 日志不记完整链接（可能带签名参数）；统一走 RemoteLog 脱敏口径（批7 P1-32）
            val safe = ToolsLogic.truncateLogLine(
                RemoteLogLogic.sanitize(
                    msg.replace(logMagnetRegex, "[磁力链接已隐藏]")
                        .replace(logUrlRegex, "[链接已隐藏]"),
                    maxLength = 4000,
                ),
            )
            val f = File(context.filesDir, "blankdown.log")
            val time = logTimeFmt.format(Date())
            f.appendText("[$time] [$category] $safe\n")
            RemoteLog.line(context, remoteMsg ?: safe)
            // 双文件轮转（批7 P1-32）：超 512KB 滚到 blankdown.log.1，只留两份
            if (ToolsLogic.shouldRotate(f.length())) {
                val bak = File(context.filesDir, "blankdown.log.1")
                try { bak.delete() } catch (e: Exception) { }
                if (!f.renameTo(bak)) {
                    val tail = f.readText().takeLast(100_000)
                    f.writeText(tail)
                }
            }
        } catch (e: Exception) {
            // 日志写不了不影响下载
        }
    }
}

/** 读本地日志（含轮转份），日志查看页用。 */
fun readLocalLog(context: Context): List<String> {
    val lines = mutableListOf<String>()
    for (name in listOf("blankdown.log.1", "blankdown.log")) {
        try {
            val f = File(context.filesDir, name)
            if (f.exists()) lines += f.readLines()
        } catch (e: Exception) { }
    }
    return lines
}

fun clearLocalLog(context: Context) {
    synchronized(logLock) {
        for (name in listOf("blankdown.log", "blankdown.log.1")) {
            try { File(context.filesDir, name).delete() } catch (e: Exception) { }
        }
    }
}

/** 完成/失败通知，提示音和震动按本地开关（渠道按组合分开建，改开关立刻生效）。 */
/**
 * 任务通知 ID：与常驻进度（1001）分开区间，完成/失败再分开，
 * 用任务 id 哈希散开，避免 id 截断/相邻任务互相覆盖。
 */
fun notificationIdFor(taskId: Long, done: Boolean): Int {
    val base = 200_000 + ((taskId * 2654435761L) ushr 16 and 0x3FFFF).toInt()
    return if (done) base else base + 400_000
}

/**
 * Toast 切主线程发：完成通知常由服务轮询线程触发，旧版直接在该线程
 * Toast.makeText().show()，没 Looper 的线程会抛异常——异常又发生在
 * 去重表落盘之前，结果是每秒重试通知、自动打开也轮不到执行。
 */
fun toastOnMain(context: Context, msg: String) {
    Handler(Looper.getMainLooper()).post {
        try { Toast.makeText(context, msg, Toast.LENGTH_LONG).show() } catch (e: Exception) { }
    }
}

fun notifyTaskEvent(context: Context, task: CoreApi.Task, done: Boolean) {
    UiPrefs.load(context)
    // 主通知文案只报状态、不带文件名/原始失败原因（v0.2.21，见
    // NotificationLogic.taskEventText）；文件名/原因回应用内看。
    val eventText = NotificationLogic.taskEventText(done, task.hashOk)
    // 同任务同内容 1 秒内重复触发合并成一条（C1）；内容变了（哈希
    // 不一致补发、失败原因变了等）签名不同照常发，不会被合并吞掉。
    // dupKey 只在内存里判重、不展示，带名/原因不算泄漏。
    val dupKey = "${task.id}|$done|${task.hashOk}|${task.name}|${task.error ?: ""}"
    if (eventNotifDuplicateWindow.isDuplicate(dupKey, System.currentTimeMillis())) return
    val sound = UiPrefs.notifySound
    val vibrate = UiPrefs.notifyVibrate
    // 连响抑制（批5 P1-1）：5 秒内同类完成只响第一次，失败独立；被抑制的降为静默渠道
    val suppressed = !soundSuppressor.shouldSound(done, System.currentTimeMillis())
    val effSound = sound && !suppressed
    val effVibrate = vibrate && !suppressed
    val channelId = NotificationLogic.eventChannelId(effSound, effVibrate)
    val channelName = "下载完成/失败" +
        (if (effSound) "·有声" else "·静音") + (if (effVibrate) "·震动" else "·不震")
    try {
        val nm = context.getSystemService(NotificationManager::class.java) ?: return
        if (Build.VERSION.SDK_INT >= 26) {
            nm.createNotificationChannel(
                NotificationChannel(channelId, channelName, NotificationManager.IMPORTANCE_DEFAULT).apply {
                    description = "任务下完或失败时提醒"
                    if (effSound) {
                        setSound(RingtoneManager.getDefaultUri(RingtoneManager.TYPE_NOTIFICATION), null)
                    } else {
                        setSound(null, null)
                    }
                    enableVibration(effVibrate)
                    if (effVibrate) vibrationPattern = longArrayOf(0, 200, 100, 200)
                    // 同常驻渠道：锁屏只露 publicVersion（完成/失败状态，
                    // 不带文件名）；旧渠道改不了此项，故 channelId 换 v2。
                    lockscreenVisibility = Notification.VISIBILITY_PRIVATE
                },
            )
        }
        if (Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            toastOnMain(context, eventText.toast)
            return
        }
        // 点通知本体直达任务详情（批5 P1-1）：带任务 id，MainActivity 消费。
        // requestCode 用任务 id 哈希 + 唯一 data URI（A14）：旧版直接用
        // notifId 当 requestCode、extras 不参与判等，哈希撞车时点 A 的
        // 通知会打开 B 的任务详情。
        val contentAction = if (done) "content-done" else "content-error"
        val launch = Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            .setData(Uri.parse(NotificationLogic.dataUriFor(task.id, contentAction)))
            .putExtra(EXTRA_OPEN_TASK_ID, task.id)
        val notifId = notificationIdFor(task.id, done)
        val pending = PendingIntent.getActivity(
            context,
            NotificationLogic.requestCodeFor(task.id, contentAction),
            launch,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        // 锁屏公开版：只报完成/失败，不带文件名和失败原因（A14 复查）
        val publicVersion = NotificationCompat.Builder(context, channelId)
            .setSmallIcon(
                if (done) android.R.drawable.stat_sys_download_done
                else android.R.drawable.stat_notify_error,
            )
            .setContentTitle(if (done) "下载完成" else "下载失败")
            .setContentText("打开应用查看")
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setGroup(NotificationLogic.EVENT_GROUP)
            .build()
        val builder = NotificationCompat.Builder(context, channelId)
            .setSmallIcon(
                if (done) android.R.drawable.stat_sys_download_done
                else android.R.drawable.stat_notify_error,
            )
            .setContentTitle(eventText.title)
            .setContentText(eventText.text)
            .setStyle(NotificationCompat.BigTextStyle().bigText(eventText.bigText))
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(publicVersion)
            // 分组汇总：逐任务通知挂同一组，另发一张只显数量的汇总
            // （postEventSummary）；extras 标记完成/失败供汇总计数，
            // 不带文件名，锁屏口径不变。
            .setGroup(NotificationLogic.EVENT_GROUP)
            .addExtras(Bundle().apply {
                putBoolean(NotificationLogic.EXTRA_EVENT_DONE, done)
            })
        // 完成通知动作：普通文件「打开」、APK「安装」（无权限「去开启安装权限」），
        // PendingIntent 直达目标界面，绕开后台拉界面限制
        if (done) {
            // 动作矩阵（批5 P1-1）：打开/安装 + 目录 + 分享，最多 3 个
            val fileOk = task.path?.let { java.io.File(it).isFile } ?: false
            val isApk = task.name.lowercase().endsWith(".apk")
            val actions = GuardNetworkLogic.notifyActions(isApk, task.kind == "torrent", fileOk)
            // 哈希对不上不给「打开/安装」动作（门禁），目录/分享保留供排查；
            // 哈希还没算完（hashOk=null）按钮照挂但只回应用（notifOpenRoute），
            // 本应用更新包没真验过同样只回应用验包，不直达安装器
            if (task.hashOk != false && actions.any { it == "打开" || it == "安装" }) {
                buildOpenPendingIntent(context, task, notifId)?.let { (label, pi) ->
                    builder.addAction(android.R.drawable.stat_sys_download_done, label, pi)
                }
            }
            if ("目录" in actions) {
                buildFolderPendingIntent(context, task, notifId)?.let { pi ->
                    builder.addAction(android.R.drawable.ic_menu_agenda, "目录", pi)
                }
            }
            if ("分享" in actions) {
                buildSharePendingIntent(context, task, notifId)?.let { pi ->
                    builder.addAction(android.R.drawable.ic_menu_share, "分享", pi)
                }
            }
        } else {
            // 失败通知「重试」（A14）：走服务 action 带任务 id 调
            // taskAction(id,"resume")，不拉界面；与完成动作矩阵分开，
            // 哈希不一致的 done 通知不走这里。
            builder.addAction(
                android.R.drawable.ic_menu_rotate, "重试",
                DownloadService.serviceActionPendingIntent(
                    context, DownloadService.ACTION_RETRY_TASK, task.id,
                ),
            )
        }
        if (Build.VERSION.SDK_INT < 26) {
            if (effSound) builder.setSound(RingtoneManager.getDefaultUri(RingtoneManager.TYPE_NOTIFICATION))
            if (effVibrate) builder.setVibrate(longArrayOf(0, 200, 100, 200))
        }
        nm.notify(notifId, builder.build())
        postEventSummary(nm, context, channelId, notifId, done)
    } catch (e: Exception) {
        toastOnMain(context, eventText.toast)
    }
    // 本地日志保留任务名/原因供应用内排查；远程版一律不带
    // （error 里可能嵌文件名/路径，远程日志承诺文件名不上传）
    logLine(context, if (done) "下载完成 ${task.name}" else "下载失败 ${task.name} ${task.error ?: ""}", remoteMsg = if (done) "下载完成" else "下载失败")
}

/**
 * 完成/失败分组汇总通知（InboxStyle）：逐任务通知挂 EVENT_GROUP，
 * 这里再发一张固定 id 的汇总，只显完成/失败数量，不带文件名，
 * 锁屏公开版同样只显数量。计数以系统现存通知为准（进程被杀重启
 * 后旧通知还在，内存计数会漏），刚发这条若系统还没登记上就手动
 * 并入，避免汇总少算一条。汇总 setOnlyAlertOnce 不重复响铃，
 * 响铃/震动由逐任务通知负责。
 */
private fun postEventSummary(
    nm: NotificationManager,
    context: Context,
    channelId: String,
    currentId: Int,
    currentDone: Boolean,
) {
    try {
        val byId = mutableMapOf<Int, Boolean>()
        for (sbn in nm.activeNotifications) {
            val n = sbn.notification ?: continue
            if (n.group != NotificationLogic.EVENT_GROUP) continue
            if (sbn.id == NotificationLogic.EVENT_SUMMARY_ID) continue
            if (n.extras?.containsKey(NotificationLogic.EXTRA_EVENT_DONE) == true) {
                byId[sbn.id] = n.extras.getBoolean(NotificationLogic.EXTRA_EVENT_DONE)
            }
        }
        byId[currentId] = currentDone
        val doneCount = byId.values.count { it }
        val failedCount = byId.size - doneCount
        if (byId.isEmpty()) return
        val summary = NotificationLogic.eventSummaryText(doneCount, failedCount)
        val launch = Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            .setData(Uri.parse(NotificationLogic.dataUriFor(0L, "event-summary")))
        val pending = PendingIntent.getActivity(
            context,
            NotificationLogic.requestCodeFor(0L, "event-summary"),
            launch,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val icon = if (doneCount == 0 && failedCount > 0) {
            android.R.drawable.stat_notify_error
        } else {
            android.R.drawable.stat_sys_download_done
        }
        // 锁屏公开版：只显数量，与主版本同文案，不带文件名
        val publicVersion = NotificationCompat.Builder(context, channelId)
            .setSmallIcon(icon)
            .setContentTitle(summary.title)
            .setContentText(summary.text)
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setGroup(NotificationLogic.EVENT_GROUP)
            .build()
        val inbox = NotificationCompat.InboxStyle()
            .setBigContentTitle(summary.title)
            .setSummaryText("共 ${byId.size} 条 · 打开应用查看")
        summary.lines.forEach { inbox.addLine(it) }
        val notif = NotificationCompat.Builder(context, channelId)
            .setSmallIcon(icon)
            .setContentTitle(summary.title)
            .setContentText(summary.text)
            .setStyle(inbox)
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(publicVersion)
            .setGroup(NotificationLogic.EVENT_GROUP)
            .setGroupSummary(true)
            .setOnlyAlertOnce(true)
            .build()
        nm.notify(NotificationLogic.EVENT_SUMMARY_ID, notif)
    } catch (e: Exception) {
        // 汇总发不出去不影响逐任务通知本身
    }
}

/** 完成文件媒体扫描：通知系统索引，文件管理器/图库可见；失败静默降级。 */
fun scanMediaFile(context: Context, task: CoreApi.Task) {
    try {
        val path = task.path?.takeIf { it.isNotEmpty() && it != "null" } ?: return
        val f = java.io.File(path)
        if (!f.isFile) return
        android.media.MediaScannerConnection.scanFile(context, arrayOf(path), null, null)
    } catch (e: Exception) { }
}

/**
 * 本应用更新包真验（通知安装按钮用）：期望哈希当 digest，走
 * ToolsLogic.verifyDownloadedUpdate 三验（校验和/包名+版本/签名），
 * 返回 true 才许直达安装器。没给期望哈希 = 没法验，返回 false 回应用
 * 走「验包并安装」（那边有发布页 digest）。只在本包+有期望哈希时调用，
 * 算 SHA-256 的开销不落到普通下载完成通知上。
 */
@Suppress("DEPRECATION") // API<28 的 GET_SIGNATURES/signatures/versionCode 兜底
private fun ownPackageUpdateVerified(context: Context, task: CoreApi.Task, file: java.io.File): Boolean {
    val expected = task.expectedSha256?.takeIf { it.isNotBlank() } ?: return false
    val pm = context.packageManager
    val flags = if (Build.VERSION.SDK_INT >= 28) {
        PackageManager.GET_SIGNING_CERTIFICATES
    } else {
        PackageManager.GET_SIGNATURES
    }
    fun signerDigests(info: android.content.pm.PackageInfo?): Set<String> {
        if (info == null) return emptySet()
        val certs = if (Build.VERSION.SDK_INT >= 28) {
            info.signingInfo?.apkContentsSigners?.map { it.toByteArray() }
        } else {
            info.signatures?.map { it.toByteArray() }
        }
        return certs.orEmpty().map { ToolsLogic.sha256Hex(it) }.toSet()
    }
    fun versionCodeOf(info: android.content.pm.PackageInfo?): Long {
        if (info == null) return 0L
        return if (Build.VERSION.SDK_INT >= 28) info.longVersionCode
        else info.versionCode.toLong()
    }
    val archive = try {
        pm.getPackageArchiveInfo(file.absolutePath, flags)
    } catch (e: Exception) {
        null
    }
    val installed = try {
        pm.getPackageInfo(context.packageName, flags)
    } catch (e: Exception) {
        null
    }
    val archiveSigners = signerDigests(archive)
    return ToolsLogic.verifyDownloadedUpdate(
        apkFile = file,
        expectedDigest = expected,
        packageMatches = archive?.packageName == context.packageName,
        versionHigher = versionCodeOf(archive) > versionCodeOf(installed),
        signatureMatches = archiveSigners.isNotEmpty() &&
            archiveSigners == signerDigests(installed),
    ) == null
}

/** 通知「打开/安装」动作的 PendingIntent；文件不在/目录返回 null 不加按钮。 */
fun buildOpenPendingIntent(context: Context, task: CoreApi.Task, notifId: Int): Pair<String, PendingIntent>? {
    return try {
        val path = task.path?.takeIf { it.isNotEmpty() && it != "null" } ?: return null
        val file = java.io.File(path)
        if (!file.isFile || file.length() == 0L) return null
        val isApk = file.extension.lowercase() == "apk"
        // 安装验包旁路封堵（v0.2.20）：旧版 APK 一律直达系统安装器，
        // 本应用更新包绕过 ToolsUi 的验包三验。先判包名是不是本应用、
        // 期望哈希算没算完，去向由 NotificationLogic.notifOpenRoute 定；
        // 回应用的按钮只打开任务详情，不拉安装器。
        val isOwnPackage = isApk && try {
            context.packageManager
                .getPackageArchiveInfo(file.absolutePath, 0)
                ?.packageName == context.packageName
        } catch (e: Exception) {
            false // 包解析不了按第三方处理，系统安装器自己会拒坏包
        }
        val route = NotificationLogic.notifOpenRoute(
            isApk = isApk,
            isOwnPackage = isOwnPackage,
            hasExpectedHash = !task.expectedSha256.isNullOrBlank(),
            hashOk = task.hashOk,
            ownPackageVerified = isOwnPackage &&
                ownPackageUpdateVerified(context, task, file),
        )
        if (route == NotifOpenRoute.OPEN_APP) {
            val launch = Intent(context, MainActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
                .setData(Uri.parse(NotificationLogic.dataUriFor(task.id, "open-app-verify")))
                .putExtra(EXTRA_OPEN_TASK_ID, task.id)
            val label = if (isOwnPackage) "去应用验包" else "打开应用"
            return label to PendingIntent.getActivity(
                context,
                NotificationLogic.requestCodeFor(task.id, "open-app-verify"),
                launch,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
        }
        if (isApk && Build.VERSION.SDK_INT >= 26 && !context.packageManager.canRequestPackageInstalls()) {
            val intent = Intent(
                android.provider.Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                android.net.Uri.parse("package:${context.packageName}"),
            ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            // requestCode 用任务 id 哈希（A14）：data 是 package: 对所有
            // 任务都一样，旧版 notifId+7 撞车会串到别的任务的动作上
            return "去开启安装权限" to PendingIntent.getActivity(
                context,
                NotificationLogic.requestCodeFor(task.id, "install-permission"),
                intent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
        }
        val uri = androidx.core.content.FileProvider.getUriForFile(
            context, "com.liubai.downloader.fileprovider", file,
        )
        val mime = if (isApk) "application/vnd.android.package-archive"
            else android.webkit.MimeTypeMap.getSingleton()
                .getMimeTypeFromExtension(file.extension.lowercase()) ?: "*/*"
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, mime)
            clipData = android.content.ClipData.newUri(context.contentResolver, file.name, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        // data 是文件 URI 本身已按文件区分，requestCode 再用任务 id
        // 哈希散开（A14），不再 notifId+7 与别的任务本体/动作撞车
        (if (isApk) "安装" else "打开") to PendingIntent.getActivity(
            context,
            NotificationLogic.requestCodeFor(task.id, "open"),
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    } catch (e: Exception) {
        null // 自定义目录在 FileProvider 范围外等情况：不加按钮，点通知回应用看路径
    }
}

/** 前台服务超时被系统停掉时的通知：告诉用户任务已暂停、打开应用继续。 */
fun notifyPausedByTimeout(context: Context) {
    try {
        val channelId = "download_paused_timeout_v3"
        val nm = context.getSystemService(NotificationManager::class.java) ?: return
        if (Build.VERSION.SDK_INT >= 26) {
            nm.createNotificationChannel(
                NotificationChannel(channelId, "下载暂停提醒", NotificationManager.IMPORTANCE_LOW).apply {
                    description = "系统限制后台运行时长导致下载暂停时提醒（静默，不响铃）"
                    setSound(null, null)
                    enableVibration(false)
                    lockscreenVisibility = Notification.VISIBILITY_PRIVATE
                },
            )
        }
        if (Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        val launch = Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            .setData(Uri.parse(NotificationLogic.dataUriFor(0L, "timeout-content")))
        val pending = PendingIntent.getActivity(
            context,
            NotificationLogic.requestCodeFor(0L, "timeout-content"),
            launch,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        // 本来就不带文件名；锁屏公开版再收一层，只报已暂停（A14 复查）
        val publicVersion = NotificationCompat.Builder(context, channelId)
            .setSmallIcon(android.R.drawable.stat_sys_download_done)
            .setContentTitle("下载已暂停")
            .setContentText("打开应用继续")
            .setContentIntent(pending)
            .setAutoCancel(true)
            .build()
        val notif = NotificationCompat.Builder(context, channelId)
            .setSmallIcon(android.R.drawable.stat_sys_download_done)
            .setContentTitle("下载已暂停")
            .setContentText("系统限制了后台运行时长，任务已暂停，打开应用继续。")
            .setStyle(
                NotificationCompat.BigTextStyle()
                    .bigText("系统限制了后台运行时长（dataSync 前台服务额度用完），任务已暂停、进度已保存，打开 BlankDown 会自动继续。"),
            )
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(publicVersion)
            .build()
        nm.notify(1002, notif)
    } catch (e: Exception) {
        // 通知发不出去不影响暂停落盘
    }
    logLine(context, "前台服务超时：已发暂停通知")
}

/** 服务里用的大小/速度文本（跟随界面单位设置）。 */
private val binaryUnits = arrayOf("B", "KiB", "MiB", "GiB", "TiB")
private val decimalUnits = arrayOf("B", "KB", "MB", "GB", "TB")

fun fmtSizeText(bytes: Long): String {
    if (bytes <= 0) return "0 B"
    val binary = UiPrefs.sizeUnitBinary
    val base = if (binary) 1024.0 else 1000.0
    val units = if (binary) binaryUnits else decimalUnits
    var v = bytes.toDouble()
    var i = 0
    while (v >= base && i < units.lastIndex) {
        v /= base
        i++
    }
    return if (i == 0) "$bytes B" else String.format(Locale.US, "%.2f %s", v, units[i])
}

fun fmtSpeedText(bps: Double): String = fmtSizeText(bps.toLong()) + "/s"

/** 通知点开直达任务详情的 extra 键（批5 P1-1）。 */
const val EXTRA_OPEN_TASK_ID = "open_task_id"

private val soundSuppressor = GuardNetworkLogic.SoundSuppressor()

/** 完成/失败通知同任务同内容 1 秒合并窗口（C1，见 notifyTaskEvent）。 */
private val eventNotifDuplicateWindow = NotificationLogic.DuplicateWindow()

/** 完成通知「目录」动作：直达文件夹，失败回应用。 */
fun buildFolderPendingIntent(context: Context, task: CoreApi.Task, notifId: Int): PendingIntent? {
    return try {
        val path = task.path?.takeIf { it.isNotEmpty() && it != "null" } ?: return null
        val dir = java.io.File(path).parentFile ?: return null
        if (!dir.exists()) return null
        val rel = dir.absolutePath.substringAfter("/Download/", "")
        val intent = if (rel.isNotEmpty()) {
            val uri = android.provider.DocumentsContract.buildDocumentUri(
                "com.android.externalstorage.documents", "primary:Download/$rel",
            )
            Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "vnd.android.document/directory")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            }
        } else {
            val uri = androidx.core.content.FileProvider.getUriForFile(
                context, "com.liubai.downloader.fileprovider", dir,
            )
            Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "resource/folder")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            }
        }
        PendingIntent.getActivity(
            context,
            NotificationLogic.requestCodeFor(task.id, "folder"),
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    } catch (e: Exception) {
        null
    }
}

/** 完成通知「分享」动作：分享文件本体。 */
fun buildSharePendingIntent(context: Context, task: CoreApi.Task, notifId: Int): PendingIntent? {
    return try {
        val path = task.path?.takeIf { it.isNotEmpty() && it != "null" } ?: return null
        val file = java.io.File(path)
        if (!file.isFile) return null
        val uri = androidx.core.content.FileProvider.getUriForFile(
            context, "com.liubai.downloader.fileprovider", file,
        )
        val mime = TaskUiLogic.MIME_OVERRIDES[file.extension.lowercase()]
            ?: android.webkit.MimeTypeMap.getSingleton()
                .getMimeTypeFromExtension(file.extension.lowercase()) ?: "*/*"
        val send = Intent(Intent.ACTION_SEND).apply {
            type = mime
            putExtra(Intent.EXTRA_STREAM, uri)
            clipData = android.content.ClipData.newUri(context.contentResolver, file.name, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        // chooser 外层 intent 带唯一 data URI 参与 PendingIntent 判等
        // （真载荷在 EXTRA_INTENT 里，不受影响），requestCode 用任务
        // id 哈希（A14），旧版 notifId+13 撞车会分享成别的文件
        val chooser = Intent.createChooser(send, "分享文件")
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            .setData(Uri.parse(NotificationLogic.dataUriFor(task.id, "share")))
        PendingIntent.getActivity(
            context,
            NotificationLogic.requestCodeFor(task.id, "share"),
            chooser,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    } catch (e: Exception) {
        null
    }
}

/** 通知健康分级（批5 P1-1）：应用级/进度渠道/完成渠道分别报。 */
fun notifyHealthOf(context: Context): GuardNetworkLogic.NotifyHealth {
    return try {
        DownloadService.ensureChannels(context)
        val nm = context.getSystemService(NotificationManager::class.java)
            ?: return GuardNetworkLogic.NotifyHealth.OK
        val progressImp = if (Build.VERSION.SDK_INT >= 26) {
            nm.getNotificationChannel(DownloadService.CHANNEL_PROGRESS)?.importance
        } else null
        // 只查当前声音/震动组合实际用的渠道：旧版四渠道取最小重要性，
        // 用户关掉一个用不上的静音渠道就误报「完成提醒被折叠」。
        UiPrefs.load(context)
        val eventChannel = NotificationLogic.eventChannelId(UiPrefs.notifySound, UiPrefs.notifyVibrate)
        val eventImp = if (Build.VERSION.SDK_INT >= 26) {
            nm.getNotificationChannel(eventChannel)?.importance
        } else null
        GuardNetworkLogic.notifyHealth(nm.areNotificationsEnabled(), progressImp, eventImp)
    } catch (e: Exception) {
        GuardNetworkLogic.NotifyHealth.OK
    }
}
