package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** 批E 生态内容单测：LFS 指针 / 分卷预检 / HLS 解析 / APK 验真 / webhook 脱敏。 */
class EcologyLogicTest {

    // ---- E2 Git LFS ----
    @Test
    fun lfsPointerParsed() {
        val oid = "a".repeat(64)
        val text = "version https://git-lfs.github.com/spec/v1\noid sha256:$oid\nsize 123456789\n"
        val p = EcologyLogic.parseLfsPointer(text)
        assertNotNull(p)
        assertEquals(oid, p!!.oidSha256)
        assertEquals(123456789L, p.sizeBytes)
        assertTrue(EcologyLogic.lfsWarning(p).contains("不是真文件"))
    }

    @Test
    fun lfsPointerToleratesBomAndCrlf() {
        val text = "\uFEFFversion https://git-lfs.github.com/spec/v1\r\nsize 42\r\n"
        val p = EcologyLogic.parseLfsPointer(text)
        assertNotNull(p)
        assertEquals(42L, p!!.sizeBytes)
        assertNull(p.oidSha256)
    }

    @Test
    fun lfsRejectsLookalikes() {
        assertNull(EcologyLogic.parseLfsPointer("version https://git-lfs.github.com/spec/v1evil\nsize 1"))
        assertNull(EcologyLogic.parseLfsPointer("hello\nversion https://git-lfs.github.com/spec/v1"))
        assertNull(EcologyLogic.parseLfsPointer(""))
        assertFalse(EcologyLogic.isLfsPointer("just a readme"))
    }

    // ---- E4 分卷 ----
    @Test
    fun volumeNamingFamilies() {
        assertEquals(1, EcologyLogic.parseVolume("movie.part1.rar")!!.index)
        assertEquals(2, EcologyLogic.parseVolume("movie.part02.rar")!!.index)
        assertEquals("zip", EcologyLogic.parseVolume("movie.zip.001")!!.family)
        assertEquals(3, EcologyLogic.parseVolume("movie.7z.003")!!.index)
        assertEquals("", EcologyLogic.parseVolume("movie.002")!!.family)
        assertEquals("z", EcologyLogic.parseVolume("movie.z01")!!.family)
        assertEquals(0, EcologyLogic.parseVolume("movie.r00")!!.index)
        assertNull(EcologyLogic.parseVolume("movie.mkv"))
        assertNull(EcologyLogic.parseVolume("app.v1.2.3.apk"))
        assertNull(EcologyLogic.parseVolume("backup.2024"))
        assertNull(EcologyLogic.parseVolume("movie.000"))
    }

    @Test
    fun volumeMissingAndGrouping() {
        val groups = EcologyLogic.groupVolumes(
            listOf("Movie.zip.001", "movie.zip.003", "other.part1.rar", "other.part2.rar", "readme.txt"),
        )
        assertEquals(2, groups.size)
        val movie = groups.first { it.baseName.equals("movie", true) }
        assertEquals(listOf(2), movie.missing)
        assertFalse(movie.noGapSeen)
        assertTrue(movie.summary().contains("缺第 2 卷"))
        val other = groups.first { it.baseName == "other" }
        assertTrue(other.missing.isEmpty())
        assertTrue(other.noGapSeen)
    }

    @Test
    fun volumeDuplicatesAndFamiliesNotMixed() {
        val groups = EcologyLogic.groupVolumes(
            listOf("a.zip.001", "A.zip.001", "a.002"),
        )
        assertEquals(2, groups.size)
        val zipGroup = groups.first { it.family == "zip" }
        assertEquals(listOf(1), zipGroup.duplicateIndices)
        assertFalse(zipGroup.noGapSeen)
    }

    @Test
    fun volumeRarOldStyleGapFromZero() {
        val groups = EcologyLogic.groupVolumes(listOf("old.r01", "old.r02"))
        assertEquals(listOf(0), groups.single().missing)
        assertTrue(groups.single().summary().contains("首卷"))
    }

    // ---- E1 HLS ----
    @Test
    fun hlsMasterPlaylist() {
        val text = """
            #EXTM3U
            #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,CODECS="avc1.4d401f,mp4a.40.2"
            low/index.m3u8
            #EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720
            https://cdn.example.com/hi.m3u8?token=secret
        """.trimIndent()
        val p = EcologyLogic.parseHls(text, "https://example.com/live/master.m3u8")
        assertEquals(EcologyLogic.HlsKind.MASTER, p.kind)
        assertEquals(2, p.variants.size)
        assertEquals("https://example.com/live/low/index.m3u8", p.variants[0].uri)
        assertEquals("avc1.4d401f,mp4a.40.2", p.variants[0].codecs)
        assertEquals(0, p.segmentCount)
        assertTrue(EcologyLogic.hlsNotice(p).contains("不能直接下载"))
    }

    @Test
    fun hlsMediaPlaylistCountsAndLive() {
        val text = """
            #EXTM3U
            #EXT-X-TARGETDURATION:10
            #EXT-X-KEY:METHOD=AES-128,URI="key.bin"
            #EXTINF:9.5,
            seg1.ts
            #EXTINF:10.0,
            ../seg2.ts
        """.trimIndent()
        val p = EcologyLogic.parseHls(text, "https://example.com/a/b/list.m3u8")
        assertEquals(EcologyLogic.HlsKind.MEDIA, p.kind)
        assertEquals(2, p.segmentCount)
        assertEquals(19.5, p.totalDurationSec, 0.001)
        assertEquals(10, p.targetDurationSec)
        assertTrue(p.isLive)
        assertTrue(p.encrypted)
        assertEquals("https://example.com/a/seg2.ts", p.sampleUris[1])
    }

    @Test
    fun hlsVodAndUnknown() {
        val vod = "#EXTM3U\n#EXTINF:5,\na.ts\n#EXT-X-ENDLIST\n"
        assertFalse(EcologyLogic.parseHls(vod).isLive)
        assertEquals(EcologyLogic.HlsKind.UNKNOWN, EcologyLogic.parseHls("not a playlist").kind)
        assertFalse(EcologyLogic.parseHls("not a playlist").validHeader)
    }

    @Test
    fun hlsUrlDetection() {
        assertTrue(EcologyLogic.looksLikeHls("https://x.com/a/b.m3u8?token=1"))
        assertTrue(EcologyLogic.looksLikeHls("https://x.com/play", "application/vnd.apple.mpegurl"))
        assertFalse(EcologyLogic.looksLikeHls("https://x.com/movie.mp4"))
        assertFalse(EcologyLogic.looksLikeHls("https://x.com/m3u8-guide.html"))
    }

    @Test
    fun resolveUriForms() {
        assertEquals("https://a.com/x.ts", EcologyLogic.resolveUri("https://a.com/d/l.m3u8", "/x.ts"))
        assertEquals("https://cdn.com/x.ts", EcologyLogic.resolveUri("https://a.com/l.m3u8", "//cdn.com/x.ts"))
        assertEquals(
            "https://a.com/d/x.ts?k=1",
            EcologyLogic.resolveUri("https://a.com/d/l.m3u8", "x.ts?k=1"),
        )
        assertEquals("rel.ts", EcologyLogic.resolveUri(null, "rel.ts"))
    }

    // ---- E3 APK ----
    private fun apk(
        pkg: String? = "com.example.app",
        versionCode: Long? = 20,
        sha: String? = "b".repeat(64),
        signer: String? = "c".repeat(64),
    ) = EcologyLogic.ApkInfo(
        fileName = "app-v2.0.apk", sizeBytes = 1024, packageName = pkg,
        versionName = "2.0", versionCode = versionCode, sha256 = sha, signerSha256 = signer,
    )

    @Test
    fun apkFileNameGuess() {
        assertEquals("0.2.19", EcologyLogic.parseApkFileName("BlankDown-v0.2.19-beta.apk").versionGuess)
        assertEquals("app", EcologyLogic.parseApkFileName("app_1.2.3.apk").baseName)
        assertNull(EcologyLogic.parseApkFileName("app.apk").versionGuess)
        assertTrue(EcologyLogic.isApkFileName("x.APK"))
        assertFalse(EcologyLogic.isApkFileName("x.apk.zip"))
    }

    @Test
    fun apkCheckVerdicts() {
        assertEquals(EcologyLogic.ApkVerdict.BAD, EcologyLogic.apkCheck(apk(pkg = null)).verdict)
        assertEquals(
            EcologyLogic.ApkVerdict.BAD,
            EcologyLogic.apkCheck(apk(), expectedPackage = "com.other").verdict,
        )
        assertEquals(
            EcologyLogic.ApkVerdict.BAD,
            EcologyLogic.apkCheck(apk(), expectedSha256 = "d".repeat(64)).verdict,
        )
        // 期望哈希带冒号大写也认
        val colonSha = "B".repeat(64).chunked(2).joinToString(":")
        assertEquals(
            EcologyLogic.ApkVerdict.OK,
            EcologyLogic.apkCheck(apk(), expectedSha256 = colonSha).verdict,
        )
        assertEquals(
            EcologyLogic.ApkVerdict.BAD,
            EcologyLogic.apkCheck(apk(), installedSignerSha256 = "e".repeat(64)).verdict,
        )
        assertEquals(
            EcologyLogic.ApkVerdict.WARN,
            EcologyLogic.apkCheck(apk(signer = null)).verdict,
        )
        assertEquals(
            EcologyLogic.ApkVerdict.WARN,
            EcologyLogic.apkCheck(apk(), installedVersionCode = 30).verdict,
        )
        assertEquals(
            EcologyLogic.ApkVerdict.OK,
            EcologyLogic.apkCheck(
                apk(), installedVersionCode = 10,
                installedSignerSha256 = "c".repeat(64),
            ).verdict,
        )
    }

    @Test
    fun apkCardAndVersionCompare() {
        val lines = EcologyLogic.apkCardLines(apk(), "1 KB")
        assertTrue(lines.any { it.contains("com.example.app") })
        assertTrue(lines.any { it.contains("签名摘要") })
        assertTrue(EcologyLogic.compareVersionNames("1.10", "1.9") > 0)
        assertEquals(0, EcologyLogic.compareVersionNames("v1.2", "1.2.0"))
        assertEquals("未读到", EcologyLogic.shortDigest(null))
    }

    // ---- E5 webhook ----
    @Test
    fun webhookPayloadSanitized() {
        val payload = EcologyLogic.webhookPayload(
            event = "download_completed",
            taskUrl = "https://user:pass@cdn.example.com/files/secret-name.zip?token=abc123",
            sizeBytes = 2048, elapsedSec = 12, success = true,
            fileName = "secret-name.zip", includeFileName = false,
            finishedAtMillis = 1700000000000,
        )
        assertTrue(payload.contains("\"host\":\"cdn.example.com\""))
        assertTrue(payload.contains("\"event\":\"download_completed\""))
        assertFalse(payload.contains("secret-name"))
        assertFalse(payload.contains("token"))
        assertFalse(payload.contains("user"))
        assertFalse(payload.contains("file_name"))
    }

    @Test
    fun webhookPayloadOptionalFileNameAndMagnet() {
        val payload = EcologyLogic.webhookPayload(
            event = "download_failed", taskUrl = "magnet:?xt=urn:btih:ABC&dn=secret",
            sizeBytes = -5, elapsedSec = 0, success = false,
            fileName = "a\"b.zip", includeFileName = true,
        )
        assertTrue(payload.contains("\"host\":\"magnet\""))
        assertTrue(payload.contains("\"size_bytes\":0"))
        assertTrue(payload.contains("a\\\"b.zip"))
        assertFalse(payload.contains("btih"))
    }

    @Test
    fun webhookUrlValidation() {
        assertNull(EcologyLogic.webhookUrlError("https://hooks.example.com/notify"))
        assertNotNull(EcologyLogic.webhookUrlError(""))
        assertNotNull(EcologyLogic.webhookUrlError("ftp://example.com/x"))
        assertNotNull(EcologyLogic.webhookUrlError("https://"))
        assertEquals("unknown", EcologyLogic.hostOf("not a url"))
    }
}
