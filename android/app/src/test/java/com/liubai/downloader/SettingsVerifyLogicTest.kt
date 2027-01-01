package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * 设置保存读回对账单测：提交值与核心读回值逐字段比对，
 * 已知变形字段（代理密码/剪贴板扩展名/Tracker 合并列表）不假报警，
 * 真没存进核心的字段（自动镜像/全局连接上限那类）必须报出来。
 */
class SettingsVerifyLogicTest {

    @Test
    fun identicalSettingsMatch() {
        val s = CoreApi.Settings(mirrorEnabled = true, globalConnLimit = 128)
        assertTrue(SettingsVerifyLogic.mismatchedFields(s, s).isEmpty())
    }

    @Test
    fun mirrorAndGlobalConnLimitNotSavedAreReported() {
        // v0.2.21 实况：界面开了自动镜像、改了全局上限，核心读回还是默认
        val submitted = CoreApi.Settings(
            mirrorEnabled = true,
            mirrorRules = "规则|a|b",
            mirrorPresetEnabled = false,
            globalConnLimit = 256,
        )
        val readBack = CoreApi.Settings()
        assertEquals(
            listOf("自动镜像", "自定义镜像规则", "预置镜像规则", "全局连接上限"),
            SettingsVerifyLogic.mismatchedFields(submitted, readBack),
        )
    }

    @Test
    fun proxyPasswordDifferenceIgnoredButHostCompared() {
        val submitted = CoreApi.Settings(proxyUrl = "http://user:secret@127.0.0.1:7890")
        // 核心落盘脱敏、保险柜拼不回：读回没密码不算不一致
        val stripped = CoreApi.Settings(proxyUrl = "http://user@127.0.0.1:7890")
        assertTrue(SettingsVerifyLogic.mismatchedFields(submitted, stripped).isEmpty())
        // 换了代理地址没存上：要报
        val otherHost = CoreApi.Settings(proxyUrl = "http://user@127.0.0.1:1080")
        assertEquals(
            listOf("代理地址"),
            SettingsVerifyLogic.mismatchedFields(submitted, otherHost),
        )
    }

    @Test
    fun clipboardExtensionsAndTrackersIgnored() {
        // 未手动设置时核心回预置扩展名表，与提交空串天然不等
        val submitted = CoreApi.Settings(clipboardExtensions = "", btTrackers = "udp://a")
        val readBack = CoreApi.Settings(
            clipboardExtensions = "apk,zip,mp4",
            // 读回是订阅层+手填层合并列表，比提交的手填层长
            btTrackers = "udp://sub\nudp://a",
            proxyPasswordNeedsRefill = true,
        )
        assertTrue(SettingsVerifyLogic.mismatchedFields(submitted, readBack).isEmpty())
    }

    @Test
    fun coercionAndDefaultsNormalized() {
        val submitted = CoreApi.Settings(
            threads = 999, // 保存时 coerce 到 128
            lowBatteryPercent = 150,
            fixedSegments = 0,
            globalConnLimit = 9999,
            fileExists = "",
            userAgent = "",
            segmentMode = "bogus",
            downloadDir = "/storage/emulated/0/Download/",
        )
        val readBack = CoreApi.Settings(
            threads = 128,
            lowBatteryPercent = 100,
            fixedSegments = 1,
            globalConnLimit = 512,
            fileExists = "rename",
            userAgent = "smart",
            segmentMode = "smart",
            downloadDir = "/storage/emulated/0/Download",
        )
        assertTrue(SettingsVerifyLogic.mismatchedFields(submitted, readBack).isEmpty())
    }

    @Test
    fun categoriesNormalizedLikeReadBack() {
        val submitted = CoreApi.Settings(
            categories = listOf(
                CoreApi.Category(" 视频 ", listOf(".MP4", " mkv ", ""), ""),
                CoreApi.Category("", listOf("zip"), ""),
            ),
        )
        val readBack = CoreApi.Settings(
            categories = listOf(CoreApi.Category("视频", listOf("mp4", "mkv"), "")),
        )
        assertTrue(SettingsVerifyLogic.mismatchedFields(submitted, readBack).isEmpty())
        // 分类真没存上（读回还是默认表）要报
        val defaultBack = CoreApi.Settings()
        assertEquals(
            listOf("分类规则"),
            SettingsVerifyLogic.mismatchedFields(submitted, defaultBack),
        )
    }

    @Test
    fun ordinaryFieldMismatchReportedByChineseName() {
        val submitted = CoreApi.Settings(maxConcurrent = 5, wifiOnly = true, notifyOnError = false)
        val readBack = CoreApi.Settings()
        assertEquals(
            listOf("同时下载数", "失败提醒", "仅 WiFi 下载"),
            SettingsVerifyLogic.mismatchedFields(submitted, readBack),
        )
    }
}
