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
import android.net.NetworkCapabilities
import android.os.BatteryManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.widget.Toast
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * 下载前台服务（dataSync 类型）：
 * - 下载中常驻通知显示总进度百分比 + 速度，点开回应用；无下载且无待办自动停。
 * - 仅 WiFi / 低电量守护：条件不满足暂停全部活跃任务并提示，恢复后只继续被守护暂停的。
 * - 定时下载：到点把链接加进核心（服务活着时后台也能触发）。
 * 核心本身跑在本进程里，前台服务保活进程，后台下载才不会被系统杀掉。
 */
class DownloadService : Service() {
    @Volatile private var running = false
    private var worker: Thread? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        ensureChannels(this)
        val notif = buildProgressNotification(this, "BlankDown 正在下载", "准备中…", -1)
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                startForeground(NOTIF_PROGRESS, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
            } else {
                startForeground(NOTIF_PROGRESS, notif)
            }
        } catch (e: Exception) {
            // 前台服务起不来（如系统限制）就别硬撑，下载本身不受影响
            stopSelf()
            return START_NOT_STICKY
        }
        if (!running) {
            running = true
            worker = Thread { loop() }.apply { isDaemon = true; start() }
        }
        return START_STICKY
    }

    override fun onDestroy() {
        running = false
        super.onDestroy()
    }

    private fun loop() {
        UiPrefs.load(this)
        var idleRounds = 0
        while (running) {
            try {
                val settings = CoreApi.fetchSettings()
                val tasks = CoreApi.fetchTasks() ?: emptyList()
                val active = tasks.filter { it.active }
                val scheduled = ScheduledStore.list(this)
                val guardPaused = GuardStore.ids(this)

                // 定时下载到点添加
                val due = ScheduledStore.takeDue(this)
                for (item in due) {
                    val err = CoreApi.add(item.url)
                    toast(if (err == null) "定时下载已开始" else "定时下载添加失败：$err")
                    logLine(this, "定时下载触发 ${item.url} -> ${err ?: "ok"}")
                }

                // 仅 WiFi / 低电量守护
                var guardReason: String? = null
                if (settings != null) {
                    if (settings.wifiOnly && !isOnWifi(this)) {
                        guardReason = "仅 WiFi 下载：当前不是 WiFi，已暂停"
                    } else if (settings.lowBatteryPercent > 0) {
                        val pct = batteryPercent(this)
                        if (pct in 0..settings.lowBatteryPercent && !isCharging(this)) {
                            guardReason = "电量 $pct% 低于 ${settings.lowBatteryPercent}%，已暂停下载"
                        }
                    }
                }
                if (guardReason != null) {
                    val toPause = active.map { it.id }
                    if (toPause.isNotEmpty()) {
                        toPause.forEach { CoreApi.taskAction(it, "pause") }
                        GuardStore.add(this, toPause)
                        toast(guardReason)
                        logLine(this, "守护暂停 $toPause：$guardReason")
                    }
                } else if (guardPaused.isNotEmpty()) {
                    // 条件恢复：只继续被守护暂停的（用户自己暂停的不动）
                    val resumable = tasks.filter { it.id in guardPaused && it.state == "paused" }
                    resumable.forEach { CoreApi.taskAction(it.id, "resume") }
                    GuardStore.clear(this)
                    if (resumable.isNotEmpty()) {
                        toast("网络/电量已恢复，继续下载 ${resumable.size} 个任务")
                        logLine(this, "守护恢复 ${resumable.map { it.id }}")
                    }
                }

                val nowActive = if (guardReason != null) emptyList() else active
                val keepAlive = nowActive.isNotEmpty() || GuardStore.ids(this).isNotEmpty() ||
                    scheduled.isNotEmpty() || due.isNotEmpty()
                val notifyOn = settings?.notifyProgress ?: true
                if (!notifyOn && GuardStore.ids(this).isEmpty() && scheduled.isEmpty()) {
                    // 用户关了常驻进度且没有守护/定时待办：服务没必要常驻
                    break
                }
                if (keepAlive) {
                    idleRounds = 0
                    val nm = getSystemService(NotificationManager::class.java)
                    nm?.notify(NOTIF_PROGRESS, progressNotification(tasks, guardReason, scheduled))
                } else {
                    idleRounds++
                    if (idleRounds >= 2) break // 无下载自动停（连看两轮防抖动）
                }
            } catch (e: Exception) {
                // 单轮失败不退出，下一轮再看
            }
            try { Thread.sleep(1000) } catch (e: InterruptedException) { break }
        }
        running = false
        try { stopForeground(STOP_FOREGROUND_REMOVE) } catch (e: Exception) { }
        stopSelf()
    }

    private fun progressNotification(
        tasks: List<CoreApi.Task>,
        guardReason: String?,
        scheduled: List<ScheduledItem>,
    ): Notification {
        val active = tasks.filter { it.active }
        if (active.isEmpty()) {
            val text = when {
                guardReason != null -> guardReason
                GuardStore.ids(this).isNotEmpty() -> "已暂停，条件恢复后自动继续"
                scheduled.isNotEmpty() -> {
                    val next = scheduled.minOf { it.atMillis }
                    val fmt = SimpleDateFormat("MM-dd HH:mm", Locale.getDefault())
                    "定时下载等待中，下一个 ${fmt.format(Date(next))} 开始"
                }
                else -> "没有正在下载的任务"
            }
            return buildProgressNotification(this, "BlankDown", text, -1)
        }
        val totalBytes = active.sumOf { it.total }
        val doneBytes = active.sumOf { it.downloaded }
        val percent = if (totalBytes > 0) (doneBytes * 100 / totalBytes).toInt().coerceIn(0, 100) else -1
        val speed = active.sumOf { it.speed }
        val title = if (active.size == 1) active[0].name else "${active.size} 个任务下载中"
        val text = buildString {
            if (percent >= 0) append("$percent% · ")
            append(fmtSpeedText(speed))
            if (totalBytes > 0) append(" · ${fmtSizeText(doneBytes)} / ${fmtSizeText(totalBytes)}")
        }
        return buildProgressNotification(this, title, text, percent)
    }

    private fun toast(msg: String) {
        Handler(Looper.getMainLooper()).post {
            try { Toast.makeText(this, msg, Toast.LENGTH_LONG).show() } catch (e: Exception) { }
        }
    }

    companion object {
        const val NOTIF_PROGRESS = 1001
        const val CHANNEL_PROGRESS = "download_progress"

        /** 有活跃任务/守护待办/定时待办时由界面或设置页拉起；重复调用无害。 */
        fun ensureRunning(context: Context) {
            try {
                ContextCompat.startForegroundService(
                    context, Intent(context, DownloadService::class.java),
                )
            } catch (e: Exception) {
                // 后台启动前台服务被系统拦时静默：回到应用界面轮询会再拉
            }
        }

        fun ensureChannels(context: Context) {
            if (Build.VERSION.SDK_INT < 26) return
            val nm = context.getSystemService(NotificationManager::class.java) ?: return
            nm.createNotificationChannel(
                NotificationChannel(CHANNEL_PROGRESS, "下载进度", NotificationManager.IMPORTANCE_LOW).apply {
                    description = "下载中常驻显示进度和速度"
                    setShowBadge(false)
                },
            )
        }

        fun buildProgressNotification(context: Context, title: String, text: String, percent: Int): Notification {
            ensureChannels(context)
            val launch = Intent(context, MainActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            val pending = PendingIntent.getActivity(
                context, 0, launch,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            val builder = NotificationCompat.Builder(context, CHANNEL_PROGRESS)
                .setSmallIcon(android.R.drawable.stat_sys_download)
                .setContentTitle(title)
                .setContentText(text)
                .setContentIntent(pending)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setPriority(NotificationCompat.PRIORITY_LOW)
            if (percent in 0..100) builder.setProgress(100, percent, false)
            else builder.setProgress(0, 0, true)
            return builder.build()
        }

        fun isOnWifi(context: Context): Boolean {
            return try {
                val cm = context.getSystemService(ConnectivityManager::class.java) ?: return false
                val caps = cm.getNetworkCapabilities(cm.activeNetwork) ?: return false
                caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                    caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
            } catch (e: Exception) {
                false
            }
        }

        fun batteryPercent(context: Context): Int {
            return try {
                val intent = context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
                val level = intent?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1
                val scale = intent?.getIntExtra(BatteryManager.EXTRA_SCALE, -1) ?: -1
                if (level >= 0 && scale > 0) level * 100 / scale else -1
            } catch (e: Exception) {
                -1
            }
        }

        fun isCharging(context: Context): Boolean {
            return try {
                val intent = context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
                val status = intent?.getIntExtra(BatteryManager.EXTRA_STATUS, -1) ?: -1
                status == BatteryManager.BATTERY_STATUS_CHARGING ||
                    status == BatteryManager.BATTERY_STATUS_FULL
            } catch (e: Exception) {
                false
            }
        }
    }
}

/** 被仅WiFi/低电量守护暂停的任务 id，持久化，进程被杀重启后也能只恢复这些。 */
object GuardStore {
    private const val KEY = "guard_paused_ids"

    fun ids(context: Context): Set<Long> {
        val raw = context.getSharedPreferences("blankdown", Context.MODE_PRIVATE)
            .getString(KEY, "") ?: ""
        return raw.split(',').mapNotNull { it.trim().toLongOrNull() }.toSet()
    }

    fun add(context: Context, newIds: Collection<Long>) = save(context, ids(context) + newIds)

    fun clear(context: Context) = save(context, emptySet())

    private fun save(context: Context, ids: Set<Long>) {
        context.getSharedPreferences("blankdown", Context.MODE_PRIVATE).edit()
            .putString(KEY, ids.joinToString(",")).apply()
    }
}

/** 简单运行日志（导出日志分享用），只记安卓层事件，滚动保留最近约 200KB。 */
fun logLine(context: Context, msg: String) {
    try {
        val f = File(context.filesDir, "blankdown.log")
        val time = SimpleDateFormat("yyyy-MM-dd HH:mm:ss", Locale.getDefault()).format(Date())
        f.appendText("[$time] $msg\n")
        if (f.length() > 200_000) {
            val tail = f.readText().takeLast(100_000)
            f.writeText(tail)
        }
    } catch (e: Exception) {
        // 日志写不了不影响下载
    }
}

/** 完成/失败通知，提示音和震动按本地开关（渠道按组合分开建，改开关立刻生效）。 */
fun notifyTaskEvent(context: Context, task: CoreApi.Task, done: Boolean) {
    UiPrefs.load(context)
    val sound = UiPrefs.notifySound
    val vibrate = UiPrefs.notifyVibrate
    val channelId = "download_event_${if (sound) "s" else "n"}${if (vibrate) "v" else "n"}"
    try {
        val nm = context.getSystemService(NotificationManager::class.java) ?: return
        if (Build.VERSION.SDK_INT >= 26) {
            nm.createNotificationChannel(
                NotificationChannel(channelId, "下载完成/失败", NotificationManager.IMPORTANCE_DEFAULT).apply {
                    description = "任务下完或失败时提醒"
                    if (sound) {
                        setSound(RingtoneManager.getDefaultUri(RingtoneManager.TYPE_NOTIFICATION), null)
                    } else {
                        setSound(null, null)
                    }
                    enableVibration(vibrate)
                    if (vibrate) vibrationPattern = longArrayOf(0, 200, 100, 200)
                },
            )
        }
        if (Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            Toast.makeText(
                context,
                if (done) "下载完成：${task.name}" else "下载失败：${task.name}",
                Toast.LENGTH_LONG,
            ).show()
            return
        }
        val launch = Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        val pending = PendingIntent.getActivity(
            context, task.id.toInt() + if (done) 0 else 500_000, launch,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val builder = NotificationCompat.Builder(context, channelId)
            .setSmallIcon(
                if (done) android.R.drawable.stat_sys_download_done
                else android.R.drawable.stat_notify_error,
            )
            .setContentTitle(if (done) "下载完成" else "下载失败")
            .setContentText(if (done) task.name else "${task.name}${task.error?.let { "：$it" } ?: ""}")
            .setStyle(NotificationCompat.BigTextStyle().bigText(
                if (done) task.name else "${task.name}\n${task.error ?: ""}",
            ))
            .setContentIntent(pending)
            .setAutoCancel(true)
        if (Build.VERSION.SDK_INT < 26) {
            if (sound) builder.setSound(RingtoneManager.getDefaultUri(RingtoneManager.TYPE_NOTIFICATION))
            if (vibrate) builder.setVibrate(longArrayOf(0, 200, 100, 200))
        }
        nm.notify(task.id.toInt() + if (done) 0 else 500_000, builder.build())
    } catch (e: Exception) {
        Toast.makeText(
            context,
            if (done) "下载完成：${task.name}" else "下载失败：${task.name}",
            Toast.LENGTH_LONG,
        ).show()
    }
    logLine(context, if (done) "下载完成 ${task.name}" else "下载失败 ${task.name} ${task.error ?: ""}")
}

/** 服务里用的大小/速度文本（跟随界面单位设置）。 */
fun fmtSizeText(bytes: Long): String {
    if (bytes <= 0) return "0 B"
    val binary = UiPrefs.sizeUnitBinary
    val base = if (binary) 1024.0 else 1000.0
    val units = if (binary) arrayOf("B", "KiB", "MiB", "GiB", "TiB")
    else arrayOf("B", "KB", "MB", "GB", "TB")
    var v = bytes.toDouble()
    var i = 0
    while (v >= base && i < units.lastIndex) {
        v /= base
        i++
    }
    return if (i == 0) "$bytes B" else String.format(Locale.US, "%.2f %s", v, units[i])
}

fun fmtSpeedText(bps: Double): String = fmtSizeText(bps.toLong()) + "/s"
