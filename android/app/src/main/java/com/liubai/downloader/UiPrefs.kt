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
        // 旧数据损坏/类型对不上不能让启动闪退：读失败先把 prefs 文件备份一份
        // （不然下一次 save 会把默认值覆盖写回，旧数据彻底没），再用默认值进界面。
        try {
            loadUnsafe(context)
        } catch (e: Throwable) {
            try {
                val src = java.io.File(context.dataDir, "shared_prefs/$PREFS.xml")
                if (src.isFile) {
                    val bak = java.io.File(
                        src.parentFile,
                        "$PREFS.xml.bak-${System.currentTimeMillis()}",
                    )
                    src.copyTo(bak, overwrite = false)
                    logLine(context, "界面偏好读取失败，已备份旧文件 ${bak.name} 后用默认值")
                } else {
                    logLine(context, "界面偏好读取失败（无旧文件），用默认值")
                }
            } catch (ignored: Throwable) {
                // 备份也失败不拦启动，默认值照常进界面
            }
        }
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
        // 旧第二套排序键（task_sort_mode/task_sort_desc）已删：界面只认上面这套。
        // 若旧键写过而新键没写过，先迁移一次再删旧键，两套并存迟早有人接错。
        if (p.contains(KEY_SORT_MODE) || p.contains(KEY_SORT_DESC)) {
            if (!p.contains("sortMode")) {
                sortMode = p.getString(KEY_SORT_MODE, "time") ?: "time"
            }
            if (!p.contains("sortDesc")) {
                sortDesc = p.getBoolean(KEY_SORT_DESC, true)
            }
            p.edit().remove(KEY_SORT_MODE).remove(KEY_SORT_DESC)
                .putString("sortMode", sortMode).putBoolean("sortDesc", sortDesc).apply()
        }
        customColor = p.getInt("customColor", 0xFF2563EB.toInt())
        bgType = p.getInt("bgType", 0)
        bgPath = p.getString("bgPath", "") ?: ""
        motionSettingState = p.getString(KEY_MOTION, "full") ?: "full"
    }

    /**
     * 同步落盘并返回成败（A8）：旧版 apply() 异步、失败无人知道，界面假成功。
     * 偏好文件很小且只在拨开关/滑杆松手时写，commit 的代价可接受；
     * 返回 false 时调用方必须回滚界面状态并报错，不许装作保存了。
     */
    fun save(context: Context): Boolean =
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
            .commit()


    private fun prefs(context: Context) =
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    // ---- 批2-8 新增持久项 ----
    private const val KEY_CONSENT = "privacy_consent_state"
    private const val KEY_CONSENT_VERSION = "privacy_consent_version"
    private const val KEY_NOTIFY_ASKED = "notify_permission_asked"
    private const val KEY_SEARCH_QUERY = "task_search_query"
    private const val KEY_SORT_MODE = "task_sort_mode"
    private const val KEY_SORT_DESC = "task_sort_desc"
    private const val KEY_QUEUE_ORDER = "queue_order_ids"
    private const val KEY_LOCK_ENABLED = "app_lock_enabled"
    private const val KEY_LOCK_SALT = "app_lock_salt"
    private const val KEY_LOCK_HASH = "app_lock_hash"
    private const val KEY_FLAG_SECURE = "flag_secure"
    private const val KEY_PRIVACY_DISPLAY = "privacy_display"
    private const val KEY_SHARE_INCLUDE_NAME = "share_include_name"
    private const val KEY_MOTION = "motion_setting"
    private const val KEY_HINTS = "context_hints_shown"
    private const val KEY_BOOST_SNAPSHOT = "boost_yield_ids"
    private const val KEY_SELF_LIST = "self_copied_list"
    private const val KEY_UPDATE_CHANNEL = "update_channel"
    private const val KEY_UPDATE_LAST_CHECK = "update_last_check_at"
    private const val KEY_STATS_SINCE = "stats_since_at"

    fun consentState(context: Context): PrivacyConsent.State =
        PrivacyConsent.parse(prefs(context).getString(KEY_CONSENT, null))

    fun consentVersion(context: Context): Int =
        prefs(context).getInt(KEY_CONSENT_VERSION, 0)

    fun saveConsent(context: Context, state: PrivacyConsent.State) {
        prefs(context).edit()
            .putString(KEY_CONSENT, PrivacyConsent.serialize(state))
            .putInt(KEY_CONSENT_VERSION, PrivacyConsent.POLICY_VERSION)
            .apply()
    }

    /** 远程日志真正能记录：开关开且已同意（批2 P0-5）。 */
    fun remoteLogAllowed(context: Context): Boolean {
        load(context)
        return PrivacyConsent.remoteLogAllowed(remoteLogEnabled, consentState(context), consentVersion(context))
    }

    fun notifyAsked(context: Context): Boolean =
        prefs(context).getBoolean(KEY_NOTIFY_ASKED, false)

    fun markNotifyAsked(context: Context) {
        prefs(context).edit().putBoolean(KEY_NOTIFY_ASKED, true).apply()
    }

    fun searchQuery(context: Context): String =
        prefs(context).getString(KEY_SEARCH_QUERY, "") ?: ""

    fun saveSearchQuery(context: Context, query: String) {
        prefs(context).edit().putString(KEY_SEARCH_QUERY, query).apply()
    }

    fun queueOrder(context: Context): List<Long> =
        (prefs(context).getString(KEY_QUEUE_ORDER, "") ?: "")
            .split(',').mapNotNull { it.trim().toLongOrNull() }

    fun saveQueueOrder(context: Context, ids: List<Long>) {
        prefs(context).edit().putString(KEY_QUEUE_ORDER, ids.joinToString(",")).apply()
    }

    fun appLockEnabled(context: Context): Boolean =
        prefs(context).getBoolean(KEY_LOCK_ENABLED, false)

    fun appLockSalt(context: Context): String =
        prefs(context).getString(KEY_LOCK_SALT, "") ?: ""

    fun appLockHash(context: Context): String =
        prefs(context).getString(KEY_LOCK_HASH, "") ?: ""

    fun saveAppLock(context: Context, enabled: Boolean, salt: String, hash: String) {
        prefs(context).edit()
            .putBoolean(KEY_LOCK_ENABLED, enabled)
            .putString(KEY_LOCK_SALT, salt)
            .putString(KEY_LOCK_HASH, hash)
            .apply()
    }

    fun flagSecure(context: Context): Boolean =
        prefs(context).getBoolean(KEY_FLAG_SECURE, false)

    fun saveFlagSecure(context: Context, on: Boolean) {
        prefs(context).edit().putBoolean(KEY_FLAG_SECURE, on).apply()
    }

    /** 隐私显示：详情/通知不带文件名与完整链接（默认关）。 */
    fun privacyDisplay(context: Context): Boolean =
        prefs(context).getBoolean(KEY_PRIVACY_DISPLAY, false)

    fun savePrivacyDisplay(context: Context, on: Boolean) {
        prefs(context).edit().putBoolean(KEY_PRIVACY_DISPLAY, on).apply()
    }

    fun shareIncludeName(context: Context): Boolean =
        prefs(context).getBoolean(KEY_SHARE_INCLUDE_NAME, true)

    fun saveShareIncludeName(context: Context, on: Boolean) {
        prefs(context).edit().putBoolean(KEY_SHARE_INCLUDE_NAME, on).apply()
    }

    /** 动画档位（批A 真生效）：snapshot state，界面读它自动重组；full/reduced。 */
    var motionSettingState by mutableStateOf("full")
        private set

    fun motionSetting(context: Context): String {
        motionSettingState = prefs(context).getString(KEY_MOTION, "full") ?: "full"
        return motionSettingState
    }

    fun saveMotionSetting(context: Context, value: String) {
        motionSettingState = value
        prefs(context).edit().putString(KEY_MOTION, value).apply()
    }

    /**
     * 当前是否减少动画：用户选 reduced、系统动画缩放关掉（ANIMATOR_DURATION_SCALE=0）
     * 或省电模式，任一成立就降档。滑杆弹簧/视频背景据此真停，不是假开关。
     */
    fun motionReduced(context: Context): Boolean {
        val systemReduced = try {
            android.provider.Settings.Global.getFloat(
                context.contentResolver,
                android.provider.Settings.Global.ANIMATOR_DURATION_SCALE, 1f,
            ) == 0f
        } catch (e: Exception) { false }
        val powerSave = try {
            context.getSystemService(android.os.PowerManager::class.java)
                ?.isPowerSaveMode == true
        } catch (e: Exception) { false }
        return ToolsLogic.motionMode(motionSettingState, systemReduced, powerSave) !=
            ToolsLogic.MotionMode.FULL
    }

    /** 情境提示只出现一次（批5 P1-27）。 */
    fun hintShown(context: Context, key: String): Boolean =
        key in (prefs(context).getString(KEY_HINTS, "") ?: "").split(',')

    fun markHintShown(context: Context, key: String) {
        val cur = (prefs(context).getString(KEY_HINTS, "") ?: "")
            .split(',').filter { it.isNotEmpty() }.toMutableSet()
        cur += key
        prefs(context).edit().putString(KEY_HINTS, cur.joinToString(",")).apply()
    }

    /** Boost 让路快照（进程被杀后恢复用，批8 P2-32）。 */
    fun boostYieldIds(context: Context): List<Long> =
        (prefs(context).getString(KEY_BOOST_SNAPSHOT, "") ?: "")
            .split(',').mapNotNull { it.trim().toLongOrNull() }

    fun saveBoostYieldIds(context: Context, ids: List<Long>) {
        prefs(context).edit().putString(KEY_BOOST_SNAPSHOT, ids.joinToString(",")).apply()
    }

    /** 自己复制保留最近 8 条（批6 P1-10），按去重键比对。 */
    fun markSelfCopiedKey(context: Context, link: String) {
        val key = ImportPreviewLogic.dedupeKey(link)
        val cur = (prefs(context).getString(KEY_SELF_LIST, "") ?: "")
            .split('\n').filter { it.isNotEmpty() }.toMutableList()
        cur.remove(key)
        cur += key
        prefs(context).edit()
            .putString(KEY_SELF_LIST, cur.takeLast(8).joinToString("\n"))
            .apply()
        ClipboardGuard.markSelfCopied(context, link)
    }

    fun isSelfCopiedKey(context: Context, link: String): Boolean {
        if (ClipboardGuard.isSelfCopied(context, link)) return true
        val key = ImportPreviewLogic.dedupeKey(link)
        return key in (prefs(context).getString(KEY_SELF_LIST, "") ?: "").split('\n')
    }

    fun updateChannel(context: Context): String? =
        prefs(context).getString(KEY_UPDATE_CHANNEL, null)

    fun saveUpdateChannel(context: Context, channel: String?) {
        val e = prefs(context).edit()
        if (channel == null) e.remove(KEY_UPDATE_CHANNEL) else e.putString(KEY_UPDATE_CHANNEL, channel)
        e.apply()
    }

    fun updateLastCheckAt(context: Context): Long =
        prefs(context).getLong(KEY_UPDATE_LAST_CHECK, 0L)

    fun saveUpdateLastCheckAt(context: Context, at: Long) {
        prefs(context).edit().putLong(KEY_UPDATE_LAST_CHECK, at).apply()
    }

    // ---- Tracker 手填层（A6）----
    // 核心 settings.bt_trackers 是订阅层+手填层合并后的有效列表镜像，界面若把
    // 有效列表整表发回，核心会把订阅条目复制进手填层，之后订阅更新删不掉旧的。
    // 安卓模型（CoreApi.Settings）目前只带合并字段、拿不到手填层原文，所以界面
    // 自己记一份「用户在本机明确保存过的手填层」：已知时所有设置保存只回写这一层；
    // 未知（还没在本机保存过手填层）返回 null，调用方不许拿空串冒充、更不许拿
    // 合并列表冒充。等 CoreApi 补 bt_user_trackers 字段后可改以核心为准。
    private const val KEY_TRACKER_MANUAL = "bt_tracker_manual"
    private const val KEY_TRACKER_MANUAL_KNOWN = "bt_tracker_manual_known"

    // 滑杆拖动时守卫每帧都会查手填层，缓存一份免得每帧读 prefs
    @Volatile private var trackerManualCache: String? = null
    @Volatile private var trackerManualCacheLoaded = false

    /** 本机已知的手填层原文；null = 还没明确保存过（未知，不等于空）。 */
    fun trackerManual(context: Context): String? {
        if (trackerManualCacheLoaded) return trackerManualCache
        val p = prefs(context)
        val v = if (!p.getBoolean(KEY_TRACKER_MANUAL_KNOWN, false)) null
        else p.getString(KEY_TRACKER_MANUAL, "") ?: ""
        trackerManualCache = v
        trackerManualCacheLoaded = true
        return v
    }

    /** 记录用户明确保存的手填层；返回是否落盘成功，失败调用方要报错不假成功。 */
    fun saveTrackerManual(context: Context, text: String): Boolean {
        val ok = prefs(context).edit()
            .putString(KEY_TRACKER_MANUAL, text)
            .putBoolean(KEY_TRACKER_MANUAL_KNOWN, true)
            .commit()
        if (ok) {
            trackerManualCache = text
            trackerManualCacheLoaded = true
        }
        return ok
    }

    /** 统计起始点（现存记录口径标注用，批7 P1-43）。 */
    fun statsSince(context: Context): Long {
        val p = prefs(context)
        var since = p.getLong(KEY_STATS_SINCE, 0L)
        if (since <= 0L) {
            since = System.currentTimeMillis()
            p.edit().putLong(KEY_STATS_SINCE, since).apply()
        }
        return since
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
        val fp = clipFingerprint(text)
        prefs(context).edit().putString(KEY_LAST_CLIP_FP, fp).apply()
    }

    /** 指纹改 SHA-256 截断（批6 P1-10），只存哈希不存原文。 */
    fun clipFingerprint(text: String?): String {
        if (text.isNullOrEmpty()) return ""
        val digest = java.security.MessageDigest.getInstance("SHA-256")
        return digest.digest(text.toByteArray(Charsets.UTF_8))
            .joinToString("") { "%02x".format(it) }.take(32) + ":" + text.length
    }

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
