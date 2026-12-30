package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** 远程日志脱敏单测（v0.2.14）：链接只留域名，路径/参数/账号/磁力 hash 不出去。 */
class RemoteLogLogicTest {

    @Test
    fun hostOnly() {
        assertEquals(
            "mirrors.tuna.tsinghua.edu.cn",
            RemoteLogLogic.hostOf("https://mirrors.tuna.tsinghua.edu.cn/ubuntu-releases/24.04/a.iso?token=secret"),
        )
        assertEquals("example.com", RemoteLogLogic.hostOf("http://user:pass@example.com:8080/f.zip"))
        assertEquals("magnet", RemoteLogLogic.hostOf("magnet:?xt=urn:btih:abcdef"))
        assertEquals("unknown", RemoteLogLogic.hostOf("not a url"))
    }

    @Test
    fun sanitizeStripsUrls() {
        val out = RemoteLogLogic.sanitize(
            "下载失败 https://cdn.example.com/path/file.apk?sign=xyz 连接重置 magnet:?xt=urn:btih:deadbeef",
        )
        assertFalse(out.contains("sign=xyz"))
        assertFalse(out.contains("file.apk"))
        assertFalse(out.contains("deadbeef"))
        assertEquals(true, out.contains("cdn.example.com"))
    }

    @Test
    fun sanitizeStripsPathsAndFileNames() {
        // logLine 带任务名/本地路径同步远程日志时，文件名不能漏出去
        val out = RemoteLogLogic.sanitize(
            "下载失败 我的电影.mkv 无法写入 /storage/emulated/0/Download/LiubaiDownloads/secret.apk 连接重置",
        )
        assertFalse(out.contains("我的电影"))
        assertFalse(out.contains("secret.apk"))
        assertFalse(out.contains("/storage"))
        assertEquals(true, out.contains("连接重置"))
    }

    @Test
    fun sanitizeStripsEmailHashWindowsAndContentUri() {
        val out = RemoteLogLogic.sanitize(
            "联系 user.name+tag@example.com hash 0123456789abcdef0123456789abcdef01234567 " +
                "路径 C:\\Users\\someone\\Downloads\\a.zip uri content://com.android.providers/downloads/123",
        )
        assertFalse(out.contains("user.name"))
        assertFalse(out.contains("0123456789abcdef"))
        assertFalse(out.contains("someone"))
        assertFalse(out.contains("content://"))
    }

    @Test
    fun hostMasksLongRandomSubdomainOnly() {
        // 正常镜像子域保留
        assertEquals(
            "mirrors.tuna.tsinghua.edu.cn",
            RemoteLogLogic.hostOf("https://mirrors.tuna.tsinghua.edu.cn/a.iso"),
        )
        // 超过 20 字符的随机签名子域打码，主域名保留
        assertEquals(
            "*.example.com",
            RemoteLogLogic.hostOf("https://a1b2c3d4e5f6g7h8i9j0k1.example.com/f.zip"),
        )
        // 长但纯字母（非随机-looking）子域保留
        assertEquals(
            "averyverylongsubdomainname.example.com",
            RemoteLogLogic.hostOf("https://averyverylongsubdomainname.example.com/f.zip"),
        )
    }

    @Test
    fun poisonLineDetection() {
        assertTrue(RemoteLogLogic.isValidJsonLine("""{"ts":1,"event":"task_state","msg":"a}b\"c"}"""))
        assertFalse(RemoteLogLogic.isValidJsonLine("""{"ts":1,"event":"task_st"""))
        assertFalse(RemoteLogLogic.isValidJsonLine("""{"ts":1"""))
        assertFalse(RemoteLogLogic.isValidJsonLine("not json"))
        assertFalse(RemoteLogLogic.isValidJsonLine(""))
    }

    @Test
    fun batchIdStableAndContentBound() {
        val body = "{\"a\":1}\n{\"b\":2}"
        assertEquals(RemoteLogLogic.batchId(body), RemoteLogLogic.batchId(body))
        assertEquals(16, RemoteLogLogic.batchId(body).length)
        assertFalse(RemoteLogLogic.batchId(body) == RemoteLogLogic.batchId("$body\n{\"c\":3}"))
    }

    @Test
    fun backoffByStatusCode() {
        val minute = 60_000L
        // 指数退避基数 5→10→20→40 封顶 60 分钟
        assertEquals(5 * minute, RemoteLogLogic.exponentialBaseMs(1))
        assertEquals(10 * minute, RemoteLogLogic.exponentialBaseMs(2))
        assertEquals(20 * minute, RemoteLogLogic.exponentialBaseMs(3))
        assertEquals(40 * minute, RemoteLogLogic.exponentialBaseMs(4))
        assertEquals(60 * minute, RemoteLogLogic.exponentialBaseMs(5))
        assertEquals(60 * minute, RemoteLogLogic.exponentialBaseMs(99))
        // 503 退避 6 小时、404/403 退避 24 小时
        assertEquals(6 * 60 * minute, RemoteLogLogic.backoffFor(503, 1, null))
        assertEquals(24 * 60 * minute, RemoteLogLogic.backoffFor(404, 1, null))
        assertEquals(24 * 60 * minute, RemoteLogLogic.backoffFor(403, 3, null))
        // 429 按 Retry-After，封顶 1 小时
        assertEquals(120_000L, RemoteLogLogic.backoffFor(429, 1, "120"))
        assertEquals(60 * minute, RemoteLogLogic.backoffFor(429, 1, "99999"))
        // 429 无头时走指数退避（含抖动，落在基数到基数+30 秒）
        val noHeader = RemoteLogLogic.backoffFor(429, 1, null)
        assertTrue(noHeader in 5 * minute..5 * minute + 30_000L)
        // 网络错误同指数退避
        val net = RemoteLogLogic.backoffFor(-1, 2, null)
        assertTrue(net in 10 * minute..10 * minute + 30_000L)
    }
}
