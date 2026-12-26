package com.liubai.downloader

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.content.pm.PackageManager
import android.os.Build
import android.os.Environment
import android.view.WindowManager
import android.webkit.MimeTypeMap
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.Density
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.FileProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import kotlin.math.max

/**
 * BlankDown 安卓原生界面（Kotlin + Jetpack Compose）。
 * 界面布局参考 FluxDown 手机版的路子（过渡版），代码为本项目自写；
 * 下载核心是 Rust（本地服务 127.0.0.1:17890），界面通过 CoreApi 跟它说话。
 */
class MainActivity : ComponentActivity() {
    companion object {
        init {
            System.loadLibrary("liubai_downloader")
        }
    }

    private external fun nativeStart(dataDir: String, downloadDir: String)

    private var clipboard: ClipboardManager? = null
    private var lastClip = ""
    private var pendingShareLink by mutableStateOf<String?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val downloadDir = File(
            Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS),
            "LiubaiDownloads",
        )
        downloadDir.mkdirs()
        nativeStart(filesDir.absolutePath, downloadDir.absolutePath)

        UiPrefs.load(this)
        val prefs = getSharedPreferences("blankdown", Context.MODE_PRIVATE)
        // themeMode: 0 跟随系统 1 浅色 2 深色（兼容旧版 dark 布尔）
        var themeMode = prefs.getInt("themeMode", if (prefs.getBoolean("dark", false)) 2 else 1)
        var accent = prefs.getInt("accent", 0)
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(android.Manifest.permission.POST_NOTIFICATIONS), 1)
        }

        clipboard = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        clipboard?.addPrimaryClipChangedListener { reportClipboard() }
        handleShareIntent(intent)

        setContent {
          val baseDensity = LocalDensity.current
          CompositionLocalProvider(
            LocalDensity provides Density(
                baseDensity.density * UiPrefs.uiScale,
                baseDensity.fontScale * UiPrefs.fontScale,
            ),
          ) {
            var themeModeState by remember { mutableStateOf(themeMode) }
            var accentState by remember { mutableStateOf(accent) }
            val darkState = when (themeModeState) {
                2 -> true
                1 -> false
                else -> isSystemInDarkTheme()
            }
            LaunchedEffect(darkState) { applyBars(darkState) }
            BlankDownApp(
                dark = darkState,
                themeMode = themeModeState,
                accent = accentState,
                onThemeModeChange = {
                    themeModeState = it
                    themeMode = it
                    prefs.edit().putInt("themeMode", it).apply()
                },
                onAccentChange = {
                    accentState = it
                    accent = it
                    prefs.edit().putInt("accent", it).apply()
                },
                onDarkChange = {
                    val mode = if (it) 2 else 1
                    themeModeState = mode
                    themeMode = mode
                    prefs.edit().putInt("themeMode", mode).apply()
                },
                shareLink = pendingShareLink,
                onShareLinkConsumed = { pendingShareLink = null },
            )
          }
        }
    }

    /** 沉浸式：状态栏/导航栏跟界面背景同色，无黑边、无标题栏。 */
    private fun applyBars(dark: Boolean) {
        val style = SystemBarStyle.auto(
            android.graphics.Color.TRANSPARENT,
            android.graphics.Color.TRANSPARENT,
        ) { dark }
        enableEdgeToEdge(statusBarStyle = style, navigationBarStyle = style)
    }

    override fun onResume() {
        super.onResume()
        reportClipboard() // 只看剪贴板最新一条
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleShareIntent(intent)
    }

    private fun handleShareIntent(intent: Intent?) {
        if (intent == null) return
        // .torrent 文件（文件管理器打开/分享）：读出来转磁力链接再添加
        val torrentUri: Uri? = when {
            intent.action == Intent.ACTION_VIEW &&
                (intent.type == "application/x-bittorrent" ||
                    intent.data?.toString()?.lowercase()?.contains(".torrent") == true) -> intent.data
            intent.action == Intent.ACTION_SEND && intent.type == "application/x-bittorrent" ->
                if (Build.VERSION.SDK_INT >= 33) {
                    intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableExtra(Intent.EXTRA_STREAM)
                }
            else -> null
        }
        if (torrentUri != null) {
            Thread {
                try {
                    val bytes = contentResolver.openInputStream(torrentUri)?.use { it.readBytes() }
                    val magnet = bytes?.let { TorrentMagnet.fromTorrentBytes(it) }
                    runOnUiThread {
                        if (magnet != null) {
                            pendingShareLink = magnet
                        } else {
                            Toast.makeText(this, "这个 .torrent 文件读不懂，没添加。", Toast.LENGTH_LONG).show()
                        }
                    }
                } catch (e: Exception) {
                    runOnUiThread {
                        Toast.makeText(this, "种子文件打不开：${e.message}", Toast.LENGTH_LONG).show()
                    }
                }
            }.start()
            return
        }
        val text = when (intent.action) {
            Intent.ACTION_SEND -> intent.getStringExtra(Intent.EXTRA_TEXT)
            Intent.ACTION_VIEW -> intent.data?.toString()
            else -> null
        }
        if (text != null && looksLikeLink(text.trim())) {
            pendingShareLink = text.trim()
        }
    }

    private fun reportClipboard() {
        try {
            val cm = clipboard ?: return
            if (!cm.hasPrimaryClip()) return
            val clip: ClipData = cm.primaryClip ?: return
            if (clip.itemCount == 0) return
            val text = clip.getItemAt(0).coerceToText(this)?.toString()?.trim() ?: return
            // 只上报像链接尝试的内容（核心会校验+探测并说明原因），普通文本不看
            val attempt = text.startsWith("http://") || text.startsWith("https://") ||
                text.startsWith("magnet:") || text.contains("://")
            if (attempt && text != lastClip) {
                lastClip = text
                Thread { CoreApi.clipboardReport(text) }.start()
            }
        } catch (e: Exception) {
            // 剪贴板读不到就算了，不打扰用户
        }
    }

    private fun looksLikeLink(t: String): Boolean = CoreApi.isValidLink(t)
}

// ---------- 配色 ----------
data class Pal(
    val bg: Color,
    val card: Color,
    val text: Color,
    val sub: Color,
    val line: Color,
    val chipBg: Color,
    val primary: Color,
)

val AccentColors = listOf(
    "蓝色" to Color(0xFF2563EB),
    "紫色" to Color(0xFF7C3AED),
    "绿色" to Color(0xFF059669),
    "橙色" to Color(0xFFEA580C),
    "红色" to Color(0xFFDC2626),
    "青色" to Color(0xFF0891B2),
)

/** 主题包：整套配色。0 号是默认（背景中性、主色跟随主题色选择）。 */
data class ThemePack(
    val name: String,
    val primary: Color,
    val lightBg: Color,
    val lightCard: Color,
    val darkBg: Color,
    val darkCard: Color,
)

val ThemePacks = listOf(
    ThemePack("默认", Color(0xFF2563EB), Color(0xFFF3F4F6), Color(0xFFFFFFFF), Color(0xFF0D1019), Color(0xFF171B26)),
    ThemePack("海洋", Color(0xFF0284C7), Color(0xFFEFF6FB), Color(0xFFFFFFFF), Color(0xFF07141F), Color(0xFF0E2233)),
    ThemePack("森林", Color(0xFF15803D), Color(0xFFF0F7F0), Color(0xFFFFFFFF), Color(0xFF0A1710), Color(0xFF12261A)),
    ThemePack("落日", Color(0xFFEA580C), Color(0xFFFFF5EC), Color(0xFFFFFFFF), Color(0xFF1D120A), Color(0xFF2B1B10)),
    ThemePack("葡萄", Color(0xFF7C3AED), Color(0xFFF5F0FF), Color(0xFFFFFFFF), Color(0xFF150E24), Color(0xFF211736)),
    ThemePack("樱花", Color(0xFFDB2777), Color(0xFFFFF0F6), Color(0xFFFFFFFF), Color(0xFF1F0D16), Color(0xFF2E1521)),
    ThemePack("石墨", Color(0xFF475569), Color(0xFFF1F5F9), Color(0xFFFFFFFF), Color(0xFF0B0F14), Color(0xFF161D26)),
    ThemePack("蜜糖", Color(0xFFD97706), Color(0xFFFFFAEB), Color(0xFFFFFFFF), Color(0xFF1C1507), Color(0xFF2A200D)),
    ThemePack("自定义", Color(0xFF2563EB), Color(0xFFF3F4F6), Color(0xFFFFFFFF), Color(0xFF0D1019), Color(0xFF171B26)),
    ThemePack("彩虹", Color(0xFFEC4899), Color(0xFFFFF7FB), Color(0xFFFFFFFF), Color(0xFF140D1F), Color(0xFF201631)),
)

val THEME_PACK_CUSTOM = 8
val THEME_PACK_RAINBOW = 9

fun palette(dark: Boolean, accent: Int = 0): Pal {
    val pack = ThemePacks.getOrElse(UiPrefs.themePack) { ThemePacks[0] }
    val primary = when (UiPrefs.themePack) {
        0 -> AccentColors.getOrElse(accent) { AccentColors[0] }.second
        THEME_PACK_CUSTOM -> Color(UiPrefs.customColor)
        THEME_PACK_RAINBOW -> Color.hsv(UiPrefs.rainbowHue, 0.75f, 0.92f)
        else -> pack.primary
    }
    return if (dark) {
        Pal(
            bg = pack.darkBg, card = pack.darkCard, text = Color(0xFFE5E7EB),
            sub = Color(0xFF9CA3AF), line = pack.darkCard.copy(alpha = 0.9f).let {
                Color(it.red * 1.25f, it.green * 1.25f, it.blue * 1.25f)
            },
            chipBg = Color(
                (pack.darkCard.red * 1.35f).coerceAtMost(1f),
                (pack.darkCard.green * 1.35f).coerceAtMost(1f),
                (pack.darkCard.blue * 1.35f).coerceAtMost(1f),
            ),
            primary = primary,
        )
    } else {
        Pal(
            bg = pack.lightBg, card = pack.lightCard, text = Color(0xFF111827),
            sub = Color(0xFF6B7280), line = Color(0xFFE5E7EB),
            chipBg = Color(
                (pack.lightBg.red * 0.96f), (pack.lightBg.green * 0.96f), (pack.lightBg.blue * 0.97f),
            ),
            primary = primary,
        )
    }
}

fun gradientOf(primary: Color): Brush =
    if (UiPrefs.themePack == THEME_PACK_RAINBOW) {
        // 彩虹流彩：色相随时间推进，渐变跟着流动
        val h = UiPrefs.rainbowHue
        Brush.horizontalGradient(
            listOf(
                Color.hsv(h, 0.75f, 0.92f),
                Color.hsv((h + 60f) % 360f, 0.75f, 0.92f),
                Color.hsv((h + 140f) % 360f, 0.75f, 0.92f),
                Color.hsv((h + 220f) % 360f, 0.75f, 0.92f),
            ),
        )
    } else {
        Brush.horizontalGradient(listOf(primary.copy(alpha = 0.85f), primary))
    }

// ---------- 格式化 ----------
fun fmtSize(bytes: Long): String = fmtSizeText(bytes)

fun fmtSpeed(bps: Double): String = fmtSpeedText(bps)

fun fmtEta(sec: Long): String {
    if (sec <= 0) return "—"
    val h = sec / 3600
    val m = (sec % 3600) / 60
    val s = sec % 60
    return when {
        h > 0 -> "${h}小时${m}分"
        m > 0 -> "${m}分${s}秒"
        else -> "${s}秒"
    }
}

fun stateLabel(t: CoreApi.Task): String = when {
    t.seeding -> "做种中"
    t.state == "probing" -> "准备中"
    t.state == "downloading" -> "下载中"
    t.state == "queued" -> "等待中"
    t.state == "paused" -> "已暂停"
    t.state == "done" -> "已完成"
    t.state == "error" -> "失败"
    else -> t.state
}

fun categoryColor(cat: String): Color = when (cat) {
    "视频" -> Color(0xFF8B5CF6)
    "音频" -> Color(0xFFEC4899)
    "图片" -> Color(0xFF10B981)
    "文档" -> Color(0xFFF59E0B)
    "压缩包" -> Color(0xFF6366F1)
    "程序" -> Color(0xFF2563EB)
    else -> Color(0xFF6B7280)
}

// ---------- 主界面 ----------
/** 剪贴板扩展名过滤：设置了监视扩展名时，只有对应类型链接（磁力除外）才提示。 */
fun clipExtAllowed(link: String, settings: CoreApi.Settings): Boolean {
    val exts = settings.clipboardExtensions.split(',', ' ', ';')
        .map { it.trim().trimStart('.').lowercase() }.filter { it.isNotEmpty() }
    if (exts.isEmpty() || link.startsWith("magnet:")) return true
    val path = link.substringBefore('?').substringBefore('#')
    val ext = path.substringAfterLast('.', "").lowercase()
    return ext in exts
}

@Composable
fun BlankDownApp(
    dark: Boolean,
    themeMode: Int,
    accent: Int,
    onThemeModeChange: (Int) -> Unit,
    onAccentChange: (Int) -> Unit,
    onDarkChange: (Boolean) -> Unit,
    shareLink: String?,
    onShareLinkConsumed: () -> Unit,
) {
    val pal = palette(dark, accent)
    val context = LocalContext.current
    val scope = rememberCoroutineScope()

    var tasks by remember { mutableStateOf<List<CoreApi.Task>>(emptyList()) }
    var settings by remember { mutableStateOf(CoreApi.Settings()) }
    var pendingClip by remember { mutableStateOf<String?>(null) }
    val dismissedClips = remember { mutableSetOf<String>() } // 忽略过的内容不再弹
    var clipNotice by remember { mutableStateOf<String?>(null) }
    val dismissedNotices = remember { mutableSetOf<String>() }
    var coreReady by remember { mutableStateOf(false) }

    var tab by remember { mutableStateOf(0) } // 0 下载 1 设置
    var detailId by remember { mutableStateOf<Long?>(null) }
    var settingsPage by remember { mutableStateOf<String?>(null) }
    var showAdd by remember { mutableStateOf(false) }
    var showSearch by remember { mutableStateOf(false) }
    var stateFilter by remember { mutableStateOf("全部") }
    var categoryFilter by remember { mutableStateOf("全部") }

    val speedHistory = remember { mutableStateMapOf<Long, List<Double>>() }
    val prevStates = remember { mutableStateMapOf<Long, String>() }
    var scheduled by remember { mutableStateOf<List<ScheduledItem>>(emptyList()) }

    fun refresh() {
        scope.launch {
            val t = withContext(Dispatchers.IO) { CoreApi.fetchTasks() }
            if (t != null) {
                coreReady = true
                // 完成/失败通知（只通知本次运行中刚变化的，历史任务不重复弹）
                for (task in t) {
                    val prev = prevStates[task.id]
                    if (prev != null && prev != "done" && task.state == "done" && settings.notifyOnComplete) {
                        notifyTaskEvent(context, task, done = true)
                    }
                    if (prev != null && prev != "error" && task.state == "error" && settings.notifyOnError) {
                        notifyTaskEvent(context, task, done = false)
                    }
                    prevStates[task.id] = task.state
                }
                tasks = t
                for (task in t) {
                    val hist = (speedHistory[task.id] ?: emptyList()) + task.speed
                    speedHistory[task.id] = hist.takeLast(60)
                }
                scheduled = ScheduledStore.list(context)
                // 前台服务：下载中/有定时/守护暂停待恢复时常驻，无待办它自己停
                if (t.any { it.active } || scheduled.isNotEmpty() ||
                    GuardStore.ids(context).isNotEmpty()
                ) {
                    DownloadService.ensureRunning(context)
                }
            }
            val cs = withContext(Dispatchers.IO) { CoreApi.clipboardState() }
            val clip = cs.pending?.takeIf {
                CoreApi.isValidLink(it) && it !in dismissedClips && clipExtAllowed(it, settings)
            }
            if (clip != null && settings.silentDownload) {
                // 静默下载：不弹窗直接添加
                dismissedClips.add(clip)
                val err = withContext(Dispatchers.IO) {
                    val e = CoreApi.add(clip)
                    CoreApi.clipboardDismiss()
                    e
                }
                Toast.makeText(
                    context, err ?: "已静默添加下载",
                    if (err == null) Toast.LENGTH_SHORT else Toast.LENGTH_LONG,
                ).show()
                pendingClip = null
            } else {
                pendingClip = clip
            }
            clipNotice = cs.notice?.takeIf { it !in dismissedNotices }
        }
    }

    LaunchedEffect(Unit) {
        // 等 Rust 核心本地服务起来
        repeat(30) {
            val s = withContext(Dispatchers.IO) { CoreApi.fetchSettings() }
            if (s != null) {
                settings = s
                coreReady = true
                return@repeat
            }
            delay(300)
        }
        while (true) {
            refresh()
            delay(800)
        }
    }

    LaunchedEffect(UiPrefs.themePack) {
        if (UiPrefs.themePack == THEME_PACK_RAINBOW) {
            while (true) {
                delay(60)
                UiPrefs.rainbowHue = (UiPrefs.rainbowHue + 1.5f) % 360f
            }
        }
    }

    val anyActive = tasks.any { it.active }
    LaunchedEffect(settings.keepAwake, anyActive) {
        val activity = context as? android.app.Activity
        if (settings.keepAwake && anyActive) {
            activity?.window?.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            activity?.window?.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    LaunchedEffect(shareLink) {
        if (shareLink != null) {
            withContext(Dispatchers.IO) { CoreApi.add(shareLink) }
            onShareLinkConsumed()
            tab = 0
            refresh()
        }
    }

    fun act(block: () -> Unit) {
        scope.launch {
            withContext(Dispatchers.IO) { block() }
            refresh()
        }
    }

    val detailTask = tasks.firstOrNull { it.id == detailId }

    MaterialTheme(
        colorScheme = if (dark) darkColorScheme(primary = pal.primary, background = pal.bg, surface = pal.card)
        else lightColorScheme(primary = pal.primary, background = pal.bg, surface = pal.card),
    ) {
        Surface(modifier = Modifier.fillMaxSize(), color = pal.bg) {
            Box(modifier = Modifier.fillMaxSize()) {
                AppBackground(pal = pal, dark = dark)
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .statusBarsPadding()
                        .padding(bottom = 96.dp),
                ) {
                    when {
                        detailTask != null -> DetailScreen(
                            pal = pal,
                            task = detailTask,
                            history = speedHistory[detailTask.id] ?: emptyList(),
                            elapsedSec = detailTask.elapsedSec,
                            onBack = { detailId = null },
                            onAction = { a -> act { CoreApi.taskAction(detailTask.id, a) } },
                            onDelete = { deleteFile ->
                                act { CoreApi.deleteTask(detailTask.id, deleteFile) }
                                detailId = null
                            },
                        )
                        showSearch -> SearchScreen(
                            pal = pal,
                            tasks = tasks,
                            categoryNames = settings.categories.map { it.name },
                            onBack = { showSearch = false },
                            onOpenTask = { id ->
                                showSearch = false
                                detailId = id
                            },
                            onTaskAction = { id, a -> act { CoreApi.taskAction(id, a) } },
                        )
                        tab == 1 -> SettingsScreen(
                            pal = pal,
                            dark = dark,
                            themeMode = themeMode,
                            accent = accent,
                            settings = settings,
                            page = settingsPage,
                            hasActiveTasks = tasks.any { it.active },
                            onPage = { settingsPage = it },
                            onThemeModeChange = onThemeModeChange,
                            onAccentChange = onAccentChange,
                            onDarkChange = onDarkChange,
                            onSettingsChange = { s ->
                                settings = s
                                scope.launch {
                                    val err = withContext(Dispatchers.IO) { CoreApi.saveSettings(s) }
                                    if (err != null) {
                                        Toast.makeText(context, err, Toast.LENGTH_LONG).show()
                                        val fresh = withContext(Dispatchers.IO) { CoreApi.fetchSettings() }
                                        if (fresh != null) settings = fresh
                                    }
                                }
                            },
                        )
                        else -> DownloadScreen(
                            pal = pal,
                            dark = dark,
                            tasks = tasks,
                            settings = settings,
                            scheduled = scheduled,
                            onCancelScheduled = { item ->
                                ScheduledStore.remove(context, item)
                                scheduled = ScheduledStore.list(context)
                                Toast.makeText(context, "已取消定时下载", Toast.LENGTH_SHORT).show()
                            },
                            onSettingsChange = { s ->
                                settings = s
                                scope.launch {
                                    val err = withContext(Dispatchers.IO) { CoreApi.saveSettings(s) }
                                    if (err != null) Toast.makeText(context, err, Toast.LENGTH_LONG).show()
                                }
                            },
                            coreReady = coreReady,
                            stateFilter = stateFilter,
                            onStateFilter = { stateFilter = it },
                            categoryFilter = categoryFilter,
                            onCategoryFilter = { categoryFilter = it },
                            onDarkToggle = { onDarkChange(!dark) },
                            onOpenSearch = { showSearch = true },
                            onOpenTask = { detailId = it },
                            onTaskAction = { id, a -> act { CoreApi.taskAction(id, a) } },
                            onPauseAll = {
                                act {
                                    tasks.filter { it.active }
                                        .forEach { CoreApi.taskAction(it.id, "pause") }
                                }
                            },
                            onResumeAll = {
                                act {
                                    tasks.filter { it.state == "paused" || it.state == "error" }
                                        .forEach { CoreApi.taskAction(it.id, "resume") }
                                }
                            },
                            onDeleteTask = { id, deleteFile ->
                                act { CoreApi.deleteTask(id, deleteFile) }
                            },
                            onAct = { block -> act(block) },
                            onRefresh = { refresh() },
                        )
                    }
                }

                // 剪贴板识别提示
                if (pendingClip != null && detailTask == null) {
                    Surface(
                        modifier = Modifier
                            .align(Alignment.BottomCenter)
                            .navigationBarsPadding()
                            .padding(start = 16.dp, end = 16.dp, bottom = 104.dp)
                            .fillMaxWidth()
                            .shadow(8.dp, RoundedCornerShape(20.dp)),
                        shape = RoundedCornerShape(20.dp),
                        color = pal.card,
                    ) {
                        Column(modifier = Modifier.padding(16.dp)) {
                            Text("检测到下载链接", color = pal.text, fontWeight = FontWeight.Bold, fontSize = 15.sp)
                            Text(
                                pendingClip ?: "",
                                color = pal.sub, fontSize = 12.sp, maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.padding(top = 4.dp),
                            )
                            Row(
                                modifier = Modifier.padding(top = 10.dp),
                                horizontalArrangement = Arrangement.End,
                            ) {
                                TextButton(onClick = {
                                    pendingClip?.let { dismissedClips.add(it) }
                                    pendingClip = null
                                    act { CoreApi.clipboardDismiss() }
                                }) { Text("忽略") }
                                Spacer(Modifier.width(8.dp))
                                Button(
                                    onClick = {
                                        val link = pendingClip ?: ""
                                        dismissedClips.add(link)
                                        pendingClip = null
                                        scope.launch {
                                            val err = withContext(Dispatchers.IO) {
                                                val e = CoreApi.add(link)
                                                CoreApi.clipboardDismiss()
                                                e
                                            }
                                            if (err != null) Toast.makeText(context, err, Toast.LENGTH_LONG).show()
                                            refresh()
                                        }
                                    },
                                    shape = RoundedCornerShape(14.dp),
                                ) { Text("添加下载") }
                            }
                        }
                    }
                }

                // 剪贴板链接不能下：直接说清原因
                if (clipNotice != null && pendingClip == null && detailTask == null) {
                    Surface(
                        modifier = Modifier
                            .align(Alignment.BottomCenter)
                            .navigationBarsPadding()
                            .padding(start = 16.dp, end = 16.dp, bottom = 104.dp)
                            .fillMaxWidth()
                            .shadow(8.dp, RoundedCornerShape(20.dp)),
                        shape = RoundedCornerShape(20.dp),
                        color = pal.card,
                    ) {
                        Column(modifier = Modifier.padding(16.dp)) {
                            Text("这个链接下不了", color = pal.text, fontWeight = FontWeight.Bold, fontSize = 15.sp)
                            Text(clipNotice ?: "", color = pal.sub, fontSize = 13.sp, modifier = Modifier.padding(top = 4.dp))
                            Row(modifier = Modifier.padding(top = 8.dp), horizontalArrangement = Arrangement.End) {
                                TextButton(onClick = {
                                    clipNotice?.let { dismissedNotices.add(it) }
                                    clipNotice = null
                                    act { CoreApi.clipboardDismiss() }
                                }) { Text("知道了") }
                            }
                        }
                    }
                }

                // 底部悬浮导航 + 新建按钮
                Row(
                    modifier = Modifier
                        .align(Alignment.BottomCenter)
                        .navigationBarsPadding()
                        .padding(start = 16.dp, end = 16.dp, bottom = 14.dp)
                        .fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Surface(
                        modifier = Modifier
                            .weight(1f)
                            .shadow(10.dp, RoundedCornerShape(28.dp)),
                        shape = RoundedCornerShape(28.dp),
                        color = pal.card,
                    ) {
                        Row(modifier = Modifier.padding(6.dp)) {
                            NavItem(pal, BdIcons.Download, "下载", tab == 0 && detailTask == null, Modifier.weight(1f)) {
                                tab = 0; detailId = null; showSearch = false
                            }
                            NavItem(pal, BdIcons.Settings, "设置", tab == 1 && detailTask == null, Modifier.weight(1f)) {
                                tab = 1; detailId = null; settingsPage = null
                            }
                        }
                    }
                    Spacer(Modifier.width(12.dp))
                    Box(
                        modifier = Modifier
                            .size(60.dp)
                            .shadow(10.dp, CircleShape)
                            .clip(CircleShape)
                            .background(gradientOf(pal.primary))
                            .clickable { showAdd = true },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(BdIcons.Add, contentDescription = "新建下载", tint = Color.White, modifier = Modifier.size(30.dp))
                    }
                }
            }
        }

        if (showAdd) {
            AddDialog(
                pal = pal,
                onDismiss = { showAdd = false },
                onAdd = { link, delayMinutes ->
                    showAdd = false
                    tab = 0
                    if (delayMinutes > 0) {
                        val at = System.currentTimeMillis() + delayMinutes * 60_000L
                        ScheduledStore.add(context, ScheduledItem(link, at))
                        scheduled = ScheduledStore.list(context)
                        DownloadService.ensureRunning(context)
                        val fmt = SimpleDateFormat("MM-dd HH:mm", Locale.getDefault())
                        Toast.makeText(
                            context, "已定时：${fmt.format(Date(at))} 开始下载（保持应用别被划掉）",
                            Toast.LENGTH_LONG,
                        ).show()
                        logLine(context, "新建定时下载 ${fmt.format(Date(at))} $link")
                    } else {
                        scope.launch {
                            val err = withContext(Dispatchers.IO) { CoreApi.add(link) }
                            Toast.makeText(context, err ?: "已开始下载", if (err == null) Toast.LENGTH_SHORT else Toast.LENGTH_LONG).show()
                            refresh()
                        }
                    }
                },
            )
        }
    }
}

@Composable
fun NavItem(pal: Pal, icon: ImageVector, label: String, selected: Boolean, modifier: Modifier, onClick: () -> Unit) {
    Column(
        modifier = modifier
            .clip(RoundedCornerShape(22.dp))
            .background(if (selected) pal.primary.copy(alpha = 0.12f) else Color.Transparent)
            .clickable { onClick() }
            .padding(vertical = 8.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(icon, contentDescription = label, tint = if (selected) pal.primary else pal.sub, modifier = Modifier.size(24.dp))
        Text(label, color = if (selected) pal.primary else pal.sub, fontSize = 12.sp, fontWeight = if (selected) FontWeight.Bold else FontWeight.Normal)
    }
}

// ---------- 详情页 ----------
@Composable
fun DetailScreen(
    pal: Pal,
    task: CoreApi.Task,
    history: List<Double>,
    elapsedSec: Long,
    onBack: () -> Unit,
    onAction: (String) -> Unit,
    onDelete: (Boolean) -> Unit,
) {
    val context = LocalContext.current
    var tab by remember { mutableStateOf(0) } // 0 常规 1 速度 2 高级
    var confirmDelete by remember { mutableStateOf(false) }
    BackHandler { onBack() }

    Column(
        modifier = Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Surface(shape = CircleShape, color = pal.card, modifier = Modifier.size(42.dp)) {
                IconButton(onClick = onBack) {
                    Icon(BdIcons.Back, contentDescription = "返回", tint = pal.text)
                }
            }
            Spacer(Modifier.width(12.dp))
            Text("任务详情", color = pal.text, fontSize = 22.sp, fontWeight = FontWeight.Bold)
        }

        Surface(shape = RoundedCornerShape(28.dp), color = pal.card, modifier = Modifier.fillMaxWidth()) {
            Column(modifier = Modifier.padding(20.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Box(
                        modifier = Modifier.size(52.dp).clip(RoundedCornerShape(16.dp))
                            .background(categoryColor(task.category).copy(alpha = 0.14f)),
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            if (task.kind == "torrent") BdIcons.Magnet else BdIcons.File,
                            contentDescription = null, tint = categoryColor(task.category),
                            modifier = Modifier.size(28.dp),
                        )
                    }
                    Spacer(Modifier.width(12.dp))
                    Column(modifier = Modifier.weight(1f)) {
                        Text(task.name, color = pal.text, fontSize = 16.sp, fontWeight = FontWeight.Bold, maxLines = 3, overflow = TextOverflow.Ellipsis)
                        Text(
                            if (UiPrefs.hideSource) "${stateLabel(task)} · ${task.category}"
                            else "${stateLabel(task)} · ${task.category} · ${if (task.kind == "torrent") "BT/磁力" else "HTTP"}",
                            color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 3.dp),
                        )
                    }
                }
                Spacer(Modifier.height(18.dp))
                Row(verticalAlignment = Alignment.Bottom) {
                    Text(
                        "${(task.progress * 100).toInt()}",
                        color = pal.text, fontSize = 44.sp, fontWeight = FontWeight.Bold,
                    )
                    Text("%", color = pal.sub, fontSize = 18.sp, modifier = Modifier.padding(bottom = 8.dp))
                    Spacer(Modifier.weight(1f))
                    Text(
                        if (task.total > 0) "${fmtSize(task.downloaded)} / ${fmtSize(task.total)}" else fmtSize(task.downloaded),
                        color = pal.sub, fontSize = 13.sp, modifier = Modifier.padding(bottom = 10.dp),
                    )
                }
                Box(
                    modifier = Modifier.fillMaxWidth().height(8.dp).clip(RoundedCornerShape(4.dp)).background(pal.chipBg),
                ) {
                    Box(
                        modifier = Modifier.fillMaxWidth(max(task.progress, 0.02f)).height(8.dp)
                            .clip(RoundedCornerShape(4.dp)).background(gradientOf(pal.primary)),
                    )
                }
                val shownDetailError = task.error?.takeUnless {
                    task.state == "downloading" && task.speed > 0 && it.contains("正在自动重试")
                }
                if (!shownDetailError.isNullOrEmpty()) {
                    Text(shownDetailError, color = Color(0xFFEF4444), fontSize = 13.sp, modifier = Modifier.padding(top = 12.dp))
                } else if (!task.notice.isNullOrEmpty()) {
                    Text(task.notice, color = pal.sub, fontSize = 13.sp, modifier = Modifier.padding(top = 12.dp))
                }
                Spacer(Modifier.height(18.dp))
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    DetailButton(pal, if (task.state == "done") BdIcons.File else BdIcons.Pause,
                        when (task.state) {
                            "done" -> "打开文件"
                            "paused", "error" -> "继续"
                            else -> "暂停"
                        }, Modifier.weight(1f)) {
                        when (task.state) {
                            "done" -> openTaskFile(context, task)
                            "paused", "error" -> onAction("resume")
                            else -> onAction("pause")
                        }
                    }
                    DetailButton(pal, BdIcons.Folder, "文件夹", Modifier.weight(1f)) {
                        openTaskFolder(context, task)
                    }
                    DetailButton(pal, BdIcons.Share, "分享", Modifier.weight(1f)) {
                        shareTaskFile(context, task)
                    }
                    DetailButton(pal, BdIcons.Delete, "删除", Modifier.weight(1f), danger = true) {
                        confirmDelete = true
                    }
                }
            }
        }

        // 常规 / 速度 / 高级
        Surface(shape = RoundedCornerShape(22.dp), color = pal.chipBg, modifier = Modifier.fillMaxWidth()) {
            Row(modifier = Modifier.padding(5.dp)) {
                listOf("常规", "速度", "高级").forEachIndexed { i, label ->
                    Box(
                        modifier = Modifier.weight(1f).clip(RoundedCornerShape(17.dp))
                            .background(if (tab == i) pal.card else Color.Transparent)
                            .clickable { tab = i }
                            .padding(vertical = 10.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(label, color = if (tab == i) pal.text else pal.sub, fontSize = 14.sp,
                            fontWeight = if (tab == i) FontWeight.Bold else FontWeight.Normal)
                    }
                }
            }
        }

        Surface(shape = RoundedCornerShape(28.dp), color = pal.card, modifier = Modifier.fillMaxWidth()) {
            Column(modifier = Modifier.padding(20.dp)) {
                when (tab) {
                    0 -> {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            // 来源构成圆环
                            Box(contentAlignment = Alignment.Center) {
                                Canvas(modifier = Modifier.size(110.dp)) {
                                    drawArc(
                                        color = Color(0xFFE5E7EB), startAngle = -90f, sweepAngle = 360f,
                                        useCenter = false, style = Stroke(width = 16f, cap = StrokeCap.Round),
                                    )
                                    drawArc(
                                        color = pal.primary, startAngle = -90f,
                                        sweepAngle = 360f * task.progress,
                                        useCenter = false, style = Stroke(width = 16f, cap = StrokeCap.Round),
                                    )
                                }
                                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                                    Text("${(task.progress * 100).toInt()}%", color = pal.text, fontWeight = FontWeight.Bold, fontSize = 18.sp)
                                    Text("已下载", color = pal.sub, fontSize = 11.sp)
                                }
                            }
                            Spacer(Modifier.width(20.dp))
                            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                                InfoLine(pal, "状态", stateLabel(task))
                                InfoLine(pal, "已下载", fmtSize(task.downloaded))
                                InfoLine(pal, "总大小", if (task.total > 0) fmtSize(task.total) else "探测中…")
                                if (task.kind == "http") InfoLine(pal, "分段数", "${task.segments}")
                                if (task.kind == "torrent") InfoLine(pal, "已上传", fmtSize(task.uploaded))
                            }
                        }
                        if (task.segDetail.isNotEmpty() && task.total > 0) {
                            Spacer(Modifier.height(18.dp))
                            Text("分段进度", color = pal.text, fontWeight = FontWeight.SemiBold, fontSize = 14.sp)
                            Spacer(Modifier.height(8.dp))
                            // 分段可视化：整条按字节位置切分，下完的部分变蓝
                            Box(
                                modifier = Modifier.fillMaxWidth().height(14.dp)
                                    .clip(RoundedCornerShape(7.dp)).background(pal.chipBg),
                            ) {
                                Canvas(modifier = Modifier.fillMaxSize()) {
                                    val w = size.width
                                    val h = size.height
                                    for (seg in task.segDetail) {
                                        val x0 = w * (seg.start.toFloat() / task.total)
                                        val x1 = w * ((seg.start + seg.done).toFloat() / task.total)
                                        if (x1 > x0) {
                                            drawRect(
                                                color = if (seg.active) Color(0xFF2563EB) else Color(0xFF93C5FD),
                                                topLeft = Offset(x0, 0f),
                                                size = androidx.compose.ui.geometry.Size(max(x1 - x0, 1f), h),
                                            )
                                        }
                                    }
                                }
                            }
                            Text(
                                "深蓝是正在下的段，浅蓝是下完的段。段会边下边自动切细，哪慢补哪。",
                                color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 8.dp),
                            )
                        }
                    }
                    1 -> {
                        val peak = history.maxOrNull() ?: 0.0
                        val avg = if (history.isNotEmpty()) history.average() else 0.0
                        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                            StatBox(pal, "当前", fmtSpeed(task.speed), Modifier.weight(1f))
                            StatBox(pal, "平均", fmtSpeed(avg), Modifier.weight(1f))
                        }
                        Spacer(Modifier.height(10.dp))
                        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                            StatBox(pal, "峰值", fmtSpeed(peak), Modifier.weight(1f))
                            StatBox(pal, "用时", fmtEta(elapsedSec), Modifier.weight(1f))
                        }
                        Spacer(Modifier.height(18.dp))
                        Text("速度曲线", color = pal.text, fontWeight = FontWeight.SemiBold, fontSize = 14.sp)
                        Spacer(Modifier.height(8.dp))
                        Canvas(
                            modifier = Modifier.fillMaxWidth().height(120.dp)
                                .clip(RoundedCornerShape(16.dp)).background(pal.chipBg),
                        ) {
                            if (history.size >= 2 && peak > 0) {
                                val stepX = size.width / (history.size - 1)
                                val path = Path()
                                history.forEachIndexed { i, v ->
                                    val x = i * stepX
                                    val y = size.height - (v / peak).toFloat() * (size.height - 16f) - 8f
                                    if (i == 0) path.moveTo(x, y) else path.lineTo(x, y)
                                }
                                drawPath(path, color = pal.primary, style = Stroke(width = 3f, cap = StrokeCap.Round))
                            }
                        }
                        if (task.upSpeed > 0) {
                            Text("上传速度 ${fmtSpeed(task.upSpeed)}", color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 8.dp))
                        }
                    }
                    else -> {
                        InfoLine(pal, "任务 ID", "${task.id}")
                        InfoLine(pal, "协议", if (task.kind == "torrent") "BitTorrent / 磁力" else "HTTP / HTTPS")
                        InfoLine(pal, "分类", task.category)
                        InfoLine(pal, "大小", if (task.total > 0) fmtSize(task.total) else "探测中…")
                        if (!UiPrefs.hideSource) {
                            Spacer(Modifier.height(6.dp))
                            Text("来源地址", color = pal.sub, fontSize = 12.sp)
                            Text(task.url, color = pal.text, fontSize = 12.sp, modifier = Modifier.padding(top = 2.dp))
                        }
                        Spacer(Modifier.height(10.dp))
                        Text("保存位置", color = pal.sub, fontSize = 12.sp)
                        Text(task.path ?: "Download/LiubaiDownloads/${task.category}/", color = pal.text, fontSize = 12.sp, modifier = Modifier.padding(top = 2.dp))
                    }
                }
            }
        }
    }

    if (confirmDelete) {
        AlertDialog(
            onDismissRequest = { confirmDelete = false },
            containerColor = pal.card,
            title = { Text("删除任务", color = pal.text, fontWeight = FontWeight.Bold) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(task.name, color = pal.sub, fontSize = 13.sp, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    TextButton(onClick = { confirmDelete = false; onDelete(false) }) {
                        Text("只删任务记录（文件保留）")
                    }
                    TextButton(onClick = { confirmDelete = false; onDelete(true) }) {
                        Text("删除任务和文件", color = Color(0xFFEF4444))
                    }
                }
            },
            confirmButton = {},
            dismissButton = {
                TextButton(onClick = { confirmDelete = false }) { Text("取消") }
            },
        )
    }
}
@Composable
fun DetailButton(pal: Pal, icon: ImageVector, label: String, modifier: Modifier, danger: Boolean = false, onClick: () -> Unit) {
    val tint = if (danger) Color(0xFFEF4444) else pal.primary
    Column(
        modifier = modifier.clip(RoundedCornerShape(18.dp)).background(pal.chipBg)
            .clickable { onClick() }.padding(vertical = 12.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(icon, contentDescription = label, tint = tint, modifier = Modifier.size(22.dp))
        Text(label, color = if (danger) tint else pal.text, fontSize = 12.sp, modifier = Modifier.padding(top = 4.dp))
    }
}

@Composable
fun InfoLine(pal: Pal, label: String, value: String) {
    Row {
        Text(label, color = pal.sub, fontSize = 13.sp, modifier = Modifier.width(64.dp))
        Text(value, color = pal.text, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
    }
}

@Composable
fun StatBox(pal: Pal, label: String, value: String, modifier: Modifier) {
    Column(
        modifier = modifier.clip(RoundedCornerShape(18.dp)).background(pal.chipBg).padding(14.dp),
    ) {
        Text(label, color = pal.sub, fontSize = 12.sp)
        Text(value, color = pal.text, fontSize = 17.sp, fontWeight = FontWeight.Bold, modifier = Modifier.padding(top = 3.dp))
    }
}

