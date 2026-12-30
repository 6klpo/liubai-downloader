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

    /**
     * P0-4 脱敏样本表（PATCH2-A §3.4 的 20 条 + 补充）：每条断言敏感子串不出去，
     * 不误伤样本断言原样保留。顺序敏感四处（otherScheme<path、裸账号<邮箱、
     * Bearer<kv、hash<手机号）各有对应样本，改顺序会被测出来。
     */
    @Test
    fun sanitizeSampleTable20() {
        val hex40 = "0123456789abcdef0123456789abcdef01234567"
        val base32 = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"
        // 1 大写 MAGNET + dn 种子名
        assertEquals("[magnet]", RemoteLogLogic.sanitize("MAGNET:?xt=urn:btih:${"A".repeat(40)}&dn=MyMovie2024"))
        // 2 混合大小写 Magnet + base32
        assertEquals("[magnet]", RemoteLogLogic.sanitize("Magnet:?xt=urn:btih:$base32&dn=x"))
        // 3 SHA-256 64 位
        assertEquals(
            "期望哈希 [hash已隐藏] 不一致",
            RemoteLogLogic.sanitize("期望哈希 ${"0123456789abcdef".repeat(4)} 不一致"),
        )
        // 4 MD5 32 位 hex
        assertEquals(
            "md5 [hash已隐藏] 校验",
            RemoteLogLogic.sanitize("md5 ${"0123456789abcdef".repeat(2)} 校验"),
        )
        // 5 32 位 base32 infohash
        assertEquals("base32 [hash已隐藏] 种子", RemoteLogLogic.sanitize("base32 $base32 种子"))
        // 6 带空格中文文件名整段抹（不只最后一截）
        val cn = RemoteLogLogic.sanitize("我的 电影 2024.mkv 下载失败")
        assertFalse(cn.contains("我的"))
        assertFalse(cn.contains("电影"))
        assertTrue(cn.contains("下载失败"))
        // 7 多截英文文件名
        val en = RemoteLogLogic.sanitize("Ubuntu 24.04 LTS Desktop amd64.iso 校验失败")
        assertFalse(en.contains("Ubuntu"))
        assertFalse(en.contains("amd64"))
        assertTrue(en.contains("校验失败"))
        // 8 裸 user:pass@（须赶在邮箱规则前）
        assertEquals(
            "代理 [账号已隐藏]@127.0.0.1:7890 连接被拒",
            RemoteLogLogic.sanitize("代理 user:secretpass@127.0.0.1:7890 连接被拒"),
        )
        // 9 socks5 带账号（须赶在路径规则前，密码不能残留）
        assertEquals(
            "socks5 127.0.0.1:1080 失败",
            RemoteLogLogic.sanitize("socks5://user:secretpass@127.0.0.1:1080 失败"),
        )
        // 10 ftp 带账号
        assertEquals(
            "ftp ftp.example.com:21 失败",
            RemoteLogLogic.sanitize("ftp://user:secretpass@ftp.example.com:21/f.zip 失败"),
        )
        // 11 token=
        val tok = RemoteLogLogic.sanitize("token=tok_ABC123xyz 请求失败")
        assertFalse(tok.contains("tok_ABC123xyz"))
        assertTrue(tok.contains("token=[已隐藏]"))
        // 12 Authorization: Bearer（须赶在 kv 规则前，令牌不能残留）
        assertEquals(
            "Authorization: Bearer [已隐藏] 401",
            RemoteLogLogic.sanitize("Authorization: Bearer abcDEF123._-xyz 401"),
        )
        // 13 passkey=
        val pk = RemoteLogLogic.sanitize("passkey=0123456789abcdef tracker 拒绝")
        assertFalse(pk.contains("0123456789abcdef"))
        assertTrue(pk.contains("passkey=[已隐藏]"))
        // 14 password:
        assertEquals(
            "password=[已隐藏] 登录失败",
            RemoteLogLogic.sanitize("password: hunter2 登录失败"),
        )
        // 15 手机号
        assertEquals(
            "手机号 [手机号已隐藏] 验证码超时",
            RemoteLogLogic.sanitize("手机号 13812345678 验证码超时"),
        )
        // 16 +86 与分隔写法
        assertFalse(RemoteLogLogic.sanitize("联系 +86 138-1234-5678 失败").contains("138"))
        assertFalse(RemoteLogLogic.sanitize("电话 138 1234 5678").contains("1234"))
        // 17 不误伤：正常日志
        assertEquals(
            "正常日志 连接重置 example.com 速度 102400 段数 16",
            RemoteLogLogic.sanitize("正常日志 连接重置 example.com 速度 102400 段数 16"),
        )
        // 18 不误伤：版本号/12 开头 11 位数字/13 位时间戳
        assertEquals(
            "版本号 0.2.15 任务 12345678901 字节 时间戳 1750000000000",
            RemoteLogLogic.sanitize("版本号 0.2.15 任务 12345678901 字节 时间戳 1750000000000"),
        )
        // 19 不误伤：镜像域名保留
        assertEquals(
            "下载 mirrors.tuna.tsinghua.edu.cn 完成",
            RemoteLogLogic.sanitize("下载 https://mirrors.tuna.tsinghua.edu.cn/ubuntu/24.04/a.iso 完成"),
        )
        // 20 不误伤：句中 iso 一词
        assertEquals(
            "错误码 404 文件不存在，稍后重试。iso 镜像源正常",
            RemoteLogLogic.sanitize("错误码 404 文件不存在，稍后重试。iso 镜像源正常"),
        )
        // 补充：SHA-512 128 位 hex
        assertFalse(
            RemoteLogLogic.sanitize("sha512 ${"0123456789abcdef".repeat(8)} 校验")
                .contains("0123456789abcdef"),
        )
        // 补充：大写 HTTPS / CONTENT 不绕过
        assertEquals(
            "失败 cdn.example.com 重试",
            RemoteLogLogic.sanitize("失败 HTTPS://cdn.example.com/a/b.zip?token=abc123 重试"),
        )
        assertFalse(
            RemoteLogLogic.sanitize("打开 CONTENT://com.android.providers/downloads/123 失败")
                .contains("content://"),
        )
        // 补充：socks5h 带账号
        assertEquals(
            "socks5h 127.0.0.1:1080 失败",
            RemoteLogLogic.sanitize("socks5h://user:secretpass@127.0.0.1:1080 失败"),
        )
        // 补充：40 位 hash 本身仍抹（hash 排手机号前）
        assertFalse(RemoteLogLogic.sanitize("hash $hex40 结束").contains(hex40))
        // 工程性：5000 字无扩展名长文本不卡死、输出封顶 500
        val longOut = RemoteLogLogic.sanitize("无扩展名长文本".repeat(1000))
        assertTrue(longOut.length <= 500)
    }
}
