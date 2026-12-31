package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * v0.2.20 更新检查闭环单测：GitHub releases 挑选（预发布/正式版、最高版本、
 * 固定包名）、digest 缺失封堵、查不到的人话报错、下载阶段判定。
 */
class UpdateFlowLogicTest {

    private val sha = "a".repeat(64)
    private val abis = listOf("arm64-v8a")

    private fun rel(
        tag: String,
        prerelease: Boolean = true,
        draft: Boolean = false,
        assets: List<ToolsLogic.ReleaseAsset> = listOf(
            ToolsLogic.ReleaseAsset(
                "liubai-downloader.apk",
                "https://github.com/6klpo/liubai-downloader/releases/download/$tag/liubai-downloader.apk",
                "sha256:$sha",
            ),
        ),
    ) = ToolsLogic.ReleaseCandidate(tag, prerelease, draft, assets)

    @Test
    fun picksNewerPrereleaseOverCurrent() {
        val sel = ToolsLogic.selectLatestUpdate(
            "0.2.20", listOf(rel("v0.2.20"), rel("v0.2.21-beta")), "beta", abis,
        )
        assertTrue(sel is ToolsLogic.UpdateSelection.Available)
        assertEquals("v0.2.21-beta", (sel as ToolsLogic.UpdateSelection.Available).tag)
        assertEquals("liubai-downloader.apk", sel.asset.name)
    }

    @Test
    fun upToDateWhenLatestNotNewer() {
        val sel = ToolsLogic.selectLatestUpdate(
            "0.2.20", listOf(rel("v0.2.20"), rel("v0.2.19")), "beta", abis,
        )
        assertEquals(ToolsLogic.UpdateSelection.UpToDate("v0.2.20"), sel)
    }

    @Test
    fun picksHighestVersionNotFirstListed() {
        // 热修复旧基线后发排在前面，不能误当最新
        val sel = ToolsLogic.selectLatestUpdate(
            "0.2.20",
            listOf(rel("v0.2.20.1"), rel("v0.2.22-beta"), rel("v0.2.21")),
            "beta", abis,
        )
        assertEquals(
            "v0.2.22-beta",
            (sel as ToolsLogic.UpdateSelection.Available).tag,
        )
    }

    @Test
    fun stableChannelSkipsPrerelease() {
        val sel = ToolsLogic.selectLatestUpdate(
            "0.2.20", listOf(rel("v0.2.21-beta"), rel("v0.2.20", prerelease = false)),
            "stable", abis,
        )
        assertEquals(ToolsLogic.UpdateSelection.UpToDate("v0.2.20"), sel)
    }

    @Test
    fun draftIgnored() {
        val sel = ToolsLogic.selectLatestUpdate(
            "0.2.20", listOf(rel("v0.2.21", draft = true), rel("v0.2.20")), "beta", abis,
        )
        assertEquals(ToolsLogic.UpdateSelection.UpToDate("v0.2.20"), sel)
    }

    @Test
    fun emptyDigestBlockedBeforeDownload() {
        val noDigest = rel(
            "v0.2.21",
            assets = listOf(
                ToolsLogic.ReleaseAsset(
                    "liubai-downloader.apk", "https://e.com/a.apk", null,
                ),
            ),
        )
        val sel = ToolsLogic.selectLatestUpdate("0.2.20", listOf(noDigest), "beta", abis)
        assertEquals(
            ToolsLogic.UpdateSelection.Blocked(
                "v0.2.21", ToolsLogic.UpdateBlockReason.NO_DIGEST,
            ),
            sel,
        )
        // 格式不对的 digest 同样封堵
        val badDigest = rel(
            "v0.2.21",
            assets = listOf(
                ToolsLogic.ReleaseAsset(
                    "liubai-downloader.apk", "https://e.com/a.apk", "md5:abc",
                ),
            ),
        )
        assertEquals(
            ToolsLogic.UpdateBlockReason.NO_DIGEST,
            (ToolsLogic.selectLatestUpdate("0.2.20", listOf(badDigest), "beta", abis)
                as ToolsLogic.UpdateSelection.Blocked).reason,
        )
    }

    @Test
    fun missingApkOrHttpUrlBlocked() {
        val noApk = rel(
            "v0.2.21",
            assets = listOf(ToolsLogic.ReleaseAsset("notes.txt", "https://e.com/n.txt", null)),
        )
        assertEquals(
            ToolsLogic.UpdateBlockReason.NO_APK_ASSET,
            (ToolsLogic.selectLatestUpdate("0.2.20", listOf(noApk), "beta", abis)
                as ToolsLogic.UpdateSelection.Blocked).reason,
        )
        val http = rel(
            "v0.2.21",
            assets = listOf(
                ToolsLogic.ReleaseAsset(
                    "liubai-downloader.apk", "http://e.com/a.apk", "sha256:$sha",
                ),
            ),
        )
        assertEquals(
            ToolsLogic.UpdateBlockReason.BAD_URL,
            (ToolsLogic.selectLatestUpdate("0.2.20", listOf(http), "beta", abis)
                as ToolsLogic.UpdateSelection.Blocked).reason,
        )
    }

    @Test
    fun noReleasesIsBlockedNotUpToDate() {
        val sel = ToolsLogic.selectLatestUpdate("0.2.20", emptyList(), "beta", abis)
        assertEquals(
            ToolsLogic.UpdateSelection.Blocked(null, ToolsLogic.UpdateBlockReason.NO_RELEASES),
            sel,
        )
    }

    @Test
    fun exactAssetNamePreferred() {
        assertEquals(
            "liubai-downloader.apk",
            ToolsLogic.selectUpdateApkAsset(
                listOf("other-arm64-v8a.apk", "liubai-downloader.apk"), abis,
            ),
        )
    }

    @Test
    fun errorMessagesHumanAndRetryable() {
        val limited = ToolsLogic.updateCheckErrorMessage(403, 300, null)
        assertTrue(limited.contains("限流"))
        assertTrue(limited.contains("5 分钟"))
        assertTrue(limited.contains("没法确认是不是最新"))
        assertTrue(limited.contains("可重试"))
        assertTrue(
            ToolsLogic.updateCheckErrorMessage(null, null, "UnknownHostException")
                .contains("连不上 GitHub"),
        )
        assertTrue(
            ToolsLogic.updateCheckErrorMessage(503, null, null).contains("服务端出错"),
        )
        // 报错文案绝不冒充已最新
        assertTrue(!limited.contains("已是最新"))
    }

    @Test
    fun taskPhaseAndProgress() {
        assertEquals(
            ToolsLogic.UpdateTaskPhase.DONE, ToolsLogic.updateTaskPhase("done"),
        )
        assertEquals(
            ToolsLogic.UpdateTaskPhase.PAUSED, ToolsLogic.updateTaskPhase("paused"),
        )
        assertEquals(
            ToolsLogic.UpdateTaskPhase.FAILED, ToolsLogic.updateTaskPhase("error"),
        )
        assertEquals(
            ToolsLogic.UpdateTaskPhase.ACTIVE, ToolsLogic.updateTaskPhase("downloading"),
        )
        assertEquals(
            ToolsLogic.UpdateTaskPhase.MISSING, ToolsLogic.updateTaskPhase(null),
        )
        assertTrue(
            ToolsLogic.updateProgressText("v0.2.21", 3L * 1024 * 1024, 6L * 1024 * 1024)
                .contains("50%"),
        )
        // 总量未知不编百分比
        assertTrue(!ToolsLogic.updateProgressText("v0.2.21", 1024, 0).contains("%"))
    }
}
