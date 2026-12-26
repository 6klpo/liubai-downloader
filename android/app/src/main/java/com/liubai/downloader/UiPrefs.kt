package com.liubai.downloader

import android.content.Context
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

/**
 * 安卓层本地偏好（不进核心设置）：外观、通知提示音/震动、排序等。
 * 用 Compose snapshot state 存单例，界面读它自动重组；改动立刻写 SharedPreferences。
 */
object UiPrefs {
    private const val PREFS = "blankdown"

    /** 主题包：0 = 默认（跟随主题色），其余为整套配色（见 ThemePacks）。 */
    var themePack by mutableStateOf(0)
    /** 文件大小单位：true = KiB/MiB（1024 进制），false = KB/MB（1000 进制）。 */
    var sizeUnitBinary by mutableStateOf(true)
    /** 字体大小倍率 0.85~1.3。 */
    var fontScale by mutableStateOf(1f)
    /** 界面缩放倍率 0.85~1.2（连间距图标一起缩放）。 */
    var uiScale by mutableStateOf(1f)
    /** 列表密度：true = 紧凑，false = 舒适。 */
    var compactList by mutableStateOf(false)
    /** 隐藏任务来源（列表不显示协议、详情不显示来源地址）。 */
    var hideSource by mutableStateOf(false)
    /** 完成/失败通知提示音。 */
    var notifySound by mutableStateOf(true)
    /** 完成/失败通知震动。 */
    var notifyVibrate by mutableStateOf(true)
    /** 任务排序：time / size / name。 */
    var sortMode by mutableStateOf("time")
    /** 排序方向：true = 降序（新/大在前），false = 升序。 */
    var sortDesc by mutableStateOf(true)
    /** 自定义主题色（ARGB），主题包选「自定义」时用。 */
    var customColor by mutableStateOf(0xFF2563EB.toInt())
    /** 背景：0 默认 / 1 图片 / 2 视频。 */
    var bgType by mutableStateOf(0)
    /** 背景文件在应用私有目录里的路径（上传时拷进来，不怕原文件被删）。 */
    var bgPath by mutableStateOf("")
    /** 彩虹主题当前色相（0~360，界面定时推进，不持久化）。 */
    var rainbowHue by mutableStateOf(0f)

    private var loaded = false

    fun load(context: Context) {
        if (loaded) return
        loaded = true
        val p = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        themePack = p.getInt("themePack", 0)
        sizeUnitBinary = p.getBoolean("sizeUnitBinary", true)
        fontScale = p.getFloat("fontScale", 1f).coerceIn(0.85f, 1.3f)
        uiScale = p.getFloat("uiScale", 1f).coerceIn(0.85f, 1.2f)
        compactList = p.getBoolean("compactList", false)
        hideSource = p.getBoolean("hideSource", false)
        notifySound = p.getBoolean("notifySound", true)
        notifyVibrate = p.getBoolean("notifyVibrate", true)
        sortMode = p.getString("sortMode", "time") ?: "time"
        sortDesc = p.getBoolean("sortDesc", true)
        customColor = p.getInt("customColor", 0xFF2563EB.toInt())
        bgType = p.getInt("bgType", 0)
        bgPath = p.getString("bgPath", "") ?: ""
    }

    fun save(context: Context) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
            .putInt("themePack", themePack)
            .putBoolean("sizeUnitBinary", sizeUnitBinary)
            .putFloat("fontScale", fontScale)
            .putFloat("uiScale", uiScale)
            .putBoolean("compactList", compactList)
            .putBoolean("hideSource", hideSource)
            .putBoolean("notifySound", notifySound)
            .putBoolean("notifyVibrate", notifyVibrate)
            .putString("sortMode", sortMode)
            .putBoolean("sortDesc", sortDesc)
            .putInt("customColor", customColor)
            .putInt("bgType", bgType)
            .putString("bgPath", bgPath)
            .apply()
    }
}

/** 定时下载一条：到点由前台服务（或界面轮询）把链接加进核心。存在本地 prefs 的 JSON 数组里。 */
data class ScheduledItem(val url: String, val atMillis: Long)

object ScheduledStore {
    private const val KEY = "scheduled_downloads"

    fun list(context: Context): List<ScheduledItem> {
        val raw = context.getSharedPreferences("blankdown", Context.MODE_PRIVATE).getString(KEY, null)
            ?: return emptyList()
        return try {
            val arr = org.json.JSONArray(raw)
            (0 until arr.length()).mapNotNull { i ->
                val o = arr.optJSONObject(i) ?: return@mapNotNull null
                val url = o.optString("url")
                if (url.isEmpty()) null else ScheduledItem(url, o.optLong("at"))
            }.sortedBy { it.atMillis }
        } catch (e: Exception) {
            emptyList()
        }
    }

    fun add(context: Context, item: ScheduledItem) = save(context, list(context) + item)

    fun remove(context: Context, item: ScheduledItem) =
        save(context, list(context).filterNot { it.url == item.url && it.atMillis == item.atMillis })

    fun save(context: Context, items: List<ScheduledItem>) {
        val arr = org.json.JSONArray()
        for (it in items) arr.put(org.json.JSONObject().put("url", it.url).put("at", it.atMillis))
        context.getSharedPreferences("blankdown", Context.MODE_PRIVATE).edit()
            .putString(KEY, arr.toString()).apply()
    }

    /** 取出已到点的并从表里删掉（调用方负责真正添加，添加失败也要告知用户）。 */
    fun takeDue(context: Context, now: Long = System.currentTimeMillis()): List<ScheduledItem> {
        val all = list(context)
        val due = all.filter { it.atMillis <= now }
        if (due.isNotEmpty()) save(context, all.filter { it.atMillis > now })
        return due
    }
}
