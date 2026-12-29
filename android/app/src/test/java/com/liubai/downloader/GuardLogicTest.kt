package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 上午功课四件改进的判定单测（2026-12-29）：
 * 自动打开四路决策、待补跳 1 分钟有效期、通知被系统关判定、划掉拉回条件。
 */
class GuardLogicTest {

    @Test
    fun autoOpenForegroundOpensNow() {
        assertEquals(
            AutoOpenDecision.OPEN_NOW,
            decideAutoOpen(
                isApk = false, autoOpenOnComplete = true, autoInstallApk = false,
                fileOk = true, isForeground = true,
            ),
        )
    }

    @Test
    fun autoOpenBackgroundBecomesPendingNotSwallowed() {
        // 下完瞬间下拉通知栏/切界面：不再静默吞掉，记待补跳
        assertEquals(
            AutoOpenDecision.PENDING,
            decideAutoOpen(
                isApk = false, autoOpenOnComplete = true, autoInstallApk = false,
                fileOk = true, isForeground = false,
            ),
        )
    }

    @Test
    fun autoOpenSwitchOffSkipsWithReason() {
        assertEquals(
            AutoOpenDecision.SKIP_SWITCH_OFF,
            decideAutoOpen(
                isApk = false, autoOpenOnComplete = false, autoInstallApk = true,
                fileOk = true, isForeground = true,
            ),
        )
    }

    @Test
    fun apkUsesInstallSwitchNotOpenSwitch() {
        // APK 只认自动安装开关：自动打开开着、自动安装关着仍跳过
        assertEquals(
            AutoOpenDecision.SKIP_SWITCH_OFF,
            decideAutoOpen(
                isApk = true, autoOpenOnComplete = true, autoInstallApk = false,
                fileOk = true, isForeground = true,
            ),
        )
        assertEquals(
            AutoOpenDecision.PENDING,
            decideAutoOpen(
                isApk = true, autoOpenOnComplete = false, autoInstallApk = true,
                fileOk = true, isForeground = false,
            ),
        )
    }

    @Test
    fun autoOpenMissingFileSkipsEvenInForeground() {
        assertEquals(
            AutoOpenDecision.SKIP_FILE_MISSING,
            decideAutoOpen(
                isApk = false, autoOpenOnComplete = true, autoInstallApk = false,
                fileOk = false, isForeground = true,
            ),
        )
        // 开关关优先于文件不在：日志原因先报开关
        assertEquals(
            AutoOpenDecision.SKIP_SWITCH_OFF,
            decideAutoOpen(
                isApk = false, autoOpenOnComplete = false, autoInstallApk = false,
                fileOk = false, isForeground = false,
            ),
        )
    }

    @Test
    fun pendingWindowIsOneMinute() {
        val start = 1_000_000L
        val expires = start + PENDING_AUTO_OPEN_WINDOW_MS
        assertEquals(60_000L, PENDING_AUTO_OPEN_WINDOW_MS)
        assertTrue(isPendingAutoOpenValid(start, expires))
        assertTrue(isPendingAutoOpenValid(expires, expires))
        assertFalse(isPendingAutoOpenValid(expires + 1, expires))
    }

    @Test
    fun notificationBlockedAppLevelWins() {
        assertEquals(
            NotificationBlocked.APP_DISABLED,
            notificationBlocked(appNotificationsEnabled = false, channelImportance = 3),
        )
        // 应用级关时渠道重要性可能连带为 NONE，先报应用级
        assertEquals(
            NotificationBlocked.APP_DISABLED,
            notificationBlocked(appNotificationsEnabled = false, channelImportance = 0),
        )
    }

    @Test
    fun notificationBlockedChannelNone() {
        assertEquals(
            NotificationBlocked.CHANNEL_DISABLED,
            notificationBlocked(appNotificationsEnabled = true, channelImportance = 0),
        )
    }

    @Test
    fun notificationOkWhenEnabledAndChannelAlive() {
        assertNull(notificationBlocked(appNotificationsEnabled = true, channelImportance = 3))
        // 渠道还没建（查不到）不误报被关
        assertNull(notificationBlocked(appNotificationsEnabled = true, channelImportance = null))
    }

    @Test
    fun restartAfterTaskRemovedOnlyWithActiveTasks() {
        assertTrue(shouldRestartAfterTaskRemoved(hasActiveTasks = true))
        assertFalse(shouldRestartAfterTaskRemoved(hasActiveTasks = false))
    }

    @Test
    fun restoreBackupSkipsDoneWithFilePresent() {
        // 已下完且文件还在：不重复下
        assertFalse(shouldRestoreBackupTask("done", "/sdcard/Download/a.zip", fileExists = true))
        // 已下完但文件没了（换手机）：重新添加
        assertTrue(shouldRestoreBackupTask("done", "/sdcard/Download/a.zip", fileExists = false))
        // 旧备份没记路径的已下完：跳过，不冒险多下一份
        assertFalse(shouldRestoreBackupTask("done", null, fileExists = false))
        assertFalse(shouldRestoreBackupTask("done", "", fileExists = false))
    }

    @Test
    fun restoreBackupAddsUnfinished() {
        for (state in listOf("downloading", "paused", "error", "queued", "probing", "")) {
            assertTrue(shouldRestoreBackupTask(state, null, fileExists = false))
        }
    }
}
