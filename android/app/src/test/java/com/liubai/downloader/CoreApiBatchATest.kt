package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

/**
 * 批A（v0.2.19）安卓 CoreApi/工具逻辑单测：
 * A5 note 路由、A7 更新版本比较/digest/验包、A8 设置保存假成功、
 * A10 测代理字段与耗时、A13 error_code 映射、B8 去重键对齐核心。
 */
class CoreApiBatchATest {

    // ---- A5 note 路由 ----
    @Test
    fun noteTagsPathIsCoreRouteFirst() {
        assertEquals(
            listOf("/api/task/7/note-tags", "/api/task/7/note"),
            CoreApi.noteTagsPaths(7),
        )
    }

    // ---- A8 设置保存：解析异常/缺 ok = 失败，不假成功 ----
    @Test
    fun saveSettingsResultOnlyOkTrueSucceeds() {
        assertNull(CoreApi.saveSettingsResult("""{"ok":true}"""))
        assertNull(CoreApi.saveSettingsResult("""{ "ok" : true , "settings":{} }"""))
        // 核心明确失败：带原因透传
        assertEquals("代理格式不对", CoreApi.saveSettingsResult("""{"ok":false,"error":"代理格式不对"}"""))
        assertEquals("设置保存失败。", CoreApi.saveSettingsResult("""{"ok":false}"""))
        // 非 JSON（拦截页/核心半死）与缺 ok：失败，不许当成功
        assertNotNull(CoreApi.saveSettingsResult("<html>502 Bad Gateway</html>"))
        assertNotNull(CoreApi.saveSettingsResult(""))
        assertNotNull(CoreApi.saveSettingsResult("""{"settings":{}}"""))
        assertNotNull(CoreApi.saveSettingsResult(null))
    }

    // ---- A10 测代理：测输入框值、耗时 ms/elapsed_ms ----
    @Test
    fun proxyTestFieldsAlwaysCarryInputValue() {
        assertEquals(mapOf("proxy_url" to "http://127.0.0.1:7890"),
            CoreApi.proxyTestFields(" http://127.0.0.1:7890 "))
        // 空串也带上：核心据此测直连，而不是回落已保存代理
        assertEquals(mapOf("proxy_url" to ""), CoreApi.proxyTestFields(""))
        assertEquals(mapOf("proxy_url" to ""), CoreApi.proxyTestFields("  "))
    }

    @Test
    fun proxyTestResponseReadsMsFirst() {
        val core = """{"ok":true,"source":"input","status":200,"ms":123}"""
        assertEquals(
            "代理通了（123 毫秒）：http://127.0.0.1:7890",
            CoreApi.parseProxyTestResponse(core, "http://127.0.0.1:7890"),
        )
        // 旧字段名兼容
        assertTrue(
            CoreApi.parseProxyTestResponse("""{"ok":true,"elapsed_ms":45}""", "socks5://127.0.0.1:1080")
                .contains("45 毫秒"),
        )
        // 两名都有以核心 ms 为准
        assertTrue(
            CoreApi.parseProxyTestResponse("""{"ok":true,"ms":10,"elapsed_ms":99}""", "http://h:1")
                .contains("10 毫秒"),
        )
        // 密码脱敏
        val redacted = CoreApi.parseProxyTestResponse(core, "http://user:secret@127.0.0.1:7890")
        assertFalse(redacted.contains("secret"))
        assertTrue(redacted.contains("user:***@"))
        // 失败透传原因；直连用核心 message
        assertEquals(
            "代理不通：代理要求认证（407），检查代理用户名密码。",
            CoreApi.parseProxyTestResponse(
                """{"ok":false,"error":"代理要求认证（407），检查代理用户名密码。"}""",
                "http://127.0.0.1:7890",
            ),
        )
        assertEquals(
            "当前直连（没设代理）。",
            CoreApi.parseProxyTestResponse(
                """{"ok":true,"source":"none","message":"当前直连（没设代理）。"}""", "",
            ),
        )
    }

    // ---- A13 error_code 13+ 码映射 ----
    @Test
    fun errorCodeHintsCoverCoreCodes() {
        val codes = listOf(
            "enospc", "hash_mismatch", "part_missing", "login_page", "write_error",
            "multipart_byteranges", "content_encoding_unsupported",
            "http_401", "http_403", "http_404", "http_410", "http_416",
            "http_429", "http_503", "http_other",
        )
        for (code in codes) {
            val hint = CoreApi.errorCodeHint(code)
            assertNotNull("码 $code 应有中文提示", hint)
            assertTrue(hint!!.isNotBlank())
        }
        assertTrue(CoreApi.errorCodeHint("enospc")!!.contains("空间"))
        assertTrue(CoreApi.errorCodeHint("http_404")!!.contains("404"))
        assertTrue(CoreApi.errorCodeHint("login_page")!!.contains("登录"))
        // 未知/空码不编造
        assertNull(CoreApi.errorCodeHint(""))
        assertNull(CoreApi.errorCodeHint(null))
        assertNull(CoreApi.errorCodeHint("bt_no_peers"))
        // 永久码与核心 is_permanent_error_code 同口径
        for (code in listOf(
            "enospc", "write_error", "content_encoding_unsupported",
            "multipart_byteranges", "login_page", "part_missing", "hash_mismatch",
        )) assertTrue(code, CoreApi.isPermanentErrorCode(code))
        for (code in listOf("http_429", "http_503", "http_404", "", "network")) {
            assertFalse(code, CoreApi.isPermanentErrorCode(code))
        }
    }

    @Test
    fun taskDisplayErrorFallsBackToCodeHint() {
        fun task(error: String?, code: String) = CoreApi.Task(
            id = 1, kind = "http", url = "https://example.com/a.zip", name = "a.zip",
            state = "error", downloaded = 0, total = 0, speed = 0.0, upSpeed = 0.0,
            uploaded = 0, eta = 0, segments = 0, segDetail = emptyList(),
            error = error, notice = null, path = null, errorCode = code,
        )
        assertEquals("核心文案", task("核心文案", "enospc").displayError)
        assertTrue(task(null, "enospc").displayError!!.contains("空间"))
        assertNull(task(null, "").displayError)
    }

    // ---- A13 备份预览响应摘要 ----
    @Test
    fun backupPreviewSummaryParsesCoreCounts() {
        val text = """{"ok":true,"version":1,"tasks":12,"bad_tasks":1,"duplicates":3,"has_settings":true}"""
        val summary = CoreApi.backupPreviewSummary(text)
        assertNotNull(summary)
        assertTrue(summary!!.contains("12"))
        assertTrue(summary.contains("3"))
        assertNull(CoreApi.backupPreviewSummary("""{"ok":false,"error":"x"}"""))
    }

    // ---- B8 去重键对齐核心 ----
    @Test
    fun dedupeKeyMagnetBase32EqualsHex() {
        val hex = "0123456789abcdef0123456789abcdef01234567"
        val base32 = "AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH"
        assertEquals(
            CoreApi.linkDedupKey("magnet:?xt=urn:btih:$hex&dn=a"),
            CoreApi.linkDedupKey("magnet:?xt=urn:btih:$base32&dn=b&tr=udp://t.example.com:6969"),
        )
        assertEquals("magnet:$hex", CoreApi.linkDedupKey("magnet:?xt=urn:btih:${base32.lowercase()}"))
        assertEquals("magnet:$hex", CoreApi.linkDedupKey("magnet:?xt=urn:btih:${hex.uppercase()}"))
    }

    @Test
    fun dedupeKeyHttpAlignsCore() {
        // host 小写 + 尾点剥掉 + 默认端口只剥本 scheme + fragment 剥掉
        assertEquals(
            "https://example.com/a.zip",
            CoreApi.linkDedupKey("https://EXAMPLE.com.:443/a.zip#frag"),
        )
        assertEquals(
            "http://example.com/a.zip",
            CoreApi.linkDedupKey("http://example.com:80/a.zip"),
        )
        // http/https 不等价；非本 scheme 默认端口保留
        assertFalse(
            CoreApi.linkDedupKey("http://example.com/a.zip") ==
                CoreApi.linkDedupKey("https://example.com/a.zip"),
        )
        assertEquals(
            "http://example.com:443/a.zip",
            CoreApi.linkDedupKey("http://example.com:443/a.zip"),
        )
        assertEquals(
            "https://example.com:80/a.zip",
            CoreApi.linkDedupKey("https://example.com:80/a.zip"),
        )
        // IPv6 不切碎，默认端口照剥
        assertEquals(
            "http://[2001:db8::1]/a.zip",
            CoreApi.linkDedupKey("http://[2001:DB8::1]:80/a.zip"),
        )
        assertEquals(
            "http://[::1]:8080/a.zip",
            CoreApi.linkDedupKey("http://[::1]:8080/a.zip"),
        )
        // userinfo 保留：不同账号不算同一链接
        assertFalse(
            CoreApi.linkDedupKey("https://user1@example.com/a.zip") ==
                CoreApi.linkDedupKey("https://user2@example.com/a.zip"),
        )
        // 路径百分号：未保留字符解码、保留字符只统一大写；query 不解码不排序
        assertEquals(
            CoreApi.linkDedupKey("https://example.com/%7Euser/a%2fb.zip?x=%7e&y=1"),
            CoreApi.linkDedupKey("https://example.com/~user/a%2Fb.zip?x=%7E&y=1"),
        )
        assertFalse(
            CoreApi.linkDedupKey("https://example.com/a.zip?b=2&a=1") ==
                CoreApi.linkDedupKey("https://example.com/a.zip?a=1&b=2"),
        )
    }

    // ---- A7 版本比较：同基 beta 序号、正式版 > beta ----
    @Test
    fun versionCompareBetaSequence() {
        assertTrue(ToolsLogic.isNewerVersion("v0.2.19-beta.12", "0.2.19-beta.11"))
        assertFalse(ToolsLogic.isNewerVersion("v0.2.19-beta.11", "0.2.19-beta.12"))
        assertFalse(ToolsLogic.isNewerVersion("0.2.19-beta.11", "0.2.19-beta.11"))
        // 同基正式版比 beta 新；stable 用户不被推同基 beta
        assertTrue(ToolsLogic.isNewerVersion("0.2.19", "0.2.19-beta.12"))
        assertFalse(ToolsLogic.isNewerVersion("0.2.19-beta.1", "0.2.19"))
        // 跨基照常
        assertTrue(ToolsLogic.isNewerVersion("0.2.20-beta.1", "0.2.19"))
        assertTrue(ToolsLogic.isNewerVersion("0.3.0-beta.1", "0.2.19-beta.99"))
        assertFalse(ToolsLogic.isNewerVersion("0.2.18", "0.2.19-beta.1"))
        // 无序号 beta 视为 beta.0
        assertTrue(ToolsLogic.isNewerVersion("0.2.19-beta.1", "0.2.19-beta"))
        // 解析不了不瞎推
        assertFalse(ToolsLogic.isNewerVersion("garbage", "0.2.19"))
        assertEquals(0, ToolsLogic.compareVersions("0.2.19", "v0.2.19"))
    }

    @Test
    fun updateAvailableByNameChannelFilter() {
        // beta 渠道：同基新 beta 能查到
        assertTrue(ToolsLogic.updateAvailableByName("0.2.19-beta.11", "v0.2.19-beta.12", true, "beta"))
        // stable 渠道：prerelease 不推
        assertFalse(ToolsLogic.updateAvailableByName("0.2.18", "v0.2.19-beta.1", true, "stable"))
        assertTrue(ToolsLogic.updateAvailableByName("0.2.18", "v0.2.19", false, "stable"))
        // beta 渠道也认正式版
        assertTrue(ToolsLogic.updateAvailableByName("0.2.19-beta.12", "v0.2.19", false, "beta"))
    }

    // ---- A7 digest 真比对 + 验包真调用 ----
    @Test
    fun digestParseAndMatch() {
        val hex = "5ad9499cb8b5e49a9aacf18c0ff3d0e6cc29c4a76dbd8f65752f61735c60a793"
        assertEquals(hex, ToolsLogic.parseDigest("sha256:$hex"))
        assertEquals(hex, ToolsLogic.parseDigest("SHA256:${hex.uppercase()}"))
        assertEquals(hex, ToolsLogic.parseDigest(hex))
        assertNull(ToolsLogic.parseDigest(""))
        assertNull(ToolsLogic.parseDigest(null))
        assertNull(ToolsLogic.parseDigest("md5:${"a".repeat(32)}"))
        assertNull(ToolsLogic.parseDigest("sha256:xyz"))
        assertEquals(true, ToolsLogic.digestMatches("sha256:$hex", hex.uppercase()))
        assertEquals(false, ToolsLogic.digestMatches("sha256:$hex", "0".repeat(64)))
        assertNull(ToolsLogic.digestMatches("", hex)) // 没法验 ≠ 通过
        assertEquals(hex, ToolsLogic.sha256Hex("blankdown-update".toByteArray()))
    }

    @Test
    fun verifyDownloadedUpdateReallyChecksDigest() {
        val file = File.createTempFile("blankdown-update", ".apk")
        try {
            file.writeBytes("blankdown-update".toByteArray())
            val hex = "5ad9499cb8b5e49a9aacf18c0ff3d0e6cc29c4a76dbd8f65752f61735c60a793"
            // 全对才放行
            assertNull(
                ToolsLogic.verifyDownloadedUpdate(file, "sha256:$hex", true, true, true),
            )
            // digest 对不上拦下
            assertNotNull(
                ToolsLogic.verifyDownloadedUpdate(file, "sha256:${"0".repeat(64)}", true, true, true),
            )
            // 没 digest 不假装验过
            assertNotNull(ToolsLogic.verifyDownloadedUpdate(file, "", true, true, true))
            assertNotNull(ToolsLogic.verifyDownloadedUpdate(file, null, true, true, true))
            // 包名/版本/签名任一不对拦下
            assertNotNull(ToolsLogic.verifyDownloadedUpdate(file, "sha256:$hex", false, true, true))
            assertNotNull(ToolsLogic.verifyDownloadedUpdate(file, "sha256:$hex", true, false, true))
            assertNotNull(ToolsLogic.verifyDownloadedUpdate(file, "sha256:$hex", true, true, false))
            // 文件不在拦下
            assertNotNull(
                ToolsLogic.verifyDownloadedUpdate(
                    File(file.parent, "no-such-update.apk"), "sha256:$hex", true, true, true,
                ),
            )
        } finally {
            file.delete()
        }
    }

    @Test
    fun selectUpdateApkAssetPrefersUniversalThenAbi() {
        assertEquals(
            "liubai-downloader.apk",
            ToolsLogic.selectUpdateApkAsset(listOf("liubai-downloader.apk"), listOf("arm64-v8a")),
        )
        assertEquals(
            "app-universal.apk",
            ToolsLogic.selectUpdateApkAsset(
                listOf("app-arm64-v8a.apk", "app-universal.apk"), listOf("arm64-v8a"),
            ),
        )
        assertEquals(
            "app-arm64-v8a.apk",
            ToolsLogic.selectUpdateApkAsset(
                listOf("app-x86_64.apk", "app-arm64-v8a.apk"), listOf("arm64-v8a", "armeabi-v7a"),
            ),
        )
        assertNull(
            ToolsLogic.selectUpdateApkAsset(
                listOf("app-x86_64.apk", "app-x86.apk"), listOf("arm64-v8a"),
            ),
        )
        assertNull(ToolsLogic.selectUpdateApkAsset(listOf("notes.txt"), listOf("arm64-v8a")))
    }
}
