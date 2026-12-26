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
                    error = o.optString("error").ifEmpty { null },
                    notice = o.optString("notice").ifEmpty { null },
                    path = o.optString("path").ifEmpty { null },
                )
            }
        } catch (e: Exception) {
            null
        }
    }

    fun add(url: String): Boolean =
        request("POST", "/api/add", JSONObject().put("url", url)) != null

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
            )
        } catch (e: Exception) {
            null
        }
    }

    fun saveSettings(s: Settings) {
        request(
            "POST", "/api/settings",
            JSONObject()
                .put("threads", s.threads)
                .put("classify", s.classify)
                .put("clipboard_watch", s.clipboardWatch),
        )
    }

    fun clipboardPending(): String? {
        val text = request("GET", "/api/clipboard") ?: return null
        return try {
            JSONObject(text).optString("pending").ifEmpty { null }
        } catch (e: Exception) {
            null
        }
    }

    fun clipboardDismiss() {
        request("POST", "/api/clipboard/dismiss", JSONObject())
    }

    fun clipboardReport(text: String) {
        request("POST", "/api/clipboard/report", JSONObject().put("text", text))
    }
}
