package com.liubai.downloader

/**
 * 设置保存读回对账（纯逻辑，可单测）：
 * 保存接口回 ok 只说明核心收到了请求，不说明字段真落进核心——
 * v0.2.21 就栽在自动镜像/全局连接上限「保存成功、核心没存」上，
 * 界面还照常显示新值，用户以为生效了。保存成功后必须 fetchSettings
 * 读回逐字段比对，不一致的字段名列出来，界面回滚到读回值并红字提示。
 *
 * 已知变形字段不比（比了只会假报警）：
 * - proxyUrl 的密码部分：核心落盘脱敏、读回靠保险柜拼回，密码可能
 *   拼不回（needsRefill）——只比剥掉密码后的地址，密码本身不比；
 * - proxyPasswordNeedsRefill：读回侧派生标记，不是提交字段；
 * - clipboardExtensions：提交是逗号串、核心存数组读回拼串，且未手动
 *   设置时核心回预置表，与提交的空串天然不等；
 * - btTrackers：提交的是手填层，读回是订阅层+手填层合并列表，
 *   天然不等（见 SettingsUi 的 A6 守卫）。
 *
 * 其余字段先按保存/读回两侧已知的归一化对齐再比（保存时 coerce 的
 * 范围、读回时空串回默认/非法值回默认、分类名与扩展名的清洗），
 * 免得归一化差异被误报成没保存。
 */
object SettingsVerifyLogic {

    /** 返回不一致字段的中文名列表；空 = 提交值与核心读回值一致。 */
    fun mismatchedFields(
        submitted: CoreApi.Settings,
        readBack: CoreApi.Settings,
    ): List<String> {
        val out = mutableListOf<String>()
        fun check(label: String, same: Boolean) {
            if (!same) out += label
        }
        check("连接上限", submitted.threads.coerceIn(1, 128) == readBack.threads)
        check("自动分类", submitted.classify == readBack.classify)
        check("剪贴板识别", submitted.clipboardWatch == readBack.clipboardWatch)
        check("下载目录", normDir(submitted.downloadDir) == normDir(readBack.downloadDir))
        check("同时下载数", submitted.maxConcurrent == readBack.maxConcurrent)
        check("限速", submitted.speedLimitKbps == readBack.speedLimitKbps)
        check(
            "代理地址",
            SecretVault.stripProxyPassword(submitted.proxyUrl.trim()) ==
                SecretVault.stripProxyPassword(readBack.proxyUrl.trim()),
        )
        check("连接超时", submitted.connectTimeoutSecs == readBack.connectTimeoutSecs)
        check("重试次数", submitted.retryCount == readBack.retryCount)
        check("完成提醒", submitted.notifyOnComplete == readBack.notifyOnComplete)
        check("分类规则", normCategories(submitted.categories) == normCategories(readBack.categories))
        check("同名文件处理", submitted.fileExists.ifEmpty { "rename" } == readBack.fileExists)
        check("浏览器标识", submitted.userAgent.ifEmpty { "smart" } == readBack.userAgent)
        check("自定义浏览器标识", submitted.userAgentCustom.trim() == readBack.userAgentCustom.trim())
        check("常驻进度通知", submitted.notifyProgress == readBack.notifyProgress)
        check("失败提醒", submitted.notifyOnError == readBack.notifyOnError)
        check("下载时保持亮屏", submitted.keepAwake == readBack.keepAwake)
        check("启动时继续下载", submitted.resumeOnStart == readBack.resumeOnStart)
        check("自动清理已完成", submitted.autoCleanDoneDays == readBack.autoCleanDoneDays)
        check("种子下载", submitted.btEnabled == readBack.btEnabled)
        check("DHT", submitted.btDht == readBack.btDht)
        check("自动做种", submitted.btSeedEnabled == readBack.btSeedEnabled)
        check("做种分享率", submitted.btSeedRatioX100 == readBack.btSeedRatioX100)
        check("做种时长", submitted.btSeedTimeMins == readBack.btSeedTimeMins)
        check("做种上传限速", submitted.btUploadLimitKbps == readBack.btUploadLimitKbps)
        check("重试间隔", submitted.retryIntervalSecs == readBack.retryIntervalSecs)
        check("跟随上次目录", submitted.followLastDir == readBack.followLastDir)
        check("静默下载", submitted.silentDownload == readBack.silentDownload)
        check("剪贴板类型选择", submitted.clipboardExtensionsSet == readBack.clipboardExtensionsSet)
        check("下载后校验哈希", submitted.hashCheck == readBack.hashCheck)
        check("仅 WiFi 下载", submitted.wifiOnly == readBack.wifiOnly)
        check(
            "低电量停止",
            submitted.lowBatteryPercent.coerceIn(0, 100) ==
                readBack.lowBatteryPercent.coerceIn(0, 100),
        )
        check("分段模式", normSegmentMode(submitted.segmentMode) == normSegmentMode(readBack.segmentMode))
        check(
            "固定分段数",
            submitted.fixedSegments.coerceIn(1, 128) == readBack.fixedSegments.coerceIn(1, 128),
        )
        check("智能连接数", submitted.threadsAuto == readBack.threadsAuto)
        check("下完自动打开", submitted.autoOpenOnComplete == readBack.autoOpenOnComplete)
        check("下完自动安装", submitted.autoInstallApk == readBack.autoInstallApk)
        check("断网自动重试", submitted.networkAutoRetry == readBack.networkAutoRetry)
        check("自动镜像", submitted.mirrorEnabled == readBack.mirrorEnabled)
        check("自定义镜像规则", submitted.mirrorRules.trim() == readBack.mirrorRules.trim())
        check("预置镜像规则", submitted.mirrorPresetEnabled == readBack.mirrorPresetEnabled)
        check(
            "全局连接上限",
            submitted.globalConnLimit.coerceIn(8, 512) == readBack.globalConnLimit.coerceIn(8, 512),
        )
        return out
    }

    private fun normDir(dir: String): String {
        val t = dir.trim()
        return if (t.length > 1) t.trimEnd('/') else t
    }

    private fun normSegmentMode(mode: String): String =
        if (mode in listOf("smart", "max", "fixed")) mode else "smart"

    /**
     * 分类归一化与 fetchSettings 读回清洗对齐：名称去空白、空名丢弃，
     * 扩展名去点转小写去空，dir 的 "null" 当空；清洗后为空 = 核心回默认表。
     */
    private fun normCategories(cats: List<CoreApi.Category>): List<CoreApi.Category> {
        val cleaned = cats.mapNotNull { c ->
            val name = c.name.trim()
            if (name.isEmpty()) return@mapNotNull null
            CoreApi.Category(
                name = name,
                extensions = c.extensions
                    .map { it.trim().trimStart('.').lowercase() }
                    .filter { it.isNotEmpty() },
                dir = c.dir.takeIf { it != "null" } ?: "",
            )
        }
        return cleaned.ifEmpty { CoreApi.defaultCategories() }
    }
}
