package com.liubai.downloader

/**
 * 备份导入预览/版本门/撤销纯逻辑（批2 P0-30 + P1-15 安卓侧）。
 * 预览与执行同源：差异在这里算，界面照此展示、照此执行，不各算一套。
 * 核心 canonical 格式统一（/api/backup/ 下）属核心侧，本文件管界面套 legacy 通道的安全层。
 */
object BackupLogic {

    /** 界面套备份当前版本；高于此 = 来自更新版本，预览警告+列忽略数，确认才导。 */
    const val KNOWN_BACKUP_VERSION = 2

    enum class Strategy { ALL, TASKS_ONLY, SMART_MERGE }

    data class Preview(
        val exportedAtMillis: Long,
        val version: Int,
        val fromNewerVersion: Boolean,
        val unknownFieldCount: Int,
        val taskTotal: Int,
        val taskNew: Int,
        val taskExistingSkip: Int,
        val taskDoneSkip: Int,
        val strippedCount: Int,
        /** 设置变更按组列：组名 -> 变更项数（只列变的）。 */
        val settingChanges: Map<String, Int>,
        val proxyNote: String?,
        val invalidDirs: List<String>,
        val inFlightWarning: Boolean,
    ) {
        fun summaryLines(): List<String> = buildList {
            if (exportedAtMillis > 0) {
                val fmt = java.text.SimpleDateFormat("yyyy-MM-dd HH:mm", java.util.Locale.getDefault())
                add("备份导出时间：${fmt.format(java.util.Date(exportedAtMillis))}")
            }
            if (fromNewerVersion) {
                add("⚠ 这份备份来自更新版本，未知设置将被忽略（约 $unknownFieldCount 项），确认后才导入")
            }
            add("任务共 $taskTotal 条：将新增 $taskNew 条，已存在跳过 $taskExistingSkip 条，已下完跳过 $taskDoneSkip 条")
            if (strippedCount > 0) {
                add("其中 $strippedCount 条链接在导出时剥除了签名令牌/私有通行证，恢复后可能下不了，需重新添加链接")
            }
            if (settingChanges.isEmpty()) add("设置没有变化")
            else add("设置将变更：" + settingChanges.entries.joinToString("、") { "${it.key} ${it.value} 项" })
            proxyNote?.let { add(it) }
            if (invalidDirs.isNotEmpty()) {
                add("这些目录在本机不存在/不可写，将回落到本机现值：${invalidDirs.joinToString("、")}")
            }
            if (inFlightWarning) add("⚠ 有任务正在下载，限速/并发/代理变更会立刻影响在途任务")
        }
    }

    /** 设置字段分组（预览按组报数）。键为 CoreApi.Settings 的逻辑字段名。 */
    val SETTING_GROUPS: Map<String, String> = mapOf(
        "downloadDir" to "目录", "categories" to "分类表", "classify" to "分类表",
        "followLastDir" to "目录",
        "proxyUrl" to "代理",
        "speedLimitKbps" to "限速并发", "maxConcurrent" to "限速并发",
        "threads" to "限速并发", "threadsAuto" to "限速并发",
        "segmentMode" to "限速并发", "fixedSegments" to "限速并发",
        "btEnabled" to "种子", "btDht" to "种子", "btSeedEnabled" to "种子",
        "btSeedRatioX100" to "种子", "btSeedTimeMins" to "种子",
        "btUploadLimitKbps" to "种子", "btTrackers" to "种子",
    )

    /** 两份设置逐字段比对，返回变更字段名集合（预览与执行共用）。 */
    fun changedSettingFields(a: CoreApi.Settings, b: CoreApi.Settings): Set<String> {
        val out = mutableSetOf<String>()
        fun <T> cmp(name: String, x: T, y: T) { if (x != y) out += name }
        cmp("threads", a.threads, b.threads)
        cmp("classify", a.classify, b.classify)
        cmp("clipboardWatch", a.clipboardWatch, b.clipboardWatch)
        cmp("downloadDir", a.downloadDir, b.downloadDir)
        cmp("maxConcurrent", a.maxConcurrent, b.maxConcurrent)
        cmp("speedLimitKbps", a.speedLimitKbps, b.speedLimitKbps)
        cmp("proxyUrl", a.proxyUrl, b.proxyUrl)
        cmp("connectTimeoutSecs", a.connectTimeoutSecs, b.connectTimeoutSecs)
        cmp("retryCount", a.retryCount, b.retryCount)
        cmp("retryIntervalSecs", a.retryIntervalSecs, b.retryIntervalSecs)
        cmp("notifyOnComplete", a.notifyOnComplete, b.notifyOnComplete)
        cmp("notifyProgress", a.notifyProgress, b.notifyProgress)
        cmp("notifyOnError", a.notifyOnError, b.notifyOnError)
        cmp("keepAwake", a.keepAwake, b.keepAwake)
        cmp("resumeOnStart", a.resumeOnStart, b.resumeOnStart)
        cmp("autoCleanDoneDays", a.autoCleanDoneDays, b.autoCleanDoneDays)
        cmp("fileExists", a.fileExists, b.fileExists)
        cmp("userAgent", a.userAgent, b.userAgent)
        cmp("userAgentCustom", a.userAgentCustom, b.userAgentCustom)
        cmp("followLastDir", a.followLastDir, b.followLastDir)
        cmp("silentDownload", a.silentDownload, b.silentDownload)
        cmp("clipboardExtensions", a.clipboardExtensions, b.clipboardExtensions)
        cmp("clipboardExtensionsSet", a.clipboardExtensionsSet, b.clipboardExtensionsSet)
        cmp("hashCheck", a.hashCheck, b.hashCheck)
        cmp("wifiOnly", a.wifiOnly, b.wifiOnly)
        cmp("lowBatteryPercent", a.lowBatteryPercent, b.lowBatteryPercent)
        cmp("btEnabled", a.btEnabled, b.btEnabled)
        cmp("btDht", a.btDht, b.btDht)
        cmp("btSeedEnabled", a.btSeedEnabled, b.btSeedEnabled)
        cmp("btSeedRatioX100", a.btSeedRatioX100, b.btSeedRatioX100)
        cmp("btSeedTimeMins", a.btSeedTimeMins, b.btSeedTimeMins)
        cmp("btUploadLimitKbps", a.btUploadLimitKbps, b.btUploadLimitKbps)
        cmp("btTrackers", a.btTrackers, b.btTrackers)
        cmp("segmentMode", a.segmentMode, b.segmentMode)
        cmp("fixedSegments", a.fixedSegments, b.fixedSegments)
        cmp("threadsAuto", a.threadsAuto, b.threadsAuto)
        cmp("autoOpenOnComplete", a.autoOpenOnComplete, b.autoOpenOnComplete)
        cmp("autoInstallApk", a.autoInstallApk, b.autoInstallApk)
        cmp("categories", a.categories, b.categories)
        cmp("networkAutoRetry", a.networkAutoRetry, b.networkAutoRetry)
        return out
    }

    fun groupChanges(changed: Set<String>): Map<String, Int> =
        changed.groupingBy { SETTING_GROUPS[it] ?: "开关" }.eachCount()

    /**
     * 三档策略落到实际设置：
     * ①全部用备份的 ②只导任务不动设置 ③智能合并（普通设置用备份，下载目录/分类目录/代理保留本机）。
     * 代理脱敏（带 *** 或空但备份原有主机）一律保留本机代理，预览明说。
     */
    fun applyStrategy(
        current: CoreApi.Settings,
        restored: CoreApi.Settings,
        strategy: Strategy,
    ): CoreApi.Settings = when (strategy) {
        Strategy.TASKS_ONLY -> current
        Strategy.ALL -> restored.copy(
            proxyUrl = if (restored.proxyUrl.contains("***") ||
                (restored.proxyUrl.isEmpty() && current.proxyUrl.isNotEmpty())
            ) current.proxyUrl else restored.proxyUrl,
        )
        Strategy.SMART_MERGE -> restored.copy(
            downloadDir = current.downloadDir,
            proxyUrl = current.proxyUrl,
            categories = restored.categories.map { c ->
                val local = current.categories.firstOrNull { it.name == c.name }
                if (local != null) c.copy(dir = local.dir) else c
            },
        )
    }

    /**
     * 导入前目录回落（与预览文案同口径）：备份里的下载目录在本机不存在/
     * 不可写时回落本机现值——旧版预览说回落、ALL 策略却照样把不存在的
     * 目录写进设置，之后下载全往坏目录走。分类目录同理逐个回落同名本机值。
     */
    fun sanitizeRestoredDirs(
        current: CoreApi.Settings,
        restored: CoreApi.Settings,
        dirUsable: (String) -> Boolean,
    ): CoreApi.Settings = restored.copy(
        downloadDir = if (restored.downloadDir.isEmpty() || dirUsable(restored.downloadDir)) {
            restored.downloadDir
        } else current.downloadDir,
        categories = restored.categories.map { c ->
            if (c.dir.isEmpty() || dirUsable(c.dir)) c
            else c.copy(dir = current.categories.firstOrNull { it.name == c.name }?.dir ?: "")
        },
    )

    fun proxyNote(current: CoreApi.Settings, restored: CoreApi.Settings?, strategy: Strategy): String? {
        if (restored == null || strategy == Strategy.TASKS_ONLY) return null
        return when {
            restored.proxyUrl.contains("***") ->
                "代理：备份里的代理密码已脱敏，保留本机代理；备份的主机/端口未导入，需手动改"
            restored.proxyUrl.isEmpty() && current.proxyUrl.isNotEmpty() ->
                if (strategy == Strategy.SMART_MERGE) "代理：保留本机代理"
                else "代理：备份里是空的，保留本机现有代理不冲掉"
            restored.proxyUrl.isNotEmpty() && restored.proxyUrl != current.proxyUrl &&
                strategy == Strategy.ALL ->
                "⚠ 代理将换成 ${SecretVault.redactProxy(restored.proxyUrl)}"
            else -> null
        }
    }

    /** 未知任务状态降级为暂停，不整表失败、不自动开下。 */
    fun normalizeState(state: String): String = when (state.lowercase()) {
        "done", "paused", "error", "queued", "scheduled" -> state.lowercase()
        "downloading", "probing" -> "paused" // 恢复后不自动开下，等用户继续
        else -> "paused"
    }

    /**
     * 撤销语义（写死）：设置/分类回导入前；导入新增任务只删记录不删文件；
     * 导入前已有任务保留当前进度不回退；快照独有任务恢复为暂停。
     * 返回 (要删记录的任务url集合, 要恢复为暂停的url集合)。
     */
    fun undoPlan(
        snapshotUrls: Set<String>,
        importedUrls: Set<String>,
        currentUrls: Set<String>,
    ): Pair<Set<String>, Set<String>> {
        val addedByImport = importedUrls - snapshotUrls
        val toDelete = addedByImport.intersect(currentUrls)
        val toRestorePaused = (snapshotUrls - currentUrls)
        return toDelete to toRestorePaused
    }
}
