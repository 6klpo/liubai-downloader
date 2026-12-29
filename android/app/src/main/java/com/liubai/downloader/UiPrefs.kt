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
    /** 远程日志默认上传（v0.2.14 用户拍板默认开）：脱敏后上传改进下载，设置里可关。 */
    var remoteLogEnabled by mutableStateOf(true)
    /** 远程日志首次启动明示是否已看过。 */
    var remoteLogNoticeShown by mutableStateOf(false)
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
    /**
     * 背景图平均亮度 0~1（-1 = 未知/视频背景）。不落盘，背景层解码后算好填进来，
     * palette() 据此切字色与衬底明暗（v0.2.10 背景下文字可读）。
     */
    var bgLuminance by mutableStateOf(-1f)

    /** 是否有自定义背景（卡片透明/文字衬底的总开关）。 */
    val hasBg: Boolean get() = bgType != 0 && bgPath.isNotEmpty()

    private var loaded = false

    fun load(context: Context) {
        if (loaded) return
        loaded = true
        // 旧数据损坏/类型对不上不能让启动闪退：读失败就用默认值进界面
        try { loadUnsafe(context) } catch (e: Throwable) { }
    }

    private fun loadUnsafe(context: Context) {
        val p = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        themePack = p.getInt("themePack", 0).let { if (it >= 9) 0 else it } // v0.2.9 彩虹已删，旧存档回默认
        sizeUnitBinary = p.getBoolean("sizeUnitBinary", true)
        fontScale = p.getFloat("fontScale", 1f).coerceIn(0.85f, 1.3f)
        uiScale = p.getFloat("uiScale", 1f).coerceIn(0.85f, 1.2f)
        compactList = p.getBoolean("compactList", false)
        hideSource = p.getBoolean("hideSource", false)
        notifySound = p.getBoolean("notifySound", true)
        notifyVibrate = p.getBoolean("notifyVibrate", true)
        remoteLogEnabled = p.getBoolean("remoteLogEnabled", true)
        remoteLogNoticeShown = p.getBoolean("remoteLogNoticeShown", false)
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
            .putBoolean("remoteLogEnabled", remoteLogEnabled)
            .putBoolean("remoteLogNoticeShown", remoteLogNoticeShown)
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

    // 解析缓存：服务每秒轮询、设闹钟、界面刷新都调 list，旧版每次都把
    // prefs 里的 JSON 重新解析+排序。原文没变就直接用上次结果。
    @Volatile private var cachedRaw: String? = null
    @Volatile private var cachedList: List<ScheduledItem> = emptyList()

    fun list(context: Context): List<ScheduledItem> {
        val raw = context.getSharedPreferences("blankdown", Context.MODE_PRIVATE).getString(KEY, null)
            ?: return emptyList()
        if (raw == cachedRaw) return cachedList
        val parsed = try {
            val arr = org.json.JSONArray(raw)
            (0 until arr.length()).mapNotNull { i ->
                val o = arr.optJSONObject(i) ?: return@mapNotNull null
                val url = o.optString("url")
                if (url.isEmpty()) null else ScheduledItem(url, o.optLong("at"))
            }.sortedBy { it.atMillis }
        } catch (e: Exception) {
            emptyList()
        }
        cachedRaw = raw
        cachedList = parsed
        return parsed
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

/**
 * 剪贴板守卫（安卓层持久化）：
 * - enabled/exts 缓存核心设置，Activity 在拿到核心设置前也知道该不该监听；
 *   关闭时真停监听（MainActivity 按 enabled 注册/注销 listener）。
 * - ignored：用户点过「忽略」的链接，持久化，重启不再弹。
 * - selfCopied：应用自己复制出去的链接（长按复制），短时间内不反弹提示。
 */
object ClipboardGuard {
    private const val KEY_ENABLED = "clip_watch_enabled"
    private const val KEY_EXTS = "clip_watch_exts"
    private const val KEY_EXTS_SET = "clip_watch_exts_set"
    private const val KEY_IGNORED = "clip_ignored_links"
    private const val KEY_SELF = "clip_self_copied"
    private const val KEY_LAST_CLIP_FP = "clip_last_fingerprint"
    private const val SELF_TTL_MS = 10 * 60_000L
    private const val MAX_IGNORED = 200

    private fun prefs(context: Context) =
        context.getSharedPreferences("blankdown", Context.MODE_PRIVATE)

    fun enabled(context: Context): Boolean = prefs(context).getBoolean(KEY_ENABLED, true)

    /** 核心设置到达/保存时同步缓存。 */
    fun syncFromSettings(context: Context, s: CoreApi.Settings) {
        val p = prefs(context)
        if (p.getBoolean(KEY_ENABLED, true) == s.clipboardWatch &&
            (p.getString(KEY_EXTS, "") ?: "") == s.clipboardExtensions &&
            p.getBoolean(KEY_EXTS_SET, false) == s.clipboardExtensionsSet
        ) {
            return // 没变化不写，服务每秒同步也不刷盘
        }
        p.edit()
            .putBoolean(KEY_ENABLED, s.clipboardWatch)
            .putString(KEY_EXTS, s.clipboardExtensions)
            .putBoolean(KEY_EXTS_SET, s.clipboardExtensionsSet)
            .apply()
    }

    // 扩展名配置/忽略名单的解析缓存：界面剪贴板轮询每 300ms 可能查一次，
    // 旧版每次都把扩展名串切一遍、把最多 200 条忽略链接切成集合。
    // prefs 原文没变就用缓存（写入后原文变了自动失效，不用手动清）。
    @Volatile private var cachedExtRaw: String? = null
    @Volatile private var cachedExtSet: Boolean = false
    @Volatile private var cachedExtConfig: Pair<List<String>, Boolean> = emptyList<String>() to false
    @Volatile private var cachedIgnoredRaw: String? = null
    @Volatile private var cachedIgnored: Set<String> = emptySet()

    /** 缓存的监视扩展名列表 + 是否手动设过（剪贴板决策用）。 */
    fun extConfig(context: Context): Pair<List<String>, Boolean> {
        val p = prefs(context)
        val raw = p.getString(KEY_EXTS, "") ?: ""
        val set = p.getBoolean(KEY_EXTS_SET, false)
        if (raw == cachedExtRaw && set == cachedExtSet) return cachedExtConfig
        val exts = raw.split(',', ' ', ';').map { it.trim().trimStart('.').lowercase() }
            .filter { it.isNotEmpty() }
        val config = exts to set
        cachedExtRaw = raw
        cachedExtSet = set
        cachedExtConfig = config
        return config
    }

    /** 按缓存判断扩展名是否在监视范围（与界面 clipExtAllowed 同口径）。 */
    fun extAllowed(context: Context, link: String): Boolean {
        val (exts, set) = extConfig(context)
        return ClipboardLogic.extAllowed(link, exts, set)
    }

    fun ignored(context: Context): Set<String> {
        val raw = prefs(context).getString(KEY_IGNORED, "") ?: ""
        if (raw == cachedIgnoredRaw) return cachedIgnored
        val parsed = raw.split('\n').filter { it.isNotEmpty() }.toSet()
        cachedIgnoredRaw = raw
        cachedIgnored = parsed
        return parsed
    }

    fun ignore(context: Context, link: String) {
        val next = (ignored(context) + link).toList().takeLast(MAX_IGNORED)
        prefs(context).edit().putString(KEY_IGNORED, next.joinToString("\n")).apply()
    }

    fun isIgnored(context: Context, link: String): Boolean = link in ignored(context)

    /**
     * 上次处理过的剪贴板内容指纹（持久化，v0.2.13）。
     * 界面重建/进程重启后内存标记没了，靠它认出「还是刚才那份剪贴板」不重复弹；
     * 只存哈希+长度，不存原文。
     */
    fun lastClipFingerprint(context: Context): String =
        prefs(context).getString(KEY_LAST_CLIP_FP, "") ?: ""

    fun saveClipFingerprint(context: Context, text: String?) {
        val fp = if (text.isNullOrEmpty()) "" else "${text.hashCode()}:${text.length}"
        prefs(context).edit().putString(KEY_LAST_CLIP_FP, fp).apply()
    }

    fun clipFingerprint(text: String?): String =
        if (text.isNullOrEmpty()) "" else "${text.hashCode()}:${text.length}"

    /** 应用内复制链接前调用，剪贴板监听见到它不反弹。 */
    fun markSelfCopied(context: Context, link: String) {
        prefs(context).edit()
            .putString(KEY_SELF, "$link\n${System.currentTimeMillis()}")
            .apply()
    }

    fun isSelfCopied(context: Context, link: String): Boolean {
        val raw = prefs(context).getString(KEY_SELF, "") ?: return false
        val parts = raw.split('\n')
        if (parts.size < 2 || parts[0] != link) return false
        val at = parts[1].toLongOrNull() ?: return false
        return System.currentTimeMillis() - at in 0..SELF_TTL_MS
    }
}
