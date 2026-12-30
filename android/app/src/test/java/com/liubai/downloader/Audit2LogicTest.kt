package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

/**
 * v0.2.16 全面自测分工2 回归：计费做种状态推进、删除/动作假成功、
 * 哈希门禁自动打开、备份目录回落与撤销名单、device-transfer .bak 排除。
 */
class Audit2LogicTest {

    @Test
    fun seedBlockedSurvivesMeteredToOfflineTransition() {
        val v = GuardNetworkLogic.NetVerdict.METERED_PAUSE
        val off = GuardNetworkLogic.NetVerdict.OFFLINE_WAIT
        val ok = GuardNetworkLogic.NetVerdict.OK
        // 计费出现即阻断
        assertTrue(GuardNetworkLogic.seedBlockedNext(false, v, debouncePaused = true))
        // 计费→无网过渡不解除（移动数据接上不先烧一轮）
        assertTrue(GuardNetworkLogic.seedBlockedNext(true, off, debouncePaused = true))
        // 回不计费但防抖未满仍阻断，防抖满才解除
        assertTrue(GuardNetworkLogic.seedBlockedNext(true, ok, debouncePaused = true))
        assertFalse(GuardNetworkLogic.seedBlockedNext(true, ok, debouncePaused = false))
        // 从未计费：无网不阻断做种
        assertFalse(GuardNetworkLogic.seedBlockedNext(false, off, debouncePaused = true))
        assertFalse(GuardNetworkLogic.seedBlockedNext(false, ok, debouncePaused = false))
    }

    @Test
    fun coreResponseOkFieldDecidesSuccess() {
        // 核心全回 HTTP 200，成败在 ok 字段
        assertTrue(CoreApi.responseOk("""{"ok":true,"deleted_files":1}"""))
        assertTrue(CoreApi.responseOk("""{"ok": true}"""))
        assertFalse(CoreApi.responseOk("""{"ok":false,"error":"任务不存在。"}"""))
        assertFalse(CoreApi.responseOk("""{"ok" : false}"""))
        assertFalse(CoreApi.responseOk(null))
        // 旧核心无 ok 字段兼容算成功
        assertTrue(CoreApi.responseOk("""{"count":3}"""))
    }

    @Test
    fun autoOpenHashGate() {
        fun decide(hashOk: Boolean?, hasExpected: Boolean = true, foreground: Boolean = true) =
            decideAutoOpen(
                isApk = true, autoOpenOnComplete = false, autoInstallApk = true,
                fileOk = true, isForeground = foreground,
                hasExpectedHash = hasExpected, hashOk = hashOk,
            )
        // 有期望哈希还没算完：等，不赶在校验前拉安装器
        assertEquals(AutoOpenDecision.SKIP_HASH_PENDING, decide(null))
        // 对不上：拦
        assertEquals(AutoOpenDecision.SKIP_HASH_MISMATCH, decide(false))
        // 对上了：前台直跳、后台待补跳
        assertEquals(AutoOpenDecision.OPEN_NOW, decide(true))
        assertEquals(AutoOpenDecision.PENDING, decide(true, foreground = false))
        // 没给期望哈希：不挡（异步算哈希不阻塞交付）
        assertEquals(AutoOpenDecision.OPEN_NOW, decide(null, hasExpected = false))
    }

    @Test
    fun backupSanitizeDirsFallsBackToLocal() {
        val current = CoreApi.Settings(
            downloadDir = "/storage/emulated/0/Download/LiubaiDownloads",
            categories = listOf(CoreApi.Category("视频", listOf("mp4"), "视频")),
        )
        val restored = CoreApi.Settings(
            downloadDir = "/storage/OLD-PHONE/Download",
            categories = listOf(
                CoreApi.Category("视频", listOf("mp4"), "/storage/OLD-PHONE/视频"),
                CoreApi.Category("音频", listOf("mp3"), ""),
            ),
        )
        val out = BackupLogic.sanitizeRestoredDirs(current, restored) { false }
        assertEquals(current.downloadDir, out.downloadDir)
        assertEquals("视频", out.categories[0].dir)
        assertEquals("", out.categories[1].dir)
        // 目录本机可用时不回落
        val kept = BackupLogic.sanitizeRestoredDirs(current, restored) { true }
        assertEquals("/storage/OLD-PHONE/Download", kept.downloadDir)
    }

    @Test
    fun undoOnlyDeletesImportedUrls() {
        // 导入后手动加的 c 不在导入名单里，撤销不许删
        val (toDelete, _) = BackupLogic.undoPlan(
            snapshotUrls = setOf("a"),
            importedUrls = setOf("b"),
            currentUrls = setOf("a", "b", "c"),
        )
        assertEquals(setOf("b"), toDelete)
    }

    @Test
    fun backupRulesExcludeBakAndTmpVariants() {
        // atomic_write 给每个数据文件留 .bak（含 ext-tokens），内容与主文件
        // 同等敏感；换机迁移排除清单必须带 .bak 与队列 .tmp。
        val mustExclude = listOf(
            "liubai-tasks.json.bak", "liubai-settings.json.bak",
            "liubai-clipboard-dismissed.json.bak", "liubai-import-snapshot.json.bak",
            "ext-tokens.json.bak", "remote-log-queue.jsonl.tmp",
        )
        val extraction = File("src/main/res/xml/data_extraction_rules.xml").readText()
        for (name in mustExclude) {
            assertTrue(
                "$name 应在云备份和换机迁移两段都排除",
                extraction.split(name).size - 1 >= 2,
            )
        }
        val legacy = File("src/main/res/xml/backup_rules.xml").readText()
        for (name in mustExclude) assertTrue(name, legacy.contains(name))
    }

    @Test
    fun consentGateBlocksClipboardAndRemoteLogLine() {
        // 同意门未选不读剪贴板：入口函数里必须有 shouldPrompt 挡
        val main = File(
            "src/main/java/com/liubai/downloader/MainActivity.kt",
        ).readText()
        val checkClip = main.substringAfter("private fun checkClipboard()")
            .substringBefore("private fun onClipContentChanged")
        assertTrue(checkClip.contains("PrivacyConsent.shouldPrompt"))
        // 远程日志 line() 同意前不进合并缓存
        val remote = File(
            "src/main/java/com/liubai/downloader/RemoteLog.kt",
        ).readText()
        val lineFn = remote.substringAfter("fun line(context: Context, msg: String)")
            .substringBefore("private fun mergedTextLocked")
        assertTrue(lineFn.contains("if (!enabled(context)) return"))
    }

    @Test
    fun shortcutHasIconAndBootReceiverConditional() {
        val main = File(
            "src/main/java/com/liubai/downloader/MainActivity.kt",
        ).readText()
        val shortcuts = main.substringAfter("installDynamicShortcuts")
            .substringBefore("maybeAskNotificationPermission")
        assertTrue(shortcuts.contains("setIcon"))
        val alarm = File(
            "src/main/java/com/liubai/downloader/AlarmReceiver.kt",
        ).readText()
        val boot = alarm.substringAfter("class BootReceiver")
        assertTrue(boot.contains("needService"))
    }
}
