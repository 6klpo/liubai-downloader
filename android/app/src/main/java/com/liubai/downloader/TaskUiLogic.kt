package com.liubai.downloader

/**
 * 任务列表/详情/搜索/空态/MIME/错误文案纯逻辑（批7 P1-23/29/30/31/41/42/43 安卓侧）。
 */
object TaskUiLogic {

    // ---- P1-30 页签计数守恒：每个任务恰好落进一个非「全部」页签 ----
    val STATE_TABS = listOf("全部", "下载中", "定时", "已完成", "做种中", "失败", "已暂停")

    fun tabOf(state: String, seeding: Boolean, scheduledAtMillis: Long, nowMillis: Long): String = when {
        seeding -> "做种中"
        state == "scheduled" || (scheduledAtMillis > nowMillis && state != "done" && state != "error") -> "定时"
        state == "downloading" || state == "probing" || state == "queued" -> "下载中"
        state == "done" -> "已完成"
        state == "error" -> "失败"
        else -> "已暂停"
    }

    /** 多关键词 AND：空格拆词，每词命中任一字段（名称/链接/备注/标签/分类）。 */
    fun matchesQuery(query: String, fields: List<String>): Boolean {
        val terms = query.trim().split(Regex("\\s+")).filter { it.isNotEmpty() }
        if (terms.isEmpty()) return true
        return terms.all { term -> fields.any { it.contains(term, ignoreCase = true) } }
    }

    /** 自然排序键：数字段补零，file2 < file10。 */
    fun naturalKey(name: String): String =
        Regex("\\d+").replace(name.lowercase()) { it.value.padStart(12, '0') }

    /**
     * 稳定排序：大小只按 total（未知沉底）、所有档 id 二级键；
     * 方向翻转用 comparator 反转主序但 id 兜底不翻，行位不跳。
     */
    fun <T> sortedTasks(
        list: List<T>,
        mode: String,
        desc: Boolean,
        id: (T) -> Long,
        total: (T) -> Long,
        name: (T) -> String,
        queueOrder: List<Long> = emptyList(),
    ): List<T> {
        val primary: Comparator<T> = when (mode) {
            "size" -> compareBy<T> { if (total(it) > 0) 0 else 1 }
                .thenBy { total(it) }
            "name" -> compareBy { naturalKey(name(it)) }
            "queue" -> compareBy {
                val idx = queueOrder.indexOf(id(it))
                if (idx >= 0) idx else Int.MAX_VALUE
            }
            else -> compareBy { id(it) }
        }
        val directed = if (desc && mode != "queue") primary.reversed() else primary
        return list.sortedWith(directed.thenBy { id(it) })
    }

    // ---- P1-29 空态分型 ----
    enum class EmptyKind { TRUE_EMPTY, FILTER_EMPTY, SEARCH_EMPTY, CORE_STARTING, CORE_FAILED, TAB_EMPTY }

    fun emptyKind(
        coreReady: Boolean,
        coreFailed: Boolean,
        totalTasks: Int,
        shownTasks: Int,
        query: String,
        filterActive: Boolean,
    ): EmptyKind? = when {
        shownTasks > 0 -> null
        coreFailed -> EmptyKind.CORE_FAILED
        !coreReady -> EmptyKind.CORE_STARTING
        totalTasks == 0 -> EmptyKind.TRUE_EMPTY
        query.isNotBlank() -> EmptyKind.SEARCH_EMPTY
        filterActive -> EmptyKind.FILTER_EMPTY
        else -> EmptyKind.TAB_EMPTY
    }

    fun emptyText(kind: EmptyKind): Pair<String, String> = when (kind) {
        EmptyKind.TRUE_EMPTY -> "还没有下载任务" to "点右下角 + 新建下载，或复制一个下载链接试试"
        EmptyKind.FILTER_EMPTY -> "这个筛选下没有任务" to "任务还在，只是被筛选挡住了"
        EmptyKind.SEARCH_EMPTY -> "没找到" to "换个关键词，或清空搜索看全部"
        EmptyKind.CORE_STARTING -> "正在启动下载核心…" to "稍等几秒，核心起来任务就出来了"
        EmptyKind.CORE_FAILED -> "下载核心没起来" to "点重试；还不行把应用从最近任务划掉重开"
        EmptyKind.TAB_EMPTY -> "这一页是空的" to "切到「全部」能看到所有任务"
    }

    // ---- P1-31 详情现算 ----
    fun shareRatio(uploaded: Long, total: Long): Double? =
        if (total <= 0) null else uploaded.toDouble() / total

    fun hashState(expected: String?, actual: String?, hashOk: Boolean?): String = when {
        hashOk == true -> "哈希校验通过"
        hashOk == false -> "哈希不一致，文件可能坏了"
        !expected.isNullOrEmpty() && !actual.isNullOrEmpty() ->
            if (expected.equals(actual, true)) "哈希校验通过" else "哈希不一致，文件可能坏了"
        !actual.isNullOrEmpty() -> "已算哈希（下载完成时算的，无对照值）"
        !expected.isNullOrEmpty() -> "有期望哈希，下完自动校验"
        else -> "未校验"
    }

    // ---- P1-42 速度曲线记点/断点/尺度 ----
    data class SpeedPoint(val atMillis: Long, val bps: Double, val breakBefore: Boolean = false)

    class SpeedCurve(private val maxPoints: Int = 180) {
        val points = mutableListOf<SpeedPoint>()
        private var lastRecordAt = -1L
        private var zeroTailRecorded = false

        /** 1 秒一个点（距上次 ≥950ms 才记）；暂停/完成补一个 0 点收尾只补一个。 */
        fun record(bps: Double, nowMillis: Long, active: Boolean) {
            if (!active) {
                if (points.isNotEmpty() && !zeroTailRecorded) {
                    points += SpeedPoint(nowMillis, 0.0)
                    zeroTailRecorded = true
                    trim()
                }
                return
            }
            zeroTailRecorded = false
            if (lastRecordAt >= 0 && nowMillis - lastRecordAt < 950) return
            val breakBefore = lastRecordAt >= 0 && nowMillis - lastRecordAt > 2500
            points += SpeedPoint(nowMillis, bps.coerceAtLeast(0.0), breakBefore)
            lastRecordAt = nowMillis
            trim()
        }

        private fun trim() {
            while (points.size > maxPoints) points.removeAt(0)
        }

        fun clear() {
            points.clear()
            lastRecordAt = -1L
            zeroTailRecorded = false
        }
    }

    /** y 轴好看数上限：峰值+15% 余量向上取整到 1/2/5×10^n。 */
    fun niceCeil(peakBps: Double): Double {
        if (peakBps <= 0) return 1024.0
        val target = peakBps * 1.15
        var scale = 1.0
        while (scale * 10 <= target) scale *= 10
        for (m in listOf(1.0, 2.0, 5.0, 10.0)) {
            if (m * scale >= target) return m * scale
        }
        return 10 * scale
    }

    // ---- C2 ETA 平滑：EWMA + 不往回跳（v0.2.19 功课）----
    /** 速度 EWMA：首个样本直接用，之后按 alpha 混入，单点尖峰拉不动显示值。 */
    fun ewmaSpeed(prevBps: Double, sampleBps: Double, alpha: Double = 0.3): Double {
        val sample = sampleBps.coerceAtLeast(0.0)
        if (prevBps <= 0) return sample
        val a = alpha.coerceIn(0.0, 1.0)
        return (1 - a) * prevBps + a * sample
    }

    /** 由平滑速度算剩余秒；剩余为 0 给 0，速度未知给 0（界面显示 —）。 */
    fun etaFromRemaining(remainingBytes: Long, smoothedBps: Double): Long = when {
        remainingBytes <= 0 -> 0
        smoothedBps <= 0 -> 0
        else -> kotlin.math.ceil(remainingBytes / smoothedBps).toLong().coerceAtLeast(1)
    }

    /**
     * ETA 显示平滑器（一个任务/顶部汇总各一个实例）。
     * 规则：先按流逝时间自然倒数，再与原始 ETA 做 EWMA 混合；
     * 原始值单点尖峰（速度瞬时掉坑）不许把显示值往回顶——先连续
     * [riseConfirmSamples] 个样本都确认真的变慢，才允许回升，且每步
     * 最多回升 max(2 秒, 当前值 10%)，慢慢爬回去不跳变。
     * 速度变快时 EWMA 让显示值渐降，不一秒从 100 跳到 10。
     */
    class EtaSmoother(
        private val alpha: Double = 0.3,
        private val riseConfirmSamples: Int = 3,
    ) {
        private var shownSec: Double? = null
        private var lastAtMillis = -1L
        private var lastRawSec = -1L
        private var riseStreak = 0

        fun reset() {
            shownSec = null
            lastAtMillis = -1L
            lastRawSec = -1L
            riseStreak = 0
        }

        /** 返回应显示的剩余秒；非活跃或原始 ETA 未知返回 0 并重置。 */
        fun update(rawEtaSec: Long, nowMillis: Long, active: Boolean = true): Long {
            if (!active || rawEtaSec <= 0) {
                reset()
                return 0
            }
            val prev = shownSec
            if (prev == null) {
                shownSec = rawEtaSec.toDouble()
                lastAtMillis = nowMillis
                lastRawSec = rawEtaSec
                return rawEtaSec
            }
            // 同一采样重复调用（重组）不重复混合，避免越抹越偏
            if (nowMillis == lastAtMillis && rawEtaSec == lastRawSec) {
                return kotlin.math.ceil(prev).toLong().coerceAtLeast(1)
            }
            val dtSec = if (lastAtMillis >= 0) {
                ((nowMillis - lastAtMillis) / 1000.0).coerceIn(0.0, 30.0)
            } else {
                0.0
            }
            lastAtMillis = nowMillis
            lastRawSec = rawEtaSec
            val expected = (prev - dtSec).coerceAtLeast(0.0)
            val a = alpha.coerceIn(0.0, 1.0)
            val blended = (1 - a) * expected + a * rawEtaSec
            val next = if (blended <= prev) {
                riseStreak = 0
                blended
            } else {
                if (rawEtaSec > prev) riseStreak++ else riseStreak = 0
                if (riseStreak >= riseConfirmSamples) {
                    // 确认真变慢：允许回升但限步长，不一步跳回去
                    minOf(blended, prev + maxOf(2.0, prev * 0.10))
                } else {
                    expected // 尖峰先按自然倒数走，不往回跳
                }
            }
            shownSec = next
            return kotlin.math.ceil(next).toLong().coerceAtLeast(1)
        }
    }

    // ---- C3 多选：全选只选当前可见（筛选/页签外的不带进来）----
    /** 全选 = 恰好当前可见集合，之前在别的页签选的隐藏项不混进来。 */
    fun selectVisibleOnly(visibleIds: Collection<Long>): Set<Long> = visibleIds.toSet()

    fun allVisibleSelected(selected: Set<Long>, visibleIds: Collection<Long>): Boolean =
        visibleIds.isNotEmpty() && selected.containsAll(visibleIds)

    /**
     * 全选按钮开关：可见已全选时只取消可见项（隐藏项的既有选择保留）；
     * 否则选中集合恰好等于可见集合。
     */
    fun toggleSelectVisible(selected: Set<Long>, visibleIds: Collection<Long>): Set<Long> =
        if (allVisibleSelected(selected, visibleIds)) {
            selected - visibleIds.toSet()
        } else {
            selectVisibleOnly(visibleIds)
        }

    // ---- C6 状态双编码：颜色之外必须有文字标签（+ 形状区分）----
    enum class StatusKind {
        DOWNLOADING, PROBING, QUEUED, PAUSED, DONE, ERROR, SEEDING, SCHEDULED, UNKNOWN
    }

    fun statusKind(state: String, seeding: Boolean): StatusKind = when {
        seeding -> StatusKind.SEEDING
        state == "downloading" -> StatusKind.DOWNLOADING
        state == "probing" -> StatusKind.PROBING
        state == "queued" -> StatusKind.QUEUED
        state == "paused" -> StatusKind.PAUSED
        state == "done" -> StatusKind.DONE
        state == "error" -> StatusKind.ERROR
        state == "scheduled" -> StatusKind.SCHEDULED
        else -> StatusKind.UNKNOWN
    }

    fun statusLabel(kind: StatusKind): String = when (kind) {
        StatusKind.DOWNLOADING -> "下载中"
        StatusKind.PROBING -> "准备中"
        StatusKind.QUEUED -> "等待中"
        StatusKind.PAUSED -> "已暂停"
        StatusKind.DONE -> "已完成"
        StatusKind.ERROR -> "失败"
        StatusKind.SEEDING -> "做种中"
        StatusKind.SCHEDULED -> "定时等待"
        StatusKind.UNKNOWN -> "未知状态"
    }

    fun statusLabel(state: String, seeding: Boolean): String =
        statusLabel(statusKind(state, seeding))

    /**
     * 状态点形状（颜色+文字之外的第三重区分，色盲/灰度下也能分）：
     * 进行中=圆、等待类=菱形、暂停/完成=方、失败=菱形描边由界面配色区分。
     */
    fun statusShape(kind: StatusKind): String = when (kind) {
        StatusKind.DOWNLOADING, StatusKind.PROBING, StatusKind.SEEDING -> "circle"
        StatusKind.QUEUED, StatusKind.SCHEDULED, StatusKind.ERROR -> "diamond"
        StatusKind.PAUSED, StatusKind.DONE, StatusKind.UNKNOWN -> "square"
    }

    // ---- P1-41 MIME 补充表（优先于 MimeTypeMap，通知侧共用）----
    val MIME_OVERRIDES = mapOf(
        "mkv" to "video/x-matroska", "rmvb" to "video/*", "flv" to "video/*",
        "heic" to "image/heic", "heif" to "image/heif", "epub" to "application/epub+zip",
        "mobi" to "application/x-mobipocket-ebook", "7z" to "application/x-7z-compressed",
        "rar" to "application/vnd.rar", "zst" to "application/zstd",
        "torrent" to "application/x-bittorrent", "md" to "text/markdown",
        "log" to "text/plain", "srt" to "text/plain", "ass" to "text/plain",
        "flac" to "audio/flac", "opus" to "audio/opus", "iso" to "application/x-iso9660-image",
        "apk" to "application/vnd.android.package-archive",
    )

    sealed class OpenPlan {
        data class View(val mime: String) : OpenPlan()
        data class Explain(val message: String) : OpenPlan()
        object UnknownOptions : OpenPlan()
    }

    fun openPlan(extension: String, systemMime: String?): OpenPlan {
        val ext = extension.lowercase().trimStart('.')
        return when (ext) {
            "xapk", "apks", "apkm" ->
                OpenPlan.Explain("这是分包安装包，普通安装器装不了，需要分包安装器或先解压。")
            "exe", "msi", "dmg", "deb", "rpm" ->
                OpenPlan.Explain("这是电脑程序，手机装不了。文件已下好，传到电脑上用。")
            else -> {
                val mime = MIME_OVERRIDES[ext] ?: systemMime
                if (mime.isNullOrEmpty() || mime == "*/*") OpenPlan.UnknownOptions
                else OpenPlan.View(mime)
            }
        }
    }

    enum class OpenError { OUT_OF_SCOPE, NO_APP, PERMISSION, OTHER }

    fun openErrorText(error: OpenError, path: String): String = when (error) {
        OpenError.OUT_OF_SCOPE -> "文件在自定义目录，系统不让直接打开。复制路径去文件管理器找：$path"
        OpenError.NO_APP -> "没有能打开这个文件的应用。文件在：$path"
        OpenError.PERMISSION -> "没权限打开这个文件。文件在：$path"
        OpenError.OTHER -> "打不开这个文件。文件在：$path"
    }

    // ---- P1-23 错误文案（安卓显示层：状态码分档，429/503 不再说链接过期）----
    fun httpStatusText(code: Int): String = when (code) {
        401 -> "服务器要登录（401），链接可能需要账号或已失效，重新复制链接试试"
        403 -> "服务器拒绝了（403），链接可能过期或需要登录，重新复制链接试试"
        404 -> "文件不存在（404），链接可能已失效"
        408 -> "服务器等太久没响应（408），稍后重试"
        410 -> "文件已被删除（410），链接失效了"
        416 -> "续传位置对不上（416），文件可能已变化"
        429 -> "请求太频繁被限流（429），等一会儿自动继续，别反复点"
        503 -> "服务器忙（503），稍后自动重试"
        in 500..599 -> "服务器出错（$code），稍后自动重试"
        else -> "下载失败（HTTP $code）"
    }

    fun certErrorText(raw: String): String? {
        val lower = raw.lowercase()
        return when {
            "certificate expired" in lower || "notafter" in lower ->
                "证书已过期：先看手机时间对不对，时间没错就是网站证书过期了"
            "unknownissuer" in lower || "unable to find valid certification" in lower ->
                "证书不被信任（自签或被魔法解密重签）：这是安全拦截，不提供跳过按钮，换网络或关魔法试试"
            "hostname" in lower && ("verif" in lower || "mismatch" in lower) ->
                "证书域名对不上，链接可能被劫持或填错了，不继续下"
            "ssl" in lower || "tls" in lower || "handshake" in lower ->
                "加密连接失败，可能被网络拦了（SNI 重置），换网络或开关魔法试试"
            else -> null
        }
    }

    /** 假成功改报没确认成功：解析异常不当成功。 */
    fun confirmText(ok: Boolean?, what: String): String = when (ok) {
        true -> "$what 已生效"
        false -> "$what 没生效"
        null -> "$what 没确认成功，重新打开页面看一眼"
    }

    // ---- P1-43 统计现存聚合（口径标清：现存记录不是累计）----
    data class ExistingStats(
        val taskCount: Int,
        val doneCount: Int,
        val doneBytes: Long,
        val byCategory: Map<String, Int>,
        val byKind: Map<String, Int>,
        val successRate: Double?,
        val todayDone: Int,
        val last7Done: Int,
        val last30Done: Int,
    )

    fun existingStats(
        tasks: List<CoreApi.Task>,
        nowMillis: Long,
    ): ExistingStats {
        val done = tasks.filter { it.state == "done" }
        val error = tasks.count { it.state == "error" }
        val sample = done.size + error
        fun doneSince(days: Long): Int =
            done.count { it.finishedAt > 0 && nowMillis - it.finishedAt <= days * 24 * 3600_000L }
        return ExistingStats(
            taskCount = tasks.size,
            doneCount = done.size,
            doneBytes = done.filter { it.total > 0 }.sumOf { it.total },
            byCategory = tasks.groupingBy { it.category }.eachCount(),
            byKind = tasks.groupingBy { it.kind }.eachCount(),
            successRate = if (sample >= 5) done.size.toDouble() / sample else null,
            todayDone = doneSince(1),
            last7Done = doneSince(7),
            last30Done = doneSince(30),
        )
    }

    // ---- P1-21 清理门禁 ----
    fun autoCleanEligible(
        state: String,
        seeding: Boolean,
        hashOk: Boolean?,
        terminalAtMillis: Long,
        keepDays: Long,
        nowMillis: Long,
    ): Boolean {
        if (keepDays <= 0) return false
        if (state != "done" && state != "error") return false
        if (seeding) return false
        if (hashOk == false) return false // 哈希不一致不自动清
        if (terminalAtMillis <= 0) return false // 老记录首次起算，不立刻清
        val clamped = minOf(terminalAtMillis, nowMillis)
        return nowMillis - clamped >= keepDays * 24 * 3600_000L
    }

    /** 条数上限挤最旧：只挤 Done+Error，做种豁免。返回应清的 id。 */
    fun trimToLimit(
        tasks: List<CoreApi.Task>,
        limit: Int,
    ): List<Long> {
        if (limit <= 0) return emptyList()
        val terminal = tasks.filter { (it.state == "done" || it.state == "error") && !it.seeding }
            .sortedBy { if (it.finishedAt > 0) it.finishedAt else it.id }
        val excess = tasks.size - limit
        if (excess <= 0) return emptyList()
        return terminal.take(excess).map { it.id }
    }

    // ---- P1-44 备注/标签规范化 ----
    data class NoteTags(val note: String, val tags: List<String>)

    /** 超限报错不静默截断：返回错误文案，null = 合法。 */
    fun noteTagsError(note: String, tags: List<String>): String? = when {
        note.trim().length > 500 -> "备注最多 500 字，现在 ${note.trim().length} 字"
        tags.size > 10 -> "标签最多 10 个"
        tags.any { it.trim().length > 20 } -> "每个标签最多 20 字"
        tags.any { it.contains(',') || it.contains('\n') } -> "标签里不能带逗号和换行"
        else -> null
    }

    fun normalizeNoteTags(note: String, tags: List<String>): NoteTags {
        val cleanNote = note.filter { it == '\n' || !it.isISOControl() }.trim()
        val seen = mutableSetOf<String>()
        val cleanTags = tags.map { it.trim() }.filter { it.isNotEmpty() }
            .filter { seen.add(it.lowercase()) }
        return NoteTags(cleanNote, cleanTags)
    }
}

/** 设置搜索静态索引（批7 P1-45）：单项索引，标题>别名>关键词打分，多词 AND。 */
object SettingsSearchIndex {
    data class Entry(
        val id: String,
        val page: String,
        val title: String,
        val keywords: String,
        val aliases: String = "",
        val pinyin: String = "",
    )

    val entries: List<Entry> = listOf(
        Entry("appearance.theme", "appearance", "深色模式", "主题 跟随系统 浅色 深色", "夜间模式", "shense ys"),
        Entry("appearance.pack", "appearance", "主题包", "配色 主题色 颜色", "", "zhutibao"),
        Entry("appearance.font", "appearance", "字体大小", "字号 缩放 界面大小", "", "ziti zihao"),
        Entry("appearance.background", "appearance", "背景", "壁纸 背景图 背景视频", "", "beijing bizhi"),
        Entry("appearance.density", "appearance", "列表密度", "紧凑 舒适", "", "midu"),
        Entry("clipboard.watch", "clipboard", "剪贴板识别", "复制链接 自动提示 监听", "", "jiantieban"),
        Entry("clipboard.exts", "clipboard", "只提示这些类型", "扩展名 类型范围", "", "leixing"),
        Entry("clipboard.silent", "clipboard", "静默下载", "复制直接下 不弹窗", "", "jingmo"),
        Entry("download.segments", "download", "分段模式", "智能分段 极速 固定段数 线程", "连接数", "fenduan xiancheng"),
        Entry("download.concurrent", "download", "同时下载个数", "并发 任务数", "", "bingfa"),
        Entry("download.speedlimit", "download", "全局限速", "限速 速度上限 流量", "", "xiansu"),
        Entry("download.retry", "download", "失败重试", "重试次数 间隔 超时", "", "chongshi"),
        Entry("download.exists", "download", "同名文件处理", "覆盖 跳过 改名", "", "tongming fugai"),
        Entry("download.ua", "download", "浏览器标识 UA", "User-Agent 智能选择", "", "ua"),
        Entry("download.hash", "download", "哈希校验", "SHA256 校验 完整性", "", "haxi jiaoyan"),
        Entry("classify.enable", "classify", "自动分类", "按类型分文件夹 分类开关", "", "fenlei"),
        Entry("classify.table", "classify", "分类表", "分类目录 扩展名 文件夹", "", "fenleibiao"),
        Entry("storage.dir", "storage", "保存目录", "下载目录 文件夹 路径 存储", "下载位置", "mulu wenjianjia"),
        Entry("storage.follow", "storage", "跟随上次目录", "上次保存位置", "", "gensui"),
        Entry("network.proxy", "network", "代理", "proxy socks http 魔法 本机端口", "梯子", "daili mofa"),
        Entry("network.proxytest", "network", "测试代理连接", "验代理 通不通", "", "ceshi daili"),
        Entry("network.timeout", "network", "连接超时", "超时秒数", "", "chaoshi"),
        Entry("torrent.enable", "torrent", "启用种子/磁力", "BT 开关", "种子开关", "zhongzi cili"),
        Entry("torrent.dht", "torrent", "DHT 找人", "无 Tracker 找源", "", "dht"),
        Entry("torrent.seed", "torrent", "做种", "分享率 做种时长 上传限速", "", "zuozhong fenxianglv"),
        Entry("torrent.trackers", "torrent", "Tracker 列表", "tracker 更新 订阅", "", "tracker"),
        Entry("system.notify", "system", "通知", "完成提醒 失败提醒 常驻进度 提示音 震动", "提醒", "tongzhi zhendong shengyin"),
        Entry("system.wifionly", "system", "仅 WiFi 下载", "计费网络 移动数据 流量", "", "wifi liuliang"),
        Entry("system.battery", "system", "低电量暂停", "电量 电池 省电", "", "dianliang dianchi"),
        Entry("system.keepawake", "system", "锁屏保活", "唤醒锁 电池优化 后台", "保活", "baohuo suoping"),
        Entry("system.resume", "system", "启动自动继续", "重启继续 恢复下载", "", "zidong jixu"),
        Entry("system.autoclean", "system", "已完成记录保留", "自动清理记录 天数", "", "qingli jilu"),
        Entry("system.autoopen", "system", "下完自动打开", "自动安装 APK", "", "zidong dakai anzhuang"),
        Entry("system.hidesource", "system", "隐藏任务来源", "隐藏链接 隐私显示", "", "yincang laiyuan"),
        Entry("privacy.remotelog", "privacy", "远程日志", "日志上传 脱敏 改进下载", "", "yuancheng rizhi"),
        Entry("privacy.policy", "privacy", "隐私政策", "隐私 同意门", "", "yinsi"),
        Entry("privacy.applock", "privacy", "应用锁", "PIN 密码 锁定 生物识别", "", "yingyongsou mima"),
        Entry("backup.export", "backup", "导出备份", "备份 JSON 换机", "", "beifen daochu"),
        Entry("backup.import", "backup", "恢复备份", "导入 恢复 预览 撤销", "", "huifu daoru"),
        Entry("backup.clear", "backup", "清理记录", "清已完成 清失败 半成品", "", "qingli"),
        Entry("tools.hash", "tools", "文件校验工具", "算哈希 MD5 SHA256 比对", "", "jiaoyan gongju"),
        Entry("tools.log", "tools", "运行日志", "日志查看 导出日志 崩溃记录", "", "rizhi chakan"),
        Entry("tools.stats", "tools", "统计", "流量 下载量 域名", "", "tongji liuliang"),
        Entry("tools.cleanup", "tools", "存储占用与清理", "占用 释放 空间 背景残留", "", "zhanyong qingli kongjian"),
        Entry("tools.feedback", "tools", "反馈问题", "提 Issue 报告问题", "", "fankui"),
        Entry("about.version", "about", "版本与更新", "检查更新 版本号", "", "banben gengxin"),
        Entry("about.license", "about", "开源许可证", "AGPL 许可证 第三方", "", "xukezheng"),
    )

    fun search(query: String): List<Entry> {
        val terms = query.trim().lowercase().split(Regex("\\s+")).filter { it.isNotEmpty() }
        if (terms.isEmpty()) return emptyList()
        return entries.mapNotNull { entry ->
            var score = 0
            for (term in terms) {
                val s = when {
                    entry.title.lowercase().contains(term) -> 100
                    entry.aliases.lowercase().contains(term) -> 60
                    entry.keywords.lowercase().contains(term) -> 40
                    entry.pinyin.lowercase().split(' ').any { it.startsWith(term) } -> 30
                    else -> return@mapNotNull null
                }
                score += s
            }
            entry to score
        }.sortedByDescending { it.second }.map { it.first }
    }
}
