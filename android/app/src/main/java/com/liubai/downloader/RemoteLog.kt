package com.liubai.downloader

import android.content.Context
import android.os.Build
import org.json.JSONObject
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import kotlin.concurrent.thread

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
 * 通道状态：端点常量 [ENDPOINT] 目前为空占位——Cloudflare 中转还没建
 * （用户尚无 Cloudflare 账号，见 FIXLIST-v0.2.14）。端点为空时只入队
 * 不上传，队列封顶滚动；中转建好后填上地址即开始补传，客户端不用改。
 */
object RemoteLog {
    /** Cloudflare 中转上传地址（只收日志的 POST 端点）。空 = 未开通，只入队。 */
    const val ENDPOINT = ""

    private const val QUEUE_FILE = "remote-log-queue.jsonl"
    private const val MAX_QUEUE_BYTES = 512_000L
    private const val MAX_BATCH = 50
    private const val MIN_FLUSH_INTERVAL_MS = 60_000L
    private const val FAIL_BACKOFF_MS = 5 * 60_000L

    private val lock = Any()
    @Volatile private var lastFlushAt = 0L
    @Volatile private var nextRetryAt = 0L
    @Volatile private var flushing = false

    fun enabled(context: Context): Boolean {
        UiPrefs.load(context)
        return UiPrefs.remoteLogEnabled
    }

    /** 入队一条事件（已脱敏的字段）。开关关着直接丢弃。 */
    fun enqueue(context: Context, event: String, fields: Map<String, Any?> = emptyMap()) {
        if (!enabled(context)) return
        try {
            val obj = JSONObject()
            obj.put("ts", System.currentTimeMillis())
            obj.put("event", event)
            obj.put("app", appVersion(context))
            obj.put("android", Build.VERSION.RELEASE ?: "")
            obj.put("sdk", Build.VERSION.SDK_INT)
            obj.put("brand", (Build.BRAND ?: "").lowercase())
            for ((k, v) in fields) if (v != null) obj.put(k, v)
            synchronized(lock) {
                val f = File(context.filesDir, QUEUE_FILE)
                f.appendText(obj.toString() + "\n")
                if (f.length() > MAX_QUEUE_BYTES) {
                    // 封顶滚动：只留最近一半，宁丢旧日志不撑爆存储
                    val lines = f.readLines()
                    f.writeText(lines.takeLast(lines.size / 2).joinToString("\n", postfix = "\n"))
                }
            }
            maybeFlush(context)
        } catch (e: Exception) {
            // 日志入队失败绝不影响下载
        }
    }

    /** 任务状态跃迁事件：探测/下载/暂停/完成/失败都记，含分段与速度。 */
    fun taskTransition(context: Context, task: CoreApi.Task, before: String?) {
        enqueue(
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
                "elapsed_sec" to task.elapsedSec,
                "error" to task.error?.let { RemoteLogLogic.sanitize(it) },
                "notice" to task.notice?.let { RemoteLogLogic.sanitize(it) },
            ),
        )
    }

    /** 安卓层运行日志同步一份（logLine 调用，msg 已在那边抹过链接，这里再抹一遍兜底）。 */
    fun line(context: Context, msg: String) {
        enqueue(context, "app_log", mapOf("msg" to RemoteLogLogic.sanitize(msg)))
    }

    private fun appVersion(context: Context): String = try {
        context.packageManager.getPackageInfo(context.packageName, 0).versionName ?: ""
    } catch (e: Exception) {
        ""
    }

    /**
     * 尝试上传队列：端点未开通/开关关/限流间隔没到/失败退避中都直接返回。
     * 一次最多 [MAX_BATCH] 条，服务端 2xx 才从队列删，失败留队列等补传。
     */
    fun maybeFlush(context: Context) {
        if (ENDPOINT.isEmpty() || flushing || !enabled(context)) return
        val now = System.currentTimeMillis()
        if (now - lastFlushAt < MIN_FLUSH_INTERVAL_MS || now < nextRetryAt) return
        flushing = true
        lastFlushAt = now
        val appContext = context.applicationContext
        thread(name = "remote-log-flush", isDaemon = true) {
            try {
                val batch: List<String>
                synchronized(lock) {
                    val f = File(appContext.filesDir, QUEUE_FILE)
                    if (!f.exists()) return@thread
                    batch = f.readLines().filter { it.isNotBlank() }.take(MAX_BATCH)
                }
                if (batch.isEmpty()) return@thread
                val body = batch.joinToString("\n")
                val conn = URL(ENDPOINT).openConnection() as HttpURLConnection
                conn.requestMethod = "POST"
                conn.connectTimeout = 10_000
                conn.readTimeout = 15_000
                conn.doOutput = true
                conn.setRequestProperty("Content-Type", "application/x-ndjson")
                conn.outputStream.use { it.write(body.toByteArray(Charsets.UTF_8)) }
                val code = conn.responseCode
                if (code in 200..299) {
                    synchronized(lock) {
                        val f = File(appContext.filesDir, QUEUE_FILE)
                        val rest = f.readLines().filter { it.isNotBlank() }.drop(batch.size)
                        if (rest.isEmpty()) f.delete()
                        else f.writeText(rest.joinToString("\n", postfix = "\n"))
                    }
                } else {
                    nextRetryAt = System.currentTimeMillis() + FAIL_BACKOFF_MS
                }
                conn.disconnect()
            } catch (e: Exception) {
                nextRetryAt = System.currentTimeMillis() + FAIL_BACKOFF_MS
            } finally {
                flushing = false
            }
        }
    }
}

/** 纯逻辑（单测覆盖）：域名提取与文本脱敏。 */
object RemoteLogLogic {
    private val urlRegex = Regex("""https?://[^\s"'<>]+""")
    private val magnetRegex = Regex("""magnet:\?[^\s"'<>]+""")
    private val hostRegex = Regex("""^[a-zA-Z][a-zA-Z0-9+.-]*://(?:[^/@?#]*@)?([^/:?#]+)""")

    /** 链接只留域名；磁力/无域名返回协议名，不带路径参数账号。 */
    fun hostOf(url: String): String {
        if (url.startsWith("magnet:", ignoreCase = true)) return "magnet"
        val host = hostRegex.find(url)?.groupValues?.get(1)?.lowercase()
        return host?.takeIf { it.isNotBlank() } ?: "unknown"
    }

    /** 错误/日志文本脱敏：完整链接换成域名，磁力整段抹掉。 */
    fun sanitize(text: String): String = text
        .replace(magnetRegex, "[magnet]")
        .replace(urlRegex) { m -> hostOf(m.value) }
        .take(500)
}
