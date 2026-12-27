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
        // 顺手戳一下核心（进程刚被唤醒时核心服务可能还在起，服务轮询会接手）
        Thread {
            try { CoreApi.fetchTasks() } catch (e: Exception) { }
        }.apply { isDaemon = true; start() }
        ScheduleAlarm.scheduleNext(context)
    }
}

object ScheduleAlarm {
    private const val REQUEST_CODE = 17890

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
            val am = context.getSystemService(AlarmManager::class.java) ?: return
            val pi = pendingIntent(context)
            if (next == null) {
                am.cancel(pi)
                return
            }
            val canExact = Build.VERSION.SDK_INT < 31 || am.canScheduleExactAlarms()
            if (canExact) {
                am.setExactAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, next, pi)
            } else {
                am.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, next, pi)
            }
        } catch (e: Exception) {
            // 闹钟设不上不影响下载本身，前台服务活着时照样到点触发
        }
    }
}
