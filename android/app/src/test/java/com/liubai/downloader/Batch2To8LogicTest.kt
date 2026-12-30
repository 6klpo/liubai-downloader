package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** 批2-8 安卓侧纯逻辑单测：隐私/分享/备份/守护/导入/列表/工具。 */
class Batch2To8LogicTest {

    // ---- P0-5 同意门 ----
    @Test fun consentGate() {
        assertTrue(PrivacyConsent.shouldPrompt(PrivacyConsent.State.UNASKED, 0))
        assertFalse(PrivacyConsent.shouldPrompt(PrivacyConsent.State.DECLINED, 0))
        assertFalse(PrivacyConsent.shouldPrompt(
            PrivacyConsent.State.GRANTED, PrivacyConsent.POLICY_VERSION))
        assertTrue(PrivacyConsent.shouldPrompt(PrivacyConsent.State.GRANTED, 0))
        assertFalse(PrivacyConsent.remoteLogAllowed(true, PrivacyConsent.State.UNASKED, 0))
        assertFalse(PrivacyConsent.remoteLogAllowed(true, PrivacyConsent.State.DECLINED, 0))
        assertTrue(PrivacyConsent.remoteLogAllowed(
            true, PrivacyConsent.State.GRANTED, PrivacyConsent.POLICY_VERSION))
        assertFalse(PrivacyConsent.remoteLogAllowed(
            false, PrivacyConsent.State.GRANTED, PrivacyConsent.POLICY_VERSION))
        assertEquals("BlankDown/0.2.16", PrivacyConsent.uploadUserAgent("0.2.16"))
        assertTrue(PrivacyConsent.policyText().contains("待核实"))
        assertEquals("", PrivacyConsent.CONTACT_EMAIL) // 不编邮箱
    }

    // ---- P0-28 分享检查 ----
    @Test fun shareCheckNormalAndSigned() {
        val normal = ShareLinkLogic.check("https://example.com/file.zip")
        assertEquals(ShareLinkLogic.Risk.NORMAL, normal.risk)
        val signed = ShareLinkLogic.check("https://example.com/file.zip?token=abcdef123456")
        assertEquals(ShareLinkLogic.Risk.SIGNED, signed.risk)
        // key= 短参数短值不误报，长值报
        assertEquals(ShareLinkLogic.Risk.NORMAL,
            ShareLinkLogic.check("https://example.com/f.zip?key=abc").risk)
        assertEquals(ShareLinkLogic.Risk.SIGNED,
            ShareLinkLogic.check("https://example.com/f.zip?key=0123456789abcdef").risk)
        val secret = ShareLinkLogic.check("https://user:pass@example.com/f.zip")
        assertEquals(ShareLinkLogic.Risk.SECRET, secret.risk)
    }

    @Test fun shareCheckMagnetPrivate() {
        val magnet = "magnet:?xt=urn:btih:" + "a".repeat(40) +
            "&tr=" + java.net.URLEncoder.encode(
                "https://tracker.example.com/announce?passkey=secret123", "UTF-8")
        assertEquals(ShareLinkLogic.Risk.SECRET, ShareLinkLogic.check(magnet).risk)
        // 路径型 passkey
        val pathMagnet = "magnet:?xt=urn:btih:" + "a".repeat(40) +
            "&tr=" + java.net.URLEncoder.encode(
                "https://tracker.example.com/" + "a1".repeat(20) + "/announce", "UTF-8")
        assertEquals(ShareLinkLogic.Risk.SECRET, ShareLinkLogic.check(pathMagnet).risk)
        // 公开长磁力给精简版，私有禁止精简
        val longPublic = "magnet:?xt=urn:btih:" + "b".repeat(40) + "&dn=test" +
            (1..20).joinToString("") { "&tr=udp%3A%2F%2Ftracker$it.example.com%3A6969%2Fannounce" }
        val r = ShareLinkLogic.check(longPublic)
        assertNotNull(r.simplified)
        assertTrue(r.simplified!!.contains("xt=urn:btih:"))
        assertFalse(r.simplified!!.contains("tr="))
        assertNull(ShareLinkLogic.check(magnet, isPrivate = true).simplified)
    }

    @Test fun shareMaskStripCompose() {
        val masked = ShareLinkLogic.maskSensitive(
            "https://user:pass@example.com/f.zip?token=abc123&x=1")
        assertFalse(masked.contains("pass"))
        assertFalse(masked.contains("abc123"))
        assertTrue(masked.contains("x=1"))
        val (stripped, changed) = ShareLinkLogic.stripSensitive(
            "https://example.com/f.zip?token=abc&name=keep")
        assertTrue(changed)
        assertFalse(stripped.contains("token"))
        assertTrue(stripped.contains("name=keep"))
        val (magnetStripped, magnetChanged) = ShareLinkLogic.stripSensitive(
            "magnet:?xt=urn:btih:" + "a".repeat(40) + "&tr=" +
                java.net.URLEncoder.encode(
                    "https://t.example.com/announce?passkey=xyz", "UTF-8"))
        assertTrue(magnetChanged)
        assertFalse(magnetStripped.contains("passkey"))
        assertEquals("文件名.zip\nhttps://e.com/f.zip",
            ShareLinkLogic.composeShareText("文件名.zip", "https://e.com/f.zip", true))
        assertEquals("https://e.com/f.zip",
            ShareLinkLogic.composeShareText("文件名.zip", "https://e.com/f.zip", false))
    }

    @Test fun expiryParse() {
        val now = 1_700_000_000_000L
        assertEquals(1_700_000_000_000L,
            ShareLinkLogic.parseExpiryMillis("https://e.com/f?expires=1700000000", now))
        val amz = ShareLinkLogic.parseExpiryMillis(
            "https://e.com/f?X-Amz-Date=20231114T221320Z&X-Amz-Expires=3600", now)
        assertNotNull(amz)
        assertTrue(amz!! > now)
        assertNull(ShareLinkLogic.parseExpiryMillis("https://e.com/f", now))
    }

    // ---- P0-30/P1-15 备份逻辑 ----
    @Test fun backupStrategyAndUndo() {
        val current = CoreApi.Settings(proxyUrl = "http://127.0.0.1:7890", downloadDir = "/local")
        val restored = CoreApi.Settings(proxyUrl = "http://user:***@host:8080", downloadDir = "/other")
        assertEquals(current.proxyUrl,
            BackupLogic.applyStrategy(current, restored, BackupLogic.Strategy.ALL).proxyUrl)
        assertEquals(current,
            BackupLogic.applyStrategy(current, restored, BackupLogic.Strategy.TASKS_ONLY))
        val smart = BackupLogic.applyStrategy(current, restored, BackupLogic.Strategy.SMART_MERGE)
        assertEquals("/local", smart.downloadDir)
        assertEquals(current.proxyUrl, smart.proxyUrl)
        assertEquals("paused", BackupLogic.normalizeState("downloading"))
        assertEquals("paused", BackupLogic.normalizeState("waiting-unknown"))
        assertEquals("done", BackupLogic.normalizeState("done"))
        val (delete, restore) = BackupLogic.undoPlan(
            snapshotUrls = setOf("a", "b"),
            importedUrls = setOf("a", "c"),
            currentUrls = setOf("a", "c"),
        )
        assertEquals(setOf("c"), delete)
        assertEquals(setOf("b"), restore)
        val changed = BackupLogic.changedSettingFields(
            CoreApi.Settings(), CoreApi.Settings(speedLimitKbps = 100, wifiOnly = true))
        assertTrue("speedLimitKbps" in changed && "wifiOnly" in changed)
        assertEquals(1, BackupLogic.groupChanges(changed)["限速并发"])
    }

    // ---- P0-16/P0-15/P1-28 守护 ----
    @Test fun netVerdictMetered() {
        fun caps(validated: Boolean, notMetered: Boolean, captive: Boolean = false) =
            GuardNetworkLogic.NetCaps(true, validated, notMetered, captive)
        assertEquals(GuardNetworkLogic.NetVerdict.OK,
            GuardNetworkLogic.netVerdict(caps(true, true)))
        assertEquals(GuardNetworkLogic.NetVerdict.METERED_PAUSE,
            GuardNetworkLogic.netVerdict(caps(true, false)))
        assertEquals(GuardNetworkLogic.NetVerdict.OFFLINE_WAIT,
            GuardNetworkLogic.netVerdict(caps(false, true))) // 无外网 WiFi
        assertEquals(GuardNetworkLogic.NetVerdict.OFFLINE_WAIT,
            GuardNetworkLogic.netVerdict(caps(true, true, captive = true)))
        assertEquals(GuardNetworkLogic.NetVerdict.OFFLINE_WAIT,
            GuardNetworkLogic.netVerdict(null))
    }

    @Test fun guardDebounceAndBattery() {
        val d = GuardNetworkLogic.GuardDebounce(2500)
        assertTrue(d.update(GuardNetworkLogic.NetVerdict.METERED_PAUSE, 0))
        assertTrue(d.update(GuardNetworkLogic.NetVerdict.OK, 1000))
        assertTrue(d.update(GuardNetworkLogic.NetVerdict.OK, 3000))
        assertFalse(d.update(GuardNetworkLogic.NetVerdict.OK, 3600))
        val b = GuardNetworkLogic.LowBatteryGuard()
        assertTrue(b.update(20, false, 20))
        assertTrue(b.update(23, false, 20)) // 迟滞：T+5 才恢复
        assertFalse(b.update(25, false, 20))
        assertFalse(b.update(10, false, 0)) // 0 真关闭
        assertTrue(GuardNetworkLogic.keepAlive(false, true, false, false)) // 只有做种保活
        assertEquals(GuardNetworkLogic.GuardKind.SEEDING,
            GuardNetworkLogic.guardKindOf("done", true))
    }

    @Test fun notifyAndPermAndEta() {
        assertEquals(GuardNetworkLogic.NotifyHealth.PROGRESS_CHANNEL_FOLDED,
            GuardNetworkLogic.notifyHealth(true, 2, 3))
        assertEquals(GuardNetworkLogic.NotifyHealth.APP_DISABLED,
            GuardNetworkLogic.notifyHealth(false, 0, 0))
        assertEquals(GuardNetworkLogic.NotifyHealth.OK,
            GuardNetworkLogic.notifyHealth(true, null, null))
        val s = GuardNetworkLogic.SoundSuppressor()
        assertTrue(s.shouldSound(true, 0))
        assertFalse(s.shouldSound(true, 1000))
        assertTrue(s.shouldSound(false, 1000)) // 失败独立
        assertEquals(listOf("安装", "目录", "分享"),
            GuardNetworkLogic.notifyActions(true, false, true))
        assertEquals(GuardNetworkLogic.PermState.PERMANENTLY_DENIED,
            GuardNetworkLogic.permState(false, true, false))
        assertEquals(900L, GuardNetworkLogic.topEtaSec(
            listOf("downloading" to 100L, "downloading" to 900L, "queued" to 9999L)))
        assertEquals(5000L, GuardNetworkLogic.nextAlarmAt(
            listOf(9000L), listOf(5000L, 100L), 1000L))
        val ema = GuardNetworkLogic.SpeedEma()
        ema.update(1000.0, 0)
        assertTrue(ema.update(0.0, 1000) > 0) // 一抖不归零
        assertEquals(0.0, ema.update(0.0, 5000), 0.001) // 停滞 3 秒归零
    }

    // ---- P1-19/P1-10 导入与剪贴板 ----
    @Test fun importPreviewClassify() {
        val existing = mapOf(
            ImportPreviewLogic.dedupeKey("https://EXAMPLE.com:443/a.zip") to "done",
            ImportPreviewLogic.dedupeKey("https://e.com/b.zip") to "paused",
        )
        val text = """
            # 说明行
            https://example.com/a.zip
            https://e.com/b.zip https://e.com/c.zip
            https://e.com/c.zip
            这是说明文字
            https://bad
        """.trimIndent()
        val preview = ImportPreviewLogic.preview(
            text, existing,
            extract = { CoreApi.extractLinks(it) },
            isValid = { CoreApi.isValidLink(it) },
        )
        assertEquals(1, preview.newCount)
        assertEquals(3, preview.dupCount)
        assertTrue(preview.commentCount >= 2)
        assertEquals(
            ImportPreviewLogic.dedupeKey("http://Example.COM/a.zip?x=1"),
            ImportPreviewLogic.dedupeKey("https://example.com:443/a.zip?x=1"),
        )
        // query 不剥：签名不同不误认
        assertTrue(
            ImportPreviewLogic.dedupeKey("https://e.com/a?token=1") !=
                ImportPreviewLogic.dedupeKey("https://e.com/a?token=2"))
    }

    @Test fun clipIntentAndKnown() {
        val link = "https://e.com/movie.mkv"
        assertEquals(ImportPreviewLogic.ClipIntent.STRONG,
            ImportPreviewLogic.clipIntent(link, listOf(link)))
        assertEquals(ImportPreviewLogic.ClipIntent.WEAK,
            ImportPreviewLogic.clipIntent("你看这个视频特别好看快下载 $link 记得看完告诉我感受啊啊啊", listOf(link)))
        assertEquals("已经下过了", ImportPreviewLogic.knownTaskNotice("done", true))
        assertEquals("上次没下完", ImportPreviewLogic.knownTaskNotice("error", false))
        assertTrue(ImportPreviewLogic.isPrivateHost("http://192.168.1.5/f.zip"))
        assertFalse(ImportPreviewLogic.isPrivateHost("https://example.com/f.zip"))
        assertTrue(ImportPreviewLogic.magnetStageText(700).contains("别删"))
        assertNotNull(ImportPreviewLogic.magnetNoSourceText(false, false))
        assertNull(ImportPreviewLogic.magnetNoSourceText(true, false))
    }

    @Test fun trackerAndCategory() {
        val report = ImportPreviewLogic.validateTrackers(
            "udp://tracker.example.com:6969/announce\n" +
                "udp://tracker.example.com:6969/announce/\n" +
                "https://tracker2.example.com/announce\n" +
                "不是地址\n")
        assertEquals(2, report.valid.size)
        assertEquals(1, report.duplicateCount)
        assertEquals(1, report.httpsCount)
        assertEquals(listOf(4), report.badLines)
        val cats = CoreApi.defaultCategories()
        val conflicts = ImportPreviewLogic.categoryConflicts(cats, cats.size, listOf("apk"))
        assertEquals("程序", conflicts.first().occupiedBy)
        assertTrue(ImportPreviewLogic.invalidExtensions(listOf("tar.gz")).isNotEmpty())
        assertTrue(ImportPreviewLogic.isFallbackCategory(cats, cats.lastIndex))
    }

    // ---- P1-30/29/41/23 列表逻辑 ----
    @Test fun tabsSortSearchEmpty() {
        val now = 1_000_000L
        assertEquals("定时", TaskUiLogic.tabOf("queued", false, now + 10000, now))
        assertEquals("做种中", TaskUiLogic.tabOf("done", true, 0, now))
        assertEquals("已完成", TaskUiLogic.tabOf("done", false, 0, now))
        assertTrue(TaskUiLogic.matchesQuery("重要 mp4", listOf("电影.mp4", "重要")))
        assertFalse(TaskUiLogic.matchesQuery("重要 mp4", listOf("电影.mkv", "重要")))
        val sorted = TaskUiLogic.sortedTasks(
            listOf(1L to "file10", 2L to "file2", 3L to "file1"),
            "name", false, { it.first }, { 0L }, { it.second })
        assertEquals(listOf(3L, 2L, 1L), sorted.map { it.first })
        assertEquals(TaskUiLogic.EmptyKind.FILTER_EMPTY,
            TaskUiLogic.emptyKind(true, false, 5, 0, "", true))
        assertEquals(TaskUiLogic.EmptyKind.TRUE_EMPTY,
            TaskUiLogic.emptyKind(true, false, 0, 0, "", false))
    }

    @Test fun mimeAndErrorText() {
        assertTrue(TaskUiLogic.openPlan("mkv", null) is TaskUiLogic.OpenPlan.View)
        assertTrue(TaskUiLogic.openPlan("xapk", null) is TaskUiLogic.OpenPlan.Explain)
        assertTrue(TaskUiLogic.openPlan("exe", null) is TaskUiLogic.OpenPlan.Explain)
        assertEquals(TaskUiLogic.OpenPlan.UnknownOptions, TaskUiLogic.openPlan("zzz", null))
        assertTrue(TaskUiLogic.httpStatusText(429).contains("限流"))
        assertFalse(TaskUiLogic.httpStatusText(503).contains("过期"))
        assertNotNull(TaskUiLogic.certErrorText("Certificate expired"))
        assertTrue(SettingsSearchIndex.search("震动").first().page == "system")
        assertTrue(SettingsSearchIndex.search("魔法").first().page == "network")
        assertTrue(SettingsSearchIndex.search("zuozhong").isNotEmpty())
        assertEquals(SettingsSearchIndex.entries.size,
            SettingsSearchIndex.entries.map { it.id }.distinct().size)
    }

    @Test fun curveStatsCleanupNoteTags() {
        val curve = TaskUiLogic.SpeedCurve()
        curve.record(1000.0, 0, true)
        curve.record(1000.0, 500, true) // 不到 950ms 不记
        curve.record(2000.0, 1000, true)
        assertEquals(2, curve.points.size)
        curve.record(0.0, 2000, false)
        curve.record(0.0, 3000, false) // 0 点只补一个
        assertEquals(3, curve.points.size)
        assertTrue(TaskUiLogic.niceCeil(900.0) >= 1035.0)
        val now = System.currentTimeMillis()
        assertTrue(TaskUiLogic.autoCleanEligible("done", false, true, now - 8 * 86400000L, 7, now))
        assertFalse(TaskUiLogic.autoCleanEligible("done", true, true, now - 8 * 86400000L, 7, now))
        assertFalse(TaskUiLogic.autoCleanEligible("done", false, false, now - 8 * 86400000L, 7, now))
        assertNotNull(TaskUiLogic.noteTagsError("x".repeat(501), emptyList()))
        val nt = TaskUiLogic.normalizeNoteTags(" 备注 ", listOf("A", "a", "B"))
        assertEquals(listOf("A", "B"), nt.tags)
    }

    // ---- 工具逻辑 ----
    @Test fun hashToolAndPin() {
        val sha = "a".repeat(64)
        assertEquals("SHA-256", ToolsLogic.parseExpectedHash(sha.uppercase())?.algorithm)
        assertEquals("SHA-256",
            ToolsLogic.parseExpectedHash("SHA256 (file.zip) = $sha")?.algorithm)
        assertEquals("MD5", ToolsLogic.parseExpectedHash("b".repeat(32) + "  file.zip")?.algorithm)
        assertNull(ToolsLogic.parseExpectedHash("不是哈希"))
        assertEquals(ToolsLogic.HashVerdict.MATCH,
            ToolsLogic.hashVerdict(sha, mapOf("SHA-256" to sha)))
        assertNotNull(ToolsLogic.pinError("123456"))
        assertNotNull(ToolsLogic.pinError("111111"))
        assertNull(ToolsLogic.pinError("258014"))
        val hash = ToolsLogic.pinHash("258014", "salt")
        assertTrue(ToolsLogic.pinMatches("258014", "salt", hash))
        assertFalse(ToolsLogic.pinMatches("258015", "salt", hash))
    }

    @Test fun toolsMisc() {
        assertEquals(ToolsLogic.LinkKind.HLS, ToolsLogic.linkKind("https://e.com/live.m3u8?x=1"))
        assertNotNull(ToolsLogic.hlsNotice(ToolsLogic.LinkKind.HLS))
        assertEquals("蓝奏云", ToolsLogic.netdiskName("https://wwx.lanzoux.com/abc"))
        assertEquals("ab12", ToolsLogic.extractShareCode("链接 https://e.com/s 提取码: ab12"))
        assertFalse(ToolsLogic.zipEntrySafe("../evil"))
        assertFalse(ToolsLogic.zipEntrySafe("/abs/path"))
        assertTrue(ToolsLogic.zipEntrySafe("dir/file.txt"))
        assertNotNull(ToolsLogic.unzipBombCheck(10_000_000L, 5, 1000L))
        assertEquals(123L, ToolsLogic.orphanTaskId(".liubai.123.json.bak"))
        assertTrue(ToolsLogic.isOrphan(".part.999", setOf(1L, 2L)))
        assertFalse(ToolsLogic.isOrphan("movie.mp4", emptySet()))
        assertTrue(ToolsLogic.isInsuranceBackup("tasks.json.bak"))
        assertEquals(ToolsLogic.SpaceLevel.RED, ToolsLogic.spaceLevel(100L, 200L))
        assertEquals(3600L, ToolsLogic.retryAfterSec("3600", 0))
        assertEquals(ToolsLogic.RetryTier.SUSPEND_MANUAL, ToolsLogic.retryTier(7200))
        assertTrue(ToolsLogic.isLoginPageHtml("text/html; charset=utf-8", false, "zip"))
        assertFalse(ToolsLogic.isLoginPageHtml("text/html", true, "zip"))
        assertFalse(ToolsLogic.isLoginPageHtml("text/html", false, "html"))
        assertEquals(ToolsLogic.HashGate.BLOCK_MISMATCH, ToolsLogic.hashGate(true, false, false))
        assertEquals("删除任务和未完成文件", ToolsLogic.deleteRecordLabel("paused"))
    }

    @Test fun updateCrashAdaptive() {
        val info = ToolsLogic.UpdateInfo(21, "0.2.17", "https://e.com/a.apk", "abc", "beta", "")
        assertTrue(ToolsLogic.updateAvailable(20, true, info))
        assertFalse(ToolsLogic.updateAvailable(20, false, info)) // 正式装默认正式渠道
        assertFalse(ToolsLogic.updateAvailable(21, true, info))
        assertNotNull(ToolsLogic.verifyUpdatePackage(false, true, true, true))
        assertNull(ToolsLogic.verifyUpdatePackage(true, true, true, true))
        assertTrue(ToolsLogic.exitReasonIsCrash(5))
        assertFalse(ToolsLogic.exitReasonIsCrash(10))
        val advice = ToolsLogic.adaptiveShadowAdvice(
            maxConcurrent = 3, runningCount = 1,
            queued = listOf(
                Triple(1L, "a.com", 10L * 1024 * 1024),
                Triple(2L, "a.com", 0L),
                Triple(3L, "b.com", 0L),
                Triple(4L, "c.com", 0L),
            ),
            rateLimitedHosts = setOf("c.com"),
            runningHosts = emptySet(),
        )
        assertTrue(advice.admitIds.size <= 2)
        assertFalse(4L in advice.admitIds)
        val records = ToolsLogic.parseBrowserRecords(
            """[{"url":"https://e.com/a.zip"},{"url":"bad"}]""",
        ) { CoreApi.extractLinks(it) }
        assertEquals(1, records.urls.size)
        assertEquals(1, records.badRows)
        assertTrue(ToolsLogic.feedbackUrl("版本：x").contains("environment="))
        assertFalse(ToolsLogic.feedbackCopyText("env", "问题").contains("token"))
    }
}
