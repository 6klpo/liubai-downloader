package com.liubai.downloader

import android.app.AlarmManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Build

/**
 * 定时下载唤醒：定时任务以核心 scheduled_at 为准，安卓层只负责到点把进程叫醒，
 * 拉起核心 + 前台服务，核心到点自己开下；本地遗留的 ScheduledStore 条目由服务触发。
 * 没有精确闹钟权限时退到普通 allow-while-idle 闹钟（可能晚几分钟，界面有说明）。
 */
class AlarmReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent?) {
        // goAsync（批5 P0-25）：后台裸 Thread 在 onReceive 返回后进程可能被杀，
        // goAsync 把进程保活到 finish()，核心时间对齐才不丢。
        val pending = goAsync()
        CoreBootstrap.ensureStarted(context)
        DownloadService.ensureRunning(context)
        // 按核心的 scheduled_at 重新对齐下一个闹钟。旧版这里直接
        // scheduleNext(context) 不带核心时间，等于只看本地遗留条目：
        // 本地没有就把核心定时下载的闹钟取消掉（划掉拉回走的也是这个
        // 接收器），全靠服务轮询下一轮再设回来，核心没响应时就丢了。
        // 现在后台拉一次任务（轻量版）拿到核心时间再设；核心没响应就
        // 5 分钟后重试唤醒，不取消已有安排、也不丢定时任务。
        Thread {
            try {
                val tasks = try { CoreApi.fetchTasks(light = true) } catch (e: Exception) { null }
                if (tasks != null) {
                    ScheduleAlarm.scheduleNext(
                        context, tasks.map { it.scheduledAtMillis }.filter { it > 0 },
                    )
                } else {
                    ScheduleAlarm.scheduleRetry(context)
                }
            } finally {
                try { pending.finish() } catch (e: Exception) { }
            }
        }.apply { isDaemon = true; start() }
    }
}

/**
 * 划掉应用后拉回前台服务（功课第 3 件）：约 1 秒后普通 allow-while-idle 闹钟唤醒，
 * 不用精确闹钟权限。PendingIntent 固定一个（与定时下载闹钟分开），
 * 重复划掉只替换触发时间，不叠加多个闹钟；到点走 AlarmReceiver 同一条拉起路，
 * 服务还活着时 ensureRunning 不重复起轮询，不与界面心跳重拉打架。
 */
object TaskRemovedRestart {
    private const val REQUEST_CODE = 17891

    fun schedule(context: Context) {
        try {
            val am = context.getSystemService(AlarmManager::class.java) ?: return
            val intent = Intent(context, AlarmReceiver::class.java)
                .setAction("com.liubai.downloader.TASK_REMOVED_RESTART")
            val pi = PendingIntent.getBroadcast(
                context, REQUEST_CODE, intent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            am.setAndAllowWhileIdle(
                AlarmManager.RTC_WAKEUP, System.currentTimeMillis() + 1000L, pi,
            )
        } catch (e: Exception) {
            logLine(context, "划掉拉回闹钟设置失败：${e.javaClass.simpleName} ${e.message ?: ""}")
        }
    }
}

object ScheduleAlarm {
    private const val REQUEST_CODE = 17890

    // 已设闹钟的缓存（触发时间 + 是否精确）：服务每秒轮询都调 scheduleNext，
    // 旧版每秒都走一遍 AlarmManager binder 调用重设同一个闹钟（精确闹钟
    // 还可能撞系统配额）。下一个时间没变就直接跳过；进程重启缓存自然失效。
    @Volatile private var scheduledAt: Long = 0L
    @Volatile private var scheduledExact: Boolean = false

    private fun pendingIntent(context: Context): PendingIntent {
        val intent = Intent(context, AlarmReceiver::class.java)
            .setAction("com.liubai.downloader.SCHEDULE_WAKE")
        return PendingIntent.getBroadcast(
            context, REQUEST_CODE, intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    /**
     * 按「下一个到点时间」设闹钟。times 传核心下发的 scheduled_at 列表，
     * 本地遗留定时条目自动合并进来；没有待办就取消闹钟。
     */
    fun scheduleNext(context: Context, coreTimesMillis: Collection<Long> = emptyList()) {
        try {
            val now = System.currentTimeMillis()
            val next = GuardNetworkLogic.nextAlarmAt(
                coreTimesMillis,
                ScheduledStore.list(context).map { it.atMillis },
                now,
            )
            if (next == null) {
                if (scheduledAt != 0L) {
                    val am = context.getSystemService(AlarmManager::class.java) ?: return
                    am.cancel(pendingIntent(context))
                    scheduledAt = 0L
                }
                return
            }
            scheduleAt(context, next)
        } catch (e: Exception) {
            // 闹钟设不上不影响下载本身，前台服务活着时照样到点触发
        }
    }

    /** 核心没响应时的兜底：5 分钟后再唤醒一次对齐闹钟，不丢定时任务。 */
    fun scheduleRetry(context: Context) {
        try {
            scheduleAt(context, System.currentTimeMillis() + 5 * 60_000L)
        } catch (e: Exception) { }
    }

    private fun scheduleAt(context: Context, atMillis: Long) {
        val am = context.getSystemService(AlarmManager::class.java) ?: return
        val canExact = Build.VERSION.SDK_INT < 31 || am.canScheduleExactAlarms()
        if (atMillis == scheduledAt && canExact == scheduledExact) return // 同一个闹钟已设好
        val pi = pendingIntent(context)
        if (canExact) {
            am.setExactAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, atMillis, pi)
        } else {
            am.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, atMillis, pi)
        }
        scheduledAt = atMillis
        scheduledExact = canExact
    }
}

/** 精确闹钟状态（批5 P0-25）：设置页显示+引导用。 */
fun exactAlarmGranted(context: Context): Boolean {
    return try {
        if (Build.VERSION.SDK_INT < 31) true
        else context.getSystemService(AlarmManager::class.java)?.canScheduleExactAlarms() ?: false
    } catch (e: Exception) {
        false
    }
}

fun openExactAlarmSettings(context: Context) {
    try {
        if (Build.VERSION.SDK_INT >= 31) {
            context.startActivity(
                Intent(
                    android.provider.Settings.ACTION_REQUEST_SCHEDULE_EXACT_ALARM,
                    android.net.Uri.parse("package:${context.packageName}"),
                ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
            )
        }
    } catch (e: Exception) {
        try {
            context.startActivity(
                Intent(android.provider.Settings.ACTION_APPLICATION_DETAILS_SETTINGS)
                    .setData(android.net.Uri.parse("package:${context.packageName}"))
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
            )
        } catch (e2: Exception) { }
    }
}

/**
 * 开机/升级后恢复（批5 P1-7 + 批A P0-25 已在 Manifest 注册并加
 * RECEIVE_BOOT_COMPLETED 权限）：拉起核心+服务、对齐定时闹钟、
 * 守护名单在服务轮询里恢复。
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent?) {
        val action = intent?.action ?: return
        if (action != Intent.ACTION_BOOT_COMPLETED &&
            action != Intent.ACTION_MY_PACKAGE_REPLACED &&
            action != "android.intent.action.QUICKBOOT_POWERON"
        ) return
        val pending = goAsync()
        Thread {
            try {
                CoreBootstrap.ensureStarted(context)
                val tasks = try { CoreApi.fetchTasks(light = true) } catch (e: Exception) { null }
                if (tasks != null) {
                    ScheduleAlarm.scheduleNext(
                        context, tasks.map { it.scheduledAtMillis }.filter { it > 0 },
                    )
                    // 无活跃/做种/守护待办就不拉前台服务：旧版每次开机都
                    // 闪一条常驻通知再自停；定时任务靠闹钟到点唤醒即可。
                    val needService = tasks.any { it.active || it.seeding } ||
                        GuardStore.ids(context).isNotEmpty()
                    if (needService) DownloadService.ensureRunning(context)
                    logLine(
                        context,
                        if (needService) "开机/升级恢复：已拉起下载服务并对齐定时闹钟"
                        else "开机/升级恢复：无活跃任务，只对齐定时闹钟",
                    )
                } else {
                    // 核心没响应保守拉起服务+重试闹钟，不丢定时/守护恢复
                    DownloadService.ensureRunning(context)
                    ScheduleAlarm.scheduleRetry(context)
                    logLine(context, "开机/升级恢复：核心未响应，已拉起服务并排重试")
                }
            } finally {
                try { pending.finish() } catch (e: Exception) { }
            }
        }.apply { isDaemon = true; start() }
    }
}
