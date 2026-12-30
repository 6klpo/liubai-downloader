package com.liubai.downloader

/**
 * 守护/网络/通知/权限纯判定（批5 P0-15/16/25、P1-1/9/27/28 + 批6 P1-11/48）。
 * 系统调用在 DownloadService/MainActivity，这里只吃快照出结论，可单测。
 */
object GuardNetworkLogic {

    // ---- P0-16 仅 WiFi 口径：看默认网络是否计费+真能通网，不看传输类型 ----
    enum class NetVerdict { OK, METERED_PAUSE, OFFLINE_WAIT }

    data class NetCaps(
        val hasInternet: Boolean,
        val validated: Boolean,
        val notMetered: Boolean,
        val captivePortal: Boolean = false,
        val isVpn: Boolean = false,
        val hasWifiOrEthernet: Boolean = false,
    )

    /**
     * 计费口径判定（拍板推荐项）：无外网 WiFi+移动数据时默认网络是计费的，暂停；
     * 计费热点暂停；不限量移动数据系统报不计费则放行（开关小字写明计费口径）。
     * 无网与计费分开：恢复条件不同。caps 为空（读不到）按无网等待，不误放行烧流量。
     */
    fun netVerdict(caps: NetCaps?): NetVerdict = when {
        caps == null || !caps.hasInternet -> NetVerdict.OFFLINE_WAIT
        caps.captivePortal -> NetVerdict.OFFLINE_WAIT
        !caps.validated -> NetVerdict.OFFLINE_WAIT
        !caps.notMetered -> NetVerdict.METERED_PAUSE
        else -> NetVerdict.OK
    }

    /** 恢复防抖：切到计费立刻暂停，恢复要稳定 2.5 秒才继续，防抖动反复启停。 */
    class GuardDebounce(private val recoverDelayMs: Long = 2500L) {
        private var okSince: Long = -1L
        var paused: Boolean = false
            private set

        /** 返回当前是否应暂停。 */
        fun update(verdict: NetVerdict, nowMillis: Long): Boolean {
            if (verdict != NetVerdict.OK) {
                paused = true
                okSince = -1L
                return true
            }
            if (!paused) return false
            if (okSince < 0) okSince = nowMillis
            if (nowMillis - okSince >= recoverDelayMs) {
                paused = false
                okSince = -1L
                return false
            }
            return true
        }
    }

    // ---- P0-15 做种守护：名单分下载/做种两类 ----
    enum class GuardKind { DOWNLOAD, SEEDING }

    fun guardKindOf(state: String, seeding: Boolean): GuardKind? = when {
        state == "downloading" || state == "probing" || state == "queued" -> GuardKind.DOWNLOAD
        seeding -> GuardKind.SEEDING
        else -> null
    }

    /** keepAlive：下载/做种/守护等待/定时临近任一成立就保活；只有做种也保活。 */
    fun keepAlive(
        activeDownload: Boolean,
        activeSeeding: Boolean,
        guardWaiting: Boolean,
        scheduledSoon: Boolean,
    ): Boolean = activeDownload || activeSeeding || guardWaiting || scheduledSoon

    // ---- 批A P0-15 计费网络默认暂停做种（独立于「仅 WiFi」开关）----
    /**
     * 做种是否被计费网络挡住：默认口径=计费就停做种，不等用户开仅 WiFi。
     * debouncePaused 含恢复防抖期（切回不计费后稳定 2.5 秒才放行）；
     * lastBadVerdict 区分计费与无网——无网时做种本就没流量，不暂停、
     * 也不挡守护恢复。手动继续过的任务走 override 名单，不被覆盖。
     */
    fun seedMeteredBlocked(debouncePaused: Boolean, lastBadVerdict: NetVerdict?): Boolean =
        debouncePaused && lastBadVerdict == NetVerdict.METERED_PAUSE

    /**
     * 计费做种阻断的状态推进（自测分工2）：计费出现即阻断；之后转无网
     * （断 WiFi 还没切上移动数据）不解除——旧口径无网就恢复做种，移动
     * 数据一接上先烧一轮才再暂停。只在网络回到不计费且防抖期满才解除。
     * 从未计费过时无网不阻断（prev=false 保持 false）。
     */
    fun seedBlockedNext(prevBlocked: Boolean, verdict: NetVerdict, debouncePaused: Boolean): Boolean =
        when {
            verdict == NetVerdict.METERED_PAUSE -> true
            verdict == NetVerdict.OK && !debouncePaused -> false
            else -> prevBlocked
        }

    data class GuardTaskSnap(val id: Long, val state: String, val seeding: Boolean, val active: Boolean)
    data class GuardPlan(
        val pauseIds: List<Long>,
        val resumeIds: List<Long>,
        val clearOverrides: Boolean,
    )

    /**
     * 守护一轮计划（纯判定）：downloadBlocked（仅WiFi/低电量）停下载+做种；
     * 只有 seedBlocked（计费默认口径）时只停做种、下载照常，且不恢复
     * 守护名单里的已完成任务（那是被停的做种，恢复了又烧流量）；
     * 两者都不挡才全恢复并清手动接管标记。已在名单里的不重复 pause。
     */
    fun guardPlan(
        tasks: List<GuardTaskSnap>,
        guardPaused: Set<Long>,
        overrides: Set<Long>,
        downloadBlocked: Boolean,
        seedBlocked: Boolean,
    ): GuardPlan {
        val pauseIds = tasks.filter { t ->
            t.id !in overrides && t.id !in guardPaused &&
                if (downloadBlocked) (t.active || t.seeding) else (seedBlocked && t.seeding)
        }.map { it.id }
        val resumeIds = if (downloadBlocked) emptyList() else tasks.filter { t ->
            t.id in guardPaused && (t.state == "paused" || t.state == "done") &&
                !(seedBlocked && t.state == "done")
        }.map { it.id }
        return GuardPlan(pauseIds, resumeIds, clearOverrides = !downloadBlocked && !seedBlocked)
    }

    // ---- P1-28 低电量迟滞：暂停阈值 T，恢复 T+5 或充电，防阈值附近抖动 ----
    class LowBatteryGuard {
        var paused: Boolean = false
            private set

        /** threshold<=0 = 关闭（真关闭）。pct<0 读不到不暂停。插电未充电不恢复（电量不涨）。 */
        fun update(pct: Int, charging: Boolean, threshold: Int): Boolean {
            if (threshold <= 0) {
                paused = false
                return false
            }
            if (charging) {
                paused = false
                return false
            }
            if (pct < 0) return paused
            paused = if (paused) pct < threshold + 5 else pct <= threshold
            return paused
        }
    }

    /** 唤醒锁判定：活跃且字节在增长才持锁；长时间零增长（排队/无源）放锁靠周期唤醒。 */
    fun shouldHoldWakeLock(
        hasActive: Boolean,
        lastGrowthAtMillis: Long,
        nowMillis: Long,
        zeroGrowthGraceMs: Long = 10 * 60_000L,
    ): Boolean {
        if (!hasActive) return false
        if (lastGrowthAtMillis <= 0) return true
        return nowMillis - lastGrowthAtMillis < zeroGrowthGraceMs
    }

    // ---- P1-1 通知自检分级 ----
    enum class NotifyHealth {
        OK, APP_DISABLED, PROGRESS_CHANNEL_OFF, PROGRESS_CHANNEL_FOLDED,
        EVENT_CHANNEL_OFF, EVENT_CHANNEL_FOLDED,
    }

    /** importance: NONE=0 MIN=1 LOW=2 DEFAULT=3 HIGH=4；null=渠道未建不误报。 */
    fun notifyHealth(
        appEnabled: Boolean,
        progressImportance: Int?,
        eventImportance: Int?,
    ): NotifyHealth = when {
        !appEnabled -> NotifyHealth.APP_DISABLED
        progressImportance != null && progressImportance <= 0 -> NotifyHealth.PROGRESS_CHANNEL_OFF
        progressImportance != null && progressImportance <= 2 -> NotifyHealth.PROGRESS_CHANNEL_FOLDED
        eventImportance != null && eventImportance <= 0 -> NotifyHealth.EVENT_CHANNEL_OFF
        eventImportance != null && eventImportance <= 2 -> NotifyHealth.EVENT_CHANNEL_FOLDED
        else -> NotifyHealth.OK
    }

    fun notifyHealthText(health: NotifyHealth): String = when (health) {
        NotifyHealth.OK -> "通知正常"
        NotifyHealth.APP_DISABLED -> "应用通知被系统关了，下载照常但通知栏看不到进度"
        NotifyHealth.PROGRESS_CHANNEL_OFF -> "「下载进度」渠道被关了，常驻通知发不出来"
        NotifyHealth.PROGRESS_CHANNEL_FOLDED -> "「下载进度」渠道被改成静默/折叠，通知会进静默区"
        NotifyHealth.EVENT_CHANNEL_OFF -> "完成/失败提醒渠道被关了，下完不会提醒"
        NotifyHealth.EVENT_CHANNEL_FOLDED -> "完成/失败提醒渠道被改成静默/折叠"
    }

    /** 连响抑制：5 秒窗内同类完成只响第一次；失败独立不抑制。 */
    class SoundSuppressor(private val windowMs: Long = 5000L) {
        private var lastSoundAt: Long = -1L
        fun shouldSound(done: Boolean, nowMillis: Long): Boolean {
            if (!done) return true
            if (lastSoundAt >= 0 && nowMillis - lastSoundAt < windowMs) return false
            lastSoundAt = nowMillis
            return true
        }
    }

    /** 完成通知动作矩阵：APK 安装|目录|分享；普通 打开|目录|分享；多文件种子 目录|分享。 */
    fun notifyActions(isApk: Boolean, isTorrentMultiFile: Boolean, fileOk: Boolean): List<String> =
        if (!fileOk) emptyList()
        else if (isTorrentMultiFile) listOf("目录", "分享")
        else if (isApk) listOf("安装", "目录", "分享")
        else listOf("打开", "目录", "分享")

    // ---- P1-27 权限三态 ----
    enum class PermState { UNASKED, DENIED_ONCE, PERMANENTLY_DENIED, GRANTED }

    fun permState(granted: Boolean, askedBefore: Boolean, shouldShowRationale: Boolean): PermState =
        when {
            granted -> PermState.GRANTED
            !askedBefore -> PermState.UNASKED
            shouldShowRationale -> PermState.DENIED_ONCE
            else -> PermState.PERMANENTLY_DENIED
        }

    /** 情境提示只出现一次：没提示过且条件成立才弹。 */
    fun shouldShowContextHint(alreadyShown: Boolean, condition: Boolean): Boolean =
        condition && !alreadyShown

    // ---- P0-25 精确闹钟选择 ----
    enum class AlarmKind { EXACT, INEXACT }

    fun alarmKind(sdkInt: Int, canScheduleExact: Boolean): AlarmKind =
        if (sdkInt < 31 || canScheduleExact) AlarmKind.EXACT else AlarmKind.INEXACT

    /** scheduleNext 合并：核心时间+本地条目取最早未来时间；取消一个不误杀另一个。 */
    fun nextAlarmAt(coreTimes: Collection<Long>, localTimes: Collection<Long>, nowMillis: Long): Long? =
        (coreTimes + localTimes).filter { it > nowMillis }.minOrNull()

    // ---- P1-9 速度 EMA + ETA ----
    class SpeedEma(private val tauSec: Double = 3.0) {
        private var value: Double = -1.0
        private var lastAtMillis: Long = -1L
        private var lastNonZeroAt: Long = -1L

        /** 停滞 3 秒门控：真停了才归零，一抖不归零。返回平滑速度。 */
        fun update(rawBps: Double, nowMillis: Long): Double {
            if (rawBps > 0) lastNonZeroAt = nowMillis
            if (value < 0) {
                value = rawBps
                lastAtMillis = nowMillis
                return value
            }
            val dt = ((nowMillis - lastAtMillis).coerceAtLeast(0)) / 1000.0
            lastAtMillis = nowMillis
            if (rawBps <= 0.0 && lastNonZeroAt >= 0 && nowMillis - lastNonZeroAt >= 3000) {
                value = 0.0
                return value
            }
            val alpha = if (dt <= 0) 0.0 else 1.0 - kotlin.math.exp(-dt / tauSec)
            value += alpha * (rawBps - value)
            if (value < 1.0 && rawBps <= 0.0) value = 0.0
            return value
        }

        fun reset() {
            value = -1.0
            lastAtMillis = -1L
            lastNonZeroAt = -1L
        }
    }

    /** 顶部剩余取各任务 ETA 最大值（最小值必然低估）；排队任务不计入（等待时长未知）。 */
    fun topEtaSec(etas: List<Pair<String, Long>>): Long =
        etas.filter { (state, eta) -> eta > 0 && state != "queued" }
            .maxOfOrNull { it.second } ?: 0L

    // ---- P1-11 开魔法引导 / P1-48 切网文案 ----
    fun vpnStatusText(isVpn: Boolean?): String = when (isVpn) {
        true -> "当前流量：走 VPN（魔法开着）"
        false -> "当前流量：直连"
        null -> "当前流量：读不到（容器里可能看不见），下面是通用办法"
    }

    /** 403/连接重置/探测超时且走 VPN 时才拼魔法提示；直连不拼。 */
    fun magicHint(errorText: String, isVpn: Boolean): String? {
        if (!isVpn) return null
        val hit = listOf("403", "连接重置", "超时", "timeout", "reset")
            .any { errorText.contains(it, ignoreCase = true) }
        return if (hit) "开着魔法时国内文件容易这样：把魔法切到规则模式（国内直连），或在魔法里把 BlankDown 排除后到设置「网络与代理」看引导。"
        else null
    }

    fun switchNetworkHint(errorText: String, switchedRecently: Boolean): String? =
        if (switchedRecently && errorText.contains("403")) {
            "可能因切换网络导致链接失效（签名绑了出口 IP），换回原网络或重新复制链接再试。"
        } else null

    /** 不支持 Range 提示判定：实证不支持或已降级顺序模式才提示，结论未知不误报。 */
    fun rangeNotice(rangeConclusive: Boolean, rangeOk: Boolean, sequentialMode: Boolean): String? =
        if (sequentialMode || (rangeConclusive && !rangeOk)) {
            "这个服务器不支持断点续传，只能单段下；断网/切换网络会重下已下部分，慢是服务器限制。"
        } else null
}
