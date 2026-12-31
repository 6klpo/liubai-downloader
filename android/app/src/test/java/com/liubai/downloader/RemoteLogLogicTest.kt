package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.TimeZone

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

    /**
     * A9 关停判定：flushLoop 每批发送前/响应后复查。
     * 代次变了（clearQueue 已清）只停发不碰文件；没变但已关停当场清队列；
     * 已发出的批次不追回由调用方保证（响应后只停剩余批次）。
     */
    @Test
    fun flushDecisionStopsAfterDisableOrRevoke() {
        // 正常：同代次 + 开关/同意开着 → 发
        assertEquals(
            RemoteLogLogic.FlushDecision.SEND,
            RemoteLogLogic.flushDecision(3L, 3L, enabled = true),
        )
        // 关开关/撤同意走了 clearQueue（代次递增）→ 停发剩余批次
        assertEquals(
            RemoteLogLogic.FlushDecision.STOP_STALE_GENERATION,
            RemoteLogLogic.flushDecision(3L, 4L, enabled = false),
        )
        // 关停后又重新开启（代次变了、开关开着）：旧 flushLoop 仍停，
        // 不许碰新代次队列、更不许把旧批次续发
        assertEquals(
            RemoteLogLogic.FlushDecision.STOP_STALE_GENERATION,
            RemoteLogLogic.flushDecision(3L, 4L, enabled = true),
        )
        // 没走 clearQueue 入口就失效（如政策版本升级旧同意过期）→ 清队列再停
        assertEquals(
            RemoteLogLogic.FlushDecision.STOP_DISABLED_CLEAR_QUEUE,
            RemoteLogLogic.flushDecision(3L, 3L, enabled = false),
        )
    }

    /** 字段白名单：未知键整键丢，host 只留域名，文本强制脱敏，数值键不收字符串。 */
    @Test
    fun sanitizeFieldsWhitelist() {
        val out = RemoteLogLogic.sanitizeFields(
            mapOf(
                "kind" to "http",
                "host" to "https://user:pass@cdn.example.com:8080/path/secret.apk?token=abc123",
                "total" to 1024L,
                "speed_bps" to "token=abc123", // 数值键塞字符串 → 丢
                "error" to "下载 我的电影.mkv 失败 passkey=deadbeefcafe https://x.example.com/a.zip?sign=zz",
                "notice" to "联系 user@example.com",
                "msg" to "Cookie: session=abc123secret; theme=dark",
                // 未知键：整键丢弃，一个都不许出去
                "url" to "https://cdn.example.com/secret.apk?token=abc123",
                "filename" to "secret.apk",
                "name" to "我的电影",
                "token" to "abc123",
                "passkey" to "deadbeefcafe",
                "cookie" to "session=abc123secret",
                "path" to "/storage/emulated/0/Download/secret.apk",
                "headers" to "Authorization: Bearer abc123",
            ),
        )
        assertEquals(
            setOf("kind", "host", "total", "error", "notice", "msg"),
            out.keys,
        )
        assertEquals("cdn.example.com", out["host"])
        assertEquals(1024L, out["total"])
        val joined = out.values.joinToString(" ")
        assertFalse(joined.contains("secret.apk"))
        assertFalse(joined.contains("我的电影"))
        assertFalse(joined.contains("abc123"))
        assertFalse(joined.contains("deadbeefcafe"))
        assertFalse(joined.contains("user@example.com"))
        assertFalse(joined.contains("/storage"))
        // 裸域名带路径/参数/账号同样只留域名
        assertEquals(
            "tracker.example.com",
            RemoteLogLogic.sanitizeFields(
                mapOf("host" to "tracker.example.com/announce?passkey=deadbeefcafe"),
            )["host"],
        )
        assertEquals(
            "magnet",
            RemoteLogLogic.sanitizeFields(mapOf("host" to "magnet:?xt=urn:btih:abcdef"))["host"],
        )
        // 事件名只放行蛇形标识
        assertEquals("task_state", RemoteLogLogic.safeEvent("task_state"))
        assertEquals("app_log", RemoteLogLogic.safeEvent("https://cdn.example.com/secret.apk"))
        assertEquals("app_log", RemoteLogLogic.safeEvent("我的电影.mkv"))
    }

    /** 脱敏补漏（A9 复查）：Cookie/session/access_token/JSON 键/JWT/UUID/file/UNC/新扩展名。 */
    @Test
    fun sanitizeNewLeakCases() {
        // Cookie 头整段值不出去
        val cookie = RemoteLogLogic.sanitize("请求头 Cookie: session=abc123secret; uid=42 403")
        assertFalse(cookie.contains("abc123secret"))
        assertFalse(cookie.contains("uid=42"))
        // access_token 复合键（token 前是下划线，旧正则够不着）
        assertFalse(
            RemoteLogLogic.sanitize("access_token=abc123secret 过期").contains("abc123secret"),
        )
        assertFalse(
            RemoteLogLogic.sanitize("session_id: abc123secret 失效").contains("abc123secret"),
        )
        // JSON 形态引号键值
        val json = RemoteLogLogic.sanitize("""{"token":"abc123secret","passkey":"deadbeefcafe"}""")
        assertFalse(json.contains("abc123secret"))
        assertFalse(json.contains("deadbeefcafe"))
        // 裸 JWT / UUID
        assertFalse(
            RemoteLogLogic.sanitize("令牌 eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.signaturepart 失效")
                .contains("eyJhbGciOiJIUzI1NiJ9"),
        )
        assertFalse(
            RemoteLogLogic.sanitize("设备 550e8400-e29b-41d4-a716-446655440000 报错")
                .contains("550e8400"),
        )
        // file:// 与 UNC 路径整段抹，服务器名/文件名都不留
        val file = RemoteLogLogic.sanitize("打开 file:///storage/emulated/0/Download/secret.apk 失败")
        assertFalse(file.contains("secret.apk"))
        assertFalse(file.contains("/storage"))
        val unc = RemoteLogLogic.sanitize("共享 \\\\nas-server\\share\\secret.mkv 不可达")
        assertFalse(unc.contains("nas-server"))
        assertFalse(unc.contains("secret.mkv"))
        // magnet 无 ? 写法
        assertEquals(
            "[magnet]",
            RemoteLogLogic.sanitize("magnet:xt=urn:btih:${"A".repeat(40)}&dn=MyMovie"),
        )
        // 新扩展名文件名
        assertFalse(RemoteLogLogic.sanitize("安装 我的应用.xapk 失败").contains("我的应用"))
        assertFalse(RemoteLogLogic.sanitize("播放 某视频.webm 卡住").contains("某视频"))
        assertFalse(RemoteLogLogic.sanitize("截图 隐私照片.jpg 已保存").contains("隐私照片"))
        // 不误伤：author= 不是 auth 秘密，正常词保留
        assertEquals(
            "author=张三 提交",
            RemoteLogLogic.sanitize("author=张三 提交"),
        )
        // hostOf 非法主机不原样出去
        assertEquals("unknown", RemoteLogLogic.hostOf("https://[::1]/f.zip"))
        assertEquals("example.com", RemoteLogLogic.hostOf("https://example.com./f.zip"))
    }

    /** 同意门：同意后默认开（用户拍板不改），关开关/撤同意/旧政策版本一律不许传。 */
    @Test
    fun consentGateDefaultOnAfterGrant() {
        val v = PrivacyConsent.POLICY_VERSION
        assertTrue(PrivacyConsent.remoteLogAllowed(true, PrivacyConsent.State.GRANTED, v))
        assertFalse(PrivacyConsent.remoteLogAllowed(false, PrivacyConsent.State.GRANTED, v))
        assertFalse(PrivacyConsent.remoteLogAllowed(true, PrivacyConsent.State.DECLINED, v))
        assertFalse(PrivacyConsent.remoteLogAllowed(true, PrivacyConsent.State.UNASKED, v))
        assertFalse(PrivacyConsent.remoteLogAllowed(true, PrivacyConsent.State.GRANTED, v - 1))
        // 政策文案与关停实现对齐：撤回同意停发清队列、已发出不追回、首次明示保留
        val policy = PrivacyConsent.policyText()
        assertTrue(policy.contains("撤回同意"))
        assertTrue(policy.contains("已经发出的那一批无法追回"))
        assertTrue(policy.contains("首次启动会先问你"))
        assertTrue(policy.contains("默认开"))
    }

    /**
     * 冷启动残留 flush 时机（批A）：残留几条、刚发过不久，冷启动绕间隔
     * 立刻发；普通调用等间隔；退避期内冷启动也不许绕；空队列不发。
     */
    @Test
    fun flushTimingColdStartResidual() {
        val now = 1_000_000L
        fun timing(
            count: Int,
            lastFlushAt: Long = now - 5_000L,
            nextRetryAt: Long = 0L,
            bypass: Boolean = false,
        ) = RemoteLogLogic.flushTiming(
            count = count, now = now, lastFlushAt = lastFlushAt,
            nextRetryAt = nextRetryAt, maxBatch = 50,
            flushIntervalMs = 20_000L, bypassInterval = bypass,
        )
        // 冷启动残留 3 条：绕间隔立刻发，不再无限期躺着
        assertEquals(
            RemoteLogLogic.FlushTiming.SEND_NOW, timing(3, bypass = true).first,
        )
        // 普通入队没满间隔：等到间隔结束（还差 15 秒）
        assertEquals(
            RemoteLogLogic.FlushTiming.WAIT to 15_000L, timing(3),
        )
        // 间隔已到 / 攒满一批：立刻发
        assertEquals(
            RemoteLogLogic.FlushTiming.SEND_NOW,
            timing(3, lastFlushAt = now - 20_000L).first,
        )
        assertEquals(RemoteLogLogic.FlushTiming.SEND_NOW, timing(50).first)
        // 退避期内冷启动也不绕：等退避结束
        assertEquals(
            RemoteLogLogic.FlushTiming.WAIT to 60_000L,
            timing(3, nextRetryAt = now + 60_000L, bypass = true),
        )
        // 空队列不发
        assertEquals(RemoteLogLogic.FlushTiming.EMPTY, timing(0, bypass = true).first)
    }

    /**
     * 实时节奏与 KV 额度降级（批A 追加）：默认 20 秒一批，当日已发
     * 越多间隔越长；关键事件 850 批后不再即发；进度桶跨 10% 变化。
     */
    @Test
    fun realtimeIntervalDegradesWithDailySends() {
        assertEquals(20_000L, RemoteLogLogic.heartbeatIntervalMs(0))
        assertEquals(20_000L, RemoteLogLogic.heartbeatIntervalMs(399))
        assertEquals(45_000L, RemoteLogLogic.heartbeatIntervalMs(400))
        assertEquals(120_000L, RemoteLogLogic.heartbeatIntervalMs(650))
        assertEquals(600_000L, RemoteLogLogic.heartbeatIntervalMs(850))
        assertEquals(1_800_000L, RemoteLogLogic.heartbeatIntervalMs(950))
        assertTrue(RemoteLogLogic.keyEventImmediate(849))
        assertFalse(RemoteLogLogic.keyEventImmediate(850))
        // 10% 里程碑桶：9% 与 10% 不同桶，总大小未知不触发
        assertEquals(0, RemoteLogLogic.progressBucket(90, 1000))
        assertEquals(1, RemoteLogLogic.progressBucket(100, 1000))
        assertEquals(10, RemoteLogLogic.progressBucket(1000, 1000))
        assertEquals(-1, RemoteLogLogic.progressBucket(100, 0))
    }

    /** tz_offset_mins 写入值（批A）：含夏令时按当前时刻实际偏移。 */
    @Test
    fun tzOffsetMinsIncludesDst() {
        val shanghai = TimeZone.getTimeZone("Asia/Shanghai")
        assertEquals(480, CoreApi.tzOffsetMins(1_767_225_600_000L, shanghai))
        val newYork = TimeZone.getTimeZone("America/New_York")
        // 2026-01-15 冬令时 UTC-5；2026-07-15 夏令时 UTC-4
        assertEquals(-300, CoreApi.tzOffsetMins(1_768_478_400_000L, newYork))
        assertEquals(-240, CoreApi.tzOffsetMins(1_784_116_800_000L, newYork))
        assertEquals(0, CoreApi.tzOffsetMins(0L, TimeZone.getTimeZone("UTC")))
    }
}
