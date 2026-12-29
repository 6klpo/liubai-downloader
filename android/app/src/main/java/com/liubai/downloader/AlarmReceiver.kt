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
        CoreBootstrap.ensureStarted(context)
        DownloadService.ensureRunning(context)
        // 按核心的 scheduled_at 重新对齐下一个闹钟。旧版这里直接
        // scheduleNext(context) 不带核心时间，等于只看本地遗留条目：
        // 本地没有就把核心定时下载的闹钟取消掉（划掉拉回走的也是这个
        // 接收器），全靠服务轮询下一轮再设回来，核心没响应时就丢了。
        // 现在后台拉一次任务（轻量版）拿到核心时间再设；核心没响应就
        // 5 分钟后重试唤醒，不取消已有安排、也不丢定时任务。
        Thread {
            val tasks = try { CoreApi.fetchTasks(light = true) } catch (e: Exception) { null }
            if (tasks != null) {
                ScheduleAlarm.scheduleNext(
                    context, tasks.map { it.scheduledAtMillis }.filter { it > 0 },
                )
            } else {
                ScheduleAlarm.scheduleRetry(context)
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
            val localNext = ScheduledStore.list(context)
                .map { it.atMillis }.filter { it > now }.minOrNull()
            val coreNext = coreTimesMillis.filter { it > now }.minOrNull()
            val next = listOfNotNull(localNext, coreNext).minOrNull()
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
