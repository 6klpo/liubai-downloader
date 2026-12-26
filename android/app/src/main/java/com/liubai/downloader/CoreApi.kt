package com.liubai.downloader

import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL

/** 跟本机 Rust 下载核心说话：核心在 127.0.0.1:17890 起本地服务，界面只管显示和下指令。 */
object CoreApi {
    private const val BASE = "http://127.0.0.1:17890"

    data class Segment(val start: Long, val end: Long, val done: Long, val active: Boolean)

    data class Task(
        val id: Long,
        val kind: String, // http / torrent
        val url: String,
        val name: String,
        val state: String, // probing/downloading/paused/done/error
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
    ) {
        val progress: Float
            get() = if (total > 0) (downloaded.toFloat() / total).coerceIn(0f, 1f) else 0f
        val seeding: Boolean get() = kind == "torrent" && state == "done"
        val category: String get() = categoryOf(name)
    }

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
    )

    fun categoryOf(filename: String): String {
        val ext = filename.substringAfterLast('.', "").lowercase()
        return when (ext) {
            "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "ts", "rmvb" -> "视频"
            "mp3", "flac", "wav", "aac", "ogg", "m4a", "wma", "opus" -> "音频"
            "jpg", "jpeg", "png", "gif", "webp", "bmp", "svg", "ico", "tiff" -> "图片"
            "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "epub", "mobi", "csv", "rtf" -> "文档"
            "zip", "rar", "7z", "tar", "gz", "xz", "bz2", "zst", "iso" -> "压缩包"
            "exe", "msi", "apk", "dmg", "deb", "rpm", "appimage", "bat", "sh" -> "程序"
            else -> "其他"
        }
    }

    /** JSONObject 的 null 用 optString 会变成字符串 "null"，必须先判 isNull。 */
    private fun JSONObject.optNullableString(name: String): String? =
        if (isNull(name)) null else optString(name).ifEmpty { null }?.takeIf { it != "null" }

    private fun request(method: String, path: String, body: JSONObject? = null): String? {
        return try {
            val conn = URL(BASE + path).openConnection() as HttpURLConnection
            conn.requestMethod = method
            conn.connectTimeout = 3000
            conn.readTimeout = 5000
            if (body != null) {
                conn.doOutput = true
                conn.setRequestProperty("Content-Type", "application/json")
                conn.outputStream.use { it.write(body.toString().toByteArray(Charsets.UTF_8)) }
            }
            val text = conn.inputStream.bufferedReader(Charsets.UTF_8).readText()
            conn.disconnect()
            text
        } catch (e: Exception) {
            null
        }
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
                )
            }
        } catch (e: Exception) {
            null
        }
    }

    /** 返回 null 表示成功，否则是给用户看的失败原因（无效链接不建任务）。 */
    fun add(url: String): String? {
        if (!isValidLink(url)) return "这不是有效的下载链接（要 http/https 直链或带哈希的磁力链接），没有创建任务。"
        val text = request("POST", "/api/add", JSONObject().put("url", url.trim()))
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

    fun fetchSettings(): Settings? {
        val text = request("GET", "/api/settings") ?: return null
        return try {
            val o = JSONObject(text)
            Settings(
                threads = o.optInt("threads", 8),
                classify = o.optBoolean("classify", true),
                clipboardWatch = o.optBoolean("clipboard_watch", true),
                downloadDir = o.optString("download_dir"),
                maxConcurrent = o.optInt("max_concurrent", 3),
                speedLimitKbps = o.optLong("speed_limit_kbps", 0),
                proxyUrl = o.optString("proxy_url"),
                connectTimeoutSecs = o.optInt("connect_timeout_secs", 15),
                retryCount = o.optInt("retry_count", 5),
                notifyOnComplete = o.optBoolean("notify_on_complete", true),
            )
        } catch (e: Exception) {
            null
        }
    }

    /** 返回 null 成功，否则失败原因（代理格式不对/目录建不了等）。 */
    fun saveSettings(s: Settings): String? {
        val text = request(
            "POST", "/api/settings",
            JSONObject()
                .put("threads", s.threads)
                .put("classify", s.classify)
                .put("clipboard_watch", s.clipboardWatch)
                .put("download_dir", s.downloadDir)
                .put("max_concurrent", s.maxConcurrent)
                .put("speed_limit_kbps", s.speedLimitKbps)
                .put("proxy_url", s.proxyUrl)
                .put("connect_timeout_secs", s.connectTimeoutSecs)
                .put("retry_count", s.retryCount)
                .put("notify_on_complete", s.notifyOnComplete),
        ) ?: return "下载核心没响应，设置可能没保存。"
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
