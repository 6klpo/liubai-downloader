package com.liubai.downloader

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.Build
import android.os.Handler
import android.os.Looper
import org.json.JSONObject
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.TimeZone
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import kotlin.concurrent.thread
import kotlin.random.Random

/**
 * 远程日志（v0.2.14，用户拍板默认上传、要大量日志改进）：
 * 每次下载的关键事件（状态跃迁：探测/下载中/暂停/完成/失败，含分段数、
 * 速度、总大小、失败原因）+ 安卓层运行日志（logLine 同步一份）都进本地
 * 队列，联网时批量上传，断网留队列补传。
 *
 * 脱敏：链接只留域名（host），不记完整路径/参数/账号类信息；磁力只记
 * 「magnet」不记 hash；错误文本里的链接同样抹掉。文件名不上传。
 * 应用里不塞任何可读日志的钥匙：上传端点只收不发，读日志在服务端侧。
 *
 * 通道状态：端点 [ENDPOINT] 已填 Cloudflare Worker 地址（只收不发）。
 * 同意门（批2 P0-5）：未同意/暂不开启时一条都不记录、不入队、不上传；
 * 同意后默认开（用户拍板），设置里可关，关掉删本地队列。
 *
 * 上传节奏（实时化，批A 追加）：下载中心跳同任务只留最新一条快照待发，
 * 默认每 20 秒把所有任务心跳合并成一批发（下到 10% 后台就能看到，
 * 跨 10% 里程碑还即发不等间隔）；状态跃迁等关键事件入队即发；
 * 其余日志攒满 50 条或 20 秒间隔发。额度账：Cloudflare KV 免费每天
 * 写 1000 次、一批一键，本机按日计数已发批数分档降级拉长间隔
 * （<400 批 20 秒、<650 批 45 秒、<850 批 2 分钟、<950 批 10 分钟、
 * 之后 30 分钟，见 [RemoteLogLogic.heartbeatIntervalMs]），连续下载
 * 8 小时约发 730 批、24 小时约 920 批，不爆额度。失败按状态码分开
 * 退避并持久化；坏行/毒丸批次丢弃不堵队列；批次带内容哈希头
 * X-Batch-Id 供服务端去重；关开关删队列。
 *
 * 关停（A9）：关开关/撤回同意走 [clearQueue]，先同步递增代次再同步删队列；
 * flushLoop 每批发送前和每批响应后都复查代次+同意/开关，旧代次或已关停
 * 立即停发剩余批次（已经发出的那一批不追回）。入队字段走白名单
 * [RemoteLogLogic.sanitizeFields]，调用方漏脱敏也带不出完整链接/文件名/令牌。
 *
 * 冷启动残留（批A）：进程被杀时队列里没发完的批次，旧版要等下一次入队/
 * 开开关才有人 flush，没新日志就无限期躺着。本进程首次调用
 * （[init]/[enqueue]/[line]/[progressHeartbeat] 任一）触发一次
 * [coldStartFlush]：绕过发送间隔立刻上报残留（退避期仍尊重、到期
 * 排延时任务）；开关/同意关着则走 [maybeFlush] 的关停路当场删队列，
 * 不许关停前残留留到下次开启时补传。
 */
object RemoteLog {
    /** Cloudflare 中转上传地址（只收日志的 POST 端点）。空 = 未开通，只入队。 */
    const val ENDPOINT = "https://blankdown-log.liubai2337.workers.dev"

    private const val QUEUE_FILE = "remote-log-queue.jsonl"
    private const val MAX_QUEUE_BYTES = 512_000L
    private const val MAX_BATCH = 50
    private const val MERGE_WINDOW_MS = 60_000L
    private const val PREFS = "remote_log_state"

    private val lock = Any()
    @Volatile private var lastFlushAt = 0L
    @Volatile private var nextRetryAt = 0L
    @Volatile private var failCount = 0
    @Volatile private var flushing = false
    @Volatile private var stateLoaded = false
    @Volatile private var queueCount = -1

    /** 当日已成功发送批数（= KV 写次数估算），按本地日期持久化分档降级用。 */
    @Volatile private var sendsToday = 0
    @Volatile private var sendsDayKey = 0L
    @Volatile private var cachedAppVersion: String? = null
    @Volatile private var appContextRef: Context? = null

    /** 本进程冷启动残留 flush 是否已触发（每进程只触发一次，见 [coldStartFlush]）。 */
    @Volatile private var coldStartFlushTriggered = false

    /**
     * 队列代次：[clearQueue]（关开关/撤回同意）同步递增。在途 flushLoop 和
     * 已投递未落盘的入队任务都带着旧代次，复查发现代次变了就停发/丢弃，
     * 不许关停前攒的日志在关停后补传或把已删队列写回来。
     */
    private val generation = AtomicLong(0L)

    /** writer 刷屏丢弃计数：合并进下一条真正落盘的日志（dropped=N），不无声丢。 */
    private val droppedWriterCount = AtomicInteger(0)

    // 入队写盘走单线程 executor 串行化，调用方（可能主线程）只投递；
    // 队列设上限，刷屏时丢新日志也不堆积内存，丢弃数计数上报（见上）。
    private val writer = ThreadPoolExecutor(
        1, 1, 0L, TimeUnit.MILLISECONDS,
        ArrayBlockingQueue(256),
        { r -> Thread(r, "remote-log-writer").apply { isDaemon = true } },
        { _, _ -> droppedWriterCount.incrementAndGet() },
    )

    private val handler = Handler(Looper.getMainLooper())
    @Volatile private var flushScheduled = false
    private val scheduledFlush = Runnable {
        flushScheduled = false
        appContextRef?.let { maybeFlush(it) }
    }

    // app_log 合并状态：相同 msg 60 秒窗口内只记次数，窗口外/不同 msg 时入队合并条。
    // mergeGeneration 记合并条所属代次：关停后又快速重新开启时，关停前攒的
    // 合并条不许借新代次入队补传（writer 入队带代次复查，合并路也要带）。
    private var mergeMsg: String? = null
    private var mergeCount = 0
    private var mergeFirstAt = 0L
    private var mergeGeneration = 0L
    private val mergeFlush = Runnable { flushMerged() }

    /**
     * 冷启动入口（批A）：应用/服务启动时可显式调用触发残留批次上报；
     * 没人调用也没关系，[enqueue]/[line]/[progressHeartbeat] 首次调用
     * 同样触发，每进程只触发一次。
     */
    fun init(context: Context) {
        appContextRef = context.applicationContext
        coldStartFlush(context)
    }

    /**
     * 本进程首次调用时上报上个进程残留的队列：绕过发送间隔
     * （残留按定义已是旧日志，再等间隔只会让短命进程永远发不出去），
     * 失败退避仍尊重（[maybeFlushInternal] 内排延时任务到期再发）。
     * 开关/同意关着时 [maybeFlushInternal] 当场删残留队列（关=删队列停发）。
     * 先抢占标记再调用，防 maybeFlush→…→enqueue 递归重入。
     */
    private fun coldStartFlush(context: Context) {
        if (coldStartFlushTriggered) return
        synchronized(lock) {
            if (coldStartFlushTriggered) return
            coldStartFlushTriggered = true
        }
        maybeFlushInternal(context.applicationContext, bypassInterval = true)
    }

    fun enabled(context: Context): Boolean {
        UiPrefs.load(context)
        return UiPrefs.remoteLogAllowed(context)
    }

    private fun prefs(context: Context) =
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    private fun ensureState(context: Context) {
        if (stateLoaded) return
        synchronized(lock) {
            if (stateLoaded) return
            val p = prefs(context)
            lastFlushAt = p.getLong("last_flush_at", 0L)
            nextRetryAt = p.getLong("next_retry_at", 0L)
            failCount = p.getInt("fail_count", 0)
            sendsDayKey = p.getLong("sends_day_key", 0L)
            sendsToday = p.getInt("sends_today", 0)
            stateLoaded = true
        }
    }

    private fun persistState(context: Context) {
        prefs(context).edit()
            .putLong("last_flush_at", lastFlushAt)
            .putLong("next_retry_at", nextRetryAt)
            .putInt("fail_count", failCount)
            .putLong("sends_day_key", sendsDayKey)
            .putInt("sends_today", sendsToday)
            .apply()
    }

    /** 本地日期键（天序号）：KV 额度按天重置，降级计数跟着本地午夜清零。 */
    private fun dayKey(now: Long): Long =
        (now + TimeZone.getDefault().getOffset(now)) / 86_400_000L

    /** 当日已发批数；跨天自动清零。调用前不要求 ensureState。 */
    private fun sendsToday(context: Context): Int {
        ensureState(context)
        val today = dayKey(System.currentTimeMillis())
        if (sendsDayKey != today) {
            synchronized(lock) {
                if (sendsDayKey != today) {
                    sendsDayKey = today
                    sendsToday = 0
                    persistState(context)
                }
            }
        }
        return sendsToday
    }

    /** 一批成功送达（服务端 2xx = 一次 KV 写）后记账。 */
    private fun recordSend(context: Context) {
        ensureState(context)
        synchronized(lock) {
            val today = dayKey(System.currentTimeMillis())
            if (sendsDayKey != today) {
                sendsDayKey = today
                sendsToday = 0
            }
            sendsToday++
            persistState(context)
        }
    }

    /** 当前节奏间隔：基础 20 秒，当日发送量大了分档拉长（额度降级）。 */
    private fun currentIntervalMs(context: Context): Long =
        RemoteLogLogic.heartbeatIntervalMs(sendsToday(context))

    private fun queueFile(context: Context) = File(context.filesDir, QUEUE_FILE)

    /** 当前队列条数（首次从文件数，之后内存维护）。调用方须持 lock 或在 writer 线程。 */
    private fun countLocked(context: Context): Int {
        if (queueCount < 0) {
            val f = queueFile(context)
            queueCount = if (f.exists()) f.readLines().count { it.isNotBlank() } else 0
        }
        return queueCount
    }

    /** 原子重写队列：写临时文件再 rename，写一半被杀不损坏原队列。须持 lock。 */
    private fun writeQueueAtomicLocked(context: Context, lines: List<String>) {
        val f = queueFile(context)
        if (lines.isEmpty()) {
            f.delete()
            queueCount = 0
            return
        }
        val tmp = File(context.filesDir, "$QUEUE_FILE.tmp")
        tmp.writeText(lines.joinToString("\n", postfix = "\n"))
        if (!tmp.renameTo(f)) {
            f.delete()
            tmp.renameTo(f)
        }
        queueCount = lines.size
    }

    private fun appVersion(context: Context): String {
        cachedAppVersion?.let { return it }
        val v = try {
            context.packageManager.getPackageInfo(context.packageName, 0).versionName ?: ""
        } catch (e: Exception) {
            ""
        }
        cachedAppVersion = v
        return v
    }

    /**
     * 入队一条事件。开关/同意关着直接丢弃；字段先过白名单脱敏
     * （[RemoteLogLogic.sanitizeFields]：只放行已知键，error/notice/msg
     * 强制 sanitize，host 只留域名，其余键整键丢弃）。写盘异步串行，
     * 落盘前再复查代次+开关：投递后用户关停的，这条不许写回已删队列。
     */
    fun enqueue(context: Context, event: String, fields: Map<String, Any?> = emptyMap()) =
        enqueueInternal(context, event, fields, expectedGeneration = null)

    /**
     * [expectedGeneration] 非空时这条日志只许在该代次入队（app_log 合并条用）：
     * 关停递增代次后，哪怕开关又被快速重新打开，关停前攒的合并条也整条丢弃，
     * 不借新代次补传。
     */
    private fun enqueueInternal(
        context: Context,
        event: String,
        fields: Map<String, Any?>,
        expectedGeneration: Long?,
        // 关键事件（状态跃迁）落盘即发，不等间隔；当日发送量超降级线后
        // 退回间隔发送守额度（见 RemoteLogLogic.keyEventImmediate）
        immediateFlush: Boolean = false,
        // 心跳批量入队时先不刷，等整批落盘后统一 flush 合成一批 KV 写
        flushAfterAppend: Boolean = true,
    ) {
        // 冷启动残留先上报（每进程一次）；本条新日志随后正常入队，
        // writer 落盘后还会再 maybeFlush 一次，不会漏发。
        coldStartFlush(context)
        if (expectedGeneration != null && expectedGeneration != generation.get()) return
        if (!enabled(context)) return
        val appContext = context.applicationContext
        appContextRef = appContext
        val gen = expectedGeneration ?: generation.get()
        val safeEvent = RemoteLogLogic.safeEvent(event)
        val safeFields = RemoteLogLogic.sanitizeFields(fields)
        writer.execute {
            var droppedTaken = 0
            try {
                // 关停复查：代次变了（已清队列）或开关/同意已关，丢弃不落盘
                if (gen != generation.get() || !enabled(appContext)) return@execute
                ensureState(appContext)
                synchronized(lock) {
                    if (gen != generation.get()) return@execute
                    droppedTaken = droppedWriterCount.getAndSet(0)
                    val obj = JSONObject()
                    obj.put("ts", System.currentTimeMillis())
                    obj.put("event", safeEvent)
                    obj.put("app", appVersion(appContext))
                    obj.put("android", Build.VERSION.RELEASE ?: "")
                    obj.put("sdk", Build.VERSION.SDK_INT)
                    obj.put("brand", (Build.BRAND ?: "").lowercase())
                    for ((k, v) in safeFields) obj.put(k, v)
                    if (droppedTaken > 0) obj.put("dropped", droppedTaken)
                    val f = queueFile(appContext)
                    f.appendText(obj.toString() + "\n")
                    if (queueCount >= 0) queueCount++
                    if (f.length() > MAX_QUEUE_BYTES) {
                        // 封顶滚动：只留最近一半，宁丢旧日志不撑爆存储（原子重写）
                        val lines = f.readLines().filter { it.isNotBlank() }
                        writeQueueAtomicLocked(appContext, lines.takeLast(lines.size / 2))
                    }
                }
                if (flushAfterAppend) {
                    maybeFlushInternal(
                        appContext,
                        bypassInterval = immediateFlush &&
                            RemoteLogLogic.keyEventImmediate(sendsToday(appContext)),
                    )
                }
            } catch (e: Exception) {
                // 日志入队失败绝不影响下载；已取走的丢弃计数放回去等下一条
                if (droppedTaken > 0) droppedWriterCount.addAndGet(droppedTaken)
            }
        }
    }


    /** 网络环境标记（v0.2.20）：只记类别不记 IP——wifi/cellular/ethernet/
     *  other/none + VPN 是否开启。真机日志此前看不出开魔法慢、关魔法快
     *  的切换点，加了这个速度变化能对上网络切换。 */
    private fun netMark(context: Context): Pair<String, Boolean> = try {
        val cm = context.getSystemService(ConnectivityManager::class.java)
        val caps = cm?.activeNetwork?.let { cm.getNetworkCapabilities(it) }
        if (caps == null) {
            "none" to false
        } else {
            val kind = when {
                caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "wifi"
                caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "cellular"
                caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "ethernet"
                else -> "other"
            }
            kind to caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
        }
    } catch (e: Exception) {
        "unknown" to false
    }

    /** 任务状态跃迁事件：探测/下载/暂停/完成/失败都记，含分段与速度。
     *  关键事件不合并、落盘即发（实时化），后台立刻能看到状态变化。 */
    fun taskTransition(context: Context, task: CoreApi.Task, before: String?) {
        enqueueInternal(
            context, "task_state",
            mapOf(
                "kind" to task.kind,
                "host" to RemoteLogLogic.hostOf(task.url),
                "from" to (before ?: "new"),
                "to" to task.state,
                "total" to task.total,
                "downloaded" to task.downloaded,
                "speed_bps" to task.speed.toLong(),
                "segments" to task.totalSegments,
                "active_conn" to task.activeConnections,
                // P0-3 判读字段：段数不涨时分清是镜像真限还是我们误记上限
                "allowed" to task.allowed,
                "conn_cap" to task.connCap,
                "cap_source" to task.capSource.takeIf { it.isNotEmpty() },
                "http_403" to task.http403,
                "http_429" to task.http429,
                "http_503" to task.http503,
                "elapsed_sec" to task.elapsedSec,
                "error" to task.error?.let { RemoteLogLogic.sanitize(it) },
                "notice" to task.notice?.let { RemoteLogLogic.sanitize(it) },
                "net" to netMark(context).first,
                "vpn" to netMark(context).second,
            ),
            expectedGeneration = null,
            immediateFlush = true,
        )
    }

    // 下载中心跳合并状态（实时化）：同任务只留最新一条快照待发，周期到点
    // 所有任务快照一起入队合成一批发，不按任务各发一批烧 KV 写额度。
    private val pendingHeartbeats = LinkedHashMap<Long, Map<String, Any?>>()
    private val pendingHeartbeatBuckets = HashMap<Long, Int>()
    private val lastEmittedBuckets = HashMap<Long, Int>()
    @Volatile private var lastHeartbeatEmitAt = 0L
    @Volatile private var lastHeartbeatSnapshotAt = 0L
    @Volatile private var heartbeatMilestoneDue = false

    /**
     * 下载中实时心跳（实时化）：调用方每秒/每 350ms 喂任务列表，这里
     * 同任务只留最新一条快照（[pendingHeartbeats] 覆盖写），到点
     * （默认 20 秒，当日发送量大了按额度分档拉长）把所有任务快照
     * 合成一批入队即发——下到 10% 后台就能看到，不用等攒批；
     * 跨 10% 里程碑（[RemoteLogLogic.progressBucket] 变大）不等间隔即发。
     * 字段与 task_state 相同、同样脱敏（只留域名）。
     */
    fun progressHeartbeat(context: Context, tasks: List<CoreApi.Task>) {
        // 服务冷启动后周期调用：哪怕当前没有下载中任务（不会走 enqueue），
        // 也借首次调用把上个进程残留队列上报掉。
        coldStartFlush(context)
        if (!enabled(context)) {
            // 关停状态连待发心跳一起丢：重新开启后不许把关停前进度补传
            synchronized(lock) {
                pendingHeartbeats.clear()
                pendingHeartbeatBuckets.clear()
                heartbeatMilestoneDue = false
            }
            return
        }
        val now = System.currentTimeMillis()
        val downloading = tasks.filter { it.state == "downloading" }
        // 快照最多 1 秒更新一次：调用方 350ms 一喂，字段组装/脱敏不用那么密，
        // 1 秒粒度对 20 秒一批的实时感知没有影响。
        if (now - lastHeartbeatSnapshotAt >= 1_000L) {
            lastHeartbeatSnapshotAt = now
            synchronized(lock) {
                val aliveIds = downloading.mapTo(HashSet()) { it.id }
                pendingHeartbeats.keys.retainAll(aliveIds)
                pendingHeartbeatBuckets.keys.retainAll(aliveIds)
                lastEmittedBuckets.keys.retainAll(tasks.mapTo(HashSet()) { it.id })
                for (task in downloading) {
                    val bucket = RemoteLogLogic.progressBucket(task.downloaded, task.total)
                    pendingHeartbeatBuckets[task.id] = bucket
                    if (bucket > (lastEmittedBuckets[task.id] ?: -1)) {
                        heartbeatMilestoneDue = true
                    }
                    pendingHeartbeats[task.id] = mapOf(
                        "kind" to task.kind,
                        "host" to RemoteLogLogic.hostOf(task.url),
                        "to" to task.state,
                        "total" to task.total,
                        "downloaded" to task.downloaded,
                        "speed_bps" to task.speed.toLong(),
                        "segments" to task.totalSegments,
                        "active_conn" to task.activeConnections,
                        "allowed" to task.allowed,
                        "conn_cap" to task.connCap,
                        "cap_source" to task.capSource.takeIf { it.isNotEmpty() },
                        "http_403" to task.http403,
                        "http_429" to task.http429,
                        "http_503" to task.http503,
                        "elapsed_sec" to task.elapsedSec,
                        "error" to task.error?.let { RemoteLogLogic.sanitize(it) },
                        "net" to netMark(context).first,
                        "vpn" to netMark(context).second,
                    )
                }
            }
        }
        val intervalMs = currentIntervalMs(context)
        val milestoneImmediate = heartbeatMilestoneDue &&
            RemoteLogLogic.keyEventImmediate(sendsToday(context))
        if (now - lastHeartbeatEmitAt < intervalMs && !milestoneImmediate) return
        val batch: List<Map<String, Any?>>
        synchronized(lock) {
            if (pendingHeartbeats.isEmpty()) return
            batch = pendingHeartbeats.values.toList()
            for ((id, bucket) in pendingHeartbeatBuckets) {
                lastEmittedBuckets[id] = bucket
            }
            pendingHeartbeats.clear()
            pendingHeartbeatBuckets.clear()
            heartbeatMilestoneDue = false
            lastHeartbeatEmitAt = now
        }
        // 整批先入队（各自不刷），再投一个 writer 任务统一 flush：
        // writer 单线程串行，保证 flush 时整批已落盘，合成一次 KV 写。
        for (fields in batch) {
            enqueueInternal(
                context, "task_progress", fields,
                expectedGeneration = null, flushAfterAppend = false,
            )
        }
        val appContext = context.applicationContext
        writer.execute { maybeFlushInternal(appContext, bypassInterval = true) }
        // 兜底：writer 刷屏丢弃统一 flush 时，延时任务到期再发，不躺死
        scheduleFlush(appContext, intervalMs)
    }

    /**
     * 安卓层运行日志同步一份（logLine 调用，msg 已在那边抹过链接，这里再抹一遍兜底）。
     * 相同 msg 在 60 秒窗口内合并计数，窗口外或来不同 msg 时把合并条入队，
     * 防错误循环刷屏挤掉 task_state 重要事件。
     */
    fun line(context: Context, msg: String) {
        // 冷启动残留先上报/关停状态先删残留（每进程一次，见 coldStartFlush）
        coldStartFlush(context)
        // 同意门/开关关着时连合并缓存都不进：旧版先在内存攒着，
        // 用户之后点同意，同意前的日志行会被 flushMerged 补上传。
        if (!enabled(context)) return
        val clean = RemoteLogLogic.sanitize(msg)
        appContextRef = context.applicationContext
        val now = System.currentTimeMillis()
        var toEnqueue: String? = null
        var toEnqueueGeneration = 0L
        synchronized(lock) {
            when {
                mergeMsg == clean && now - mergeFirstAt < MERGE_WINDOW_MS -> mergeCount++
                mergeMsg == null -> {
                    mergeMsg = clean; mergeCount = 1; mergeFirstAt = now
                    mergeGeneration = generation.get()
                    handler.removeCallbacks(mergeFlush)
                    handler.postDelayed(mergeFlush, MERGE_WINDOW_MS)
                }
                else -> {
                    toEnqueue = mergedTextLocked()
                    toEnqueueGeneration = mergeGeneration
                    mergeMsg = clean; mergeCount = 1; mergeFirstAt = now
                    mergeGeneration = generation.get()
                    handler.removeCallbacks(mergeFlush)
                    handler.postDelayed(mergeFlush, MERGE_WINDOW_MS)
                }
            }
        }
        toEnqueue?.let {
            enqueueInternal(context, "app_log", mapOf("msg" to it), toEnqueueGeneration)
        }
    }

    private fun mergedTextLocked(): String {
        val m = mergeMsg ?: return ""
        return if (mergeCount > 1) "$m ×$mergeCount" else m
    }

    private fun flushMerged() {
        val ctx = appContextRef ?: return
        val text: String
        val gen: Long
        synchronized(lock) {
            if (mergeMsg == null) return
            text = mergedTextLocked()
            gen = mergeGeneration
            mergeMsg = null; mergeCount = 0
        }
        // 关停判定与 flushLoop 同口径：代次变了（关停后哪怕已重新开启）
        // 关停前攒的合并条整条丢弃；没走 clearQueue 入口就失效的当场清队列。
        when (RemoteLogLogic.flushDecision(gen, generation.get(), enabled(ctx))) {
            RemoteLogLogic.FlushDecision.SEND ->
                enqueueInternal(ctx, "app_log", mapOf("msg" to text), gen)
            RemoteLogLogic.FlushDecision.STOP_STALE_GENERATION -> Unit
            RemoteLogLogic.FlushDecision.STOP_DISABLED_CLEAR_QUEUE -> clearQueue(ctx)
        }
    }

    /**
     * 关开关/撤回同意时立刻停传并删残留队列：文案承诺「关掉立刻停止记录
     * 和上传」，旧日志不许日后补传。先同步递增代次（在途 flushLoop 下一批
     * 发送前/响应后复查即停，已投递未落盘的入队直接丢弃），再同步删队列
     * 文件——不走 writer 异步队列，刷屏时删除任务被丢弃、队列残留补传的
     * 路堵死。已经发出的那一批不追回。
     */
    fun clearQueue(context: Context) {
        val appContext = context.applicationContext
        generation.incrementAndGet()
        handler.removeCallbacks(scheduledFlush)
        flushScheduled = false
        handler.removeCallbacks(mergeFlush)
        droppedWriterCount.set(0)
        synchronized(lock) {
            mergeMsg = null; mergeCount = 0
            pendingHeartbeats.clear()
            pendingHeartbeatBuckets.clear()
            lastEmittedBuckets.clear()
            heartbeatMilestoneDue = false
            queueFile(appContext).delete()
            File(appContext.filesDir, "$QUEUE_FILE.tmp").delete()
            queueCount = 0
        }
    }

    /**
     * flushLoop 关停门：每批发送前、每批响应后都过一遍。
     * 代次变了 = [clearQueue] 已清队列，只停发、不再碰队列文件
     * （文件里可能已是重新开启后新攒的日志）；代次没变但开关/同意已关
     * （如政策版本升级后旧同意失效、没走关开关入口）= 当场清队列再停发。
     * 返回 true 才许继续发下一批/排退避。
     */
    private fun flushGate(context: Context, gen: Long): Boolean =
        when (RemoteLogLogic.flushDecision(gen, generation.get(), enabled(context))) {
            RemoteLogLogic.FlushDecision.SEND -> true
            RemoteLogLogic.FlushDecision.STOP_STALE_GENERATION -> false
            RemoteLogLogic.FlushDecision.STOP_DISABLED_CLEAR_QUEUE -> {
                clearQueue(context)
                false
            }
        }

    private fun scheduleFlush(context: Context, delayMs: Long) {
        appContextRef = context.applicationContext
        if (flushScheduled) return
        flushScheduled = true
        handler.postDelayed(scheduledFlush, delayMs.coerceAtLeast(0L))
    }

    /**
     * 尝试上传队列：攒满 [MAX_BATCH] 条立即发、没满等当前节奏间隔（基础 20 秒）；
     * 被间隔/退避挡下时排延时任务到期再发，最后一批不会躺死。
     * 服务端 2xx 才按内容删队列；400 整批丢弃、413 对半拆重试，
     * 其余按状态码退避（持久化，进程重启不清零）。
     */
    fun maybeFlush(context: Context) = maybeFlushInternal(context, bypassInterval = false)

    /**
     * [bypassInterval] 给冷启动残留/心跳整批/关键事件用：绕过节奏间隔
     * 立刻发，失败退避（[nextRetryAt]）照样尊重、排延时任务到期再发。
     */
    private fun maybeFlushInternal(context: Context, bypassInterval: Boolean) {
        if (ENDPOINT.isEmpty()) return
        // 关停状态下被叫到（延时任务迟到/政策版本升级旧同意失效/冷启动残留）：
        // 残留队列当场清掉，不许留到下次同意时补传旧日志（关=删队列停发）
        if (!enabled(context)) {
            clearQueue(context)
            return
        }
        val appContext = context.applicationContext
        appContextRef = appContext
        if (flushing) {
            // 已有 flushLoop 在跑：排个延时兜底。旧版直接返回——关停后快速
            // 重新开启时旧 loop 停发退出、新队列却没人再叫 flush，又躺死。
            scheduleFlush(appContext, currentIntervalMs(appContext))
            return
        }
        ensureState(appContext)
        val now = System.currentTimeMillis()
        val count = synchronized(lock) { countLocked(appContext) }
        val (timing, waitMs) = RemoteLogLogic.flushTiming(
            count = count,
            now = now,
            lastFlushAt = lastFlushAt,
            nextRetryAt = nextRetryAt,
            maxBatch = MAX_BATCH,
            flushIntervalMs = currentIntervalMs(appContext),
            bypassInterval = bypassInterval,
        )
        when (timing) {
            RemoteLogLogic.FlushTiming.EMPTY -> return
            RemoteLogLogic.FlushTiming.WAIT -> {
                scheduleFlush(appContext, waitMs)
                return
            }
            RemoteLogLogic.FlushTiming.SEND_NOW -> Unit
        }
        // 原子抢占：两个线程同时 maybeFlush 只许一个 flushLoop 在跑
        synchronized(lock) {
            if (flushing) return
            flushing = true
        }
        lastFlushAt = now
        persistState(appContext)
        val gen = generation.get()
        thread(name = "remote-log-flush", isDaemon = true) {
            try {
                flushLoop(appContext, gen)
            } catch (e: Exception) {
                // 上传失败绝不影响下载；退避已在 flushLoop 内处理
            } finally {
                flushing = false
            }
        }
    }

    private fun flushLoop(context: Context, gen: Long) {
        var batchSize = MAX_BATCH
        while (true) {
            // 每批发送前复查同意+开关+代次：关停后剩余批次一条不发
            if (!flushGate(context, gen)) return
            // 取一批：逐行校验，坏行（进程被杀写半行等）直接从队列剔除，不堵队头
            val batch: List<String>
            synchronized(lock) {
                // 读队列期间被关停：不许把旧代次队列重写回文件
                if (gen != generation.get()) return
                val f = queueFile(context)
                if (!f.exists()) { queueCount = 0; return }
                val all = f.readLines().filter { it.isNotBlank() }
                val valid = all.filter { RemoteLogLogic.isValidJsonLine(it) }
                if (valid.size != all.size) writeQueueAtomicLocked(context, valid)
                else queueCount = valid.size
                if (valid.isEmpty()) return
                batch = valid.take(batchSize)
            }
            // 真正发网络请求前再复查一遍（读队列的工夫里也可能被关停）
            if (!flushGate(context, gen)) return
            val body = batch.joinToString("\n")
            val code: Int
            var retryAfter: String? = null
            try {
                val conn = URL(ENDPOINT).openConnection() as HttpURLConnection
                conn.requestMethod = "POST"
                conn.connectTimeout = 10_000
                conn.readTimeout = 15_000
                conn.doOutput = true
                conn.setRequestProperty("Content-Type", "application/x-ndjson")
                // 通用 UA 只带应用名+版本，不带机型（批2 P0-5）
                conn.setRequestProperty("User-Agent", PrivacyConsent.uploadUserAgent(appVersion(context)))
                conn.setRequestProperty("X-Batch-Id", RemoteLogLogic.batchId(body))
                conn.outputStream.use { it.write(body.toByteArray(Charsets.UTF_8)) }
                code = conn.responseCode
                retryAfter = conn.getHeaderField("Retry-After")
                conn.disconnect()
            } catch (e: Exception) {
                // 请求在途时被关停：不排退避、不续发，队列已由 clearQueue 清掉
                if (!flushGate(context, gen)) return
                applyBackoff(context, RemoteLogLogic.backoffFor(-1, failCount + 1, null))
                return
            }
            // 响应回来先复查：这一批已发出不追回，但关停后剩余批次停发、
            // 队列清掉（旧代次只停发不碰文件，防误删重新开启后的新日志）
            if (!flushGate(context, gen)) return
            when {
                code in 200..299 -> {
                    recordSend(context) // 一批 = 一次 KV 写，当日额度记账
                    dropBatchPrefix(context, batch, gen)
                    if (failCount != 0) { failCount = 0; persistState(context) }
                    val remaining = synchronized(lock) { countLocked(context) }
                    when {
                        remaining == 0 -> return
                        remaining >= MAX_BATCH -> continue // 攒满下一批，接着发
                        else -> {
                            scheduleFlush(context, currentIntervalMs(context))
                            return
                        }
                    }
                }
                code == 400 -> {
                    // 毒丸批次：服务端判定整批坏，丢弃防永久堵队列
                    dropBatchPrefix(context, batch, gen)
                    scheduleFlush(context, currentIntervalMs(context))
                    return
                }
                code == 413 -> {
                    if (batch.size <= 1) {
                        dropBatchPrefix(context, batch, gen)
                        scheduleFlush(context, currentIntervalMs(context))
                        return
                    }
                    batchSize = (batch.size + 1) / 2
                    continue
                }
                else -> {
                    applyBackoff(context, RemoteLogLogic.backoffFor(code, failCount + 1, retryAfter))
                    return
                }
            }
        }
    }

    /** 按内容删：只删与 batch 前缀逐行相等的部分，上传期间滚动截断也不会误删新日志。
     *  代次已变（关停/重新开启）直接不碰文件，队列归新代次管。 */
    private fun dropBatchPrefix(context: Context, batch: List<String>, gen: Long) {
        synchronized(lock) {
            if (gen != generation.get()) return
            val f = queueFile(context)
            if (!f.exists()) { queueCount = 0; return }
            val all = f.readLines().filter { it.isNotBlank() }
            var drop = 0
            while (drop < batch.size && drop < all.size && all[drop] == batch[drop]) drop++
            writeQueueAtomicLocked(context, all.drop(drop))
        }
    }

    private fun applyBackoff(context: Context, delayMs: Long) {
        failCount++
        nextRetryAt = System.currentTimeMillis() + delayMs
        persistState(context)
        scheduleFlush(context, delayMs)
    }
}

/** 纯逻辑（单测覆盖）：域名提取、文本脱敏、字段白名单、关停判定、退避、批次号、坏行。 */
object RemoteLogLogic {
    // 三个 scheme 正则开 IGNORECASE：大写 MAGNET:/HTTPS:/CONTENT: 不能绕过脱敏
    private val urlRegex = Regex("""https?://[^\s"'<>]+""", RegexOption.IGNORE_CASE)
    private val magnetRegex = Regex("""magnet:[^\s"'<>]+""", RegexOption.IGNORE_CASE)

    // 非 http scheme 的 URL（socks5/socks5h/ftp 等）只留 scheme + 主机:端口，账号密码整段丢。
    // 替换结果故意不写 //，否则后面的 pathRegex 会把 //主机 再抹一遍。
    private val otherSchemeUrlRegex = Regex(
        """\b(socks5h?|socks4a?|ftp)://(?:[^\s/@:]+(?::[^\s/@]*)?@)?([^\s/:?#]+(?::\d+)?)[^\s"'<>]*""",
        RegexOption.IGNORE_CASE,
    )

    // 裸 user:pass@（无 scheme 的代理串）。必须排在 emailRegex 前，
    // 否则邮箱规则先吃掉 pass@host、留下用户名。
    private val bareCredentialRegex = Regex("""\b[^\s/:@"']+:[^\s/@"']+@""")

    // Bearer/Basic 令牌。必须排在 kvSecretRegex 前，
    // 否则 Authorization: Bearer xxx 会被 kv 规则只吃掉 Bearer 一词、令牌残留。
    private val bearerRegex = Regex(
        """\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]+""", RegexOption.IGNORE_CASE,
    )

    // key=value / key: value 形态的秘密（token/passkey/password/cookie/session 等）。
    // 复合键必须写全：access_token 里的 token 前面是下划线、没有词边界，只写
    // token 匹配不到。键值都允许带引号，兜 JSON 形态 "token":"..."。
    // 组尾 \b 防 author= 这类正常词被 auth 误吃。
    private val kvSecretRegex = Regex(
        """["']?\b(access[_-]?token|refresh[_-]?token|auth[_-]?token|id[_-]?token|api[_-]?token|token|password|passwd|pwd|passkey|secret[_-]?key|client[_-]?secret|secret|api[_-]?key|private[_-]?key|authorization|auth|sign|signature|set[_-]?cookie|cookie|session[_-]?id|sessionid|session|user[_-]?id|uid)\b["']?\s*[:=]\s*(?!(?:Bearer|Basic)\b)["']?[^\s,;，；"']+""",
        RegexOption.IGNORE_CASE,
    )

    // 裸 JWT（eyJ 开头三段式）：没带 Bearer 前缀时 bearerRegex 够不着
    private val jwtRegex = Regex("""\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+""")

    // UUID 形态的设备/会话标识（bareHash 的整段 hex 够不着带连字符的）
    private val uuidRegex = Regex(
        """\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b"""
    )

    // 大陆手机号，含 +86 与 3-4-4 分隔写法；前后数字守卫防误伤时间戳/字节数。
    // 必须排在 bareHashRegex 后，防 hash 里数字段被当手机号。
    private val phoneRegex = Regex(
        """(?<!\d)(?:\+86[-\s]?)?1[3-9](?:\d{9}|\d[-\s]\d{4}[-\s]\d{4})(?!\d)"""
    )
    private val hostRegex = Regex("""^[a-zA-Z][a-zA-Z0-9+.-]*://(?:[^/@?#]*@)?([^/:?#]+)""")

    // 本地绝对路径（如 /storage/emulated/0/Download/xxx.apk）整段抹掉：
    // 错误文本和 logLine 里常带路径，路径尾巴就是文件名，违背「文件名不上传」。
    private val pathRegex = Regex("""(?:/[^\s"'<>:]+)+/?""")

    // 裸文件名（带常见下载扩展名）抹掉，兜底 logLine 里拼进去的任务名。
    // 允许空格分隔的多截标题（最多 6 截）：带空格文件名不能只抹最后一截。
    // 代价是可能多吃前面的上下文词（宁可多抹一句，不漏标题）。
    private val fileNameRegex = Regex(
        """[^\s"'<>/\\，。：；、！？]+(?:[ \u3000]+[^\s"'<>/\\，。：；、！？]+){0,5}?\.(?:apk|xapk|apks|aab|zip|rar|7z|tar|gz|xz|bz2|tgz|iso|img|bin|exe|msi|dmg|jar|deb|rpm|mp4|mkv|avi|mov|webm|ts|m3u8|mp3|flac|wav|m4a|opus|pdf|epub|docx|xlsx|pptx|srt|ass|jpg|jpeg|png|gif|webp|heic|svg|json|xml|csv|md|log|db|sqlite|dat|tmp|torrent|txt|part|crdownload|aria2|download|001)(?![a-zA-Z0-9])""",
        RegexOption.IGNORE_CASE,
    )

    private val emailRegex = Regex("""[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}""")

    // 裸 hash：128/64/40/32 位 hex（长者优先）+ 32 位 base32 infohash
    private val bareHashRegex = Regex(
        """\b(?:[0-9a-fA-F]{128}|[0-9a-fA-F]{64}|[0-9a-fA-F]{40}|[0-9a-fA-F]{32}|[A-Z2-7]{32})\b"""
    )
    private val windowsPathRegex = Regex("""[A-Za-z]:\\[^\s"'<>]*""")
    private val uncPathRegex = Regex("""\\\\[^\s"'<>]+""")
    private val fileUriRegex = Regex("""file://[^\s"'<>]+""", RegexOption.IGNORE_CASE)
    private val contentUriRegex = Regex("""content://[^\s"'<>]+""", RegexOption.IGNORE_CASE)

    /**
     * 链接只留域名；磁力/无域名返回协议名，不带路径参数账号。
     * 超过 20 字符且随机-looking 的子域段（带令牌/用户名的签名 CDN 主机名）打码，
     * 正常镜像子域（mirrors.tuna.tsinghua.edu.cn 这类）原样保留。
     */
    fun hostOf(url: String): String {
        if (url.startsWith("magnet:", ignoreCase = true)) return "magnet"
        val host = hostRegex.find(url)?.groupValues?.get(1)?.lowercase()?.trimEnd('.')
            ?.takeIf { it.isNotBlank() && it.all { c -> c.isLetterOrDigit() && c.code < 128 || c == '.' || c == '-' } }
            ?: return "unknown"
        val labels = host.split('.')
        if (labels.size <= 2) return host
        return labels.mapIndexed { i, label ->
            if (i < labels.size - 2 && label.length > 20 &&
                label.any { it.isDigit() } && label.any { it.isLetter() }
            ) "*" else label
        }.joinToString(".")
    }

    /**
     * 错误/日志文本脱敏：完整链接换成域名，磁力/路径/文件名/邮箱/裸 hash/
     * 代理账号/令牌/手机号等整段抹掉。替换顺序敏感（P0-4，四处先后改错
     * 就会重新漏，单测样本表各有一条回归）：
     * otherScheme 在 path 前、裸账号在邮箱前、Bearer 在 kv 前、hash 在手机号前。
     * [maxLength] 默认 500（远程日志）；本地导出脱敏副本逐行传更大值。
     */
    fun sanitize(text: String, maxLength: Int = 500): String = text
        // 先封顶输入防超长串正则回溯；输出再截到 maxLength
        .take(maxOf(4000, maxLength * 4))
        .replace(magnetRegex, "[magnet]")
        .replace(contentUriRegex, "[content-uri]")
        .replace(windowsPathRegex, "[路径已隐藏]")
        .replace(uncPathRegex, "[路径已隐藏]")
        .replace(fileUriRegex, "[路径已隐藏]")
        .replace(otherSchemeUrlRegex, "$1 $2")
        .replace(bareCredentialRegex, "[账号已隐藏]@")
        .replace(bearerRegex, "$1 [已隐藏]")
        .replace(kvSecretRegex, "$1=[已隐藏]")
        .replace(jwtRegex, "[令牌已隐藏]")
        .replace(uuidRegex, "[id已隐藏]")
        .replace(emailRegex, "[邮箱已隐藏]")
        .replace(bareHashRegex, "[hash已隐藏]")
        .replace(phoneRegex, "[手机号已隐藏]")
        .replace(urlRegex) { m -> hostOf(m.value) }
        .replace(pathRegex, "[路径已隐藏]")
        .replace(fileNameRegex, "[文件已隐藏]")
        .take(maxLength)

    /** flushLoop 关停判定（A9）：见 [RemoteLog.flushGate] 的三路处理。 */
    enum class FlushDecision { SEND, STOP_STALE_GENERATION, STOP_DISABLED_CLEAR_QUEUE }

    /**
     * 每批发送前/响应后复查：代次变了说明 clearQueue 已清队列，只停发、
     * 不再碰文件（可能已是重新开启后的新日志）；代次没变但已关停，
     * 当场清队列再停发；两者都正常才许发。已发出的批次不追回。
     */
    fun flushDecision(
        batchGeneration: Long,
        currentGeneration: Long,
        enabled: Boolean,
    ): FlushDecision = when {
        batchGeneration != currentGeneration -> FlushDecision.STOP_STALE_GENERATION
        !enabled -> FlushDecision.STOP_DISABLED_CLEAR_QUEUE
        else -> FlushDecision.SEND
    }

    /** maybeFlush 时机判定：空队列不发、退避/间隔没到等、其余立刻发。 */
    enum class FlushTiming { EMPTY, WAIT, SEND_NOW }

    /**
     * 返回 (判定, 还要等多少毫秒)。规矩：
     * - 队列空 → [FlushTiming.EMPTY]；
     * - 失败退避期内一律等到退避结束，冷启动残留也不许绕（防 503/404
     *   长退避被每次冷启动打穿、反复撞服务端）；
     * - 攒满一批、间隔已到、或冷启动残留（[bypassInterval]）→ 立刻发；
     * - 其余等到间隔结束，调用方排延时任务，最后一批不会躺死。
     */
    fun flushTiming(
        count: Int,
        now: Long,
        lastFlushAt: Long,
        nextRetryAt: Long,
        maxBatch: Int,
        flushIntervalMs: Long,
        bypassInterval: Boolean,
    ): Pair<FlushTiming, Long> = when {
        count <= 0 -> FlushTiming.EMPTY to 0L
        now < nextRetryAt -> FlushTiming.WAIT to (nextRetryAt - now)
        count >= maxBatch || bypassInterval ||
            now - lastFlushAt >= flushIntervalMs -> FlushTiming.SEND_NOW to 0L
        else -> FlushTiming.WAIT to (lastFlushAt + flushIntervalMs - now)
    }

    /**
     * 实时节奏与额度降级（批A 追加）：Cloudflare KV 免费每天写 1000 次、
     * 一批一键。心跳合并一批默认 20 秒一发（180 批/小时），当日已发
     * 批数越过分档线就拉长间隔：连续下载 2 小时约 380 批、8 小时约
     * 730 批、24 小时约 920 批，留余量给关键事件，不爆日额度。
     */
    fun heartbeatIntervalMs(sendsToday: Int): Long = when {
        sendsToday < 400 -> 20_000L
        sendsToday < 650 -> 45_000L
        sendsToday < 850 -> 120_000L
        sendsToday < 950 -> 600_000L
        else -> 1_800_000L
    }

    /** 关键事件/里程碑是否即发：当日发送量到 850 批后退回间隔发送守额度。 */
    fun keyEventImmediate(sendsToday: Int): Boolean = sendsToday < 850

    /** 进度 10% 桶（0..10）：跨桶即里程碑即发；总大小未知返回 -1 不触发。 */
    fun progressBucket(downloaded: Long, total: Long): Int =
        if (total <= 0L) -1
        else (downloaded.coerceAtLeast(0L) * 10 / total).toInt().coerceIn(0, 10)

    /** 事件名只放行小写蛇形标识，带链接/文件名形态的事件名降级 app_log。 */
    fun safeEvent(event: String): String {
        val e = event.trim().lowercase()
        return if (e.matches(Regex("[a-z][a-z0-9_]{0,31}"))) e else "app_log"
    }

    // 字段白名单：数值键只收 Number（字符串形态的数值丢弃，防把令牌塞进数值键）
    private val numericFieldKeys = setOf(
        "total", "downloaded", "speed_bps", "segments", "active_conn",
        "allowed", "conn_cap", "http_403", "http_429", "http_503",
        "elapsed_sec", "dropped",
    )
    // 短枚举字符串键：sanitize 后截 64
    private val enumFieldKeys = setOf("kind", "from", "to", "cap_source", "net", "vpn")
    // 自由文本键：强制 sanitize
    private val textFieldKeys = setOf("error", "notice", "msg")

    /**
     * 入队字段白名单（简报「直接用」）：只放行已知键，未来调用方漏脱敏也
     * 带不出完整链接/文件名/账号/passkey/token——url/filename/name/token/
     * cookie/path 等未知键整键丢弃；host 无论传完整链接还是裸域名+路径，
     * 一律只留域名；error/notice/msg 强制 [sanitize]。
     */
    fun sanitizeFields(fields: Map<String, Any?>): Map<String, Any> {
        val out = LinkedHashMap<String, Any>()
        for ((k, v) in fields) {
            if (v == null) continue
            when (k) {
                "host" -> out[k] = hostField(v.toString())
                in numericFieldKeys -> if (v is Number) out[k] = v
                in enumFieldKeys -> out[k] = sanitize(v.toString(), maxLength = 64)
                in textFieldKeys -> out[k] = sanitize(v.toString())
                else -> Unit // 未知键整键丢弃
            }
        }
        return out
    }

    /** host 字段归一：完整链接/磁力走 [hostOf]；裸域名（可能带路径/参数/账号）补 scheme 后同样只留域名。 */
    private fun hostField(raw: String): String {
        val s = raw.trim()
        return if (s.contains("://") || s.startsWith("magnet:", ignoreCase = true)) {
            hostOf(s)
        } else {
            hostOf("https://$s")
        }
    }

    /** 队列行是否像完整 JSON 对象（防进程被杀写半行的毒丸）。不依赖 org.json，单测可跑。 */
    fun isValidJsonLine(line: String): Boolean {
        val s = line.trim()
        if (s.length < 2 || s.first() != '{' || s.last() != '}') return false
        var depth = 0
        var inString = false
        var escaped = false
        for (c in s) {
            when {
                escaped -> escaped = false
                c == '\\' && inString -> escaped = true
                c == '"' -> inString = !inString
                !inString && c == '{' -> depth++
                !inString && c == '}' -> {
                    depth--
                    if (depth < 0) return false
                }
            }
        }
        return depth == 0 && !inString
    }

    /** 批次号：body 内容哈希前 16 位十六进制，服务端拼进 KV 键名天然去重。 */
    fun batchId(body: String): String {
        val digest = MessageDigest.getInstance("SHA-256")
            .digest(body.toByteArray(Charsets.UTF_8))
        return digest.take(8).joinToString("") { "%02x".format(it) }
    }

    /**
     * 失败退避（毫秒）：网络错误（code=-1）/5xx 指数退避 5→10→20→40 分钟封顶 1 小时加抖动；
     * 429 按 Retry-After 封顶 1 小时；503（KV 额度满，按天重置）退避 6 小时；
     * 404/403（端点配错）退避 24 小时。failCount 为含本次的连续失败次数（从 1 起）。
     */
    fun backoffFor(code: Int, failCount: Int, retryAfterHeader: String?): Long {
        val minute = 60_000L
        return when (code) {
            429 -> {
                val sec = retryAfterHeader?.trim()?.toLongOrNull()
                if (sec != null && sec > 0) (sec * 1000).coerceAtMost(60 * minute)
                else exponentialBackoff(failCount)
            }
            503 -> 6 * 60 * minute
            404, 403 -> 24 * 60 * minute
            else -> exponentialBackoff(failCount)
        }
    }

    /** 指数退避基数（不含抖动，单测断言用）：5 分钟起翻倍，封顶 1 小时。 */
    fun exponentialBaseMs(failCount: Int): Long {
        val minute = 60_000L
        val shift = (failCount - 1).coerceIn(0, 10)
        return (5 * minute shl shift).coerceAtMost(60 * minute)
    }

    private fun exponentialBackoff(failCount: Int): Long =
        exponentialBaseMs(failCount) + Random.nextLong(0, 30_000L)
}
