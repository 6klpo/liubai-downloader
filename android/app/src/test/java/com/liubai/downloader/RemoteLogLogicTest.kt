package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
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
}
