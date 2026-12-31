package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 剪贴板决策单测（v0.2.10）。核心回归：真机复制 https://proof.ovh.net/files/10Mb.dat
 * 切回没反应——.dat 不在默认监视扩展名里，旧版静默丢弃；现在必须给出 EXT_BLOCKED 轻提示。
 */
class ClipboardLogicTest {

    private val preset = listOf(
        "apk", "xapk", "zip", "rar", "7z", "tar", "gz", "mp4", "mkv", "mov",
        "mp3", "flac", "pdf", "iso", "torrent", "exe", "msi", "dmg", "epub",
    )

    @Test
    fun datLinkNotInPresetIsExtBlockedNotSilent() {
        val link = "https://proof.ovh.net/files/10Mb.dat"
        assertFalse(ClipboardLogic.extAllowed(link, preset, extsSet = true))
        val decision = ClipboardLogic.decide(
            link = link,
            lastHandledLink = "",
            selfCopied = false,
            ignored = false,
            extAllowed = ClipboardLogic.extAllowed(link, preset, extsSet = true),
            knownTaskUrls = emptySet(),
        )
        assertEquals(ClipboardLogic.Decision.EXT_BLOCKED, decision)
    }

    @Test
    fun apkLinkReports() {
        val link = "https://example.com/app.apk"
        assertTrue(ClipboardLogic.extAllowed(link, preset, extsSet = true))
        assertEquals(
            ClipboardLogic.Decision.REPORT,
            ClipboardLogic.decide(link, "", false, false, true, emptySet()),
        )
    }

    @Test
    fun alreadyDownloadedGivesHint() {
        val link = "https://example.com/app.apk"
        assertEquals(
            ClipboardLogic.Decision.ALREADY_USED,
            ClipboardLogic.decide(link, "", false, false, true, setOf(link)),
        )
    }

    @Test
    fun ignoredBeforeSilent() {
        // v0.2.13 同一链接只识别一次：忽略过/提示过直接静默，不再反复弹
        val link = "https://example.com/app.apk"
        assertEquals(
            ClipboardLogic.Decision.DUPLICATE,
            ClipboardLogic.decide(link, "", false, true, true, emptySet()),
        )
        // 已下过且提示过（已记忽略）：也不能再弹「已经下过了」
        assertEquals(
            ClipboardLogic.Decision.DUPLICATE,
            ClipboardLogic.decide(link, "", false, true, true, setOf(link)),
        )
    }

    @Test
    fun duplicateSameContentSilent() {
        val link = "https://example.com/app.apk"
        assertEquals(
            ClipboardLogic.Decision.DUPLICATE,
            ClipboardLogic.decide(link, link, false, false, true, emptySet()),
        )
    }

    @Test
    fun selfCopiedSilent() {
        val link = "https://example.com/app.apk"
        assertEquals(
            ClipboardLogic.Decision.SELF_COPIED,
            ClipboardLogic.decide(link, "", true, false, true, emptySet()),
        )
    }

    @Test
    fun magnetAlwaysAllowed() {
        val link = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"
        assertTrue(ClipboardLogic.extAllowed(link, preset, extsSet = true))
        assertTrue(ClipboardLogic.extAllowed(link, emptyList(), extsSet = false))
    }

    @Test
    fun emptyExtsSemantics() {
        val link = "https://example.com/file.dat"
        // 手动设为空 = 全部提示
        assertTrue(ClipboardLogic.extAllowed(link, emptyList(), extsSet = true))
        // 没设过且预置没下发 = 不自动弹（但决策层给轻提示，不静默）
        assertFalse(ClipboardLogic.extAllowed(link, emptyList(), extsSet = false))
    }

    @Test
    fun extensionParsing() {
        assertEquals("dat", ClipboardLogic.extensionOf("https://proof.ovh.net/files/10Mb.dat"))
        assertEquals("apk", ClipboardLogic.extensionOf("https://example.com/a.APK?token=1#x"))
        assertEquals("", ClipboardLogic.extensionOf("https://example.com/download"))
        assertEquals("", ClipboardLogic.extensionOf("https://example.com/path.with.dots/file"))
    }

    @Test
    fun batchFilterSameAsSingle() {
        val links = listOf(
            "https://example.com/a.apk",
            "https://example.com/b.dat",
            "https://example.com/a.apk",
            "https://example.com/c.apk",
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
        )
        val out = ClipboardLogic.filterBatch(
            links, listOf("apk"), extsSet = true,
            knownTaskUrls = setOf("https://example.com/c.apk"),
            isSelfCopied = { false }, isIgnored = { false },
        )
        // dat 被扩展名过滤、c 已下过、重复去重、磁力放行
        assertEquals(listOf("https://example.com/a.apk", links[4]), out)
    }

    @Test
    fun alreadyUsedByDedupeKeyNotRawString() {
        // 任务里存 hex 磁力，剪贴板是 base32 写法：同一条，不重复弹
        val known = setOf("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567")
        assertEquals(
            ClipboardLogic.Decision.ALREADY_USED,
            ClipboardLogic.decide(
                "magnet:?xt=urn:btih:AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH",
                "", false, false, true, known,
            ),
        )
        // host 大小写/尾点/默认端口差异同样算已下过
        assertEquals(
            ClipboardLogic.Decision.ALREADY_USED,
            ClipboardLogic.decide(
                "https://EXAMPLE.com./app.apk", "", false, false, true,
                setOf("https://example.com:443/app.apk"),
            ),
        )
        // 批量：同一链接两种写法只留一条
        val out = ClipboardLogic.filterBatch(
            listOf(
                "https://example.com/a.apk",
                "https://EXAMPLE.com:443/a.apk",
            ),
            listOf("apk"), extsSet = true,
            knownTaskUrls = emptySet(),
            isSelfCopied = { false }, isIgnored = { false },
        )
        assertEquals(listOf("https://example.com/a.apk"), out)
    }
}
