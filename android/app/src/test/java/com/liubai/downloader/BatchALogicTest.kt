package com.liubai.downloader

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

/**
 * 批A 安卓项单测（2026-12-30 晚课）：.torrent 原始字节入口、快捷方式消费白名单、
 * 计费网络默认暂停做种的守护计划、动画档位、BootReceiver 注册与备份排除清单。
 */
class BatchALogicTest {

    /** 带 passkey 的 private 种子：announce 里埋了秘密串，绝不能出现在 magnet 里。 */
    private fun privateTorrentBytes(): ByteArray {
        val announce = "https://tracker.example.com/announce?passkey=SECRET123"
        val pieces = ByteArray(20) { it.toByte() }
        val head = "d8:announce${announce.length}:$announce" +
            "4:infod6:lengthi12345e4:name4:test7:privatei1e" +
            "12:piece lengthi16384e6:pieces20:"
        return head.toByteArray(Charsets.UTF_8) + pieces + "ee".toByteArray(Charsets.UTF_8)
    }

    @Test
    fun torrentKeepsRawBytesAndBareMagnet() {
        val bytes = privateTorrentBytes()
        val info = TorrentMagnet.parse(bytes)
        assertNotNull(info)
        info!!
        assertTrue(info.isPrivate)
        assertEquals("test", info.name)
        // 原始字节整份保留，添加时走 torrent_bytes_b64，不转磁力
        assertArrayEquals(bytes, info.rawBytes)
        // magnet 只有裸 btih：不带 tr=/ws=，passkey 不进任务 url
        assertTrue(info.magnet.startsWith("magnet:?xt=urn:btih:"))
        assertFalse(info.magnet.contains("tr="))
        assertFalse(info.magnet.contains("SECRET123"))
        // base64 可往返，核心解出来就是原字节
        assertArrayEquals(bytes, java.util.Base64.getDecoder().decode(TorrentMagnet.base64(bytes)))
    }

    @Test
    fun torrentSizeCapFitsCoreBodyLimit() {
        // 核心请求体上限 10MB，base64 膨胀 4/3，上限编码后必须留余量
        val encoded = (TorrentMagnet.MAX_TORRENT_BYTES + 2) / 3 * 4
        assertTrue(encoded < 10 * 1024 * 1024)
        assertNull(TorrentMagnet.parse(ByteArray(TorrentMagnet.MAX_TORRENT_BYTES + 1)))
    }

    @Test
    fun shortcutWhitelist() {
        assertEquals("new_download_dialog", ToolsLogic.shortcutTarget("new"))
        assertEquals("import_paste", ToolsLogic.shortcutTarget("import"))
        assertNull(ToolsLogic.shortcutTarget(null))
        assertNull(ToolsLogic.shortcutTarget(""))
        assertNull(ToolsLogic.shortcutTarget("delete_all"))
    }

    private fun snap(id: Long, state: String, seeding: Boolean = false, active: Boolean = false) =
        GuardNetworkLogic.GuardTaskSnap(id, state, seeding, active)

    @Test
    fun meteredPausesSeedingOnlyByDefault() {
        // 仅 WiFi 没开（downloadBlocked=false），计费网络照样默认停做种、下载不动
        val tasks = listOf(
            snap(1, "downloading", active = true),
            snap(2, "done", seeding = true),
        )
        val plan = GuardNetworkLogic.guardPlan(
            tasks, guardPaused = emptySet(), overrides = emptySet(),
            downloadBlocked = false, seedBlocked = true,
        )
        assertEquals(listOf(2L), plan.pauseIds)
        assertTrue(plan.resumeIds.isEmpty())
        assertFalse(plan.clearOverrides)
    }

    @Test
    fun meteredDoesNotResumeGuardPausedSeeding() {
        // 做种已被守护停住（state=done 在名单里）：计费期间不许恢复，
        // 但被旧守护停住的下载（paused）可以恢复
        val tasks = listOf(snap(1, "paused"), snap(2, "done"))
        val plan = GuardNetworkLogic.guardPlan(
            tasks, guardPaused = setOf(1L, 2L), overrides = emptySet(),
            downloadBlocked = false, seedBlocked = true,
        )
        assertEquals(listOf(1L), plan.resumeIds)
        assertTrue(plan.pauseIds.isEmpty())
    }

    @Test
    fun unmeteredResumesAllAndClearsOverrides() {
        val tasks = listOf(snap(1, "paused"), snap(2, "done"))
        val plan = GuardNetworkLogic.guardPlan(
            tasks, guardPaused = setOf(1L, 2L), overrides = setOf(3L),
            downloadBlocked = false, seedBlocked = false,
        )
        assertEquals(listOf(1L, 2L), plan.resumeIds)
        assertTrue(plan.clearOverrides)
    }

    @Test
    fun downloadBlockedPausesActiveAndSeedingButNotOverrides() {
        val tasks = listOf(
            snap(1, "downloading", active = true),
            snap(2, "done", seeding = true),
            snap(3, "downloading", active = true),
        )
        val plan = GuardNetworkLogic.guardPlan(
            tasks, guardPaused = emptySet(), overrides = setOf(3L),
            downloadBlocked = true, seedBlocked = true,
        )
        assertEquals(listOf(1L, 2L), plan.pauseIds)
        assertTrue(plan.resumeIds.isEmpty())
    }

    @Test
    fun seedBlockedOnlyForMeteredNotOffline() {
        assertTrue(
            GuardNetworkLogic.seedMeteredBlocked(
                true, GuardNetworkLogic.NetVerdict.METERED_PAUSE,
            ),
        )
        assertFalse(
            GuardNetworkLogic.seedMeteredBlocked(
                true, GuardNetworkLogic.NetVerdict.OFFLINE_WAIT,
            ),
        )
        assertFalse(
            GuardNetworkLogic.seedMeteredBlocked(
                false, GuardNetworkLogic.NetVerdict.METERED_PAUSE,
            ),
        )
    }

    @Test
    fun motionModeReducedWins() {
        assertEquals(
            ToolsLogic.MotionMode.REDUCED,
            ToolsLogic.motionMode("reduced", systemReduced = false, powerSave = false),
        )
        assertEquals(
            ToolsLogic.MotionMode.REDUCED,
            ToolsLogic.motionMode("full", systemReduced = true, powerSave = false),
        )
        assertEquals(
            ToolsLogic.MotionMode.POWER_SAVE,
            ToolsLogic.motionMode("full", systemReduced = false, powerSave = true),
        )
        assertEquals(
            ToolsLogic.MotionMode.FULL,
            ToolsLogic.motionMode("full", systemReduced = false, powerSave = false),
        )
    }

    @Test
    fun manifestRegistersBootReceiver() {
        val manifest = File("src/main/AndroidManifest.xml").readText()
        assertTrue(manifest.contains("android.permission.RECEIVE_BOOT_COMPLETED"))
        assertTrue(manifest.contains(".BootReceiver"))
        assertTrue(manifest.contains("android.intent.action.BOOT_COMPLETED"))
        assertTrue(manifest.contains("android.intent.action.MY_PACKAGE_REPLACED"))
    }

    @Test
    fun backupRulesExcludeSensitiveFilesEverywhere() {
        val mustExclude = listOf(
            "liubai-tasks.json", "liubai-clipboard-dismissed.json", "core-token.txt",
            "ext-tokens.json", "remote-log-queue.jsonl", "blankdown.log",
            "backup-snapshot.json", "torrents", "blankdown_secrets.xml",
            "remote_log_state.xml", "blankdown.xml",
        )
        val extraction = File("src/main/res/xml/data_extraction_rules.xml").readText()
        // cloud-backup 与 device-transfer 两段都要有（每项至少出现两次）
        for (name in mustExclude) {
            assertTrue(
                "$name 应在云备份和换机迁移两段都排除",
                extraction.split(name).size - 1 >= 2,
            )
        }
        val legacy = File("src/main/res/xml/backup_rules.xml").readText()
        for (name in mustExclude) assertTrue(name, legacy.contains(name))
    }
}
