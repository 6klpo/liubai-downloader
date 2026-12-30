package com.liubai.downloader

import android.app.ActivityManager
import android.content.Context
import android.os.Build
import java.io.File

/**
 * 崩溃记录（批3 P1-33 安卓侧）：未捕获异常落盘（脱敏+指纹+保留清理），
 * 下次启动横幅提示可导出；ApplicationExitInfo 读系统退出原因，
 * 只认崩溃/ANR，其余只计数不提示。原生崩溃靠系统记录，应用内抓不到。
 */
object CrashStore {
    private const val DIR = "crashes"
    private const val KEY_LAST_EXIT_AT = "last_exit_checked_at"
    @Volatile private var installed = false

    fun install(context: Context) {
        if (installed) return
        installed = true
        val appContext = context.applicationContext
        val previous = Thread.getDefaultUncaughtExceptionHandler()
        Thread.setDefaultUncaughtExceptionHandler { thread, error ->
            try {
                writeCrash(appContext, "uncaught", error)
            } catch (e: Exception) { }
            previous?.uncaughtException(thread, error)
        }
    }

    private fun dir(context: Context): File =
        File(context.filesDir, DIR).apply { mkdirs() }

    fun writeCrash(context: Context, kind: String, error: Throwable): File? {
        return try {
            val frames = error.stackTrace.take(30).map {
                "${it.className}.${it.methodName}(${it.fileName ?: "?"}:${it.lineNumber})"
            }
            val fingerprint = ToolsLogic.crashFingerprint(
                kind, error.javaClass.name, frames,
            )
            val now = System.currentTimeMillis()
            val file = File(dir(context), "crash-$now-$fingerprint.txt")
            val text = buildString {
                appendLine("BlankDown 崩溃记录")
                appendLine("时间：${java.text.SimpleDateFormat("yyyy-MM-dd HH:mm:ss", java.util.Locale.getDefault()).format(java.util.Date(now))}")
                appendLine("类型：$kind")
                appendLine("指纹：$fingerprint")
                appendLine("版本：${appVersionName(context)}（构建 ${appVersionCode(context)}）")
                appendLine("异常：${error.javaClass.name}")
                appendLine("信息：${RemoteLogLogic.sanitize(error.message ?: "", maxLength = 500)}")
                appendLine("堆栈（已脱敏）：")
                frames.forEach { appendLine("  $it") }
                var cause = error.cause
                var depth = 0
                while (cause != null && depth < 3) {
                    appendLine("Caused by: ${cause.javaClass.name}: " +
                        RemoteLogLogic.sanitize(cause.message ?: "", maxLength = 300))
                    cause = cause.cause
                    depth++
                }
            }
            file.writeText(text)
            prune(context, keepNewest = file.name)
            file
        } catch (e: Exception) {
            null
        }
    }

    fun list(context: Context): List<File> =
        dir(context).listFiles()?.filter { it.isFile }
            ?.sortedByDescending { it.lastModified() } ?: emptyList()

    fun prune(context: Context, keepNewest: String? = list(context).firstOrNull()?.name) {
        try {
            val files = list(context).map { Triple(it.name, it.length(), it.lastModified()) }
            val toDelete = ToolsLogic.crashFilesToDelete(
                files, System.currentTimeMillis(), keepNewest,
            )
            toDelete.forEach { name -> File(dir(context), name).delete() }
        } catch (e: Exception) { }
    }

    fun clear(context: Context) {
        list(context).forEach { try { it.delete() } catch (e: Exception) { } }
    }

    /**
     * 系统退出原因（API 30+）：返回上次检查之后新增的崩溃/ANR 次数。
     * 低内存/用户划掉等正常退出只计数不提示，这里直接过滤掉。
     */
    fun newCrashExitCount(context: Context): Int {
        if (Build.VERSION.SDK_INT < 30) return 0
        return try {
            val prefs = context.getSharedPreferences("blankdown", Context.MODE_PRIVATE)
            val lastChecked = prefs.getLong(KEY_LAST_EXIT_AT, 0L)
            val am = context.getSystemService(ActivityManager::class.java) ?: return 0
            val reasons = am.getHistoricalProcessExitReasons(context.packageName, 0, 20)
            var count = 0
            var newest = lastChecked
            for (info in reasons) {
                if (info.timestamp > newest) newest = info.timestamp
                if (info.timestamp > lastChecked &&
                    ToolsLogic.exitReasonIsCrash(info.reason)
                ) count++
            }
            prefs.edit().putLong(KEY_LAST_EXIT_AT, newest).apply()
            count
        } catch (e: Exception) {
            0
        }
    }
}
