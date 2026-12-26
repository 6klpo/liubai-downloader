package com.liubai.downloader

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.pm.PackageManager
import android.os.Build
import android.os.Environment
import android.webkit.MimeTypeMap
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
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
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.app.NotificationCompat
import androidx.core.content.FileProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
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

fun palette(dark: Boolean, accent: Int = 0): Pal {
    val primary = AccentColors.getOrElse(accent) { AccentColors[0] }.second
    return if (dark) {
        Pal(
            bg = Color(0xFF0D1019), card = Color(0xFF171B26), text = Color(0xFFE5E7EB),
            sub = Color(0xFF9CA3AF), line = Color(0xFF232839), chipBg = Color(0xFF1E2433),
            primary = primary,
        )
    } else {
        Pal(
            bg = Color(0xFFF3F4F6), card = Color(0xFFFFFFFF), text = Color(0xFF111827),
            sub = Color(0xFF6B7280), line = Color(0xFFE5E7EB), chipBg = Color(0xFFEEF1F6),
            primary = primary,
        )
    }
}

fun gradientOf(primary: Color): Brush =
    Brush.horizontalGradient(listOf(primary.copy(alpha = 0.85f), primary))

// ---------- 格式化 ----------
fun fmtSize(bytes: Long): String {
    if (bytes <= 0) return "0 B"
    val units = arrayOf("B", "KB", "MB", "GB", "TB")
    var v = bytes.toDouble()
    var i = 0
    while (v >= 1024 && i < units.lastIndex) {
        v /= 1024
        i++
    }
    return if (i == 0) "$bytes B" else String.format("%.2f %s", v, units[i])
}

fun fmtSpeed(bps: Double): String = fmtSize(bps.toLong()) + "/s"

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
    var stateFilter by remember { mutableStateOf("全部") }
    var categoryFilter by remember { mutableStateOf("全部") }

    val speedHistory = remember { mutableStateMapOf<Long, List<Double>>() }
    val prevStates = remember { mutableStateMapOf<Long, String>() }
    val firstSeen = remember { mutableStateMapOf<Long, Long>() }

    fun refresh() {
        scope.launch {
            val t = withContext(Dispatchers.IO) { CoreApi.fetchTasks() }
            if (t != null) {
                coreReady = true
                // 下载完成通知（只通知本次运行中刚下完的，历史已完成不重复弹）
                for (task in t) {
                    val prev = prevStates[task.id]
                    if (prev != null && prev != "done" && task.state == "done" && settings.notifyOnComplete) {
                        notifyComplete(context, task)
                    }
                    prevStates[task.id] = task.state
                }
                tasks = t
                val now = System.currentTimeMillis()
                for (task in t) {
                    if (firstSeen[task.id] == null) firstSeen[task.id] = now
                    val hist = (speedHistory[task.id] ?: emptyList()) + task.speed
                    speedHistory[task.id] = hist.takeLast(60)
                }
            }
            val cs = withContext(Dispatchers.IO) { CoreApi.clipboardState() }
            pendingClip = cs.pending?.takeIf { CoreApi.isValidLink(it) && it !in dismissedClips }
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
                            elapsedSec = ((System.currentTimeMillis() - (firstSeen[detailTask.id] ?: System.currentTimeMillis())) / 1000),
                            onBack = { detailId = null },
                            onAction = { a -> act { CoreApi.taskAction(detailTask.id, a) } },
                            onDelete = {
                                act { CoreApi.taskAction(detailTask.id, "delete") }
                                detailId = null
                            },
                        )
                        tab == 1 -> SettingsScreen(
                            pal = pal,
                            dark = dark,
                            themeMode = themeMode,
                            accent = accent,
                            settings = settings,
                            page = settingsPage,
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
                            coreReady = coreReady,
                            stateFilter = stateFilter,
                            onStateFilter = { stateFilter = it },
                            categoryFilter = categoryFilter,
                            onCategoryFilter = { categoryFilter = it },
                            onDarkToggle = { onDarkChange(!dark) },
                            onOpenTask = { detailId = it },
                            onTaskAction = { id, a -> act { CoreApi.taskAction(id, a) } },
                            onPauseAll = {
                                act {
                                    tasks.filter { it.state == "downloading" || it.state == "probing" || it.state == "queued" }
                                        .forEach { CoreApi.taskAction(it.id, "pause") }
                                }
                            },
                            onResumeAll = {
                                act {
                                    tasks.filter { it.state == "paused" || it.state == "error" }
                                        .forEach { CoreApi.taskAction(it.id, "resume") }
                                }
                            },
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
                                tab = 0; detailId = null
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
                onAdd = { link ->
                    showAdd = false
                    tab = 0
                    scope.launch {
                        val err = withContext(Dispatchers.IO) { CoreApi.add(link) }
                        Toast.makeText(context, err ?: "已开始下载", if (err == null) Toast.LENGTH_SHORT else Toast.LENGTH_LONG).show()
                        refresh()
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

@Composable
fun AddDialog(pal: Pal, onDismiss: () -> Unit, onAdd: (String) -> Unit) {
    val context = LocalContext.current
    var text by remember { mutableStateOf("") }
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = pal.card,
        title = { Text("新建下载", color = pal.text, fontWeight = FontWeight.Bold) },
        text = {
            Column {
                OutlinedTextField(
                    value = text,
                    onValueChange = { text = it },
                    placeholder = { Text("粘贴直链或磁力链接", color = pal.sub) },
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(16.dp),
                    minLines = 2,
                )
                TextButton(onClick = {
                    val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                    val clipText = cm.primaryClip?.takeIf { it.itemCount > 0 }
                        ?.getItemAt(0)?.coerceToText(context)?.toString()?.trim()
                    if (!clipText.isNullOrEmpty()) text = clipText
                }) { Text("从剪贴板粘贴") }
                Text("点开始立刻下，文件信息边下边补全。", color = pal.sub, fontSize = 12.sp)
            }
        },
        confirmButton = {
            Button(
                onClick = {
                    val link = text.trim()
                    if (CoreApi.isValidLink(link)) onAdd(link)
                    else Toast.makeText(context, "这不是有效的下载链接，没有创建任务。", Toast.LENGTH_LONG).show()
                },
                shape = RoundedCornerShape(14.dp),
            ) { Text("开始下载") }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) { Text("取消") }
        },
    )
}

// ---------- 下载页 ----------
@Composable
fun DownloadScreen(
    pal: Pal,
    dark: Boolean,
    tasks: List<CoreApi.Task>,
    coreReady: Boolean,
    stateFilter: String,
    onStateFilter: (String) -> Unit,
    categoryFilter: String,
    onCategoryFilter: (String) -> Unit,
    onDarkToggle: () -> Unit,
    onOpenTask: (Long) -> Unit,
    onTaskAction: (Long, String) -> Unit,
    onPauseAll: () -> Unit,
    onResumeAll: () -> Unit,
) {
    val totalSpeed = tasks.sumOf { it.speed }
    val totalUp = tasks.sumOf { it.upSpeed }
    val active = tasks.count { it.state == "downloading" || it.state == "probing" }
    val eta = tasks.filter { it.eta > 0 }.minOfOrNull { it.eta } ?: 0

    val stateTabs = listOf("全部", "下载中", "已完成", "做种中", "失败", "已暂停")
    fun countFor(tab: String): Int = when (tab) {
        "全部" -> tasks.size
        "下载中" -> tasks.count { it.state == "downloading" || it.state == "probing" || it.state == "queued" }
        "已完成" -> tasks.count { it.state == "done" && !it.seeding }
        "做种中" -> tasks.count { it.seeding }
        "失败" -> tasks.count { it.state == "error" }
        "已暂停" -> tasks.count { it.state == "paused" }
        else -> 0
    }
    val categories = listOf("全部") + tasks.map { it.category }.distinct()
    val shown = tasks.filter { t ->
        val stateOk = when (stateFilter) {
            "全部" -> true
            "下载中" -> t.state == "downloading" || t.state == "probing" || t.state == "queued"
            "已完成" -> t.state == "done" && !t.seeding
            "做种中" -> t.seeding
            "失败" -> t.state == "error"
            "已暂停" -> t.state == "paused"
            else -> true
        }
        val catOk = categoryFilter == "全部" || t.category == categoryFilter
        stateOk && catOk
    }

    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 12.dp, bottom = 16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("下载", color = pal.text, fontSize = 34.sp, fontWeight = FontWeight.Bold, modifier = Modifier.weight(1f))
                Surface(
                    shape = CircleShape, color = pal.card,
                    modifier = Modifier.size(44.dp).shadow(4.dp, CircleShape),
                ) {
                    IconButton(onClick = onDarkToggle) {
                        Icon(
                            if (dark) BdIcons.Sun else BdIcons.Moon,
                            contentDescription = "切换深色模式",
                            tint = Color(0xFFF59E0B),
                        )
                    }
                }
            }
        }
        item {
            // 实时吞吐大卡
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .shadow(8.dp, RoundedCornerShape(28.dp))
                    .clip(RoundedCornerShape(28.dp))
                    .background(gradientOf(pal.primary))
                    .padding(20.dp),
            ) {
                Column {
                    Text("实时吞吐", color = Color.White.copy(alpha = 0.85f), fontSize = 13.sp)
                    Row(verticalAlignment = Alignment.Bottom) {
                        val parts = fmtSpeed(totalSpeed).split(" ")
                        Text(parts[0], color = Color.White, fontSize = 44.sp, fontWeight = FontWeight.Bold)
                        Spacer(Modifier.width(6.dp))
                        Text(parts.getOrElse(1) { "B/s" }, color = Color.White.copy(alpha = 0.9f), fontSize = 18.sp, modifier = Modifier.padding(bottom = 8.dp))
                    }
                    Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(top = 6.dp)) {
                        Text("↑ 上传 ${fmtSpeed(totalUp)}", color = Color.White.copy(alpha = 0.9f), fontSize = 13.sp)
                        Spacer(Modifier.width(16.dp))
                        Text("活跃 $active", color = Color.White.copy(alpha = 0.9f), fontSize = 13.sp)
                        Spacer(Modifier.width(16.dp))
                        Text("剩余 ${fmtEta(eta)}", color = Color.White.copy(alpha = 0.9f), fontSize = 13.sp)
                        Spacer(Modifier.weight(1f))
                        val anyActive = active > 0
                        Surface(
                            shape = RoundedCornerShape(20.dp),
                            color = Color.White.copy(alpha = 0.22f),
                            modifier = Modifier.clickable { if (anyActive) onPauseAll() else onResumeAll() },
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Icon(
                                    if (anyActive) BdIcons.Pause else BdIcons.Play,
                                    contentDescription = null, tint = Color.White, modifier = Modifier.size(16.dp),
                                )
                                Spacer(Modifier.width(4.dp))
                                Text(if (anyActive) "全部暂停" else "全部恢复", color = Color.White, fontSize = 13.sp)
                            }
                        }
                    }
                }
            }
        }
        item {
            Row(
                modifier = Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                for (tabName in stateTabs) {
                    val selected = stateFilter == tabName
                    Surface(
                        shape = RoundedCornerShape(20.dp),
                        color = if (selected) pal.primary else pal.chipBg,
                        modifier = Modifier.clickable { onStateFilter(tabName) },
                    ) {
                        Text(
                            "$tabName ${countFor(tabName)}",
                            color = if (selected) Color.White else pal.sub,
                            fontSize = 13.sp,
                            fontWeight = if (selected) FontWeight.Bold else FontWeight.Normal,
                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp),
                        )
                    }
                }
            }
        }
        if (categories.size > 1) {
            item {
                Row(
                    modifier = Modifier.horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    for (cat in categories) {
                        val selected = categoryFilter == cat
                        Surface(
                            shape = RoundedCornerShape(16.dp),
                            color = if (selected) pal.primary.copy(alpha = 0.12f) else Color.Transparent,
                            modifier = Modifier
                                .clip(RoundedCornerShape(16.dp))
                                .background(if (selected) pal.primary.copy(alpha = 0.12f) else pal.chipBg)
                                .clickable { onCategoryFilter(cat) },
                        ) {
                            Text(
                                cat,
                                color = if (selected) pal.primary else pal.sub,
                                fontSize = 12.sp,
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                            )
                        }
                    }
                }
            }
        }
        if (shown.isEmpty()) {
            item {
                Surface(shape = RoundedCornerShape(28.dp), color = pal.card, modifier = Modifier.fillMaxWidth()) {
                    Column(
                        modifier = Modifier.padding(vertical = 44.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                    ) {
                        Text(
                            if (!coreReady) "正在启动下载核心…" else "这里还没有任务",
                            color = pal.sub, fontSize = 15.sp,
                        )
                        Text(
                            "点右下角 + 新建下载，或复制一个下载链接试试",
                            color = pal.sub, fontSize = 13.sp,
                            modifier = Modifier.padding(top = 6.dp),
                        )
                    }
                }
            }
        }
        items(shown, key = { it.id }) { task ->
            TaskRow(pal, task, onClick = { onOpenTask(task.id) }, onAction = { a -> onTaskAction(task.id, a) })
        }
    }
}

@Composable
fun TaskRow(pal: Pal, task: CoreApi.Task, onClick: () -> Unit, onAction: (String) -> Unit) {
    val context = LocalContext.current
    Surface(
        shape = RoundedCornerShape(24.dp), color = pal.card,
        modifier = Modifier.fillMaxWidth().clickable { onClick() },
    ) {
        Column(modifier = Modifier.padding(16.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Box(
                    modifier = Modifier
                        .size(46.dp)
                        .clip(RoundedCornerShape(14.dp))
                        .background(categoryColor(task.category).copy(alpha = 0.14f)),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        if (task.kind == "torrent") BdIcons.Magnet else BdIcons.File,
                        contentDescription = null,
                        tint = categoryColor(task.category),
                        modifier = Modifier.size(24.dp),
                    )
                }
                Spacer(Modifier.width(12.dp))
                Column(modifier = Modifier.weight(1f)) {
                    Text(task.name, color = pal.text, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    val sizeText = if (task.total > 0) "${fmtSize(task.downloaded)} / ${fmtSize(task.total)}" else fmtSize(task.downloaded)
                    Text(
                        "$sizeText · ${if (task.kind == "torrent") "BT/磁力" else "HTTP"} · ${task.category}",
                        color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 2.dp),
                    )
                }
                when {
                    task.state == "downloading" || task.state == "probing" || task.state == "queued" -> {
                        IconButton(onClick = { onAction("pause") }) {
                            Icon(BdIcons.Pause, contentDescription = "暂停", tint = pal.primary)
                        }
                        if (task.downloaded == 0L) {
                            IconButton(onClick = { onAction("delete") }) {
                                Icon(BdIcons.Delete, contentDescription = "删除任务", tint = Color(0xFFEF4444))
                            }
                        }
                    }
                    task.state == "paused" || task.state == "error" -> {
                        IconButton(onClick = { onAction("resume") }) {
                            Icon(BdIcons.Play, contentDescription = "继续", tint = pal.primary)
                        }
                        IconButton(onClick = { onAction("delete") }) {
                            Icon(BdIcons.Delete, contentDescription = "删除任务", tint = Color(0xFFEF4444))
                        }
                    }
                    task.state == "done" -> {
                        Surface(
                            shape = RoundedCornerShape(16.dp), color = pal.chipBg,
                            modifier = Modifier.clickable { openTaskFile(context, task) },
                        ) {
                            Text("打开", color = pal.text, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 14.dp, vertical = 7.dp))
                        }
                    }
                }
            }
            if (task.state == "downloading" || task.state == "probing" || task.state == "queued" || task.state == "paused") {
                Spacer(Modifier.height(12.dp))
                Box(
                    modifier = Modifier.fillMaxWidth().height(6.dp).clip(RoundedCornerShape(3.dp)).background(pal.chipBg),
                ) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth(max(task.progress, 0.02f))
                            .height(6.dp)
                            .clip(RoundedCornerShape(3.dp))
                            .background(gradientOf(pal.primary)),
                    )
                }
                Row(modifier = Modifier.padding(top = 8.dp)) {
                    Text(
                        "${stateLabel(task)} ${(task.progress * 100).toInt()}%",
                        color = pal.primary, fontSize = 12.sp, fontWeight = FontWeight.SemiBold,
                    )
                    Spacer(Modifier.weight(1f))
                    if (task.speed > 0) {
                        Text("${fmtSpeed(task.speed)} · 剩余 ${fmtEta(task.eta)}", color = pal.sub, fontSize = 12.sp)
                    }
                }
            }
            val shownError = task.error?.takeUnless {
                task.state == "downloading" && task.speed > 0 && it.contains("正在自动重试")
            }
            if (!shownError.isNullOrEmpty()) {
                Text(shownError, color = Color(0xFFEF4444), fontSize = 12.sp, modifier = Modifier.padding(top = 8.dp))
            } else if (!task.notice.isNullOrEmpty() && task.state != "done") {
                Text(task.notice, color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 8.dp))
            }
        }
    }
}

fun openTaskFile(context: Context, task: CoreApi.Task) {
    val path = task.path
    if (path.isNullOrEmpty() || path == "null") {
        Toast.makeText(context, "还没拿到文件路径，文件在 Download/LiubaiDownloads 里找。", Toast.LENGTH_LONG).show()
        return
    }
    val file = File(path)
    if (!file.exists()) {
        Toast.makeText(context, "文件不在了，可能被移动或删了。原路径：$path", Toast.LENGTH_LONG).show()
        return
    }
    try {
        val uri = FileProvider.getUriForFile(context, "com.liubai.downloader.fileprovider", file)
        val ext = file.extension.lowercase()
        val mime = when (ext) {
            "apk" -> "application/vnd.android.package-archive"
            else -> MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext) ?: "*/*"
        }
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, mime)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        // 用选择器，卓易通里没有默认应用时也能挑；真没有应用会抛异常走提示
        context.startActivity(Intent.createChooser(intent, "打开文件").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    } catch (e: Exception) {
        Toast.makeText(context, "打不开：没有能打开 .${
            file.extension
        } 的应用。文件在：$path", Toast.LENGTH_LONG).show()
    }
}

/** 打开文件所在文件夹：依次试系统文件管理器定位、目录 Uri，都不行就把路径说清。 */
fun openTaskFolder(context: Context, task: CoreApi.Task) {
    val path = task.path
    val dir = if (!path.isNullOrEmpty() && path != "null") File(path).parentFile else null
    if (dir == null || !dir.exists()) {
        Toast.makeText(context, "文件夹还没建好或不在了，下载目录是 Download/LiubaiDownloads。", Toast.LENGTH_LONG).show()
        return
    }
    // 1) 系统文档界面定位到该目录（Download 下的相对路径）
    try {
        val rel = dir.absolutePath.substringAfter("/Download/", "")
        if (rel.isNotEmpty()) {
            val docId = "primary:Download/$rel"
            val uri = android.provider.DocumentsContract.buildDocumentUri(
                "com.android.externalstorage.documents", docId,
            )
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "vnd.android.document/directory")
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            context.startActivity(intent)
            return
        }
    } catch (e: Exception) {
        // 落到下一种方式
    }
    // 2) FileProvider 目录 Uri
    try {
        val uri = FileProvider.getUriForFile(context, "com.liubai.downloader.fileprovider", dir)
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, "resource/folder")
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        context.startActivity(Intent.createChooser(intent, "打开文件夹").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        return
    } catch (e: Exception) {
        // 落到提示
    }
    Toast.makeText(context, "这个环境打不开文件夹（卓易通可能没文件管理器），路径是：${dir.absolutePath}", Toast.LENGTH_LONG).show()
}

fun shareTaskFile(context: Context, task: CoreApi.Task) {
    val path = task.path
    if (path.isNullOrEmpty() || !File(path).exists()) {
        Toast.makeText(context, "文件还没下好或不在了", Toast.LENGTH_SHORT).show()
        return
    }
    try {
        val uri = FileProvider.getUriForFile(context, "com.liubai.downloader.fileprovider", File(path))
        val intent = Intent(Intent.ACTION_SEND).apply {
            type = "*/*"
            putExtra(Intent.EXTRA_STREAM, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        context.startActivity(Intent.createChooser(intent, "分享文件"))
    } catch (e: Exception) {
        Toast.makeText(context, "分享失败", Toast.LENGTH_SHORT).show()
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
    onDelete: () -> Unit,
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
                            "${stateLabel(task)} · ${task.category} · ${if (task.kind == "torrent") "BT/磁力" else "HTTP"}",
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
                        Spacer(Modifier.height(6.dp))
                        Text("来源地址", color = pal.sub, fontSize = 12.sp)
                        Text(task.url, color = pal.text, fontSize = 12.sp, modifier = Modifier.padding(top = 2.dp))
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
                Text(
                    if (task.state == "done") "只删任务记录，下载好的文件保留。" else "没下完的文件也会一起删掉。",
                    color = pal.sub,
                )
            },
            confirmButton = {
                Button(
                    onClick = { confirmDelete = false; onDelete() },
                    colors = ButtonDefaults.buttonColors(containerColor = Color(0xFFEF4444)),
                    shape = RoundedCornerShape(14.dp),
                ) { Text("删除") }
            },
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

// ---------- 设置页 ----------
data class SettingItem(
    val page: String,
    val group: String,
    val title: String,
    val subtitle: String,
    val icon: ImageVector,
)

@Composable
fun SettingsScreen(
    pal: Pal,
    dark: Boolean,
    themeMode: Int,
    accent: Int,
    settings: CoreApi.Settings,
    page: String?,
    onPage: (String?) -> Unit,
    onThemeModeChange: (Int) -> Unit,
    onAccentChange: (Int) -> Unit,
    onDarkChange: (Boolean) -> Unit,
    onSettingsChange: (CoreApi.Settings) -> Unit,
) {
    if (page != null) {
        BackHandler { onPage(null) }
        SettingsSubPage(pal, dark, themeMode, accent, settings, page, onBack = { onPage(null) },
            onThemeModeChange, onAccentChange, onSettingsChange)
        return
    }
    var query by remember { mutableStateOf("") }
    val themeLabel = when (themeMode) { 0 -> "跟随系统"; 2 -> "深色模式"; else -> "浅色模式" }
    val accentLabel = AccentColors.getOrElse(accent) { AccentColors[0] }.first
    val items = listOf(
        SettingItem("appearance", "通用", "外观", "$themeLabel · 主题色$accentLabel", BdIcons.Moon),
        SettingItem("clipboard", "通用", "剪贴板识别", if (settings.clipboardWatch) "复制链接自动提示添加" else "已关闭", BdIcons.Check),
        SettingItem("notify", "通用", "通知", if (settings.notifyOnComplete) "下载完成时通知" else "已关闭", BdIcons.Check),
        SettingItem("download", "下载", "下载设置",
            "线程 ${settings.threads} · 同时 ${settings.maxConcurrent} 个" +
                if (settings.speedLimitKbps > 0) " · 限速 ${settings.speedLimitKbps} KB/s" else " · 不限速",
            BdIcons.Download),
        SettingItem("classify", "下载", "分类与识别", if (settings.classify) "按类型自动分文件夹" else "全部放一个文件夹", BdIcons.Folder),
        SettingItem("storage", "下载", "存储", settings.downloadDir.ifEmpty { "Download/LiubaiDownloads" }, BdIcons.File),
        SettingItem("network", "网络", "网络与代理",
            if (settings.proxyUrl.isEmpty()) "直连（跟随系统）· 超时 ${settings.connectTimeoutSecs} 秒 · 重试 ${settings.retryCount} 次"
            else "代理 ${settings.proxyUrl} · 超时 ${settings.connectTimeoutSecs} 秒",
            BdIcons.Search),
        SettingItem("torrent", "BitTorrent", "种子与磁力", "DHT / HTTP tracker，下完自动做种", BdIcons.Magnet),
        SettingItem("about", "关于", "关于 BlankDown", "版本 0.2.2 · AGPL-3.0", BdIcons.Search),
    ).filter {
        query.isBlank() || it.title.contains(query) || it.subtitle.contains(query) || it.group.contains(query)
    }

    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 12.dp, bottom = 16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item { Text("设置", color = pal.text, fontSize = 34.sp, fontWeight = FontWeight.Bold) }
        item {
            OutlinedTextField(
                value = query,
                onValueChange = { query = it },
                placeholder = { Text("搜索设置", color = pal.sub) },
                leadingIcon = { Icon(BdIcons.Search, contentDescription = null, tint = pal.sub) },
                singleLine = true,
                shape = RoundedCornerShape(20.dp),
                modifier = Modifier.fillMaxWidth(),
            )
        }
        val groups = items.groupBy { it.group }
        for ((group, groupItems) in groups) {
            item {
                Text(group, color = pal.sub, fontSize = 13.sp, fontWeight = FontWeight.SemiBold,
                    modifier = Modifier.padding(start = 6.dp, top = 4.dp))
            }
            item {
                Surface(shape = RoundedCornerShape(26.dp), color = pal.card, modifier = Modifier.fillMaxWidth()) {
                    Column {
                        groupItems.forEachIndexed { i, item ->
                            Row(
                                modifier = Modifier.fillMaxWidth().clickable { onPage(item.page) }
                                    .padding(horizontal = 16.dp, vertical = 14.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Box(
                                    modifier = Modifier.size(42.dp).clip(RoundedCornerShape(13.dp))
                                        .background(pal.primary.copy(alpha = 0.12f)),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Icon(item.icon, contentDescription = null, tint = pal.primary, modifier = Modifier.size(22.dp))
                                }
                                Spacer(Modifier.width(12.dp))
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(item.title, color = pal.text, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                                    Text(item.subtitle, color = pal.sub, fontSize = 12.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                }
                                Icon(BdIcons.Back, contentDescription = null, tint = pal.sub,
                                    modifier = Modifier.size(20.dp).graphicsLayer(rotationZ = 180f))
                            }
                            if (i < groupItems.lastIndex) {
                                Box(modifier = Modifier.fillMaxWidth().padding(start = 70.dp).height(1.dp).background(pal.line))
                            }
                        }
                    }
                }
            }
        }
        if (items.isEmpty()) {
            item { Text("没有找到这个设置", color = pal.sub, modifier = Modifier.padding(8.dp)) }
        }
    }
}

@Composable
fun SettingsSubPage(
    pal: Pal,
    dark: Boolean,
    themeMode: Int,
    accent: Int,
    settings: CoreApi.Settings,
    page: String,
    onBack: () -> Unit,
    onThemeModeChange: (Int) -> Unit,
    onAccentChange: (Int) -> Unit,
    onSettingsChange: (CoreApi.Settings) -> Unit,
) {
    val context = LocalContext.current
    val title = when (page) {
        "appearance" -> "外观"
        "clipboard" -> "剪贴板识别"
        "notify" -> "通知"
        "download" -> "下载设置"
        "classify" -> "分类与识别"
        "storage" -> "存储"
        "network" -> "网络与代理"
        "torrent" -> "种子与磁力"
        else -> "关于 BlankDown"
    }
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
            Text(title, color = pal.text, fontSize = 24.sp, fontWeight = FontWeight.Bold)
        }
        Surface(shape = RoundedCornerShape(26.dp), color = pal.card, modifier = Modifier.fillMaxWidth()) {
            Column(modifier = Modifier.padding(20.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
                when (page) {
                    "appearance" -> {
                        Text("主题模式", color = pal.text, fontWeight = FontWeight.SemiBold)
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            listOf(0 to "跟随系统", 1 to "浅色", 2 to "深色").forEach { (mode, label) ->
                                val selected = themeMode == mode
                                Surface(
                                    shape = RoundedCornerShape(16.dp),
                                    color = if (selected) pal.primary else pal.chipBg,
                                    modifier = Modifier.clickable { onThemeModeChange(mode) },
                                ) {
                                    Text(label, color = if (selected) Color.White else pal.sub, fontSize = 13.sp,
                                        fontWeight = if (selected) FontWeight.Bold else FontWeight.Normal,
                                        modifier = Modifier.padding(horizontal = 16.dp, vertical = 9.dp))
                                }
                            }
                        }
                        Text("主题色", color = pal.text, fontWeight = FontWeight.SemiBold)
                        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                            AccentColors.forEachIndexed { i, (label, color) ->
                                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                                    Box(
                                        modifier = Modifier.size(44.dp).clip(CircleShape).background(color)
                                            .clickable { onAccentChange(i) },
                                        contentAlignment = Alignment.Center,
                                    ) {
                                        if (accent == i) {
                                            Icon(BdIcons.Check, contentDescription = label, tint = Color.White,
                                                modifier = Modifier.size(22.dp))
                                        }
                                    }
                                    Text(label, color = pal.sub, fontSize = 11.sp, modifier = Modifier.padding(top = 4.dp))
                                }
                            }
                        }
                        Text("状态栏和导航栏会跟界面背景同色。", color = pal.sub, fontSize = 13.sp)
                    }
                    "clipboard" -> {
                        SwitchRow(pal, "剪贴板识别链接", "复制下载链接后提示添加，只看像链接的内容", settings.clipboardWatch) {
                            onSettingsChange(settings.copy(clipboardWatch = it))
                        }
                    }
                    "notify" -> {
                        SwitchRow(pal, "下载完成通知", "任务下完时发一条系统通知", settings.notifyOnComplete) {
                            onSettingsChange(settings.copy(notifyOnComplete = it))
                        }
                        Text("第一次打开应用时会请求通知权限；如果拒绝了，去系统设置里给 BlankDown 打开通知。", color = pal.sub, fontSize = 13.sp)
                    }
                    "download" -> {
                        Text("并发线程：${settings.threads}", color = pal.text, fontWeight = FontWeight.SemiBold)
                        Slider(
                            value = settings.threads.toFloat(),
                            onValueChange = { onSettingsChange(settings.copy(threads = it.toInt().coerceIn(1, 32))) },
                            valueRange = 1f..32f, steps = 30,
                        )
                        Text("段数不用调：小文件少分段，大文件边下边自动切细，哪段慢补哪段。服务器只支持单段时会明说。", color = pal.sub, fontSize = 13.sp)
                        Text("同时下载任务：${settings.maxConcurrent} 个", color = pal.text, fontWeight = FontWeight.SemiBold)
                        Slider(
                            value = settings.maxConcurrent.toFloat(),
                            onValueChange = { onSettingsChange(settings.copy(maxConcurrent = it.toInt().coerceIn(1, 10))) },
                            valueRange = 1f..10f, steps = 8,
                        )
                        Text("超出的任务排队等待，前面的下完自动接上。", color = pal.sub, fontSize = 13.sp)
                        Text(
                            if (settings.speedLimitKbps == 0L) "全局限速：不限速"
                            else "全局限速：${settings.speedLimitKbps} KB/s",
                            color = pal.text, fontWeight = FontWeight.SemiBold,
                        )
                        val speedOptions = listOf(0L, 256L, 512L, 1024L, 2048L, 5120L, 10240L)
                        val speedIndex = speedOptions.indexOf(settings.speedLimitKbps).coerceAtLeast(0)
                        Slider(
                            value = speedIndex.toFloat(),
                            onValueChange = {
                                onSettingsChange(settings.copy(speedLimitKbps = speedOptions[it.toInt().coerceIn(0, speedOptions.lastIndex)]))
                            },
                            valueRange = 0f..speedOptions.lastIndex.toFloat(),
                            steps = speedOptions.size - 2,
                        )
                        Text("限速对所有直链任务合计生效，滑到最左是不限速。", color = pal.sub, fontSize = 13.sp)
                        Text("点下载立刻开下，文件大小、分类这些信息在下载同时慢慢补全，不用等探测。", color = pal.sub, fontSize = 13.sp)
                    }
                    "classify" -> {
                        SwitchRow(pal, "自动分类", "视频/音频/图片/文档/压缩包/程序分文件夹放", settings.classify) {
                            onSettingsChange(settings.copy(classify = it))
                        }
                        SwitchRow(pal, "剪贴板识别链接", "复制下载链接后提示添加", settings.clipboardWatch) {
                            onSettingsChange(settings.copy(clipboardWatch = it))
                        }
                    }
                    "storage" -> {
                        Text("保存目录", color = pal.sub, fontSize = 12.sp)
                        Text(settings.downloadDir.ifEmpty { "Download/LiubaiDownloads" }, color = pal.text, fontSize = 14.sp)
                        val downloadRoot = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS).absolutePath
                        val presets = listOf(
                            "Download/LiubaiDownloads" to "$downloadRoot/LiubaiDownloads",
                            "Download/BlankDown" to "$downloadRoot/BlankDown",
                            "Download 根目录" to downloadRoot,
                        )
                        presets.forEach { (label, path) ->
                            val selected = settings.downloadDir == path
                            Surface(
                                shape = RoundedCornerShape(16.dp),
                                color = if (selected) pal.primary.copy(alpha = 0.12f) else pal.chipBg,
                                modifier = Modifier.fillMaxWidth().clickable {
                                    onSettingsChange(settings.copy(downloadDir = path))
                                },
                            ) {
                                Row(modifier = Modifier.padding(14.dp), verticalAlignment = Alignment.CenterVertically) {
                                    Column(modifier = Modifier.weight(1f)) {
                                        Text(label, color = pal.text, fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
                                        Text(path, color = pal.sub, fontSize = 11.sp)
                                    }
                                    if (selected) Icon(BdIcons.Check, contentDescription = null, tint = pal.primary)
                                }
                            }
                        }
                        Text("新任务下到新目录，老任务文件不搬家。开启自动分类时文件进类型子文件夹。", color = pal.sub, fontSize = 13.sp)
                    }
                    "network" -> {
                        var proxyText by remember(settings.proxyUrl) { mutableStateOf(settings.proxyUrl) }
                        Text("代理服务器", color = pal.text, fontWeight = FontWeight.SemiBold)
                        OutlinedTextField(
                            value = proxyText,
                            onValueChange = { proxyText = it },
                            placeholder = { Text("留空跟随系统，如 http://127.0.0.1:7890", color = pal.sub, fontSize = 13.sp) },
                            singleLine = true,
                            shape = RoundedCornerShape(16.dp),
                            modifier = Modifier.fillMaxWidth(),
                        )
                        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                            Button(
                                onClick = { onSettingsChange(settings.copy(proxyUrl = proxyText.trim())) },
                                shape = RoundedCornerShape(14.dp),
                            ) { Text("保存代理") }
                            TextButton(onClick = {
                                proxyText = ""
                                onSettingsChange(settings.copy(proxyUrl = ""))
                            }) { Text("清除") }
                        }
                        Text("支持 http:// 和 socks5:// 代理，只影响直链下载。留空时跟随系统（魔法软件开的系统代理照常生效）。", color = pal.sub, fontSize = 13.sp)
                        Text("连接超时：${settings.connectTimeoutSecs} 秒", color = pal.text, fontWeight = FontWeight.SemiBold)
                        Slider(
                            value = settings.connectTimeoutSecs.toFloat(),
                            onValueChange = { onSettingsChange(settings.copy(connectTimeoutSecs = it.toInt().coerceIn(3, 120))) },
                            valueRange = 3f..60f, steps = 56,
                        )
                        Text("失败重试：${settings.retryCount} 次", color = pal.text, fontWeight = FontWeight.SemiBold)
                        Slider(
                            value = settings.retryCount.toFloat(),
                            onValueChange = { onSettingsChange(settings.copy(retryCount = it.toInt().coerceIn(0, 20))) },
                            valueRange = 0f..20f, steps = 19,
                        )
                        Text("关于 WiFi+移动数据双通道（聚合网卡）：安卓应用层没法把两个网络绑成一条连接一起下，那是系统/厂商层的功能，应用里加开关也是假的，所以不加。咱们靠多段并发把单条网络跑满；想双通道加速，开手机系统自带的双通道/网络加速功能即可。", color = pal.sub, fontSize = 13.sp)
                    }
                    "torrent" -> {
                        Text("支持磁力链接和 .torrent 种子文件。", color = pal.text, fontSize = 14.sp)
                        Text(
                            "安卓版走 DHT 和 HTTP tracker；HTTPS tracker 暂时用不了，个别种子找 peer 会慢。下完会自动做种（上传分享），不想做种在任务详情里暂停或删除。",
                            color = pal.sub, fontSize = 13.sp,
                        )
                    }
                    else -> {
                        Text("BlankDown 留白下载器", color = pal.text, fontSize = 17.sp, fontWeight = FontWeight.Bold)
                        Text("版本 0.2.2（测试版）", color = pal.sub, fontSize = 13.sp)
                        InfoLine(pal, "开发者", "留白（6klpo）")
                        InfoLine(pal, "许可证", "AGPL-3.0")
                        Text("项目地址", color = pal.sub, fontSize = 12.sp)
                        Text(
                            "https://github.com/6klpo/liubai-downloader",
                            color = pal.primary, fontSize = 13.sp,
                            modifier = Modifier.clickable {
                                try {
                                    context.startActivity(
                                        Intent(Intent.ACTION_VIEW, Uri.parse("https://github.com/6klpo/liubai-downloader"))
                                            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                                    )
                                } catch (e: Exception) {
                                    Toast.makeText(context, "打不开浏览器，复制地址手动打开", Toast.LENGTH_SHORT).show()
                                }
                            },
                        )
                        Text(
                            "直链多线程动态分段 + 种子/磁力，两种合一。下载核心用 Rust 写，安卓界面是原生 Compose。点下载立刻下，信息边下边补全。",
                            color = pal.sub, fontSize = 13.sp,
                        )
                        Text(
                            "声明：本项目界面布局参考 FluxDown 手机版的路子（过渡版），后期会换自己的 UI；下载核心为本项目自写。项目以 AGPL-3.0 许可证开源，使用、修改和分发请遵守该许可证。",
                            color = pal.sub, fontSize = 13.sp,
                        )
                    }
                }
            }
        }
    }
}

@Composable
fun SwitchRow(pal: Pal, title: String, subtitle: String, checked: Boolean, onChange: (Boolean) -> Unit) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Column(modifier = Modifier.weight(1f)) {
            Text(title, color = pal.text, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
            Text(subtitle, color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 2.dp))
        }
        Switch(checked = checked, onCheckedChange = onChange)
    }
}

/** 下载完成系统通知。没权限时退回 Toast，不静默失败。 */
fun notifyComplete(context: Context, task: CoreApi.Task) {
    try {
        val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        if (Build.VERSION.SDK_INT >= 26) {
            nm.createNotificationChannel(
                NotificationChannel("download_done", "下载完成", NotificationManager.IMPORTANCE_DEFAULT)
            )
        }
        if (Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            Toast.makeText(context, "下载完成：${task.name}", Toast.LENGTH_LONG).show()
            return
        }
        val launch = Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        val pending = android.app.PendingIntent.getActivity(
            context, task.id.toInt(), launch,
            android.app.PendingIntent.FLAG_UPDATE_CURRENT or android.app.PendingIntent.FLAG_IMMUTABLE,
        )
        val notification = NotificationCompat.Builder(context, "download_done")
            .setSmallIcon(android.R.drawable.stat_sys_download_done)
            .setContentTitle("下载完成")
            .setContentText(task.name)
            .setContentIntent(pending)
            .setAutoCancel(true)
            .build()
        nm.notify(task.id.toInt(), notification)
    } catch (e: Exception) {
        Toast.makeText(context, "下载完成：${task.name}", Toast.LENGTH_LONG).show()
    }
}
