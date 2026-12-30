package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * P0-8 磁力拦截单测（安卓侧与核心同步口径）：剥 so=、纯 v2 拒、
 * btih 精确 40hex/32base32、btmh 精确 1220+64hex（坏的剥掉不拖死混合链接）。
 */
class CoreApiLinkTest {

    private val hex40 = "0123456789abcdef0123456789abcdef01234567"
    private val base32 = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"
    private val btmh = "1220" + "0123456789abcdef".repeat(4)

    @Test
    fun exactBtihAccepted() {
        assertTrue(CoreApi.isValidLink("magnet:?xt=urn:btih:$hex40&dn=x&tr=udp://tracker.example.com:6969"))
        assertTrue(CoreApi.isValidLink("magnet:?xt=urn:btih:${hex40.uppercase()}"))
        assertTrue(CoreApi.isValidLink("magnet:?xt=urn:btih:$base32"))
        // 小写 base32 收下并规范化成大写（引擎只认大写）
        val cleaned = CoreApi.cleanMagnetLink("magnet:?xt=urn:btih:${base32.lowercase()}")
        assertEquals("magnet:?xt=urn:btih:$base32", cleaned)
        // scheme/参数名/URN 大小写与 xt 编码规范化
        assertTrue(CoreApi.isValidLink("MAGNET:?XT=URN:BTIH:$hex40&DN=x"))
        assertTrue(CoreApi.isValidLink("magnet:?xt=urn%3Abtih%3A$hex40"))
    }

    @Test
    fun truncatedOrGarbageBtihRejected() {
        assertFalse(CoreApi.isValidLink("magnet:?xt=urn:btih:${hex40.dropLast(1)}")) // 39 位截断
        assertFalse(CoreApi.isValidLink("magnet:?xt=urn:btih:${hex40.dropLast(8)}")) // 32 位 hex 不是 base32 形态也拒？见下
        assertFalse(CoreApi.isValidLink("magnet:?xt=urn:btih:${"g".repeat(40)}")) // 非 hex
        assertFalse(CoreApi.isValidLink("magnet:?xt=urn:btih:${"A".repeat(31)}1")) // base32 含 1
        assertFalse(CoreApi.isValidLink("magnet:?xt=urn:btih:${"汉".repeat(32)}")) // 中文不算
        assertFalse(CoreApi.isValidLink("magnet:?dn=only-name"))
        // 好坏 btih 并存整条拒
        assertFalse(CoreApi.isValidLink("magnet:?xt=urn:btih:$hex40&xt=urn:btih:${hex40.dropLast(4)}"))
    }

    @Test
    fun pureV2RejectedMixedKept() {
        // 纯 v2（btmh 精确也拒，引擎只支持 v1/混合）
        assertFalse(CoreApi.isValidLink("magnet:?xt=urn:btmh:$btmh&dn=x"))
        assertNull(CoreApi.cleanMagnetLink("magnet:?xt=urn:btmh:$btmh"))
        // 混合：btih+精确 btmh 都保留
        val mixed = CoreApi.cleanMagnetLink("magnet:?xt=urn:btih:$hex40&xt=urn:btmh:$btmh&dn=x")
        assertNotNull(mixed)
        assertTrue(mixed!!.contains("urn:btmh:$btmh"))
        // 混合但 btmh 截断：剥坏 btmh，用 v1
        val stripped = CoreApi.cleanMagnetLink("magnet:?xt=urn:btih:$hex40&xt=urn:btmh:${btmh.dropLast(20)}&dn=x")
        assertNotNull(stripped)
        assertFalse(stripped!!.contains("btmh"))
        assertTrue(stripped.contains("urn:btih:$hex40"))
        // btmh 1220+56 位 base32（引擎 panic 形态）：混合剥掉、纯的拒
        val panicForm = "1220" + "A".repeat(56)
        assertFalse(CoreApi.isValidLink("magnet:?xt=urn:btmh:$panicForm"))
        val cleanedPanic = CoreApi.cleanMagnetLink("magnet:?xt=urn:btih:$hex40&xt=urn:btmh:$panicForm")
        assertNotNull(cleanedPanic)
        assertFalse(cleanedPanic!!.contains("btmh"))
    }

    @Test
    fun soParamStrippedBeforeJudgingAndSending() {
        val huge = "magnet:?xt=urn:btih:$hex40&so=0-99999999&dn=x"
        assertTrue(CoreApi.isValidLink(huge))
        val cleaned = CoreApi.cleanMagnetLink(huge)
        assertNotNull(cleaned)
        assertFalse(cleaned!!.contains("so="))
        assertTrue(cleaned.contains("dn=x"))
        // 编码绕过同样剥：%73o= / so%3D / 大写 SO=
        for (so in listOf("%73o=0-99999999", "so%3D0-99999999", "SO=0-1", "s%6f=0")) {
            val c = CoreApi.cleanMagnetLink("magnet:?xt=urn:btih:$hex40&$so")
            assertNotNull(so, c)
            assertFalse(so, c!!.lowercase().contains("so"))
        }
        // 只有 so 没有 btih 仍拒
        assertFalse(CoreApi.isValidLink("magnet:?so=0&dn=x"))
        // dn 值里编码的 so 不是参数，不剥 dn
        val dnKept = CoreApi.cleanMagnetLink("magnet:?xt=urn:btih:$hex40&dn=a%26so%3D1")
        assertNotNull(dnKept)
        assertTrue(dnKept!!.contains("dn=a%26so%3D1"))
        // 提取链接返回清洗后形态
        val extracted = CoreApi.extractLink("分享给你 $huge 好用")
        assertNotNull(extracted)
        assertFalse(extracted!!.contains("so="))
    }

    @Test
    fun httpLinksUnchanged() {
        assertTrue(CoreApi.isValidLink("https://mirrors.tuna.tsinghua.edu.cn/ubuntu/a.iso"))
        assertTrue(CoreApi.isValidLink("http://127.0.0.1:8080/f.zip"))
        assertFalse(CoreApi.isValidLink("https://nodot/f.zip"))
        assertFalse(CoreApi.isValidLink("ftp://example.com/f.zip"))
        assertFalse(CoreApi.isValidLink("not a link"))
    }
}
