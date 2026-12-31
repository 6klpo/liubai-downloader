package com.liubai.downloader

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.util.TimeZone

/**
 * 跟本机 Rust 下载核心说话：核心在 127.0.0.1:17890 起本地服务，界面只管显示和下指令。
 *
 * v0.2.4：与核心契约对齐——segment_mode/fixed_segments/low_battery_percent、
 * user_agent 可为 "smart"、clipboard_extensions 默认预置 + clipboard_extensions_set、
 * bt_trackers 默认预置、POST /api/trackers/update；任务带 active_connections/
 * active_segments/total_segments/segment_mode/threads_limit/hash_ok/expected_sha256/
 * scheduled_at。所有核心接口带 X-BlankDown-Token（data_dir/core-token.txt）。
 * 缺字段用默认值，保存时全字段一起发。
 */
object CoreApi {
    // 核心实际端口：17890 被占时核心随机端口并写 core-port.txt，这里跟随读。
    // 端口只在核心重启时才可能变，缓存 10 秒：界面+服务+剪贴板每秒好几次请求，
    // 旧版每次请求都打开 core-port.txt 读一遍，纯浪费。请求连不上时立刻失效缓存，
    // 下一次请求重读文件跟随新端口（见 requestRaw 的 GET 重试）。
    @Volatile private var cachedBase: String? = null
    @Volatile private var cachedBaseAt: Long = 0L

    private fun base(): String {
        val now = System.currentTimeMillis()
        cachedBase?.let { if (now - cachedBaseAt < 10_000L) return it }
        var result = "http://127.0.0.1:17890"
        val dir = dataDir
        if (dir != null) {
            try {
                val p = File(dir, "core-port.txt").readText().trim().toIntOrNull()
                if (p != null && p in 1..65535) result = "http://127.0.0.1:$p"
            } catch (e: Exception) { }
        }
        cachedBase = result
        cachedBaseAt = now
        return result
    }

    private fun invalidateBase() {
        cachedBase = null
        cachedBaseAt = 0L
    }

    @Volatile private var dataDir: File? = null
    @Volatile private var cachedToken: String? = null

    /** 应用上下文弱引用：代理密码保险柜（SecretVault）要用，不持有 Activity。 */
    @Volatile private var appContextRef: java.lang.ref.WeakReference<Context>? = null
    private val appContext: Context? get() = appContextRef?.get()

    /** 已迁移进保险柜的代理密码（内存缓存，避免服务每秒轮询反复加解密）。 */
    @Volatile private var migratedProxyPassword: String? = null

    /** 核心启动前/后都可调用：记住 data_dir，令牌文件在它下面。 */
    fun init(context: Context) {
        dataDir = context.filesDir
        appContextRef = java.lang.ref.WeakReference(context.applicationContext)
    }

    fun init(dataDirPath: String) {
        dataDir = File(dataDirPath)
    }

    /**
     * 本机时区偏移分钟数（批A）：核心 tz_offset_mins 默认 480（东八区），
     * 安卓层从不写入时换时区/夏令时地区日聚合与夜间限速全按东八区算。
     * 用当前时刻的实际偏移（[TimeZone.getOffset] 含夏令时），钳到核心
     * normalize 的 -720..840。纯函数便于单测锁夏令时口径。
     */
    fun tzOffsetMins(
        nowMillis: Long = System.currentTimeMillis(),
        zone: TimeZone = TimeZone.getDefault(),
    ): Int = (zone.getOffset(nowMillis) / 60_000).coerceIn(-720, 840)

    /** tz 同步失败节流：同一偏移值 10 分钟内只重试一次，防 fetchSettings 轮询刷 POST。 */
    @Volatile private var lastTzSyncValue: Int? = null
    @Volatile private var lastTzSyncAt: Long = 0L

    /**
     * 设置同步时把本机时区偏移写给核心（批A）：[fetchSettings] 发现核心
     * 存的 tz_offset_mins 与本机不一致就部分更新（核心 POST /api/settings
     * 只应用 body 里出现的字段，单带 tz 不动其他设置）。核心没回该字段
     * （旧核心）不发，保存设置时 [saveSettings] 照样带上。
     */
    private fun syncTzOffsetIfNeeded(coreTzOffsetMins: Int?) {
        if (coreTzOffsetMins == null) return
        val local = tzOffsetMins()
        if (coreTzOffsetMins == local) {
            lastTzSyncValue = local
            return
        }
        val now = System.currentTimeMillis()
        if (lastTzSyncValue == local && now - lastTzSyncAt < 10 * 60_000L) return
        lastTzSyncValue = local
        lastTzSyncAt = now
        // 写失败不影响设置读取；下次同步（10 分钟后或偏移再变）重试
        request("POST", "/api/settings", JSONObject().put("tz_offset_mins", local))
    }

    /**
     * 读 core-token.txt；核心刚启动可能还没写好，短暂重试等待。
     * 调用方都在 IO/后台线程，等待不会卡界面。
     */
    private fun token(waitMs: Long = 3000): String? {
        cachedToken?.takeIf { it.isNotEmpty() }?.let { return it }
        val dir = dataDir ?: return null
        val deadline = System.currentTimeMillis() + waitMs
        while (true) {
            try {
                val f = File(dir, "core-token.txt")
                if (f.exists()) {
                    val t = f.readText().trim()
                    if (t.isNotEmpty()) {
                        cachedToken = t
                        return t
                    }
                }
            } catch (e: Exception) {
                // 读不到就等下一轮
            }
            if (System.currentTimeMillis() >= deadline) return null
            try { Thread.sleep(120) } catch (e: InterruptedException) { return null }
        }
    }

    private fun invalidateToken() {
        cachedToken = null
    }

    data class Segment(val start: Long, val end: Long, val done: Long, val active: Boolean)

    data class Task(
        val id: Long,
        val kind: String, // http / torrent
        val url: String,
        val name: String,
        val state: String, // probing/queued/downloading/paused/done/error
        val downloaded: Long,
        val total: Long,
        val speed: Double,
        val upSpeed: Double,
        val uploaded: Long,
        val eta: Long,
        val segments: Int,
        val segDetail: List<Segment>,
        val error: String?,
        val notice: String?,
        val path: String?,
        /** 核心累计的实际下载用时（秒），暂停不计；旧核心没这字段时为 0。 */
        val elapsedSec: Long = 0,
        /** 核心按分类表匹配出的分类名；旧核心没这字段时本地按扩展名推。 */
        val categoryName: String? = null,
        val finishedAt: Long = 0,
        val seedingFlag: Boolean? = null,
        /** 单任务限速 KB/s，0 = 不限（核心支持时下发）。 */
        val speedLimitKbps: Long = 0,
        /** 当前活跃连接数（核心真实下发，不再拿累计段数冒充）。 */
        val activeConnections: Int = 0,
        /** 当前活跃分段数。 */
        val activeSegments: Int = 0,
        /** 总分段数。 */
        val totalSegments: Int = 0,
        /** 本任务实际用的分段模式 smart/max/fixed。 */
        val segmentMode: String = "",
        /** 本任务连接上限。 */
        val threadsLimit: Int = 0,
        /** 哈希校验结果：true 通过 / false 不一致 / null 未校验或未知。 */
        val hashOk: Boolean? = null,
        /** 期望的 SHA-256（核心下发时）。 */
        val expectedSha256: String? = null,
        /** 定时开始时间（毫秒），0 = 非定时；以核心为准。 */
        val scheduledAtMillis: Long = 0,
        /** P0-3 判读字段（核心下发同名字段，旧核心缺省 0/空）：智能模式当前放行连接数。 */
        val allowed: Int = 0,
        /** 当前并发上限，0 = 不限。 */
        val connCap: Int = 0,
        /** 上限来源（如 403/429/503/host/manual，核心定口径；空 = 未下发/无上限）。 */
        val capSource: String = "",
        /** 本任务累计撞 403/429/503 次数（核心计数）。 */
        val http403: Int = 0,
        val http429: Int = 0,
        val http503: Int = 0,
        /** 实际 SHA-256（核心下发时，批7 P1-31）；旧核心缺省 null。 */
        val hashSha256: String? = null,
        val autoRetryCount: Int = 0,
        val nextRetryAtMillis: Long = 0,
        /** 添加时间（核心补 created_at 后下发）；0 = 旧任务未知，不编造。 */
        val createdAtMillis: Long = 0,
        /** 靠 Cookie/请求头才能下（核心只下发有没有，批2 P0-28）。 */
        val hasHeaders: Boolean = false,
        /** 已知私有种子（核心下发，批2 P0-28）。 */
        val isPrivate: Boolean = false,
        /** 已降级顺序模式（不支持 Range，批6 P1-48）。 */
        val sequentialMode: Boolean = false,
        val note: String = "",
        val tags: List<String> = emptyList(),
        /** 核心 error_code（批A A13）：旧核心/无错误时为空串，界面按码给中文提示。 */
        val errorCode: String = "",
    ) {
        /** 按 error_code 的中文处置提示；无码/未知码为 null（界面退回 error 文案）。 */
        val errorHint: String? get() = errorCodeHint(errorCode)
        /** 展示用错误：核心文案优先，没有文案时用 error_code 映射，不空白。 */
        val displayError: String? get() = error?.takeIf { it.isNotBlank() } ?: errorHint
        val progress: Float
            get() = if (total > 0) (downloaded.toFloat() / total).coerceIn(0f, 1f) else 0f
        val seeding: Boolean get() = seedingFlag ?: (kind == "torrent" && state == "done")
        // 分类只认核心下发的 category，不再本地按扩展名重算，避免自定义分类被串类；
        // 核心没下发时归「其他」，不猜。
        val category: String get() = categoryName?.takeIf { it.isNotEmpty() } ?: "其他"
        val active: Boolean get() = state == "downloading" || state == "probing" || state == "queued"
        val activeDownload: Boolean get() = active
        val activeSeeding: Boolean get() = seeding
    }

    /** 自定义分类：名称 + 匹配扩展名 + 保存目录（相对下载目录的子文件夹名，或绝对路径；留空用分类名）。 */
    data class Category(
        val name: String,
        val extensions: List<String> = emptyList(),
        val dir: String = "",
    )

    fun defaultCategories(): List<Category> = listOf(
        Category("视频", listOf("mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "ts", "rmvb")),
        Category("音频", listOf("mp3", "flac", "wav", "aac", "ogg", "m4a", "wma", "opus")),
        Category("图片", listOf("jpg", "jpeg", "png", "gif", "webp", "bmp", "svg", "ico", "tiff")),
        Category("文档", listOf("pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "epub", "mobi", "csv", "rtf")),
        Category("压缩包", listOf("zip", "rar", "7z", "tar", "gz", "xz", "bz2", "zst", "iso")),
        Category("程序", listOf("exe", "msi", "apk", "dmg", "deb", "rpm", "appimage", "bat", "sh")),
        Category("其他", emptyList()),
    )

    data class Settings(
        val threads: Int = 8,
        val classify: Boolean = true,
        val clipboardWatch: Boolean = true,
        val downloadDir: String = "",
        val maxConcurrent: Int = 3,
        val speedLimitKbps: Long = 0,
        val proxyUrl: String = "",
        val connectTimeoutSecs: Int = 15,
        val retryCount: Int = 5,
        val notifyOnComplete: Boolean = true,
        // ---- v0.2.3 核心已有 ----
        val categories: List<Category> = defaultCategories(),
        val fileExists: String = "rename", // rename / overwrite / skip
        val userAgent: String = "smart", // smart/chrome/firefox/edge/safari/blankdown/custom
        val userAgentCustom: String = "",
        val notifyProgress: Boolean = true,
        val notifyOnError: Boolean = true,
        val keepAwake: Boolean = false,
        val resumeOnStart: Boolean = false,
        val autoCleanDoneDays: Long = 0,
        val btEnabled: Boolean = true,
        val btDht: Boolean = true,
        val btSeedEnabled: Boolean = true,
        val btSeedRatioX100: Long = 0,
        val btSeedTimeMins: Long = 0,
        val btUploadLimitKbps: Long = 0,
        val btTrackers: String = "",
        // ---- 核心后续新增（容错：缺字段取默认，保存照发）----
        val retryIntervalSecs: Int = 1, // 与核心默认对齐（批2 P0-26）
        val followLastDir: Boolean = false,
        val silentDownload: Boolean = false,
        /** 剪贴板监视的扩展名（逗号分隔）；核心默认预置常用类型。 */
        val clipboardExtensions: String = "",
        /** false = 还没手动改过，用核心预置；true = 以 clipboardExtensions 为准（空 = 全部提示）。 */
        val clipboardExtensionsSet: Boolean = false,
        val hashCheck: Boolean = false,
        val wifiOnly: Boolean = false,
        /** 低电量自动停止阈值（百分比），0 = 关闭；守护按此值真生效。 */
        val lowBatteryPercent: Int = 20, // 核心默认 20，0=显式关闭（批2 P0-26）
        /** 分段模式：smart 智能 / max 极速 / fixed 固定。 */
        val segmentMode: String = "smart",
        /** 固定分段时的段数 1..128。 */
        val fixedSegments: Int = 32, // 与核心默认对齐（批2 P0-26）
        /** 智能选择线程：连接上限自动调整，默认开；关掉用 threads 手动固定。 */
        val threadsAuto: Boolean = true,
        /** 代理密码在保险柜里解不开（换机/密钥失效），界面提示重填，不崩。 */
        val proxyPasswordNeedsRefill: Boolean = false,
        /** 普通文件下完自动打开（默认关，前台才跳，后台走通知动作）。 */
        val autoOpenOnComplete: Boolean = false,
        /** APK 下完自动拉起系统安装器（默认关，只拉起不静默安装）。 */
        val autoInstallApk: Boolean = false,
        /** 断网自动重试（核心真生效，批2 P1-15 补界面模型）。 */
        val networkAutoRetry: Boolean = true,
        /** 自动镜像总开关（v0.2.21，默认关）：开后命中规则的链接改走镜像源，界面须先明示确认。 */
        val mirrorEnabled: Boolean = false,
        /** 自定义镜像规则文本，每行「名称|匹配|模板」；空 = 无自定义规则。 */
        val mirrorRules: String = "",
        /** 预置镜像规则开关（默认开，仅 mirrorEnabled 开时生效）。 */
        val mirrorPresetEnabled: Boolean = true,
        /** 全局连接上限（所有任务合计）8..512，默认 96，防连接爆炸。 */
        val globalConnLimit: Int = 96,
    )

    // categoryOf 只读不改，共用一份默认分类表，别每次调用重建 7 个分类的列表
    private val cachedDefaultCategories: List<Category> by lazy { defaultCategories() }

    fun categoryOf(filename: String): String {
        val ext = filename.substringAfterLast('.', "").lowercase()
        return cachedDefaultCategories.firstOrNull { ext.isNotEmpty() && ext in it.extensions }?.name ?: "其他"
    }

    /** JSONObject 的 null 用 optString 会变成字符串 "null"，必须先判 isNull。 */
    private fun JSONObject.optNullableString(name: String): String? =
        if (isNull(name)) null else optString(name).ifEmpty { null }?.takeIf { it != "null" }

    /** 容错读字符串：核心若把某字段做成数组（如 clipboard_extensions），拼成逗号串。 */
    private fun JSONObject.optStringOrArray(name: String): String {
        if (isNull(name)) return ""
        optJSONArray(name)?.let { arr ->
            return (0 until arr.length()).mapNotNull { arr.optString(it).takeIf { s -> s.isNotEmpty() && s != "null" } }
                .joinToString(",")
        }
        return optString(name).takeIf { it != "null" } ?: ""
    }

    /** 返回 (HTTP 状态码, 正文)；连不上返回 null。404 等错误码也返回，方便调用方判断接口存不存在。 */
    private fun requestRaw(
        method: String, path: String, body: JSONObject? = null, readTimeoutMs: Int = 8000,
    ): Pair<Int, String>? {
        val startedAt = System.currentTimeMillis()
        val first = requestOnce(method, path, body, token(), readTimeoutMs)
        // 令牌过期/核心重启换了令牌：清缓存重读文件再试一次
        if (first != null && (first.first == 401 || first.first == 403)) {
            invalidateToken()
            invalidateBase()
            val retry = requestOnce(method, path, body, token(), readTimeoutMs)
            if (retry != null) return retry
        }
        // 核心重启换了随机端口、缓存里还是旧端口：连接被拒是立刻失败的，
        // 失效端口缓存后 GET 再试一次就能跟上新端口，不用等 10 秒缓存过期。
        // 只重试 GET（无副作用）；失败耗时超过 1 秒说明是超时不是端口不对，不重试
        // 免得把一次慢请求拖成两次。POST 不重试，怕请求其实到了核心、重试变重复添加。
        if (first == null && method == "GET" &&
            System.currentTimeMillis() - startedAt < 1000L
        ) {
            invalidateBase()
            return requestOnce(method, path, body, token(), readTimeoutMs)
        }
        return first
    }

    private fun requestOnce(
        method: String, path: String, body: JSONObject?, tok: String?, readTimeoutMs: Int = 8000,
    ): Pair<Int, String>? {
        return try {
            val conn = URL(base() + path).openConnection() as HttpURLConnection
            conn.requestMethod = method
            conn.connectTimeout = 3000
            conn.readTimeout = readTimeoutMs
            if (!tok.isNullOrEmpty()) conn.setRequestProperty("X-BlankDown-Token", tok)
            if (body != null) {
                conn.doOutput = true
                conn.setRequestProperty("Content-Type", "application/json")
                conn.outputStream.use { it.write(body.toString().toByteArray(Charsets.UTF_8)) }
            }
            val code = conn.responseCode
            val stream = if (code in 200..299) conn.inputStream else conn.errorStream
            // 读完并关流、不断开连接：HttpURLConnection 的连接池能复用这条
            // localhost 连接，轮询不用每秒新建好几条 TCP。旧版 readText 后
            // 直接 disconnect，每次请求都新建连接还把流晾着没关。
            val text = stream?.bufferedReader(Charsets.UTF_8)?.use { it.readText() } ?: ""
            code to text
        } catch (e: Exception) {
            null
        }
    }

    private fun request(method: String, path: String, body: JSONObject? = null): String? {
        val (code, text) = requestRaw(method, path, body) ?: return null
        return if (code in 200..299) text else null
    }

    /**
     * 拉任务列表。light=true 时不组装 segDetail（分段明细）：服务轮询、剪贴板
     * 已下过判断、闹钟唤醒都用不上分段明细，旧版每秒把每任务最多上百个
     * Segment 对象白组装一遍。界面列表/详情要画分段格子，用默认完整版。
     */
    fun fetchTasks(light: Boolean = false): List<Task>? {
        val text = (if (light) request("GET", "/api/tasks?light=1") else null)
            ?: request("GET", "/api/tasks") ?: return null
        return try {
            val arr = JSONObject(text).optJSONArray("tasks") ?: return emptyList()
            (0 until arr.length()).map { i ->
                val o = arr.getJSONObject(i)
                val segs = o.optJSONArray("seg_detail")
                Task(
                    id = o.optLong("id"),
                    kind = o.optString("kind", "http"),
                    url = o.optString("url"),
                    name = o.optString("name", "未命名"),
                    state = o.optString("state", "probing"),
                    downloaded = o.optLong("downloaded"),
                    total = o.optLong("total"),
                    speed = o.optDouble("speed", 0.0),
                    upSpeed = o.optDouble("up_speed", 0.0),
                    uploaded = o.optLong("uploaded"),
                    eta = o.optLong("eta"),
                    segments = o.optInt("segments"),
                    segDetail = if (light || segs == null) emptyList() else (0 until segs.length()).map { j ->
                        val s = segs.getJSONObject(j)
                        Segment(s.optLong("start"), s.optLong("end"), s.optLong("done"), s.optBoolean("active"))
                    },
                    error = o.optNullableString("error"),
                    notice = o.optNullableString("notice"),
                    path = o.optNullableString("path"),
                    elapsedSec = o.optLong("elapsed_sec", 0),
                    categoryName = o.optNullableString("category"),
                    finishedAt = o.optLong("finished_at", 0),
                    seedingFlag = if (o.has("seeding") && !o.isNull("seeding")) o.optBoolean("seeding") else null,
                    speedLimitKbps = when {
                        o.has("speed_limit_kbps") -> o.optLong("speed_limit_kbps", 0)
                        o.has("limit_kbps") -> o.optLong("limit_kbps", 0)
                        else -> 0
                    },
                    activeConnections = o.optInt("active_connections", 0),
                    activeSegments = o.optInt("active_segments", 0),
                    totalSegments = o.optInt("total_segments", 0),
                    segmentMode = o.optString("segment_mode").takeIf { it != "null" } ?: "",
                    threadsLimit = o.optInt("threads_limit", 0),
                    hashOk = if (o.has("hash_ok") && !o.isNull("hash_ok")) o.optBoolean("hash_ok") else null,
                    expectedSha256 = o.optNullableString("expected_sha256"),
                    scheduledAtMillis = run {
                        val v = when {
                            o.has("scheduled_at_ms") -> o.optLong("scheduled_at_ms", 0)
                            o.has("scheduled_at") -> o.optLong("scheduled_at", 0)
                            else -> 0L
                        }
                        // 秒级时间戳转毫秒（1e11 以下按秒算）
                        if (v in 1 until 100_000_000_000L) v * 1000 else v
                    },
                    // P0-3：解析容缺省，旧核心没下发时 0/空，不崩不猜
                    allowed = o.optInt("allowed", 0),
                    connCap = o.optInt("conn_cap", 0),
                    capSource = o.optString("cap_source").takeIf { it != "null" } ?: "",
                    http403 = o.optInt("http_403", 0),
                    http429 = o.optInt("http_429", 0),
                    http503 = o.optInt("http_503", 0),
                    hashSha256 = o.optNullableString("hash_sha256"),
                    autoRetryCount = o.optInt("auto_retry_count", 0),
                    nextRetryAtMillis = o.optLong("next_retry_at_ms", o.optLong("next_retry_at", 0)),
                    createdAtMillis = o.optLong("created_at_ms", o.optLong("created_at", 0))
                        .let { if (it in 1 until 100_000_000_000L) it * 1000 else it },
                    hasHeaders = o.optBoolean("has_headers", false),
                    isPrivate = o.optBoolean("is_private", o.optBoolean("private", false)),
                    sequentialMode = o.optBoolean("sequential_mode", false),
                    errorCode = o.optString("error_code").takeIf { it != "null" } ?: "",
                    note = o.optString("note").takeIf { it != "null" } ?: "",
                    tags = o.optJSONArray("tags")?.let { arr ->
                        (0 until arr.length()).mapNotNull { arr.optString(it).takeIf { t -> t.isNotEmpty() } }
                    } ?: emptyList(),
                )
            }
        } catch (e: Exception) {
            null
        }
    }

    /** 返回 null 表示成功，否则是给用户看的失败原因（无效链接不建任务）。 */
    fun add(url: String): String? = addWithOptions(url, null, null)

    /** 再下一份/仍然下载：不删旧任务旧文件，新建任务、文件名冲突自动加后缀。 */
    fun addDuplicate(url: String): String? =
        addInternal(url, null, null, 0L, null, allowDuplicate = true)

    /**
     * 添加任务，可带保存目录/文件名（核心支持时生效；旧核心忽略多余字段）。
     * 返回 null 成功，否则失败原因。
     */
    fun addWithOptions(url: String, dir: String?, filename: String?): String? =
        addInternal(url, dir, filename, 0L, null)

    /** 带期望 SHA-256 添加（批4 P0-10 界面入口）；格式不对当场拦。 */
    fun addWithHash(url: String, expectedSha256: String?, delayMinutes: Int = 0): String? {
        val hash = expectedSha256?.trim()?.lowercase()?.takeIf { it.isNotEmpty() }
        if (hash != null && !(hash.length == 64 && hash.all { it in '0'..'9' || it in 'a'..'f' })) {
            return "期望哈希格式不对：要 64 位十六进制 SHA-256，没有创建任务。"
        }
        val at = if (delayMinutes > 0) System.currentTimeMillis() + delayMinutes * 60_000L else 0L
        return addInternal(url, null, null, at, null, expectedSha256 = hash)
    }

    /**
     * 定时下载：scheduled_at 交给核心统一管理（秒 + 毫秒两种字段都带，核心认哪种用哪种），
     * 界面/服务只负责 AlarmManager 到点唤醒进程，不再各记一套。
     */
    fun addScheduled(url: String, atMillis: Long): String? =
        addInternal(url, null, null, atMillis, null)

    /**
     * .torrent 原始字节添加（批A P0-7）：url 只带裸 btih 供核心路由/去重，
     * 种子本体走 torrent_bytes_b64，核心从字节解析 private/tracker/webseed
     * 并选私有会话——private 种子不进公开会话、不拼 tr= 泄 passkey。
     */
    fun addTorrent(info: TorrentMagnet.TorrentInfo): String? =
        addInternal(info.magnet, null, null, 0L, info)

    private fun addInternal(
        url: String, dir: String?, filename: String?,
        scheduledAtMillis: Long, torrent: TorrentMagnet.TorrentInfo?,
        allowDuplicate: Boolean = false,
        expectedSha256: String? = null,
    ): String? {
        if (!isValidLink(url)) return "这不是有效的下载链接（要 http/https 直链或带哈希的磁力链接），没有创建任务。"
        // 磁力先清洗再交核心：剥 so=（防无上限展开爆内存）、剥坏 btmh、规范 xt 写法
        val body = JSONObject().put("url", cleanMagnetLink(url) ?: url.trim())
        if (allowDuplicate) body.put("allow_duplicate", true)
        if (!expectedSha256.isNullOrEmpty()) body.put("expected_sha256", expectedSha256)
        if (scheduledAtMillis > 0) {
            body.put("scheduled_at", scheduledAtMillis / 1000)
            body.put("scheduled_at_ms", scheduledAtMillis)
        }
        if (torrent != null) {
            // 只发原始字节：trackers/webseeds 不再单发（核心从字节解析，
            // 单发会把带 passkey 的私有 tracker 持久化进任务记录）
            body.put("torrent_bytes_b64", TorrentMagnet.base64(torrent.rawBytes))
            body.put("torrent_source", "file")
            body.put("private", torrent.isPrivate)
            body.put("torrent_private", torrent.isPrivate)
        }
        if (!dir.isNullOrEmpty()) {
            body.put("dir", dir)
            body.put("download_dir", dir)
            body.put("save_dir", dir)
        }
        if (!filename.isNullOrEmpty()) {
            body.put("filename", filename)
            body.put("name", filename)
        }
        val (code, text) = requestRaw("POST", "/api/add", body)
            ?: return "下载核心没响应（连不上本机核心服务），稍等一下再试；还不行就把应用从最近任务划掉重开。"
        if (code !in 200..299) {
            val detail = try {
                JSONObject(text).optNullableString("error")
            } catch (e: Exception) { null }
            return detail ?: "添加失败（核心返回 $code），稍后再试。"
        }
        return try {
            val o = JSONObject(text)
            if (o.optBoolean("ok")) null else o.optNullableString("error") ?: "添加失败。"
        } catch (e: Exception) {
            "添加失败。"
        }
    }

    /**
     * 从带标题/说明的分享文本里提取第一条下载链接（外部分享、剪贴板、导入列表都用它）。
     * 提取不到返回 null；www. 开头的补 https://。
     */
    fun extractLink(text: String): String? = extractLinks(text).firstOrNull()

    // 链接正则只编译一次，剪贴板/分享每次识别不再重编译
    private val linkRegex = Regex(
        "(magnet:\\?[^\\s\"'<>]+|https?://[^\\s\"'<>]+|www\\.[^\\s\"'<>]+)",
        RegexOption.IGNORE_CASE,
    )

    /**
     * 多链接批量识别（批6 P1-10/P1-19 口径）：去尾标点补全角/反引号/星号、
     * &amp; 还原、裸汉字粘连截断、大小写不敏感；去重保序，上限明示由调用方报。
     */
    fun extractLinks(text: String, limit: Int = 50): List<String> {
        val cleaned = text.replace("&amp;", "&").replace("&AMP;", "&")
        val out = LinkedHashSet<String>()
        for (m in linkRegex.findAll(cleaned)) {
            var link = m.value.trimEnd(
                ')', ']', '}', '>', '。', '，', '；', '、', '」', '』', '】', '》',
                '！', '？', '：', '`', '*', '_', '|', '~', '.', ',', ';', '…',
            )
            // 裸汉字粘连（app.apk提取码1234）：在第一个汉字处截断
            val hanIndex = link.indexOfFirst { it.code in 0x4E00..0x9FFF }
            if (hanIndex > 0) link = link.substring(0, hanIndex)
                .trimEnd('.', ',', ';', '。', '，')
            if (link.startsWith("www.", ignoreCase = true)) link = "https://" + link.substring(4)
            if (isValidLink(link)) out.add(cleanMagnetLink(link) ?: link)
            if (out.size >= limit) break
        }
        return out.toList()
    }

    /** 百分号解码（仅 ASCII）：判断编码绕过的参数名/值用，解不了的原样留。 */
    private fun percentDecodeAscii(text: String): String {
        if (!text.contains('%')) return text
        val out = StringBuilder(text.length)
        var i = 0
        while (i < text.length) {
            val c = text[i]
            if (c == '%' && i + 2 < text.length) {
                val v = text.substring(i + 1, i + 3).toIntOrNull(16)
                if (v != null && v in 0..127) {
                    out.append(v.toChar())
                    i += 3
                    continue
                }
            }
            out.append(c)
            i++
        }
        return out.toString()
    }

    private fun isExactBtih(hash: String): Boolean =
        (hash.length == 40 && hash.all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }) ||
            (hash.length == 32 && hash.all { it in 'A'..'Z' || it in 'a'..'z' || it in '2'..'7' })

    private fun isExactBtmh(hash: String): Boolean =
        hash.length == 68 && hash.startsWith("1220") &&
            hash.substring(4).all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }

    /**
     * 磁力清洗+精确校验（P0-8，与核心同步口径）。返回可安全交核心的规范串，
     * 不是合格磁力返回 null：
     * - 剥全部 so= 参数（含 %73o=、so%3D 等编码绕过）：so 让引擎无上限展开
     *   文件下标会爆内存，且分享链接不该替用户选文件；
     * - btih 精确 40 位 hex 或 32 位 base32（截断/垃圾 hash 当场拒）；
     * - btmh 精确 1220+64 位 hex；坏 btmh（截断/56 位 base32 等会让引擎
     *   panic 的形态）直接剥掉，不拖死带好 btih 的混合链接；
     * - 纯 v2（只有 btmh、没有 btih）拒：当前引擎只支持 v1/混合；
     * - 有坏 btih 又有好 btih 时整条拒（多半是两条链接粘连，不猜哪个对）；
     * - xt 参数名/URN 大小写与百分号编码规范化（base32 hash 转大写，
     *   引擎只认大写 base32），其余参数（dn/tr 等）原样保留。
     */
    fun cleanMagnetLink(raw: String): String? {
        val t = raw.trim()
        if (!t.startsWith("magnet:?", ignoreCase = true)) return null
        if (t.any { it.isWhitespace() }) return null
        val query = t.substring("magnet:?".length)
        var goodBtih = 0
        var badBtih = 0
        val kept = ArrayList<String>()
        for (param in query.split('&')) {
            if (param.isEmpty()) continue
            val decoded = percentDecodeAscii(param)
            val eq = decoded.indexOf('=')
            val key = if (eq >= 0) decoded.substring(0, eq) else decoded
            // so= 一律剥（key 解码后判，编码绕过也算）
            if (key.equals("so", ignoreCase = true)) continue
            if (key.equals("xt", ignoreCase = true) && eq >= 0) {
                val value = decoded.substring(eq + 1)
                val lowerValue = value.lowercase()
                when {
                    lowerValue.startsWith("urn:btih:") -> {
                        val hash = value.substring("urn:btih:".length)
                        if (isExactBtih(hash)) {
                            goodBtih++
                            // 32 位 base32 引擎只认大写；40 位 hex 原样
                            val normalized = if (hash.length == 32) hash.uppercase() else hash
                            kept.add("xt=urn:btih:$normalized")
                        } else {
                            badBtih++
                        }
                    }
                    lowerValue.startsWith("urn:btmh:") -> {
                        val hash = value.substring("urn:btmh:".length)
                        // 坏 btmh 剥掉（不进 kept），好 btmh 规范化保留
                        if (isExactBtmh(hash)) kept.add("xt=urn:btmh:$hash")
                    }
                    else -> kept.add(param)
                }
            } else {
                kept.add(param)
            }
        }
        // 纯 v2 / 无好 btih / 好坏 btih 并存：拒
        if (goodBtih == 0 || badBtih > 0) return null
        val cleaned = "magnet:?" + kept.joinToString("&")
        if (cleaned.length < 10 || cleaned.length > 65536) return null // 长磁力放宽 64KB（批3 P1-22）
        return cleaned
    }

    fun isValidLink(raw: String): Boolean {
        val t = raw.trim()
        if (t.equals("null", true) || t.any { it.isWhitespace() }) return false
        // 磁力先剥 so= 再判断（长度也按剥完算），与 cleanMagnetLink 同一口径
        if (t.startsWith("magnet:?", ignoreCase = true)) return cleanMagnetLink(t) != null
        if (t.length < 10 || t.length > 4096) return false
        val rest = when {
            t.startsWith("https://", ignoreCase = true) -> t.substring(8)
            t.startsWith("http://", ignoreCase = true) -> t.substring(7)
            else -> return false
        }
        val host = rest.substringBefore('/').substringBefore('?').substringBefore('#')
            .substringAfterLast('@').substringBefore(':')
        if (host.isEmpty() || host.startsWith(".") || host.endsWith(".") || host.contains("..")) return false
        if (host == "localhost") return true
        if (!host.contains('.') || !host.all { it.isLetterOrDigit() || it == '.' || it == '-' }) return false
        val parts = host.split('.')
        if (parts.size == 4 && parts.all { it.isNotEmpty() && it.all { c -> c.isDigit() } }) return true
        val tld = parts.last()
        return tld.length >= 2 && tld.all { it.isLetter() }
    }

    /**
     * error_code -> 中文处置提示（批A A13）。码表与核心 lib.rs 对齐：
     * 非 HTTP 七码（enospc/hash_mismatch/part_missing/login_page/write_error/
     * multipart_byteranges/content_encoding_unsupported）+ HTTP 八码
     * （http_401/403/404/410/416/429/503/other）。未知码返回 null，
     * 界面退回核心 error 文案，不编造。
     */
    fun errorCodeHint(code: String?): String? = when (code?.trim()?.lowercase()) {
        "enospc" -> "磁盘空间不够了，任务已暂停。清出空间后点继续，不用重新下载。"
        "hash_mismatch" -> "文件校验和对不上，下载到的内容和预期不一致。删掉重下，或核对链接是不是换版了。"
        "part_missing" -> "未完成文件不见了（可能被清理或移动），没法续传，只能重新下载。"
        "login_page" -> "链接打开的是登录页不是文件。先在浏览器登录后复制真实下载链接再添加。"
        "write_error" -> "写文件失败（存储不可用或权限问题）。检查下载目录还能不能写，再重试。"
        "multipart_byteranges" -> "服务器把分段打包成特殊格式返回，不是文件本身，已拒绝写盘。换个直链再试。"
        "content_encoding_unsupported" -> "服务器强制用当前版本解不了的压缩编码传输，已拒绝写盘。换个直链或稍后再试。"
        "http_401" -> "需要登录或链接已过期（401）。重新复制带登录状态的下载链接。"
        "http_403" -> "服务器拒绝访问（403），链接可能过期或需要登录。换新链接再试。"
        "http_404" -> "文件不存在（404），链接已失效。确认链接没复制错，或换个来源。"
        "http_410" -> "文件已被删除（410），链接失效，换个来源。"
        "http_416" -> "续传位置对不上（416），文件可能已换版。删掉任务重新添加。"
        "http_429" -> "请求太频繁被限流（429），已自动放慢稍后继续，不用手动重试。"
        "http_503" -> "服务器暂时不可用（503），稍后自动重试。"
        "http_other" -> "服务器返回了错误，链接可能已失效或需要登录。换新链接再试。"
        else -> null
    }

    /** 与核心 is_permanent_error_code 同口径：这些码自动重试只会撞墙，等用户处置。 */
    fun isPermanentErrorCode(code: String?): Boolean =
        code?.trim()?.lowercase() in setOf(
            "enospc", "write_error", "content_encoding_unsupported",
            "multipart_byteranges", "login_page", "part_missing", "hash_mismatch",
        )

    /** base32（A-Z2-7）解码成字节；非法字符/长度返回 null。磁力 btih 规范化用。 */
    fun base32Decode(text: String): ByteArray? {
        val t = text.trim().uppercase().trimEnd('=')
        if (t.isEmpty()) return null
        val out = ArrayList<Byte>(t.length * 5 / 8)
        var buffer = 0
        var bits = 0
        for (c in t) {
            val v = when (c) {
                in 'A'..'Z' -> c - 'A'
                in '2'..'7' -> c - '2' + 26
                else -> return null
            }
            buffer = (buffer shl 5) or v
            bits += 5
            if (bits >= 8) {
                bits -= 8
                out.add(((buffer shr bits) and 0xFF).toByte())
            }
        }
        return ByteArray(out.size) { out[it] }
    }

    /** 百分号规范化（与核心 normalize_percent 同口径）：十六进制大写，可选解未保留字符。 */
    private fun normalizePercent(text: String, decodeUnreserved: Boolean): String {
        if (!text.contains('%')) return text
        val out = StringBuilder(text.length)
        var i = 0
        while (i < text.length) {
            val c = text[i]
            if (c == '%' && i + 2 < text.length) {
                val v = text.substring(i + 1, i + 3).toIntOrNull(16)
                if (v != null) {
                    val ch = v.toChar()
                    if (decodeUnreserved && (ch.isLetterOrDigit() && ch.code < 128 ||
                            ch == '-' || ch == '.' || ch == '_' || ch == '~')
                    ) {
                        out.append(ch)
                    } else {
                        out.append('%').append(text.substring(i + 1, i + 3).uppercase())
                    }
                    i += 3
                    continue
                }
            }
            out.append(c)
            i++
        }
        return out.toString()
    }

    /**
     * 去重键，与核心 link_dedup_key 同口径（批A B8 安卓侧对齐，ImportPreviewLogic
     * 的 dedupeKey 应改为委托本函数）：
     * - 磁力只取 xt btih，32 位 base32 转 40 位 hex（与 hex 写法同键）；
     * - http/https 不等价（scheme 原样保留小写）；
     * - host 小写、剥尾点；默认端口只剥本 scheme 的（http:80 / https:443，
     *   http:443、https:80 保留）；IPv6 host 带方括号不切碎；
     * - userinfo 保留（核心 url 串保留，带不同账号不算同一链接）；
     * - fragment 剥掉；路径百分号解未保留字符，query 只统一十六进制大小写、
     *   不排序不解码（签名参数顺序可能参与签名）。
     */
    fun linkDedupKey(url: String): String {
        val t = url.trim()
        if (t.startsWith("magnet:", ignoreCase = true)) {
            val hash = Regex("xt=urn:btih:([A-Za-z0-9]+)", RegexOption.IGNORE_CASE)
                .find(t)?.groupValues?.get(1)
            if (hash != null) {
                if (hash.length == 32) {
                    base32Decode(hash)?.takeIf { it.size == 20 }?.let { bytes ->
                        return "magnet:" + bytes.joinToString("") { "%02x".format(it) }
                    }
                }
                return "magnet:" + hash.lowercase()
            }
            return "magnet:" + t.lowercase()
        }
        val noFrag = t.substringBefore('#')
        val schemeEnd = noFrag.indexOf("://")
        if (schemeEnd < 0) return noFrag
        val scheme = noFrag.substring(0, schemeEnd).lowercase()
        val rest = noFrag.substring(schemeEnd + 3)
        val authorityEnd = rest.indexOfFirst { it == '/' || it == '?' }
            .let { if (it < 0) rest.length else it }
        val authority = rest.substring(0, authorityEnd)
        var tail = rest.substring(authorityEnd)
        val at = authority.lastIndexOf('@')
        val userInfo = if (at >= 0) authority.substring(0, at + 1) else ""
        val hostPort = if (at >= 0) authority.substring(at + 1) else authority
        val host: String
        val port: String
        if (hostPort.startsWith("[")) {
            val close = hostPort.indexOf(']')
            if (close < 0) return noFrag
            host = hostPort.substring(0, close + 1).lowercase()
            port = if (close + 1 < hostPort.length && hostPort[close + 1] == ':') {
                hostPort.substring(close + 2)
            } else ""
        } else {
            host = hostPort.substringBefore(':').lowercase().trimEnd('.')
            port = hostPort.substringAfter(':', "")
        }
        val isDefaultPort = (scheme == "http" && port == "80") ||
            (scheme == "https" && port == "443")
        val portPart = if (port.isEmpty() || isDefaultPort) "" else ":$port"
        if (tail.isEmpty()) tail = "/"
        val q = tail.indexOf('?')
        tail = if (q >= 0) {
            normalizePercent(tail.substring(0, q), decodeUnreserved = true) +
                "?" + normalizePercent(tail.substring(q + 1), decodeUnreserved = false)
        } else {
            normalizePercent(tail, decodeUnreserved = true)
        }
        return "$scheme://$userInfo$host$portPart$tail"
    }

    /**
     * 核心响应是否真成功：核心所有响应都是 HTTP 200，成败在 body 的
     * ok 字段里（json_response 不设状态码）。旧版只看 HTTP 层，删除
     * 不存在的任务/暂停失败都报成功（假成功）。无 ok 字段按旧核心
     * 兼容算成功；纯字符串判定不依赖 org.json，单测可覆盖。
     */
    fun responseOk(text: String?): Boolean =
        text != null && !Regex(""""ok"\s*:\s*false""").containsMatchIn(text)

    fun taskAction(id: Long, action: String): Boolean =
        responseOk(request("POST", "/api/task/$id/$action", JSONObject()))

    /**
     * 全部暂停走核心批量端点 POST /api/tasks/pause-all（P0-21）：核心一次
     * 停掉下载中/探测中/排队/定时/做种，不再逐个 pause（暂停一个拉起排队
     * 一个、定时漏暂停）。返回核心实际暂停条数（响应 count），失败 -1。
     */
    fun pauseAll(): Int = bulkTaskAction("/api/tasks/pause-all")

    /** 全部继续走 POST /api/tasks/resume-all：核心继续已暂停/失败，定时的尊重原定时间。返回实际条数，失败 -1。 */
    fun resumeAll(): Int = bulkTaskAction("/api/tasks/resume-all")

    private fun bulkTaskAction(path: String): Int {
        val text = request("POST", path, JSONObject()) ?: return -1
        return try {
            val o = JSONObject(text)
            if (o.has("ok") && !o.optBoolean("ok")) -1
            else if (o.has("count")) o.optInt("count", -1)
            else -1 // 没回条数就没法对账，按失败处理让界面退回乐观状态
        } catch (e: Exception) {
            -1
        }
    }

    /** 删除任务；deleteFile=true 连下好的文件一起删。核心回 ok:false（如任务不存在）算失败不假报。 */
    fun deleteTask(id: Long, deleteFile: Boolean): Boolean =
        responseOk(
            request("POST", "/api/task/$id/delete", JSONObject().put("delete_file", deleteFile)),
        )

    /**
     * 单任务限速（KB/s，0=不限）。核心真路由只有 speed-limit（批A A13 核查），
     * 不再依次试 limit/set-limit/speed_limit 三个必然 ok:false 的假动作名。
     * 核心没回 ok:true 返回 false，界面要明说，不能假装生效。
     */
    fun setTaskSpeedLimit(id: Long, kbps: Long): Boolean {
        val body = JSONObject().put("speed_limit_kbps", kbps)
        val r = requestRaw("POST", "/api/task/$id/speed-limit", body) ?: return false
        if (r.first !in 200..299) return false
        return try { JSONObject(r.second).optBoolean("ok", false) } catch (e: Exception) { false }
    }

    /**
     * 克隆任务（批4 P1-16）：优先核心克隆端点（设置/分类/哈希/请求头一起克隆）；
     * 核心没回 ok 时退回同链接重加并明说「按新链接添加，旧设置没带过来」，不假装克隆。
     */
    fun cloneTask(task: Task): String? {
        val r = requestRaw("POST", "/api/task/${task.id}/clone", JSONObject())
        if (r != null && r.first in 200..299) {
            val ok = try { JSONObject(r.second).optBoolean("ok", false) } catch (e: Exception) { false }
            if (ok) return null
        }
        val err = addInternal(task.url, null, null, 0L, null, allowDuplicate = true)
        return err ?: "已按新链接重新添加（核心克隆还没落地，旧任务的限速/备注没带过来）。"
    }

    /** 批量操作（批8 P2-18）：核心批量端点优先，没回 ok 就逐条做并报成功数。 */
    fun batchAction(ids: List<Long>, action: String): Int {
        if (ids.isEmpty()) return 0
        val body = JSONObject().put("ids", org.json.JSONArray(ids)).put("action", action)
        val r = requestRaw("POST", "/api/tasks/batch", body)
        if (r != null && r.first in 200..299) {
            try {
                val o = JSONObject(r.second)
                if (o.optBoolean("ok", false)) {
                    // 核心批量端点回 results 逐条 ok，没有 count 字段；
                    // 旧版缺 count 就按全部成功报，单条失败被吞（假成功）。
                    val results = o.optJSONArray("results")
                    if (results != null) {
                        return (0 until results.length()).count {
                            results.optJSONObject(it)?.optBoolean("ok", false) == true
                        }
                    }
                    return o.optInt("count", ids.size)
                }
            } catch (e: Exception) { }
        }
        var ok = 0
        for (id in ids) if (taskAction(id, action)) ok++
        return ok
    }

    /**
     * 备注/标签路由（批A A5）：核心真路由是 note-tags，旧安卓发的 note
     * 核心不认、保存必失败。先发 note-tags；核心回 ok:false/404 时再试旧名
     * note 兼容可能只认旧名的核心，两端任一认即可。
     */
    fun noteTagsPaths(id: Long): List<String> =
        listOf("/api/task/$id/note-tags", "/api/task/$id/note")

    /** 备注/标签（批7 P1-44）：核心存，界面编辑；核心没回 ok 返回 false 不假装存了。 */
    fun setNoteTags(id: Long, note: String, tags: List<String>): Boolean {
        val body = JSONObject().put("note", note)
            .put("tags", org.json.JSONArray(tags))
        for (path in noteTagsPaths(id)) {
            val r = requestRaw("POST", path, body) ?: return false
            if (r.first in 200..299 &&
                try { JSONObject(r.second).optBoolean("ok", false) } catch (e: Exception) { false }
            ) return true
        }
        return false
    }

    /** 换链接（批4 P1-47）：核心 replace-url 优先，旧链接失效时保进度换新。 */
    fun replaceUrl(id: Long, newUrl: String): String? {
        if (!isValidLink(newUrl)) return "新链接格式不对，没有换。"
        val body = JSONObject().put("url", newUrl).put("new_url", newUrl)
        val r = requestRaw("POST", "/api/task/$id/replace-url", body)
        if (r != null && r.first in 200..299) {
            val o = try { JSONObject(r.second) } catch (e: Exception) { null }
            if (o?.optBoolean("ok", false) == true) return null
            val msg = o?.optString("error")?.takeIf { it.isNotEmpty() }
            if (msg != null) return "换链接被核心拒绝：$msg"
        }
        return "核心换链接还没落地，旧任务没动。可以先复制旧链接信息，再用新链接新建任务。"
    }

    /** 队列重排（批8 P2-19）：核心 reorder 优先；没回 ok 返回 false，界面保留本地顺序。 */
    fun reorderQueue(ids: List<Long>): Boolean {
        val body = JSONObject().put("ids", org.json.JSONArray(ids))
        val r = requestRaw("POST", "/api/tasks/reorder", body) ?: return false
        if (r.first !in 200..299) return false
        return try { JSONObject(r.second).optBoolean("ok", false) } catch (e: Exception) { false }
    }

    /**
     * 测代理请求字段（批A A10）：proxy_url 永远带上输入框当前值——哪怕是空串
     * （空串 = 测直连），核心据此测输入值而不是已保存设置；字段缺失才表示
     * 测已保存值。纯函数便于单测锁契约。
     */
    fun proxyTestFields(inputProxyUrl: String): Map<String, String> =
        mapOf("proxy_url" to inputProxyUrl.trim())

    /**
     * 解析测代理响应（批A A10）：耗时字段核心回 ms，旧安卓读 elapsed_ms
     * 永远读不到；两名都认、ms 优先。纯字符串解析不依赖 org.json，单测可覆盖。
     */
    fun parseProxyTestResponse(text: String, inputProxyUrl: String): String {
        val ok = Regex(""""ok"\s*:\s*true""").containsMatchIn(text)
        if (!ok) {
            val err = jsonStringField(text, "error")
            return "代理不通：${err?.takeIf { it.isNotEmpty() } ?: "核心没给出原因"}"
        }
        val input = inputProxyUrl.trim()
        if (input.isEmpty()) {
            return jsonStringField(text, "message")?.takeIf { it.isNotEmpty() }
                ?: "当前直连（没设代理），输入框是空的，测的是直连。"
        }
        val ms = Regex(""""ms"\s*:\s*(\d+)""").find(text)?.groupValues?.get(1)?.toLongOrNull()
            ?: Regex(""""elapsed_ms"\s*:\s*(\d+)""").find(text)?.groupValues?.get(1)?.toLongOrNull()
        return "代理通了${if (ms != null) "（${ms} 毫秒）" else ""}：${SecretVault.redactProxy(input)}"
    }

    /** 从 JSON 文本抠一个字符串字段（容忍转义）；抠不到返回 null。 */
    fun jsonStringField(text: String, name: String): String? {
        val m = Regex(""""${Regex.escape(name)}"\s*:\s*"((?:\\.|[^"\\])*)"""").find(text)
            ?: return null
        val raw = m.groupValues[1]
        if (!raw.contains('\\')) return raw
        val out = StringBuilder(raw.length)
        var i = 0
        while (i < raw.length) {
            val c = raw[i]
            if (c == '\\' && i + 1 < raw.length) {
                when (val n = raw[i + 1]) {
                    'n' -> { out.append('\n'); i += 2 }
                    't' -> { out.append('\t'); i += 2 }
                    'r' -> { out.append('\r'); i += 2 }
                    'u' -> {
                        val hex = raw.substring(i + 2, minOf(i + 6, raw.length))
                        val code = hex.toIntOrNull(16)
                        if (code != null && hex.length == 4) {
                            out.append(code.toChar()); i += 6
                        } else { out.append(n); i += 2 }
                    }
                    else -> { out.append(n); i += 2 }
                }
            } else {
                out.append(c); i++
            }
        }
        return out.toString()
    }

    /**
     * 测代理（批7 P1-3，批A A10 修）：测的是输入框当前值（proxy_url 随请求
     * 发给核心一次性探活、不落盘），不是已保存设置；改了没保存也能测。
     */
    fun testProxy(proxyUrl: String): String {
        val body = JSONObject()
        for ((k, v) in proxyTestFields(proxyUrl)) body.put(k, v)
        val r = requestRaw("POST", "/api/proxy/test", body)
            ?: return "下载核心没响应，没法测代理。"
        if (r.first !in 200..299) {
            return "核心测代理接口还没落地（HTTP ${r.first}）。先保存代理，再新建一个小文件任务试下。"
        }
        return parseProxyTestResponse(r.second, proxyUrl)
    }

    /** 备份预览响应拼摘要（纯函数）：核心回 tasks/duplicates/has_settings 等计数。 */
    fun backupPreviewSummary(text: String): String? {
        if (!Regex(""""ok"\s*:\s*true""").containsMatchIn(text)) return null
        fun num(name: String): Long? =
            Regex(""""$name"\s*:\s*(\d+)""").find(text)?.groupValues?.get(1)?.toLongOrNull()
        val tasks = num("tasks") ?: return null
        val dup = num("duplicates") ?: 0
        val bad = num("bad_tasks") ?: 0
        val hasSettings = Regex(""""has_settings"\s*:\s*true""").containsMatchIn(text)
        return buildString {
            append("备份里有 $tasks 个任务")
            if (dup > 0) append("，其中 $dup 个和现有任务重复")
            if (bad > 0) append("，$bad 个任务记录已损坏会跳过")
            append(if (hasSettings) "，含设置。" else "，不含设置。")
        }
    }

    /**
     * 核心备份预览（批A A13 修路由）：核心没有 /api/backup/preview，
     * 真路由是 POST /api/backup/import 带 preview:true，备份对象本身作
     * 请求体。解析不了/核心没回 ok 返回 null，界面走 legacy 通道。
     */
    fun coreBackupPreview(jsonText: String): String? {
        val body = try {
            JSONObject(jsonText).put("preview", true)
        } catch (e: Exception) {
            return null
        }
        val r = requestRaw("POST", "/api/backup/import", body) ?: return null
        if (r.first !in 200..299) return null
        return backupPreviewSummary(r.second)
    }

    /** 核心累计统计（批7 P1-43）；没回 ok 返回 null，界面只标现存记录口径。 */
    fun coreStats(): JSONObject? {
        val r = requestRaw("GET", "/api/stats", null) ?: return null
        if (r.first !in 200..299) return null
        return try {
            JSONObject(r.second).takeIf { it.optBoolean("ok", false) }
        } catch (e: Exception) {
            null
        }
    }

    /** 任务重命名（核心接口）；不支持返回 false。界面不再本地改文件名（批7 P1-31）。 */
    fun renameTask(id: Long, newName: String): Boolean {
        // 核心真路由只有 rename、只读 name/new_name（批A A13 核查），不试假动作名
        val body = JSONObject().put("name", newName)
        val r = requestRaw("POST", "/api/task/$id/rename", body) ?: return false
        if (r.first !in 200..299) return false
        return try { JSONObject(r.second).optBoolean("ok", false) } catch (e: Exception) { false }
    }

    /** 清理已完成记录（文件保留）；includeError 连失败记录一起清。返回清掉条数，失败 -1。 */
    fun clearDone(includeError: Boolean): Int {
        val text = request("POST", "/api/tasks/clear-done", JSONObject().put("include_error", includeError))
            ?: return -1
        if (!responseOk(text)) return -1
        return try { JSONObject(text).optInt("removed", 0) } catch (e: Exception) { -1 }
    }

    /** 一键把所有分类目录建出来。返回给用户看的结果说明。 */
    fun createCategoryDirs(): String {
        val text = request("POST", "/api/categories/create-dirs", JSONObject())
            ?: return "下载核心没响应，分类目录没建。"
        return try {
            val o = JSONObject(text)
            val created = o.optJSONArray("created")?.length() ?: 0
            val failedArr = o.optJSONArray("failed")
            val failed = if (failedArr == null) emptyList()
            else (0 until failedArr.length()).map { failedArr.optString(it) }
            if (failed.isEmpty()) "已建好 $created 个分类目录。"
            else "建好 $created 个，失败 ${failed.size} 个：${failed.joinToString("；")}"
        } catch (e: Exception) {
            "分类目录创建结果没读懂，去文件管理器看一眼。"
        }
    }

    fun fetchSettings(): Settings? {
        val text = request("GET", "/api/settings") ?: return null
        return try {
            val o = JSONObject(text)
            val catsArr = o.optJSONArray("categories")
            val cats = if (catsArr == null || catsArr.length() == 0) defaultCategories()
            else (0 until catsArr.length()).mapNotNull { i ->
                val c = catsArr.optJSONObject(i) ?: return@mapNotNull null
                val name = c.optString("name").trim()
                if (name.isEmpty()) return@mapNotNull null
                val extArr = c.optJSONArray("extensions")
                val exts = when {
                    extArr != null -> (0 until extArr.length())
                        .map { extArr.optString(it).trim().trimStart('.').lowercase() }
                        .filter { it.isNotEmpty() }
                    else -> c.optString("extensions").split(',', ' ', ';')
                        .map { it.trim().trimStart('.').lowercase() }.filter { it.isNotEmpty() }
                }
                Category(name, exts, c.optString("dir").takeIf { it != "null" } ?: "")
            }.ifEmpty { defaultCategories() }
            // 代理密码保险柜（v0.2.10）：核心回带密码 = 旧明文，迁移进 Keystore 加密存；
            // 核心回脱敏版（新核心落盘脱敏）= 从保险柜拼回给界面/运行时；
            // 保险柜解不开 = 标记让用户重填。
            val rawProxy = o.optString("proxy_url").takeIf { it != "null" } ?: ""
            var proxyNeedsRefill = false
            val effectiveProxy = run {
                val ctx = appContext
                val pw = SecretVault.proxyPassword(rawProxy)
                when {
                    ctx == null -> rawProxy
                    pw != null -> {
                        if (migratedProxyPassword != pw) {
                            if (SecretVault.storeProxyPassword(ctx, pw)) {
                                migratedProxyPassword = pw
                            }
                        }
                        rawProxy
                    }
                    rawProxy.contains("@") -> {
                        val stored = SecretVault.loadProxyPassword(ctx)
                        when {
                            stored == null -> rawProxy
                            stored.isEmpty() -> {
                                proxyNeedsRefill = true
                                rawProxy
                            }
                            else -> SecretVault.withProxyPassword(rawProxy, stored)
                        }
                    }
                    else -> rawProxy
                }
            }
            // 核心存的时区偏移（旧核心没这字段为 null）：与本机不一致时同步写入
            val coreTzOffsetMins =
                if (o.has("tz_offset_mins") && !o.isNull("tz_offset_mins")) {
                    o.optInt("tz_offset_mins")
                } else {
                    null
                }
            val settings = Settings(
                threads = o.optInt("threads", 8),
                classify = o.optBoolean("classify", true),
                clipboardWatch = o.optBoolean("clipboard_watch", true),
                downloadDir = o.optString("download_dir").takeIf { it != "null" } ?: "",
                maxConcurrent = o.optInt("max_concurrent", 3),
                speedLimitKbps = o.optLong("speed_limit_kbps", 0),
                proxyUrl = effectiveProxy,
                proxyPasswordNeedsRefill = proxyNeedsRefill,
                connectTimeoutSecs = o.optInt("connect_timeout_secs", 15),
                retryCount = o.optInt("retry_count", 5),
                notifyOnComplete = o.optBoolean("notify_on_complete", true),
                categories = cats,
                fileExists = o.optString("file_exists", "rename").ifEmpty { "rename" },
                userAgent = o.optString("user_agent", "smart").ifEmpty { "smart" },
                userAgentCustom = o.optString("user_agent_custom").takeIf { it != "null" } ?: "",
                notifyProgress = o.optBoolean("notify_progress", true),
                notifyOnError = o.optBoolean("notify_on_error", true),
                keepAwake = o.optBoolean("keep_awake", false),
                resumeOnStart = o.optBoolean("resume_on_start", false),
                autoCleanDoneDays = o.optLong("auto_clean_done_days", 0),
                btEnabled = o.optBoolean("bt_enabled", true),
                btDht = o.optBoolean("bt_dht", true),
                btSeedEnabled = o.optBoolean("bt_seed_enabled", true),
                btSeedRatioX100 = o.optLong("bt_seed_ratio_x100", 0),
                btSeedTimeMins = o.optLong("bt_seed_time_mins", 0),
                btUploadLimitKbps = o.optLong("bt_upload_limit_kbps", 0),
                btTrackers = o.optString("bt_trackers").takeIf { it != "null" } ?: "",
                retryIntervalSecs = o.optInt("retry_interval_secs", 1),
                followLastDir = o.optBoolean("follow_last_dir", false),
                silentDownload = o.optBoolean("silent_download", false),
                clipboardExtensions = o.optStringOrArray("clipboard_extensions"),
                clipboardExtensionsSet = o.optBoolean("clipboard_extensions_set", false),
                hashCheck = o.optBoolean("hash_check", false),
                wifiOnly = o.optBoolean("wifi_only", false),
                lowBatteryPercent = o.optInt("low_battery_percent", 20).coerceIn(0, 100),
                segmentMode = o.optString("segment_mode", "smart")
                    .takeIf { it in listOf("smart", "max", "fixed") } ?: "smart",
                fixedSegments = o.optInt("fixed_segments", 32).coerceIn(1, 128),
                threadsAuto = o.optBoolean("threads_auto", true),
                autoOpenOnComplete = o.optBoolean("auto_open_on_complete", false),
                autoInstallApk = o.optBoolean("auto_install_apk", false),
                networkAutoRetry = o.optBoolean("network_auto_retry", true),
                // v0.2.21 镜像/全局连接上限：旧核心缺字段取默认（镜像关、预置开、上限 96）
                mirrorEnabled = o.optBoolean("mirror_enabled", false),
                mirrorRules = o.optString("mirror_rules").takeIf { it != "null" } ?: "",
                mirrorPresetEnabled = o.optBoolean("mirror_preset_enabled", true),
                globalConnLimit = o.optInt("global_conn_limit", 96).coerceIn(8, 512),
            )
            syncTzOffsetIfNeeded(coreTzOffsetMins)
            settings
        } catch (e: Exception) {
            null
        }
    }

    /** 返回 null 成功，否则失败原因（代理格式不对/目录建不了等）。全字段一起发，旧核心忽略不认识的。 */
    fun saveSettings(s: Settings): String? {
        val cats = JSONArray()
        for (c in s.categories) {
            cats.put(
                JSONObject()
                    .put("name", c.name)
                    .put("extensions", JSONArray(c.extensions))
                    .put("dir", c.dir),
            )
        }
        val clipExts = s.clipboardExtensions.split(',', ' ', ';', '\n')
            .map { it.trim().trimStart('.').lowercase() }.filter { it.isNotEmpty() }
        // 代理密码先入保险柜（Keystore AES-256-GCM），再把完整 proxy_url 给核心运行时用，
        // 并带 proxy_url_runtime_only 请核心落盘时脱敏（核心契约，旧核心忽略标记）。
        var effectiveProxy = s.proxyUrl
        var proxyRuntimeOnly = false
        appContext?.let { ctx ->
            val pw = SecretVault.proxyPassword(effectiveProxy)
            when {
                pw != null -> {
                    if (SecretVault.storeProxyPassword(ctx, pw)) migratedProxyPassword = pw
                    proxyRuntimeOnly = true
                }
                effectiveProxy.contains("@") -> {
                    val stored = SecretVault.loadProxyPassword(ctx)
                    if (!stored.isNullOrEmpty()) {
                        effectiveProxy = SecretVault.withProxyPassword(effectiveProxy, stored)
                        proxyRuntimeOnly = true
                    }
                }
                else -> {
                    // 代理清空/换成无账号代理：旧密码一并清掉，不留孤儿密文
                    SecretVault.clearProxyPassword(ctx)
                    migratedProxyPassword = null
                }
            }
        }
        val body = JSONObject()
            .put("threads", s.threads.coerceIn(1, 128))
            .put("classify", s.classify)
            .put("clipboard_watch", s.clipboardWatch)
            .put("download_dir", s.downloadDir)
            .put("max_concurrent", s.maxConcurrent)
            .put("speed_limit_kbps", s.speedLimitKbps)
            .put("proxy_url", effectiveProxy)
            .put("proxy_url_runtime_only", proxyRuntimeOnly)
            .put("connect_timeout_secs", s.connectTimeoutSecs)
            .put("retry_count", s.retryCount)
            .put("notify_on_complete", s.notifyOnComplete)
            .put("categories", cats)
            .put("file_exists", s.fileExists)
            .put("user_agent", s.userAgent)
            .put("user_agent_custom", s.userAgentCustom)
            .put("notify_progress", s.notifyProgress)
            .put("notify_on_error", s.notifyOnError)
            .put("keep_awake", s.keepAwake)
            .put("resume_on_start", s.resumeOnStart)
            .put("auto_clean_done_days", s.autoCleanDoneDays)
            .put("bt_enabled", s.btEnabled)
            .put("bt_dht", s.btDht)
            .put("bt_seed_enabled", s.btSeedEnabled)
            .put("bt_seed_ratio_x100", s.btSeedRatioX100)
            .put("bt_seed_time_mins", s.btSeedTimeMins)
            .put("bt_upload_limit_kbps", s.btUploadLimitKbps)
            .put("bt_trackers", s.btTrackers)
            .put("retry_interval_secs", s.retryIntervalSecs)
            .put("follow_last_dir", s.followLastDir)
            .put("silent_download", s.silentDownload)
            // 扩展名表：数组和逗号串两种形态都带上，核心认哪种用哪种
            .put("clipboard_extensions", JSONArray(clipExts))
            .put("clipboard_extensions_text", clipExts.joinToString(","))
            .put("clipboard_extensions_set", s.clipboardExtensionsSet)
            .put("hash_check", s.hashCheck)
            .put("wifi_only", s.wifiOnly)
            .put("low_battery_percent", s.lowBatteryPercent.coerceIn(0, 100))
            .put("segment_mode", s.segmentMode)
            .put("fixed_segments", s.fixedSegments.coerceIn(1, 128))
            .put("threads_auto", s.threadsAuto)
            .put("auto_open_on_complete", s.autoOpenOnComplete)
            .put("auto_install_apk", s.autoInstallApk)
            .put("network_auto_retry", s.networkAutoRetry)
            .put("mirror_enabled", s.mirrorEnabled)
            .put("mirror_rules", s.mirrorRules)
            .put("mirror_preset_enabled", s.mirrorPresetEnabled)
            .put("global_conn_limit", s.globalConnLimit.coerceIn(8, 512))
            // 本机时区偏移随每次保存一起写（批A）：换时区/夏令时后核心日聚合、
            // 夜间限速按真实本地时间算，不再永远停在默认 480
            .put("tz_offset_mins", tzOffsetMins())
        val text = request("POST", "/api/settings", body)
        return saveSettingsResult(text)
    }

    /**
     * 保存设置响应判定（批A A8）：只有明确 ok:true 算成功。核心回非 JSON
     * （代理拦截页/核心半死）、缺 ok、ok:false 一律算失败并给文案，
     * 界面据此回滚报错——旧版解析异常返回 null（=成功）是假成功。
     * 纯字符串判定不依赖 org.json，单测可覆盖。
     */
    fun saveSettingsResult(text: String?): String? = when {
        text == null -> "下载核心没响应，设置可能没保存。"
        Regex(""""ok"\s*:\s*true""").containsMatchIn(text) -> null
        Regex(""""ok"\s*:\s*false""").containsMatchIn(text) ->
            jsonStringField(text, "error")?.takeIf { it.isNotEmpty() } ?: "设置保存失败。"
        else -> "设置没确认保存：核心回的内容读不懂，改动已回滚，稍后再试。"
    }

    /**
     * 一键更新 Tracker：POST /api/trackers/update。
     * 返回 (给用户看的结果, 更新后的 tracker 文本或 null)；核心回了列表就带回来刷新界面。
     */
    fun updateTrackers(): Pair<String, String?> {
        // 拉公开列表要走外网，单独给 60 秒；超时后先探核心活没活，文案分清
        val (code, text) = requestRaw("POST", "/api/trackers/update", JSONObject(), readTimeoutMs = 60000)
            ?: return if (request("GET", "/api/tasks") != null) {
                "拉取 Tracker 列表超时（来源太慢），下载核心正常，稍后再点一次。" to null
            } else {
                "下载核心没响应，Tracker 没更新。" to null
            }
        if (code !in 200..299) return "Tracker 更新失败（核心返回 $code），稍后再试。" to null
        return try {
            val o = JSONObject(text)
            if (o.has("ok") && !o.optBoolean("ok")) {
                (o.optNullableString("error") ?: "Tracker 更新失败。") to null
            } else {
                val trackers = when {
                    o.has("bt_trackers") -> o.optStringOrArray("bt_trackers").replace(",", "\n")
                    o.has("trackers") -> o.optStringOrArray("trackers").replace(",", "\n")
                    else -> null
                }
                val count = when {
                    o.has("count") -> o.optInt("count", -1)
                    trackers != null -> trackers.lines().count { it.isNotBlank() }
                    else -> -1
                }
                val msg = o.optNullableString("message") ?: run {
                    val added = o.optInt("added", -1)
                    val removed = o.optInt("removed", -1)
                    val unchanged = o.optInt("unchanged", -1)
                    val source = o.optNullableString("source") ?: "公开列表"
                    val failed = o.optInt("failed_sources", 0)
                    val at = o.optLong("updated_at", 0)
                    val time = if (at > 0) {
                        "（" + java.text.SimpleDateFormat("HH:mm:ss", java.util.Locale.getDefault())
                            .format(java.util.Date(at * 1000)) + "）"
                    } else ""
                    val failNote = if (failed > 0) "有 $failed 个来源没拉成功，可再点一次重试。" else ""
                    when {
                        added == 0 && removed == 0 && unchanged >= 0 ->
                            "已是最新：从$source 拉到的和现有 $unchanged 个一模一样，没有变化$time。$failNote"
                        added >= 0 && removed >= 0 ->
                            "Tracker 已更新$time：来源$source，新增 $added 个、移除 $removed 个、保留 $unchanged 个，现在共 $count 个。$failNote"
                        count >= 0 -> "Tracker 已更新，共 $count 个。"
                        else -> "Tracker 已更新。"
                    }
                }
                msg to trackers?.takeIf { it.isNotBlank() }
            }
        } catch (e: Exception) {
            "Tracker 已更新。" to null
        }
    }

    data class ClipboardState(val pending: String?, val notice: String?)

    fun clipboardState(): ClipboardState {
        val text = request("GET", "/api/clipboard") ?: return ClipboardState(null, null)
        return try {
            val o = JSONObject(text)
            ClipboardState(
                pending = o.optNullableString("pending")?.takeIf { isValidLink(it) }
                    ?.let { cleanMagnetLink(it) ?: it },
                notice = o.optNullableString("notice"),
            )
        } catch (e: Exception) {
            ClipboardState(null, null)
        }
    }

    fun clipboardDismiss() {
        request("POST", "/api/clipboard/dismiss", JSONObject())
    }

    /** 上报剪贴板链接给核心；返回是否送达（失败时调用方清去重标记以便重试）。 */
    fun clipboardReport(text: String): Boolean =
        request("POST", "/api/clipboard/report", JSONObject().put("text", text)) != null
}
