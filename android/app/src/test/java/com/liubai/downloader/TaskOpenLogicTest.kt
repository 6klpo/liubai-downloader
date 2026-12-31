package com.liubai.downloader

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** v0.2.20：任务列表「打开」不能绕过自家更新包验包；普通文件照常打开。 */
class TaskOpenLogicTest {

    private val own = "com.liubai.downloader"

    @Test
    fun selfPackageApkNeedsVerify() {
        assertTrue(TaskOpenLogic.needsUpdateVerify("apk", own, own, null))
        assertTrue(TaskOpenLogic.needsUpdateVerify("APK", own, own, "https://example.com/x.apk"))
    }

    @Test
    fun ownReleaseUrlNeedsVerifyEvenIfPackageDiffers() {
        // 本仓库发布直链下下来的包被换包名（篡改）也要拦下验，不能直装
        assertTrue(
            TaskOpenLogic.needsUpdateVerify(
                "apk", "com.evil.fake", own,
                "https://github.com/6klpo/liubai-downloader/releases/download/v0.2.20-beta/liubai-downloader.apk",
            ),
        )
        assertTrue(
            TaskOpenLogic.isOwnReleaseUrl(
                "https://github.com/6klpo/liubai-downloader/releases/download/v1/a.apk?x=1",
            ),
        )
    }

    @Test
    fun ordinaryApkAndFilesOpenNormally() {
        assertFalse(TaskOpenLogic.needsUpdateVerify("apk", "com.other.app", own, "https://example.com/a.apk"))
        assertFalse(TaskOpenLogic.needsUpdateVerify("apk", null, own, null))
        assertFalse(TaskOpenLogic.needsUpdateVerify("zip", own, own, null))
        assertFalse(TaskOpenLogic.needsUpdateVerify("mp4", null, own, null))
        assertFalse(TaskOpenLogic.isOwnReleaseUrl("https://github.com/other/repo/releases/download/v1/a.apk"))
        assertFalse(TaskOpenLogic.isOwnReleaseUrl(null))
    }
}
