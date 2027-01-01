package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 通知动作与节流判定单测（2026-12-31 上午清单 A14/C1）：
 * 常驻通知暂停/继续按钮选择、PendingIntent requestCode 哈希防撞、
 * 1 秒更新合并、锁屏公开版与完成/失败主通知都不带文件名/原始失败原因。
 */
class NotificationLogicTest {

    // ---- A14 常驻通知按钮 ----

    @Test
    fun activeOrSeedingShowsPauseAll() {
        assertEquals(
            ProgressNotifAction.PAUSE_ALL,
            NotificationLogic.progressAction(hasActiveOrSeeding = true, hasResumable = false),
        )
        // 同时有活跃和已暂停：先给暂停（停掉正在跑的）
        assertEquals(
            ProgressNotifAction.PAUSE_ALL,
            NotificationLogic.progressAction(hasActiveOrSeeding = true, hasResumable = true),
        )
    }

    @Test
    fun onlyResumableShowsResumeAll() {
        assertEquals(
            ProgressNotifAction.RESUME_ALL,
            NotificationLogic.progressAction(hasActiveOrSeeding = false, hasResumable = true),
        )
    }

    @Test
    fun nothingToDoShowsNoAction() {
        assertEquals(
            ProgressNotifAction.NONE,
            NotificationLogic.progressAction(hasActiveOrSeeding = false, hasResumable = false),
        )
    }

    // ---- A14 requestCode 防撞 ----

    @Test
    fun requestCodeDiffersByTaskAndAction() {
        val actions = listOf(
            "content-done", "content-error", "open", "folder", "share",
            "install-permission", "com.liubai.downloader.NOTIF_RETRY_TASK",
        )
        for (action in actions) {
            assertNotEquals(
                NotificationLogic.requestCodeFor(1L, action),
                NotificationLogic.requestCodeFor(2L, action),
            )
        }
        val codesForTask = actions.map { NotificationLogic.requestCodeFor(42L, it) }
        assertEquals(actions.size, codesForTask.toSet().size)
    }

    @Test
    fun requestCodeStableAndInOwnRange() {
        // 同任务同动作必须稳定（FLAG_UPDATE_CURRENT 原地更新同一 PendingIntent）
        assertEquals(
            NotificationLogic.requestCodeFor(123456789L, "open"),
            NotificationLogic.requestCodeFor(123456789L, "open"),
        )
        // 独立区间：不撞常驻 1001、超时 1002、闹钟 17890/17891、任务通知 id 区间
        for (id in listOf(0L, 1L, 999L, 123456789L, Long.MAX_VALUE)) {
            val code = NotificationLogic.requestCodeFor(id, "retry")
            assertTrue(code >= 1_000_000)
            assertTrue(code < 1_000_000 + 0x40000000)
        }
    }

    @Test
    fun requestCodeNoCollisionForSequentialTasks() {
        // 相邻任务 id（旧版 notifId+7 最容易串的场景）逐动作验不撞
        val actions = listOf("content-done", "open", "folder", "share", "retry")
        val seen = mutableSetOf<Int>()
        for (id in 1L..2000L) {
            for (action in actions) {
                assertTrue(
                    "撞车 id=$id action=$action",
                    seen.add(NotificationLogic.requestCodeFor(id, action)),
                )
            }
        }
    }

    @Test
    fun dataUriUniquePerTaskAndAction() {
        assertNotEquals(
            NotificationLogic.dataUriFor(1L, "retry"),
            NotificationLogic.dataUriFor(2L, "retry"),
        )
        assertNotEquals(
            NotificationLogic.dataUriFor(1L, "open"),
            NotificationLogic.dataUriFor(1L, "folder"),
        )
        assertEquals("blankdown://notif/7/share", NotificationLogic.dataUriFor(7L, "share"))
    }

    // ---- C1 节流合并 ----

    @Test
    fun throttleEmitsFirstThenDefersWithinOneSecond() {
        val throttle = NotificationLogic.Throttle()
        assertEquals(
            NotificationLogic.Throttle.Decision.EMIT,
            throttle.decide("10%", nowMs = 0L),
        )
        assertEquals(
            NotificationLogic.Throttle.Decision.DEFER,
            throttle.decide("11%", nowMs = 300L),
        )
        assertEquals(700L, throttle.pendingDelayMs(nowMs = 300L))
        // 窗口内再变也只合并成待发一份，不提前发
        assertEquals(
            NotificationLogic.Throttle.Decision.DEFER,
            throttle.decide("12%", nowMs = 900L),
        )
        // 到点补发最新一份
        assertEquals(
            NotificationLogic.Throttle.Decision.EMIT,
            throttle.decide("12%", nowMs = 1000L),
        )
        assertNull(throttle.pendingDelayMs(nowMs = 1000L))
    }

    @Test
    fun throttleSkipsUnchangedContent() {
        val throttle = NotificationLogic.Throttle()
        assertEquals(
            NotificationLogic.Throttle.Decision.EMIT,
            throttle.decide("暂停中", nowMs = 0L),
        )
        assertEquals(
            NotificationLogic.Throttle.Decision.SKIP_UNCHANGED,
            throttle.decide("暂停中", nowMs = 5000L),
        )
    }

    @Test
    fun throttleForceBypassesWindowAndUnchanged() {
        // 占位通知挂过/刚点完暂停按钮：真进度和按钮翻面必须立刻发
        val throttle = NotificationLogic.Throttle()
        throttle.decide("下载中|暂停按钮", nowMs = 0L)
        assertEquals(
            NotificationLogic.Throttle.Decision.EMIT,
            throttle.decide("下载中|暂停按钮", nowMs = 100L, force = true),
        )
    }

    @Test
    fun throttleClockBackwardsDoesNotStall() {
        val throttle = NotificationLogic.Throttle()
        throttle.decide("a", nowMs = 10_000L)
        assertEquals(
            NotificationLogic.Throttle.Decision.EMIT,
            throttle.decide("b", nowMs = 5_000L),
        )
    }

    @Test
    fun duplicateWindowMergesSameTaskSameContent() {
        val window = NotificationLogic.DuplicateWindow()
        assertFalse(window.isDuplicate("7|true|null|a.apk|", nowMs = 0L))
        assertTrue(window.isDuplicate("7|true|null|a.apk|", nowMs = 500L))
        // 内容变了（哈希不一致补发）不合并
        assertFalse(window.isDuplicate("7|true|false|a.apk|", nowMs = 600L))
        // 别的任务不合并
        assertFalse(window.isDuplicate("8|true|null|a.apk|", nowMs = 600L))
        // 过了 1 秒窗口同内容可再发
        assertFalse(window.isDuplicate("7|true|null|a.apk|", nowMs = 1000L))
    }

    // ---- 锁屏/隐私 ----

    @Test
    fun publicProgressTextHasNoFilename() {
        assertEquals(
            "下载中 · 42%",
            NotificationLogic.publicProgressText(ProgressNotifAction.PAUSE_ALL, 42),
        )
        assertEquals(
            "下载中",
            NotificationLogic.publicProgressText(ProgressNotifAction.PAUSE_ALL, -1),
        )
        assertEquals(
            "已暂停，解锁后可继续",
            NotificationLogic.publicProgressText(ProgressNotifAction.RESUME_ALL, -1),
        )
        assertEquals(
            "打开应用查看",
            NotificationLogic.publicProgressText(ProgressNotifAction.NONE, -1),
        )
    }

    // ---- v0.2.20 真机：锁屏露文件名 / 折叠态看不见按钮 ----

    @Test
    fun progressTitleNeverCarriesFilename() {
        // 锁屏默认显示主通知原文，标题只能是状态文案（单任务旧版=文件名）
        assertEquals("BlankDown", NotificationLogic.progressTitle(0))
        assertEquals("BlankDown 下载中", NotificationLogic.progressTitle(1))
        assertEquals("3 个任务下载中", NotificationLogic.progressTitle(3))
    }

    @Test
    fun progressActionHintOnlyWhenButtonExists() {
        assertEquals(
            "展开可全部暂停",
            NotificationLogic.progressActionHint(ProgressNotifAction.PAUSE_ALL),
        )
        assertEquals(
            "展开可全部继续",
            NotificationLogic.progressActionHint(ProgressNotifAction.RESUME_ALL),
        )
        assertNull(NotificationLogic.progressActionHint(ProgressNotifAction.NONE))
    }

    // ---- v0.2.20 安装按钮验包旁路 ----

    @Test
    fun ownPackageApkWithoutVerificationGoesBackToApp() {
        // 本应用更新包没真验过：不直达安装器，回应用验包
        assertEquals(
            NotifOpenRoute.OPEN_APP,
            NotificationLogic.notifOpenRoute(
                isApk = true, isOwnPackage = true,
                hasExpectedHash = false, hashOk = null, ownPackageVerified = false,
            ),
        )
        // 真验通过才许直达安装
        assertEquals(
            NotifOpenRoute.DIRECT_INSTALL,
            NotificationLogic.notifOpenRoute(
                isApk = true, isOwnPackage = true,
                hasExpectedHash = true, hashOk = true, ownPackageVerified = true,
            ),
        )
    }

    @Test
    fun thirdPartyApkAndPlainFileOpenDirectly() {
        assertEquals(
            NotifOpenRoute.DIRECT_INSTALL,
            NotificationLogic.notifOpenRoute(
                isApk = true, isOwnPackage = false,
                hasExpectedHash = false, hashOk = null, ownPackageVerified = false,
            ),
        )
        assertEquals(
            NotifOpenRoute.DIRECT_OPEN,
            NotificationLogic.notifOpenRoute(
                isApk = false, isOwnPackage = false,
                hasExpectedHash = true, hashOk = true, ownPackageVerified = false,
            ),
        )
    }

    @Test
    fun hashPendingGoesBackToApp() {
        // 给了期望哈希还没算完：第三方 APK/普通文件都不直达，回应用等结果
        assertEquals(
            NotifOpenRoute.OPEN_APP,
            NotificationLogic.notifOpenRoute(
                isApk = true, isOwnPackage = false,
                hasExpectedHash = true, hashOk = null, ownPackageVerified = false,
            ),
        )
        assertEquals(
            NotifOpenRoute.OPEN_APP,
            NotificationLogic.notifOpenRoute(
                isApk = false, isOwnPackage = false,
                hasExpectedHash = true, hashOk = null, ownPackageVerified = false,
            ),
        )
    }

    // ---- v0.2.21 完成/失败主通知剥文件名/原始失败原因 ----

    /** 四处文案（标题/正文/展开大字/Toast）逐个验不含文件名与 error 原文。 */
    private fun assertEventTextClean(text: NotificationLogic.TaskEventText) {
        val fileName = "秘密文件.zip"
        val rawError = "写入 /storage/emulated/0/Download/秘密文件.zip 失败：No space left"
        for (field in listOf(text.title, text.text, text.bigText, text.toast)) {
            assertFalse("文案漏了文件名：$field", field.contains(fileName))
            assertFalse("文案漏了 error 原文：$field", field.contains(rawError))
            assertFalse("文案漏了路径：$field", field.contains("/storage/"))
            assertFalse("文案漏了 error 片段：$field", field.contains("No space left"))
        }
    }

    @Test
    fun doneEventTextHasNoFilenameOrError() {
        val text = NotificationLogic.taskEventText(done = true, hashOk = true)
        assertEquals("下载完成", text.title)
        assertEquals("打开应用查看", text.text)
        assertEquals("打开应用查看", text.bigText)
        assertEquals("下载完成，打开应用查看", text.toast)
        assertEventTextClean(text)
    }

    @Test
    fun failedEventTextHasNoFilenameOrError() {
        // 失败原因只说「打开应用查看」，error 原文（可能嵌文件名/路径）不进通知
        val text = NotificationLogic.taskEventText(done = false, hashOk = null)
        assertEquals("下载失败", text.title)
        assertEquals("打开应用查看", text.text)
        assertEquals("打开应用查看", text.bigText)
        assertEquals("下载失败，打开应用查看", text.toast)
        assertEventTextClean(text)
    }

    @Test
    fun hashMismatchEventTextKeepsAdviceWithoutFilename() {
        // 哈希不一致保留处置提示，但同样不带文件名
        val text = NotificationLogic.taskEventText(done = true, hashOk = false)
        assertEquals("哈希不一致，文件可能坏了", text.title)
        assertEquals("SHA-256 与期望对不上，建议重新下载，打开应用查看", text.text)
        assertEquals("SHA-256 与期望对不上，建议重新下载\n打开应用查看", text.bigText)
        assertEquals("哈希不一致，文件可能坏了，打开应用查看", text.toast)
        assertEventTextClean(text)
    }

    @Test
    fun doneHashPendingStillPlainDoneText() {
        // 哈希还没算完（hashOk=null）按普通完成报，不提前喊不一致
        assertEquals(
            NotificationLogic.taskEventText(done = true, hashOk = true),
            NotificationLogic.taskEventText(done = true, hashOk = null),
        )
        // 失败侧 hashOk 取什么都不影响文案
        assertEquals(
            NotificationLogic.taskEventText(done = false, hashOk = null),
            NotificationLogic.taskEventText(done = false, hashOk = false),
        )
    }

    // ---- 完成/失败分组汇总：只显数量，不带文件名 ----

    @Test
    fun eventSummaryShowsCountsOnly() {
        val text = NotificationLogic.eventSummaryText(doneCount = 3, failedCount = 1)
        assertEquals("BlankDown 下载动态", text.title)
        assertEquals("下载完成 3 个 · 下载失败 1 个", text.text)
        assertEquals(listOf("下载完成 3 个", "下载失败 1 个"), text.lines)
    }

    @Test
    fun eventSummaryOmitsZeroSide() {
        assertEquals(
            listOf("下载完成 2 个"),
            NotificationLogic.eventSummaryText(doneCount = 2, failedCount = 0).lines,
        )
        assertEquals(
            "下载失败 1 个",
            NotificationLogic.eventSummaryText(doneCount = 0, failedCount = 1).text,
        )
        // 两边都 0（不该发汇总，文案兜底也不带文件名）
        assertEquals(
            "打开应用查看",
            NotificationLogic.eventSummaryText(doneCount = 0, failedCount = 0).text,
        )
        // 负数钳到 0，不出怪文案
        assertEquals(
            "下载完成 1 个",
            NotificationLogic.eventSummaryText(doneCount = 1, failedCount = -5).text,
        )
    }

    @Test
    fun eventChannelIdIsV2ForLockscreenPrivate() {
        // 旧渠道锁屏可见性默认公开且改不了，v2 渠道创建时设私有，
        // 锁屏只露 publicVersion（状态文案不带文件名）
        assertEquals("download_event_v2_sv", NotificationLogic.eventChannelId(true, true))
        assertEquals("download_event_v2_nn", NotificationLogic.eventChannelId(false, false))
        assertEquals("download_event_v2_sn", NotificationLogic.eventChannelId(true, false))
        assertEquals("download_event_v2_nv", NotificationLogic.eventChannelId(false, true))
    }

    @Test
    fun eventSummaryIdAvoidsProgressAndTimeout() {
        // 汇总 id 不撞常驻进度 1001 / 超时提醒 1002 / 任务通知区间
        assertNotEquals(1001, NotificationLogic.EVENT_SUMMARY_ID)
        assertNotEquals(1002, NotificationLogic.EVENT_SUMMARY_ID)
        assertTrue(NotificationLogic.EVENT_SUMMARY_ID < 200_000)
    }
}
