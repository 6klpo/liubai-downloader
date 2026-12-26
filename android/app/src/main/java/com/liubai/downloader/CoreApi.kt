package com.liubai.downloader

import org.json.JSONArray
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL

/**
 * 跟本机 Rust 下载核心说话：核心在 127.0.0.1:17890 起本地服务，界面只管显示和下指令。
 *
 * v0.2.3：Settings 与 lib.rs 对齐（categories/file_exists/user_agent/notify 相关/keep_awake/
 * resume_on_start/auto_clean_done_days/bt 相关），并容错核心后续新增字段
 * （retry_interval_secs/follow_last_dir/silent_download/clipboard_extensions/hash_check/
 * wifi_only/low_battery_percent/bt_max_connections 等）：缺字段用默认值，
 * 保存时全字段一起发，旧核心不认识的字段会被它忽略，不会报错。
 */
object CoreApi {
    private const val BASE = "http://127.0.0.1:17890"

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
    ) {
        val progress: Float
            get() = if (total > 0) (downloaded.toFloat() / total).coerceIn(0f, 1f) else 0f
        val seeding: Boolean get() = seedingFlag ?: (kind == "torrent" && state == "done")
        val category: String get() = categoryName?.takeIf { it.isNotEmpty() } ?: categoryOf(name)
        val active: Boolean get() = state == "downloading" || state == "probing" || state == "queued"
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
        val userAgent: String = "chrome", // chrome/firefox/edge/safari/blankdown/custom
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
        val retryIntervalSecs: Int = 3,
        val followLastDir: Boolean = false,
        val silentDownload: Boolean = false,
        /** 剪贴板监视的扩展名（逗号分隔，如 "zip,apk,mp4"；空 = 全部链接都提示）。 */
        val clipboardExtensions: String = "",
        val hashCheck: Boolean = false,
        val wifiOnly: Boolean = false,
        /** 低电量自动停止阈值（百分比），0 = 关闭。 */
        val lowBatteryPercent: Int = 0,
        /** 种子最大连接数，0 = 引擎默认。 */
        val btMaxConnections: Int = 0,
    )

    fun categoryOf(filename: String): String {
        val ext = filename.substringAfterLast('.', "").lowercase()
        return defaultCategories().firstOrNull { ext.isNotEmpty() && ext in it.extensions }?.name ?: "其他"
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
    private fun requestRaw(method: String, path: String, body: JSONObject? = null): Pair<Int, String>? {
        return try {
            val conn = URL(BASE + path).openConnection() as HttpURLConnection
            conn.requestMethod = method
            conn.connectTimeout = 3000
            conn.readTimeout = 8000
            if (body != null) {
                conn.doOutput = true
                conn.setRequestProperty("Content-Type", "application/json")
                conn.outputStream.use { it.write(body.toString().toByteArray(Charsets.UTF_8)) }
            }
            val code = conn.responseCode
            val stream = if (code in 200..299) conn.inputStream else conn.errorStream
            val text = stream?.bufferedReader(Charsets.UTF_8)?.readText() ?: ""
            conn.disconnect()
            code to text
        } catch (e: Exception) {
            null
        }
    }

    private fun request(method: String, path: String, body: JSONObject? = null): String? {
        val (code, text) = requestRaw(method, path, body) ?: return null
        return if (code in 200..299) text else null
    }

    fun fetchTasks(): List<Task>? {
        val text = request("GET", "/api/tasks") ?: return null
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
                    segDetail = if (segs == null) emptyList() else (0 until segs.length()).map { j ->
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
                )
            }
        } catch (e: Exception) {
            null
        }
    }

    /** 返回 null 表示成功，否则是给用户看的失败原因（无效链接不建任务）。 */
    fun add(url: String): String? = addWithOptions(url, null, null)

    /**
     * 添加任务，可带保存目录/文件名（核心支持时生效；旧核心忽略多余字段）。
     * 返回 null 成功，否则失败原因。
     */
    fun addWithOptions(url: String, dir: String?, filename: String?): String? {
        if (!isValidLink(url)) return "这不是有效的下载链接（要 http/https 直链或带哈希的磁力链接），没有创建任务。"
        val body = JSONObject().put("url", url.trim())
        if (!dir.isNullOrEmpty()) {
            body.put("dir", dir)
            body.put("download_dir", dir)
            body.put("save_dir", dir)
        }
        if (!filename.isNullOrEmpty()) {
            body.put("filename", filename)
            body.put("name", filename)
        }
        val text = request("POST", "/api/add", body)
            ?: return "下载核心没响应，稍等一下再试。"
        return try {
            val o = JSONObject(text)
            if (o.optBoolean("ok")) null else o.optNullableString("error") ?: "添加失败。"
        } catch (e: Exception) {
            "添加失败。"
        }
    }

    fun isValidLink(raw: String): Boolean {
        val t = raw.trim()
        if (t.length < 10 || t.length > 4096 || t.any { it.isWhitespace() } || t.equals("null", true)) return false
        if (t.startsWith("magnet:?")) {
            return t.removePrefix("magnet:?").split('&').any {
                val h = it.removePrefix("xt=urn:btih:")
                h != it && h.length >= 32 && h.all { c -> c.isLetterOrDigit() }
            }
        }
        val rest = when {
            t.startsWith("https://") -> t.removePrefix("https://")
            t.startsWith("http://") -> t.removePrefix("http://")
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

    fun taskAction(id: Long, action: String) {
        request("POST", "/api/task/$id/$action", JSONObject())
    }

    /** 删除任务；deleteFile=true 连下好的文件一起删（核心 delete 接口支持该参数）。 */
    fun deleteTask(id: Long, deleteFile: Boolean) {
        request("POST", "/api/task/$id/delete", JSONObject().put("delete_file", deleteFile))
    }

    /**
     * 单任务限速（KB/s，0=不限）。依次试核心可能的接口名，哪个返回 2xx 用哪个；
     * 全部 404 说明当前核心还不支持，返回 false，界面要明说，不能假装生效。
     */
    fun setTaskSpeedLimit(id: Long, kbps: Long): Boolean {
        val body = JSONObject()
            .put("speed_limit_kbps", kbps)
            .put("limit_kbps", kbps)
            .put("kbps", kbps)
        for (action in listOf("limit", "speed-limit", "set-limit", "speed_limit")) {
            val r = requestRaw("POST", "/api/task/$id/$action", body) ?: return false
            if (r.first in 200..299) {
                // 核心若回 ok:false 也算没生效
                val ok = try { JSONObject(r.second).optBoolean("ok", true) } catch (e: Exception) { true }
                if (ok) return true
            }
        }
        return false
    }

    /** 任务重命名（核心接口）；不支持返回 false，界面再走本地改文件名兜底。 */
    fun renameTask(id: Long, newName: String): Boolean {
        val body = JSONObject().put("name", newName).put("new_name", newName).put("filename", newName)
        for (action in listOf("rename", "set-name")) {
            val r = requestRaw("POST", "/api/task/$id/$action", body) ?: return false
            if (r.first in 200..299) {
                val ok = try { JSONObject(r.second).optBoolean("ok", true) } catch (e: Exception) { true }
                if (ok) return true
            }
        }
        return false
    }

    /** 清理已完成记录（文件保留）；includeError 连失败记录一起清。返回清掉条数，失败 -1。 */
    fun clearDone(includeError: Boolean): Int {
        val text = request("POST", "/api/tasks/clear-done", JSONObject().put("include_error", includeError))
            ?: return -1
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
            Settings(
                threads = o.optInt("threads", 8),
                classify = o.optBoolean("classify", true),
                clipboardWatch = o.optBoolean("clipboard_watch", true),
                downloadDir = o.optString("download_dir").takeIf { it != "null" } ?: "",
                maxConcurrent = o.optInt("max_concurrent", 3),
                speedLimitKbps = o.optLong("speed_limit_kbps", 0),
                proxyUrl = o.optString("proxy_url").takeIf { it != "null" } ?: "",
                connectTimeoutSecs = o.optInt("connect_timeout_secs", 15),
                retryCount = o.optInt("retry_count", 5),
                notifyOnComplete = o.optBoolean("notify_on_complete", true),
                categories = cats,
                fileExists = o.optString("file_exists", "rename").ifEmpty { "rename" },
                userAgent = o.optString("user_agent", "chrome").ifEmpty { "chrome" },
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
                retryIntervalSecs = o.optInt("retry_interval_secs", 3),
                followLastDir = o.optBoolean("follow_last_dir", false),
                silentDownload = o.optBoolean("silent_download", false),
                clipboardExtensions = o.optStringOrArray("clipboard_extensions"),
                hashCheck = o.optBoolean("hash_check", false),
                wifiOnly = o.optBoolean("wifi_only", false),
                lowBatteryPercent = o.optInt("low_battery_percent", 0),
                btMaxConnections = when {
                    o.has("bt_max_connections") -> o.optInt("bt_max_connections", 0)
                    o.has("bt_connections") -> o.optInt("bt_connections", 0)
                    o.has("max_connections") -> o.optInt("max_connections", 0)
                    else -> 0
                },
            )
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
        val body = JSONObject()
            .put("threads", s.threads)
            .put("classify", s.classify)
            .put("clipboard_watch", s.clipboardWatch)
            .put("download_dir", s.downloadDir)
            .put("max_concurrent", s.maxConcurrent)
            .put("speed_limit_kbps", s.speedLimitKbps)
            .put("proxy_url", s.proxyUrl)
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
            .put("hash_check", s.hashCheck)
            .put("wifi_only", s.wifiOnly)
            .put("low_battery_percent", s.lowBatteryPercent)
            .put("bt_max_connections", s.btMaxConnections)
            .put("bt_connections", s.btMaxConnections)
        val text = request("POST", "/api/settings", body)
            ?: return "下载核心没响应，设置可能没保存。"
        return try {
            val o = JSONObject(text)
            if (o.optBoolean("ok")) null else o.optNullableString("error") ?: "设置保存失败。"
        } catch (e: Exception) { null }
    }

    data class ClipboardState(val pending: String?, val notice: String?)

    fun clipboardState(): ClipboardState {
        val text = request("GET", "/api/clipboard") ?: return ClipboardState(null, null)
        return try {
            val o = JSONObject(text)
            ClipboardState(
                pending = o.optNullableString("pending")?.takeIf { isValidLink(it) },
                notice = o.optNullableString("notice"),
            )
        } catch (e: Exception) {
            ClipboardState(null, null)
        }
    }

    fun clipboardDismiss() {
        request("POST", "/api/clipboard/dismiss", JSONObject())
    }

    fun clipboardReport(text: String) {
        request("POST", "/api/clipboard/report", JSONObject().put("text", text))
    }
}
