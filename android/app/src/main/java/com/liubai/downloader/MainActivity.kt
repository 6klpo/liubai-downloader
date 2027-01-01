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
import android.os.Handler
import android.os.Looper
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
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.material3.LocalTextStyle
import androidx.compose.ui.graphics.Shadow
import androidx.compose.ui.geometry.Offset as GeoOffset
import androidx.compose.ui.text.TextStyle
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
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.FileProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.withLock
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
/**
 * 核心启动单例守卫：一个进程只 nativeStart 一次。
 * Activity 重建（旋转/深浅色切换）不再重复启动核心，避免端口漂移/双核心；
 * 前台服务被系统重启、闹钟唤醒时也能经这里把核心拉起来。
 */
object CoreBootstrap {
    @Volatile private var started = false

    /** 核心启动失败原因（界面横幅显示）；启动成功为 null。失败不闪退，进界面报错。 */
    var startError by mutableStateOf<String?>(null)
        private set

    fun ensureStarted(context: Context): Boolean {
        try { CoreApi.init(context) } catch (e: Throwable) { }
        if (started) return startError == null
        synchronized(this) {
            if (started) return startError == null
            return try {
                val downloadDir = File(
                    Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS),
                    "LiubaiDownloads",
                )
                try { downloadDir.mkdirs() } catch (e: Exception) { }
                // nativeStart 的 JNI 符号绑在 MainActivity 上；无 Activity 时用一个裸实例调用，
                // 它只传路径字符串给 Rust，不依赖 Activity 生命周期。
                val host = (context as? MainActivity) ?: MainActivity()
                host.nativeStart(context.filesDir.absolutePath, downloadDir.absolutePath)
                started = true // 成功才占位：失败下次进界面/服务拉起时还能重试
                startError = null
                true
            } catch (e: Throwable) {
                // UnsatisfiedLinkError 等也接住：界面照常打开并显示原因，不空白闪退
                startError = "下载核心启动失败：${e.javaClass.simpleName} ${e.message ?: ""}".trim()
                false
            }
        }
    }
}

/** 剪贴板本地轻提示：和「没识别」区分开，让用户知道链接被认出来了、只是不重复弹下载框。 */
data class ClipLocalNotice(val link: String, val kind: ClipboardLogic.Decision, val links: List<String> = listOf(link))

class MainActivity : ComponentActivity() {
    companion object {
        /** 界面是否在前台（完成自动打开只在前台跳，后台走通知动作）。 */
        @Volatile var isForeground: Boolean = false
        init {
            // 加载失败不让类初始化崩掉整个界面；错误在 CoreBootstrap 调 native 时统一报
            try { System.loadLibrary("liubai_downloader") } catch (e: Throwable) { }
        }
    }

    // 注意：不能加 internal——Kotlin 会把字节码方法名改成 nativeStart$app，
    // 与 Rust 导出的 JNI 符号 Java_..._MainActivity_nativeStart 对不上，启动即闪退（v0.2.4 事故）。
    external fun nativeStart(dataDir: String, downloadDir: String)

    private var clipboard: ClipboardManager? = null
    private var clipListener: ClipboardManager.OnPrimaryClipChangedListener? = null

    /**
     * 剪贴板状态机（v0.2.10）：
     * - lastRawClip：上次读到的剪贴板原文。内容没变时 300ms 轮询不重复处理；
     *   换过别的内容（哪怕不是链接）就清 lastHandledLink，同一链接再复制回来能重新提示。
     * - lastHandledLink：已上报/已提示过的链接，防同一内容反复弹。
     */
    private var lastRawClip: String? = null
    private var lastHandledLink = ""
    private val clipHandler = Handler(Looper.getMainLooper())
    private var clipPolling = false
    private val clipPollRunnable = object : Runnable {
        override fun run() {
            if (!clipPolling) return
            checkClipboard()
            clipHandler.postDelayed(this, 300)
        }
    }

    /** 本地轻提示（已下过/类型不在监视范围/以前忽略过），界面渲染成卡片。 */
    var clipLocalNotice by mutableStateOf<ClipLocalNotice?>(null)
        private set

    /** 快捷方式点击待消费动作（批A）：new/import，白名单外忽略，消费后清。 */
    private var pendingShortcutAction by mutableStateOf<String?>(null)
    private var pendingShareLink by mutableStateOf<String?>(null)
    private var pendingShareTorrent by mutableStateOf<TorrentMagnet.TorrentInfo?>(null)
    /** 通知点开直达的任务 id（批5 P1-1）。 */
    var pendingOpenTaskId by mutableStateOf<Long?>(null)
        private set
    fun consumeOpenTaskId() { pendingOpenTaskId = null }
    private var backgroundedAt = 0L
    var appLocked by mutableStateOf(false)
        private set
    fun unlockApp() { appLocked = false }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        CrashStore.install(this)
        CoreBootstrap.ensureStarted(this)

        UiPrefs.load(this)
        if (UiPrefs.flagSecure(this)) {
            window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        }
        val prefs = getSharedPreferences("blankdown", Context.MODE_PRIVATE)
        // themeMode: 0 跟随系统 1 浅色 2 深色；新装默认跟随系统（批7 P1-17），
        // 老用户已有 themeMode/dark 记录不被改。
        var themeMode = if (prefs.contains("themeMode")) {
            prefs.getInt("themeMode", 0)
        } else if (prefs.contains("dark")) {
            if (prefs.getBoolean("dark", false)) 2 else 1
        } else 0
        var accent = prefs.getInt("accent", 0)
        // 通知权限不在启动时硬弹（批5 P1-27）：首次开始下载时情境说明再申请。
        clipboard = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        // 同意门选择前不注册剪贴板监听（批2 P0-5）；已做过选择才按开关注册。
        val consentChosen = !PrivacyConsent.shouldPrompt(
            UiPrefs.consentState(this), UiPrefs.consentVersion(this),
        )
        if (consentChosen) {
            setClipboardWatchEnabled(ClipboardGuard.enabled(this))
        }
        pendingOpenTaskId = intent?.getLongExtra(EXTRA_OPEN_TASK_ID, -1L)
            ?.takeIf { it > 0 }
        installDynamicShortcuts()
        consumeShortcutIntent(intent)
        handleShareIntent(intent)

        setContent {
          val baseDensity = LocalDensity.current
          CompositionLocalProvider(
            // v0.2.10 背景下文字强阴影/描边感：阴影色与字色反着来（深字配白影、白字配黑影），
            // 双层感靠大模糊+偏移；衬底和字色自适应在 palette() 里。
            // v0.2.11 正文小字固定无衬线正常字体，不跟随系统书法体（小字难认）；
            // 标题大字在各处显式用 FontFamily.Cursive 保留书法感。
            // 卡片接近全透后靠加粗+适度描边阴影保可读，不靠衬底。
            // v0.2.13 去掉文字泛光阴影（真机反馈字发虚）：可读性靠卡片局部实底+加粗，
            // 不再靠大模糊阴影描边。
            LocalTextStyle provides if (UiPrefs.hasBg) {
                TextStyle(
                    fontFamily = FontFamily.SansSerif,
                    fontWeight = FontWeight.SemiBold,
                )
            } else TextStyle(fontFamily = FontFamily.SansSerif),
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
            // 隐私同意门（批2 P0-5）：同意后远程日志默认开；暂不开启照常下载，
            // 一条都不记录。存量用户旧「知道了」不算同意，补弹一次不反复催。
            var showConsent by remember {
                mutableStateOf(
                    PrivacyConsent.shouldPrompt(
                        UiPrefs.consentState(this@MainActivity),
                        UiPrefs.consentVersion(this@MainActivity),
                    ),
                )
            }
            var showPolicy by remember { mutableStateOf(false) }
            if (showPolicy) {
                PrivacyPolicyDialog(palette(darkState, accentState)) { showPolicy = false }
            }
            if (showConsent) {
                AlertDialog(
                    onDismissRequest = { /* 同意门必须选一个，不点外面关 */ },
                    title = { Text("远程日志与隐私") },
                    text = {
                        Text(
                            "为了改进下载，BlankDown 想把每次下载的关键事件（探测、分段、速度、" +
                                "成功/失败原因）脱敏后上传：链接只记域名，不记完整地址、文件名、" +
                                "磁力哈希和账号信息。同意后默认开启，设置里随时可关。\n\n" +
                                "选「暂不开启」照常下载，一条都不记录、不上传，之后不反复催你。"
                        )
                    },
                    confirmButton = {
                        Button(onClick = {
                            UiPrefs.saveConsent(
                                this@MainActivity, PrivacyConsent.State.GRANTED,
                            )
                            UiPrefs.remoteLogEnabled = true
                            UiPrefs.remoteLogNoticeShown = true
                            UiPrefs.save(this@MainActivity)
                            showConsent = false
                            setClipboardWatchEnabled(ClipboardGuard.enabled(this@MainActivity))
                            RemoteLog.maybeFlush(this@MainActivity)
                        }) { Text("同意开启") }
                    },
                    dismissButton = {
                        Row {
                            TextButton(onClick = { showPolicy = true }) {
                                Text("查看隐私政策")
                            }
                            TextButton(onClick = {
                                UiPrefs.saveConsent(
                                    this@MainActivity, PrivacyConsent.State.DECLINED,
                                )
                                UiPrefs.remoteLogNoticeShown = true
                                UiPrefs.save(this@MainActivity)
                                RemoteLog.clearQueue(this@MainActivity)
                                showConsent = false
                                setClipboardWatchEnabled(
                                    ClipboardGuard.enabled(this@MainActivity),
                                )
                            }) { Text("暂不开启") }
                        }
                    },
                )
            }
            if (appLocked) {
                AppLockOverlay(palette(darkState, accentState)) { unlockApp() }
            }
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
                shareTorrent = pendingShareTorrent,
                onShareLinkConsumed = { pendingShareLink = null; pendingShareTorrent = null },
                shortcutAction = pendingShortcutAction,
                onShortcutConsumed = { pendingShortcutAction = null },
                clipLocalNotice = clipLocalNotice,
                onClipLocalNoticeConsumed = { clipLocalNotice = null },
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
        isForeground = true
        if (ToolsLogic.shouldLock(
                UiPrefs.appLockEnabled(this), backgroundedAt,
                System.currentTimeMillis(),
            )
        ) {
            appLocked = true
        }
        // 待自动打开补跳（功课第 4 件）：下完时被打断/不在前台记的那笔，
        // 1 分钟内回前台在这里补跳，超时作废记日志；消费口防双跳。
        try { PendingAutoOpenStore.consumeAndOpen(this) } catch (e: Exception) { }
        // 安卓 10+ 只有拿到窗口焦点才能读剪贴板，onResume 时焦点常还没到，
        // 这里只做一件事：若已有焦点就启动轮询；没焦点等 onWindowFocusChanged。
        if (hasWindowFocus()) startClipPolling()
    }

    override fun onPause() {
        isForeground = false
        backgroundedAt = System.currentTimeMillis()
        stopClipPolling()
        super.onPause()
    }

    /** 动态快捷方式（批8 P2-21）：新建下载/导入链接；静态 shortcuts.xml 属 res 未动。 */
    private fun installDynamicShortcuts() {
        try {
            if (Build.VERSION.SDK_INT < 25) return
            val sm = getSystemService(android.content.pm.ShortcutManager::class.java) ?: return
            fun shortcut(id: String, label: String, action: String, rank: Int) =
                android.content.pm.ShortcutInfo.Builder(this, id)
                    .setShortLabel(label)
                    .setLongLabel(label)
                    // 带图标：无图标的动态快捷方式部分桌面不显示/显示空白
                    .setIcon(
                        android.graphics.drawable.Icon.createWithResource(
                            this, android.R.drawable.stat_sys_download,
                        ),
                    )
                    .setRank(rank)
                    .setIntent(
                        Intent(this, MainActivity::class.java)
                            .setAction(Intent.ACTION_VIEW)
                            .putExtra("shortcut_action", action),
                    )
                    .build()
            val ok = sm.setDynamicShortcuts(
                listOf(
                    shortcut("new_download", "新建下载", "new", 0),
                    shortcut("import_links", "导入链接", "import", 1),
                ).take(sm.maxShortcutCountPerActivity.coerceAtLeast(0)),
            )
            if (!ok) logLine(this, "动态快捷方式发布被系统限流，本次没更新")
        } catch (e: Exception) { }
    }

    /** 首次开始下载时情境申请通知权限（批5 P1-27），只问一次。 */
    fun maybeAskNotificationPermission() {
        try {
            if (Build.VERSION.SDK_INT < 33) return
            if (checkSelfPermission(
                    android.Manifest.permission.POST_NOTIFICATIONS,
                ) == PackageManager.PERMISSION_GRANTED
            ) return
            if (UiPrefs.notifyAsked(this)) return
            UiPrefs.markNotifyAsked(this)
            Toast.makeText(
                this, "允许通知后，下载进度和完成提醒能显示在通知栏；拒绝也能正常下载。",
                Toast.LENGTH_LONG,
            ).show()
            requestPermissions(arrayOf(android.Manifest.permission.POST_NOTIFICATIONS), 1)
        } catch (e: Exception) { }
    }

    // v0.2.10 回前台即认：拿到焦点后立刻读 + 150/450/1000ms 各补读一次
    // （鸿蒙剪贴板在切回瞬间偶发延迟/读空），之后 300ms 轮询真读系统剪贴板兜底。
    // 旧版所谓 300ms 轮询只查核心状态、从不重读剪贴板，焦点瞬间读空就永远错过。
    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            startClipPolling()
            for (delayMs in longArrayOf(150, 450, 1000)) {
                clipHandler.postDelayed({ if (hasWindowFocus()) checkClipboard() }, delayMs)
            }
        } else {
            stopClipPolling()
        }
    }

    private fun startClipPolling() {
        // 同意门没选之前不读剪贴板：旧版只挡监听注册，onResume/焦点
        // 轮询照样读（同意弹窗还挂着就先看剪贴板，与承诺不符）。
        if (PrivacyConsent.shouldPrompt(
                UiPrefs.consentState(this), UiPrefs.consentVersion(this),
            )
        ) return
        if (!ClipboardGuard.enabled(this) || clipPolling) return
        clipPolling = true
        clipHandler.post(clipPollRunnable)
    }

    private fun stopClipPolling() {
        clipPolling = false
        clipHandler.removeCallbacks(clipPollRunnable)
    }

    /** 剪贴板识别开关：开才注册监听+轮询，关立刻注销并停轮询。设置页切换时由界面调用。 */
    fun setClipboardWatchEnabled(enabled: Boolean) {
        val cm = clipboard ?: (getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager)
            .also { clipboard = it }
        if (enabled) {
            if (clipListener == null) {
                val listener = ClipboardManager.OnPrimaryClipChangedListener { checkClipboard() }
                clipListener = listener
                cm.addPrimaryClipChangedListener(listener)
            }
            if (hasWindowFocus()) startClipPolling()
        } else {
            clipListener?.let { cm.removePrimaryClipChangedListener(it) }
            clipListener = null
            stopClipPolling()
            lastRawClip = null
            lastHandledLink = ""
            clipLocalNotice = null
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        pendingOpenTaskId = intent.getLongExtra(EXTRA_OPEN_TASK_ID, -1L)
            .takeIf { it > 0 }
        consumeShortcutIntent(intent)
        handleShareIntent(intent)
    }

    /** 快捷方式消费口（批A）：读 shortcut_action 白名单路由，读完摘掉 extra 防重建重弹。 */
    private fun consumeShortcutIntent(intent: Intent?) {
        val target = ToolsLogic.shortcutTarget(intent?.getStringExtra("shortcut_action"))
        if (target != null) {
            pendingShortcutAction = target
            intent?.removeExtra("shortcut_action")
            try {
                getSystemService(android.content.pm.ShortcutManager::class.java)
                    ?.reportShortcutUsed(
                        if (target == "new_download_dialog") "new_download" else "import_links",
                    )
            } catch (e: Exception) { }
        }
    }

    private fun handleShareIntent(intent: Intent?) {
        if (intent == null) return
        // .torrent 文件（文件管理器打开/分享）：原始字节整份交核心，不转磁力（P0-7）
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
                    val bytes = contentResolver.openInputStream(torrentUri)?.use { input ->
                        // 种子文件设大小上限，超限不读进内存。按实际大小边读边长，
                        // 旧版不管种子多小先分配 16MB 数组再拷贝一份，白白压内存。
                        val out = java.io.ByteArrayOutputStream()
                        val chunk = ByteArray(64 * 1024)
                        var total = 0
                        while (true) {
                            val n = input.read(chunk)
                            if (n < 0) break
                            total += n
                            if (total > TorrentMagnet.MAX_TORRENT_BYTES) break
                            out.write(chunk, 0, n)
                        }
                        if (total > TorrentMagnet.MAX_TORRENT_BYTES) null
                        else out.toByteArray()
                    }
                    val info = bytes?.let { TorrentMagnet.parse(it) }
                    runOnUiThread {
                        if (info != null) {
                            // 先确认再下，不自动添加
                            pendingShareTorrent = info
                            pendingShareLink = info.magnet
                        } else {
                            Toast.makeText(this, "这个 .torrent 文件读不懂或太大了，没添加。", Toast.LENGTH_LONG).show()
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
        if (intent.action == Intent.ACTION_SEND_MULTIPLE) {
            // 多条分享（批6 P1-19）：文本条目拼一起走多链接确认，不静默丢
            val texts = intent.getStringArrayListExtra(Intent.EXTRA_TEXT)
                ?: intent.getCharSequenceArrayListExtra(Intent.EXTRA_TEXT)
                    ?.map { it.toString() }
            val joined = texts?.joinToString("\n") ?: ""
            val links = CoreApi.extractLinks(joined, ImportPreviewLogic.MAX_IMPORT_LINKS)
            if (links.isNotEmpty()) {
                pendingShareLink = links.joinToString("\n")
            } else {
                Toast.makeText(this, "分享内容里没找到下载链接，没添加。", Toast.LENGTH_LONG).show()
            }
            return
        }
        val text = when (intent.action) {
            Intent.ACTION_SEND -> {
                // 分享入口（清单已注册 ACTION_SEND text/plain）：链接可能在正文、标题，
                // 或 intent 自带的 ClipData 里（部分应用只塞那里），都看一遍
                val fromClip = try {
                    intent.clipData?.takeIf { it.itemCount > 0 }
                        ?.getItemAt(0)?.coerceToText(this)?.toString()
                } catch (e: Exception) {
                    null
                }
                listOf(
                    intent.getStringExtra(Intent.EXTRA_TEXT),
                    intent.getStringExtra(Intent.EXTRA_SUBJECT),
                    fromClip,
                ).firstOrNull { !it.isNullOrBlank() && CoreApi.extractLink(it) != null }
                    ?: intent.getStringExtra(Intent.EXTRA_TEXT)
            }
            Intent.ACTION_VIEW -> intent.data?.toString()
            else -> null
        }
        // 带标题的分享文本提取链接；多条一起进确认预览
        val links = text?.let {
            CoreApi.extractLinks(it, ImportPreviewLogic.MAX_IMPORT_LINKS)
        } ?: emptyList()
        if (links.isNotEmpty()) {
            pendingShareLink = links.joinToString("\n")
        } else if (!text.isNullOrBlank() && intent.action == Intent.ACTION_SEND) {
            Toast.makeText(this, "分享内容里没找到下载链接，没添加。", Toast.LENGTH_LONG).show()
        }
    }

    /**
     * 读一次系统剪贴板并按 ClipboardLogic 决策处理。
     * 调用时机：拿到焦点、焦点后补读、300ms 轮询、剪贴板变化回调。
     * 内容没变直接返回（轮询不重复处理）；换过内容才重新决策。
     */
    private fun checkClipboard() {
        try {
            if (PrivacyConsent.shouldPrompt(
                    UiPrefs.consentState(this), UiPrefs.consentVersion(this),
                )
            ) return // 同意门未选：不读剪贴板（所有入口统一挡）
            if (!ClipboardGuard.enabled(this)) return
            if (!hasWindowFocus()) return // 没焦点读不到（安卓 10+），等焦点回调/轮询
            val cm = clipboard ?: return
            if (!cm.hasPrimaryClip()) {
                onClipContentChanged(null)
                return
            }
            val clip: ClipData = cm.primaryClip ?: return // 读空不算内容变化，等补读/轮询
            if (clip.itemCount == 0) {
                onClipContentChanged(null)
                return
            }
            val text = clip.getItemAt(0).coerceToText(this)?.toString()?.trim()
            onClipContentChanged(text)
        } catch (e: Exception) {
            // 剪贴板读不到（鸿蒙权限/延迟）不打扰用户，轮询下一轮再试
        }
    }

    private fun onClipContentChanged(text: String?) {
        if (text == lastRawClip) return // 同一内容重复读到，不重复弹
        // v0.2.13 界面重建/进程重启后内存标记丢失：持久化指纹认出同一份剪贴板，不重复弹
        if (lastRawClip == null && !text.isNullOrEmpty() &&
            ClipboardGuard.clipFingerprint(text) == ClipboardGuard.lastClipFingerprint(this)
        ) {
            lastRawClip = text
            return
        }
        // 敏感剪贴板跳过（批6 P1-10）：系统标记敏感的内容不看，
        // 且不存指纹——旧版先存指纹再判敏感，敏感内容也留了痕。
        try {
            val desc = clipboard?.primaryClip?.description
            if (Build.VERSION.SDK_INT >= 33 && desc?.extras?.getBoolean(
                    android.content.ClipDescription.EXTRA_IS_SENSITIVE,
                ) == true
            ) {
                lastRawClip = text
                return
            }
        } catch (e: Exception) { }
        lastRawClip = text
        ClipboardGuard.saveClipFingerprint(this, text)
        lastHandledLink = ""
        if (text.isNullOrEmpty()) return
        val links = CoreApi.extractLinks(text)
        // 弱意图（长文夹链接）不弹窗（批6 P1-10）；私网地址不自动探测
        if (links.isNotEmpty() &&
            ImportPreviewLogic.clipIntent(text, links) == ImportPreviewLogic.ClipIntent.WEAK
        ) return
        if (links.size > 1) {
            // v0.2.12 多链接与单链接同口径：扩展名过滤+已下过检查都补上
            val (exts, extsSet) = ClipboardGuard.extConfig(this)
            Thread {
                val knownUrls = CoreApi.fetchTasks(light = true)?.map { it.url }?.toSet() ?: emptySet()
                val usable = ClipboardLogic.filterBatch(
                    links, exts, extsSet, knownUrls,
                    isSelfCopied = { UiPrefs.isSelfCopiedKey(this, it) },
                    isIgnored = { ClipboardGuard.isIgnored(this, it) },
                ).filter { !ImportPreviewLogic.isPrivateHost(it) }
                runOnUiThread {
                    if (lastRawClip != text || usable.isEmpty()) return@runOnUiThread
                    lastHandledLink = usable.first()
                    // 轻提示一出不记忽略（批6 P1-10）：用户没看见不该永久静默，
                    // 点「知道了」才记；同一内容本会话靠 lastHandledLink 不重复弹。
                    clipLocalNotice = ClipLocalNotice(usable.first(), ClipboardLogic.Decision.REPORT, usable)
                }
            }.start()
            return
        }
        val link = links.firstOrNull() ?: return
        val (exts, extsSet) = ClipboardGuard.extConfig(this)
        if (ImportPreviewLogic.isPrivateHost(link)) return
        val extAllowed = ClipboardLogic.extAllowed(link, exts, extsSet)
        val selfCopied = UiPrefs.isSelfCopiedKey(this, link)
        val ignored = ClipboardGuard.isIgnored(this, link)
        // 已下过判断要问核心任务列表，放后台线程；决策本身是纯逻辑（ClipboardLogic）
        Thread {
            val knownUrls = CoreApi.fetchTasks(light = true)?.map { it.url }?.toSet() ?: emptySet()
            val decision = ClipboardLogic.decide(
                link = link,
                lastHandledLink = lastHandledLink,
                selfCopied = selfCopied,
                ignored = ignored,
                extAllowed = extAllowed,
                knownTaskUrls = knownUrls,
            )
            runOnUiThread {
                // 决策期间剪贴板又换了内容就作废，别弹过期链接
                if (lastRawClip != text) return@runOnUiThread
                when (decision) {
                    ClipboardLogic.Decision.REPORT -> {
                        lastHandledLink = link
                        Thread {
                            // 上报失败（核心还没起来）清标记，轮询/下次回前台还能重试，
                            // 不像旧版先记 lastClip 再上报、失败就永远压掉
                            if (!CoreApi.clipboardReport(link)) {
                                runOnUiThread {
                                    if (lastHandledLink == link) {
                                        lastHandledLink = ""
                                        lastRawClip = null
                                    }
                                }
                            }
                        }.start()
                    }
                    ClipboardLogic.Decision.ALREADY_USED,
                    ClipboardLogic.Decision.EXT_BLOCKED,
                    ClipboardLogic.Decision.IGNORED_BEFORE -> {
                        lastHandledLink = link
                        // 不自动记忽略：用户点「知道了」才记（批6 P1-10）
                        clipLocalNotice = ClipLocalNotice(link, decision)
                    }
                    else -> {
                        // SELF_COPIED / DUPLICATE / NOT_LINK 静默，但记下已处理防轮询反复决策
                        lastHandledLink = link
                    }
                }
            }
        }.start()
    }

}

@Composable
fun AppLockOverlay(pal: Pal, onUnlocked: () -> Unit) {
    val context = LocalContext.current
    var pin by remember { mutableStateOf("") }
    AlertDialog(
        onDismissRequest = { },
        containerColor = pal.card,
        title = { Text("应用已锁定", color = pal.text, fontWeight = FontWeight.Bold) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Text("输入 PIN 继续。下载在后台照常进行。", color = pal.sub, fontSize = 13.sp)
                OutlinedTextField(
                    value = pin,
                    onValueChange = { pin = it.filter { c -> c.isDigit() }.take(12) },
                    placeholder = { Text("PIN", color = pal.sub) },
                    singleLine = true,
                    visualTransformation =
                        androidx.compose.ui.text.input.PasswordVisualTransformation(),
                    shape = RoundedCornerShape(16.dp),
                    modifier = Modifier.fillMaxWidth(),
                )
            }
        },
        confirmButton = {
            Button(onClick = {
                if (ToolsLogic.pinMatches(
                        pin, UiPrefs.appLockSalt(context), UiPrefs.appLockHash(context),
                    )
                ) {
                    pin = ""
                    onUnlocked()
                } else {
                    Toast.makeText(context, "PIN 不对", Toast.LENGTH_SHORT).show()
                }
            }, shape = RoundedCornerShape(14.dp)) { Text("解锁") }
        },
    )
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
    // 整套协调配色：主色/辅色调背景/卡片/标签底同色系，浅色卡片带一点主题 tint 不再纯白刺眼
    ThemePack("默认", Color(0xFF2563EB), Color(0xFFEEF2F7), Color(0xFFF8FAFC), Color(0xFF0B1120), Color(0xFF141E33)),
    ThemePack("海洋", Color(0xFF0284C7), Color(0xFFE8F4FA), Color(0xFFF4FAFD), Color(0xFF061824), Color(0xFF0C2A3D)),
    ThemePack("森林", Color(0xFF15803D), Color(0xFFEDF5EE), Color(0xFFF6FBF6), Color(0xFF08170E), Color(0xFF10281A)),
    ThemePack("落日", Color(0xFFEA580C), Color(0xFFFDF0E6), Color(0xFFFFF8F1), Color(0xFF1E1208), Color(0xFF2E1D0F)),
    ThemePack("葡萄", Color(0xFF7C3AED), Color(0xFFF1EBFC), Color(0xFFF9F6FE), Color(0xFF140C26), Color(0xFF211640)),
    ThemePack("樱花", Color(0xFFDB2777), Color(0xFFFDEDF3), Color(0xFFFFF6F9), Color(0xFF200D17), Color(0xFF311625)),
    ThemePack("石墨", Color(0xFF475569), Color(0xFFEEF1F5), Color(0xFFF8FAFC), Color(0xFF0A0F16), Color(0xFF151E2A)),
    ThemePack("蜜糖", Color(0xFFD97706), Color(0xFFFCF4E0), Color(0xFFFFFBF0), Color(0xFF1D1606), Color(0xFF2C210C)),
    ThemePack("自定义", Color(0xFF2563EB), Color(0xFFEEF2F7), Color(0xFFF8FAFC), Color(0xFF0B1120), Color(0xFF141E33)),
)

val THEME_PACK_CUSTOM = 8

fun palette(dark: Boolean, accent: Int = 0): Pal {
    val pack = ThemePacks.getOrElse(UiPrefs.themePack) { ThemePacks[0] }
    val primary = when (UiPrefs.themePack) {
        0 -> AccentColors.getOrElse(accent) { AccentColors[0] }.second
        THEME_PACK_CUSTOM -> Color(UiPrefs.customColor)
        else -> pack.primary
    }
    if (UiPrefs.hasBg) {
        // v0.2.13 真机反馈字看不清、泛光：卡片局部底加实（白 0.62/黑 0.55），
        // 字不再直接压在背景图上；但不整屏遮罩，卡片之间和边缘背景仍露得出来
        // （用户明确：不能把背景全遮住）。字色仍按背景明暗自动切。
        val lum = UiPrefs.bgLuminance
        return if (lum >= 0.55f) {
            Pal(
                bg = pack.lightBg,
                card = Color.White.copy(alpha = 0.62f),
                text = Color(0xFF0B1526),
                sub = Color(0xFF1C3049),
                line = Color.Black.copy(alpha = 0.22f),
                chipBg = Color.White.copy(alpha = 0.72f),
                primary = primary,
            )
        } else {
            Pal(
                bg = pack.darkBg,
                card = Color.Black.copy(alpha = 0.55f),
                text = Color(0xFFF4F7FC),
                sub = Color(0xFFD7E1EF),
                line = Color.White.copy(alpha = 0.28f),
                chipBg = Color.Black.copy(alpha = 0.62f),
                primary = primary,
            )
        }
    }
    return if (dark) {
        val bg = pack.darkBg
        val card = pack.darkCard
        Pal(
            bg = bg, card = card, text = Color(0xFFE8EDF5),
            sub = Color(0xFF9FB0C3),
            line = Color(
                (card.red * 1.35f).coerceAtMost(1f),
                (card.green * 1.35f).coerceAtMost(1f),
                (card.blue * 1.35f).coerceAtMost(1f),
            ),
            chipBg = Color(
                (card.red * 1.45f).coerceAtMost(1f),
                (card.green * 1.45f).coerceAtMost(1f),
                (card.blue * 1.45f).coerceAtMost(1f),
            ),
            primary = primary,
        )
    } else {
        val bg = pack.lightBg
        val card = pack.lightCard
        Pal(
            bg = bg, card = card, text = Color(0xFF14213A),
            sub = Color(0xFF5B6B82),
            line = primary.copy(alpha = 0.14f),
            chipBg = Color(
                (bg.red * 0.94f), (bg.green * 0.95f), (bg.blue * 0.97f),
            ),
            primary = primary,
        )
    }
}

fun gradientOf(primary: Color): Brush =
    Brush.horizontalGradient(listOf(primary.copy(alpha = 0.85f), primary))

// ---------- 格式化 ----------
fun fmtSize(bytes: Long): String = fmtSizeText(bytes)

fun fmtSpeed(bps: Double): String = fmtSpeedText(bps)

/** 预计剩余上限（秒）：超过 7 天多半是速度趋近 0 时核心算出的天文数字，不再原样显示。 */
const val ETA_MAX_SEC = 7L * 24 * 3600 // 604800

/** 速度低于此值（B/s）时预计剩余没参考价值，显示「计算中」。 */
const val ETA_MIN_SPEED_BPS = 1024.0

/**
 * 预计剩余格式化。真机曾显示「10414016113304小时54分」：速度趋近 0 时
 * 核心 eta = 剩余量 / 趋零速度，成了天文数字。低速未完成直接「计算中」，
 * 超过 7 天封顶「>7天」；正常值格式不变。
 * [speedBps] 为 null 表示调用处拿不到速度（如「用时」），只做上限封顶。
 */
fun fmtEta(sec: Long, speedBps: Double? = null, finished: Boolean = false): String {
    // 低速（含 0、负数、NaN）且未完成：eta 不可信，哪怕核心给 0 也显示「计算中」
    if (!finished && speedBps != null && !(speedBps >= ETA_MIN_SPEED_BPS)) return "计算中"
    if (sec <= 0) return "—"
    if (sec > ETA_MAX_SEC) return ">7天"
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
    t.state == "scheduled" -> "定时等待"
    else -> t.state
}

fun categoryColor(cat: String): Color = when (cat) {
    "视频" -> Color(0xFF7C6BD9)
    "音频" -> Color(0xFFD96C9E)
    "图片" -> Color(0xFF3FA37C)
    "文档" -> Color(0xFFD99A2B)
    "压缩包" -> Color(0xFF5B7FD4)
    "程序" -> Color(0xFF3E7CB1)
    "安装包" -> Color(0xFF3E7CB1)
    "镜像" -> Color(0xFF6B7C93)
    "种子" -> Color(0xFF4C9A6C)
    else -> Color(0xFF7A8799)
}

// ---------- 主界面 ----------
/** 剪贴板扩展名过滤：设置了监视扩展名时，只有对应类型链接（磁力除外）才提示。 */
fun clipExtAllowed(link: String, settings: CoreApi.Settings): Boolean {
    val exts = settings.clipboardExtensions.split(',', ' ', ';')
    return ClipboardLogic.extAllowed(link, exts, settings.clipboardExtensionsSet)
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
    shareTorrent: TorrentMagnet.TorrentInfo?,
    onShareLinkConsumed: () -> Unit,
    clipLocalNotice: ClipLocalNotice? = null,
    onClipLocalNoticeConsumed: () -> Unit = {},
    shortcutAction: String? = null,
    onShortcutConsumed: () -> Unit = {},
) {
    val pal = palette(dark, accent)
    val context = LocalContext.current
    val scope = rememberCoroutineScope()

    var tasks by remember { mutableStateOf<List<CoreApi.Task>>(emptyList()) }
    var settings by remember { mutableStateOf(CoreApi.Settings()) }
    var pendingClip by remember { mutableStateOf<String?>(null) }
    var clipNotice by remember { mutableStateOf<String?>(null) }
    val dismissedNotices = remember { mutableSetOf<String>() }
    var coreReady by remember { mutableStateOf(false) }
    var settingsLoaded by remember { mutableStateOf(false) }
    var lastEnsureAt by remember { mutableStateOf(0L) }
    // 外部分享先确认：链接先存这里弹窗，用户点了添加才下；核心未就绪不丢
    var shareConfirmLink by remember { mutableStateOf<String?>(null) }
    var shareConfirmTorrent by remember { mutableStateOf<TorrentMagnet.TorrentInfo?>(null) }
    // + 菜单动作（导入链接/打开种子）转交下载页的启动器执行
    var pendingAddAction by remember { mutableStateOf<String?>(null) }
    var showAddMenu by remember { mutableStateOf(false) }
    // 刷新防重叠 + 设置保存串行化（滑杆连发不竞态）
    val refreshing = remember { java.util.concurrent.atomic.AtomicBoolean(false) }
    // v0.2.12 刷新不吞：忙时记待刷新，当前轮结束立刻补刷，不等下一轮轮询
    val refreshPending = remember { java.util.concurrent.atomic.AtomicBoolean(false) }
    var lastMiscSig by remember { mutableStateOf("") }
    var saveJob by remember { mutableStateOf<kotlinx.coroutines.Job?>(null) }
    // 设置保存读回对账的持久红字（设置页顶部状态行）：保存没落进核心/
    // 读回不一致/读回失败时挂着，直到下一次保存读回一致才清除，
    // 不靠 Toast（几秒就没，用户回头看界面还是新值会以为生效了）。
    var settingsVerifyWarning by remember { mutableStateOf<String?>(null) }
    // 设置保存互斥：cancel 停不掉已经在 IO 线程跑的阻塞 HTTP 保存，
    // 旧版滑杆连发时旧保存可能晚于新保存落到核心、把新设置覆盖回去。
    val saveMutex = remember { kotlinx.coroutines.sync.Mutex() }

    var tab by remember { mutableStateOf(0) } // 0 下载 1 设置
    var crashBanner by remember {
        mutableStateOf(
            CrashStore.list(context).isNotEmpty() ||
                CrashStore.newCrashExitCount(context) > 0,
        )
    }
    var detailId by remember { mutableStateOf<Long?>(null) }
    var settingsPage by remember { mutableStateOf<String?>(null) }
    var showAdd by remember { mutableStateOf(false) }
    var showSearch by remember { mutableStateOf(false) }
    var stateFilter by remember { mutableStateOf("全部") }
    var categoryFilter by remember { mutableStateOf("全部") }

    val speedHistory = remember { mutableStateMapOf<Long, List<Double>>() }
    var lastSpeedRecordAt by remember { mutableStateOf(0L) }
    var scheduled by remember { mutableStateOf<List<ScheduledItem>>(emptyList()) }

    /** 设置变更统一入口：本地立刻生效，保存去抖串行化，剪贴板开关同步真停/真开监听。 */
    fun applySettings(s: CoreApi.Settings) {
        settings = s
        ClipboardGuard.syncFromSettings(context, s)
        (context as? MainActivity)?.setClipboardWatchEnabled(s.clipboardWatch)
        saveJob?.cancel()
        saveJob = scope.launch {
            delay(250)
            // 保存+读回对账在同一把锁里做完：读回必须读的是这次保存的结果，
            // 不能让下一次保存插进来把核心值换掉、再拿新值跟旧提交比。
            // 保存接口回 ok 不算数（v0.2.21 自动镜像/全局连接上限就是
            // 回 ok 但核心没存），逐字段比对见 SettingsVerifyLogic。
            val (err, readBack) = saveMutex.withLock {
                val e = withContext(Dispatchers.IO) { CoreApi.saveSettings(s) }
                val rb = if (e == null) {
                    withContext(Dispatchers.IO) { CoreApi.fetchSettings() }
                } else {
                    null
                }
                e to rb
            }
            // 已有更新的编辑在路上：这次结果作废不回滚不挂红字，
            // 新编辑是全字段保存，它的读回对账会覆盖全部字段。
            if (settings != s) return@launch
            when {
                err != null -> {
                    Toast.makeText(context, err, Toast.LENGTH_LONG).show()
                    val fresh = withContext(Dispatchers.IO) { CoreApi.fetchSettings() }
                    if (settings == s) {
                        if (fresh != null) {
                            settings = fresh
                            ClipboardGuard.syncFromSettings(context, fresh)
                            (context as? MainActivity)?.setClipboardWatchEnabled(fresh.clipboardWatch)
                            settingsVerifyWarning =
                                "设置没保存上：$err 界面已恢复成核心里的值。"
                        } else {
                            settingsVerifyWarning =
                                "设置没保存上：$err 也没能从核心读回，界面显示的可能不是核心里的值。"
                        }
                    }
                }
                readBack == null -> {
                    // 保存回 ok 但读回失败：生效与否未确认，红字挂着，
                    // 下一次保存读回一致自动清除；界面先保持提交值不乱回滚。
                    settingsVerifyWarning =
                        "设置已提交，但没能从核心读回确认是否生效；再改一次设置会自动重新核对。"
                }
                else -> {
                    val mismatched = SettingsVerifyLogic.mismatchedFields(s, readBack)
                    if (mismatched.isEmpty()) {
                        settingsVerifyWarning = null
                        if (!s.clipboardExtensionsSet && s.clipboardExtensions.isEmpty()) {
                            // 恢复默认预置后采用核心下发的预置表，
                            // 界面与剪贴板过滤立刻对齐
                            settings = readBack
                            ClipboardGuard.syncFromSettings(context, readBack)
                        }
                    } else {
                        // 没存进核心的项：界面回滚到核心读回值，不许显示
                        // 没生效的新值；红字持久挂在设置页直到下次对账一致。
                        settings = readBack
                        ClipboardGuard.syncFromSettings(context, readBack)
                        (context as? MainActivity)?.setClipboardWatchEnabled(readBack.clipboardWatch)
                        settingsVerifyWarning =
                            "有 ${mismatched.size} 项设置没存进核心（${mismatched.joinToString("、")}），" +
                                "界面已恢复成核心里的值。再改一次试试；还不行多半是核心版本不支持这项。"
                        Toast.makeText(
                            context,
                            "有 ${mismatched.size} 项设置没保存上，已恢复原样",
                            Toast.LENGTH_LONG,
                        ).show()
                    }
                }
            }
        }
    }

    fun refresh() {
        if (!refreshing.compareAndSet(false, true)) {
            refreshPending.set(true)
            return
        }
        scope.launch {
            try {
                do {
                    refreshPending.set(false)
                    val t = withContext(Dispatchers.IO) { CoreApi.fetchTasks() }
                    if (t != null) {
                        coreReady = true
                        if (t != tasks) tasks = t
                        // v0.2.13 界面侧也做完成检测（与服务共用去重表+锁，不会双弹）：
                        // 服务被系统杀掉时，自动打开/安装和完成通知在前台仍能触发，
                        // 不再只靠服务轮询这一条路。
                        if (settingsLoaded) {
                            try { notifyTransitions(context, t, settings) } catch (e: Exception) { }
                        }
                        // 服务心跳过期且有活跃任务：重新拉起（旧版只在任务集合变化时拉，
                        // 服务中途死了状态不变就再也拉不回来，通知/保活一起没）
                        if (t.any { it.active } &&
                            System.currentTimeMillis() - DownloadService.lastLoopAt > 6000 &&
                            System.currentTimeMillis() - lastEnsureAt > 6000
                        ) {
                            lastEnsureAt = System.currentTimeMillis()
                            DownloadService.ensureRunning(context)
                        }
                        // 速度历史只给活跃任务记，暂停/完成的不陪跑；
                        // 一次拷贝封顶 60（旧版先拼整表再 takeLast，拷两遍），
                        // 已删/已结束任务的历史顺手清掉，map 不无限积压。
                        // 速度曲线 1 秒一个点（批7 P1-42）：350ms 刷新不重复记
                        val nowMs = System.currentTimeMillis()
                        if (nowMs - lastSpeedRecordAt >= 950) {
                            lastSpeedRecordAt = nowMs
                            for (task in t) {
                                if (!task.active) continue
                                val hist = speedHistory[task.id] ?: emptyList()
                                speedHistory[task.id] =
                                    if (hist.size >= 180) hist.takeLast(179) + task.speed
                                    else hist + task.speed
                            }
                        }
                        // 只清已删任务的历史（暂停的留着，详情页曲线还在）
                        speedHistory.keys.retainAll(t.mapTo(HashSet()) { it.id })
                        // 杂活（定时列表/闹钟/前台服务）任务集合没变就不做
                        val sig = t.joinToString(";") { "${it.id}:${it.state}:${it.scheduledAtMillis}" }
                        if (sig != lastMiscSig) {
                            lastMiscSig = sig
                            scheduled = ScheduledStore.list(context)
                            ScheduleAlarm.scheduleNext(
                                context, t.map { it.scheduledAtMillis }.filter { it > 0 },
                            )
                            if (t.any { it.active } || scheduled.isNotEmpty() ||
                                t.any { it.scheduledAtMillis > System.currentTimeMillis() } ||
                                GuardStore.ids(context).isNotEmpty()
                            ) {
                                DownloadService.ensureRunning(context)
                            }
                        }
                    }
                    if (!settings.clipboardWatch) {
                        pendingClip = null
                        clipNotice = null
                    }
                    // 剪贴板只走单独 300ms 轮询，refresh 里不再重复查（v0.2.12）
                } while (refreshPending.get())
            } finally {
                refreshing.set(false)
            }
        }
    }

    LaunchedEffect(Unit) {
        // 等 Rust 核心本地服务起来；设置只取一次成功即停，不反复覆盖用户刚改的设置
        var attempts = 0
        while (attempts < 40) {
            val s = withContext(Dispatchers.IO) { CoreApi.fetchSettings() }
            if (s != null) {
                settings = s
                settingsLoaded = true
                coreReady = true
                ClipboardGuard.syncFromSettings(context, s)
                (context as? MainActivity)?.setClipboardWatchEnabled(s.clipboardWatch)
                break
            }
            attempts++
            delay(300)
        }
        while (true) {
            refresh()
            // v0.2.9 状态刷新提速：有活跃任务 250ms 一轮，空闲 1s 省电
            delay(if (tasks.any { it.active }) 350 else 1000)
        }
    }


    val anyActive = tasks.any { it.active }
    // v0.2.9 剪贴板即时识别：单独 300ms 轮询，不跟任务刷新绑一起
    LaunchedEffect(settings.clipboardWatch) {
        if (!settings.clipboardWatch) return@LaunchedEffect
        while (true) {
            delay(300)
            val cs = withContext(Dispatchers.IO) { CoreApi.clipboardState() }
            val clip = cs.pending?.takeIf {
                CoreApi.isValidLink(it) &&
                    !ClipboardGuard.isIgnored(context, it) &&
                    !ClipboardGuard.isSelfCopied(context, it) &&
                    clipExtAllowed(it, settings)
            }
            if (clip != null && settings.silentDownload) {
                ClipboardGuard.ignore(context, clip)
                val err = withContext(Dispatchers.IO) {
                    val e = CoreApi.add(clip)
                    CoreApi.clipboardDismiss()
                    e
                }
                Toast.makeText(context, err ?: "已静默添加下载",
                    if (err == null) Toast.LENGTH_SHORT else Toast.LENGTH_LONG).show()
                if (err == null) { DownloadService.ensureRunning(context); refresh() }
                pendingClip = null
            } else if (clip != null) pendingClip = clip
            if (cs.notice != null && cs.notice !in dismissedNotices) clipNotice = cs.notice
        }
    }

    LaunchedEffect(settings.keepAwake, anyActive) {
        val activity = context as? android.app.Activity
        if (settings.keepAwake && anyActive) {
            activity?.window?.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            activity?.window?.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    LaunchedEffect(shortcutAction) {
        // 快捷方式点击真消费（批A）：新建弹新建框，导入走导入链接入口
        when (shortcutAction) {
            "new_download_dialog" -> { tab = 0; detailId = null; showAdd = true; onShortcutConsumed() }
            "import_paste" -> { tab = 0; detailId = null; pendingAddAction = "import_paste"; onShortcutConsumed() }
        }
    }

    LaunchedEffect(shareLink) {
        // 外部分享先确认再下，不自动添加；确认前链接一直留着，核心未就绪也不丢
        if (shareLink != null) {
            shareConfirmLink = shareLink
            shareConfirmTorrent = shareTorrent
            tab = 0
        }
    }

    /** 手动暂停/继续：守护名单摘掉，不被仅WiFi/低电量守护覆盖。 */
    fun manualTaskAction(id: Long, action: String) {
        GuardStore.manualTouch(context, id, resumed = action == "resume")
        // 乐观更新：点按立刻变状态；核心失败退回原样并说明（v0.2.12）
        val before = tasks
        tasks = tasks.map { t ->
            if (t.id != id) t else when (action) {
                "pause" -> t.copy(state = "paused", speed = 0.0)
                "resume" -> t.copy(state = "downloading")
                else -> t
            }
        }
        scope.launch {
            val ok = withContext(Dispatchers.IO) { CoreApi.taskAction(id, action) }
            if (!ok) {
                tasks = before
                Toast.makeText(context, "操作没成功，状态已退回。核心可能没响应。", Toast.LENGTH_LONG).show()
            }
            refresh()
        }
    }

    /** 删除乐观更新：立刻消失，失败退回。 */
    fun deleteOptimistic(id: Long, deleteFile: Boolean) {
        val before = tasks
        tasks = tasks.filter { it.id != id }
        scope.launch {
            val ok = withContext(Dispatchers.IO) { CoreApi.deleteTask(id, deleteFile) }
            if (!ok) {
                tasks = before
                Toast.makeText(context, "删除没成功，任务已退回。", Toast.LENGTH_LONG).show()
            }
            refresh()
        }
    }

    fun act(block: () -> Unit) {
        scope.launch {
            withContext(Dispatchers.IO) { block() }
            refresh()
            delay(300); refresh()
        }
    }

    val activity = context as? MainActivity
    LaunchedEffect(activity?.pendingOpenTaskId, tasks) {
        val openId = activity?.pendingOpenTaskId
        if (openId != null && tasks.any { it.id == openId }) {
            detailId = openId
            tab = 0
            activity.consumeOpenTaskId()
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
                    if (crashBanner) {
                        Surface(
                            modifier = Modifier.fillMaxWidth().padding(16.dp),
                            shape = RoundedCornerShape(16.dp),
                            color = pal.card,
                        ) {
                            Row(
                                modifier = Modifier.padding(16.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text(
                                    "上次运行有崩溃记录，可在设置→工具→运行日志导出脱敏日志反馈。",
                                    color = pal.text, fontSize = 13.sp,
                                    modifier = Modifier.weight(1f),
                                )
                                TextButton(onClick = { crashBanner = false }) { Text("知道了") }
                            }
                        }
                    }
                    CoreBootstrap.startError?.let { err ->
                        Surface(
                            modifier = Modifier.fillMaxWidth().padding(16.dp),
                            shape = RoundedCornerShape(16.dp),
                            color = Color(0xFFB3261E),
                        ) {
                            Text(
                                "$err\n界面可正常打开，但下载功能暂不可用；请更新到修复版或把这行字发给开发者。",
                                color = Color.White,
                                fontSize = 14.sp,
                                modifier = Modifier.padding(16.dp),
                            )
                        }
                    }
                    when {
                        detailTask != null -> DetailScreen(
                            pal = pal,
                            task = detailTask,
                            history = speedHistory[detailTask.id] ?: emptyList(),
                            elapsedSec = detailTask.elapsedSec,
                            onBack = { detailId = null },
                            onAction = { a -> manualTaskAction(detailTask.id, a) },
                            onDelete = { deleteFile ->
                                deleteOptimistic(detailTask.id, deleteFile)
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
                            onTaskAction = { id, a -> manualTaskAction(id, a) },
                        )
                        tab == 1 -> SettingsScreen(
                            pal = pal,
                            dark = dark,
                            themeMode = themeMode,
                            accent = accent,
                            settings = settings,
                            page = settingsPage,
                            hasActiveTasks = tasks.any { it.active },
                            tasks = tasks,
                            onRefresh = { refresh() },
                            onPage = { settingsPage = it },
                            onThemeModeChange = onThemeModeChange,
                            onAccentChange = onAccentChange,
                            onDarkChange = onDarkChange,
                            onSettingsChange = { s -> applySettings(s) },
                            verifyWarning = settingsVerifyWarning,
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
                                // 带核心时间对齐，不误杀核心定时闹钟（批5 P0-25）
                                ScheduleAlarm.scheduleNext(
                                    context,
                                    tasks.map { it.scheduledAtMillis }.filter { it > 0 },
                                )
                                Toast.makeText(context, "已取消定时下载", Toast.LENGTH_SHORT).show()
                            },
                            onCancelCoreScheduled = { task ->
                                deleteOptimistic(task.id, false)
                                Toast.makeText(context, "已取消定时下载", Toast.LENGTH_SHORT).show()
                            },
                            addAction = pendingAddAction,
                            onAddActionConsumed = { pendingAddAction = null },
                            onSettingsChange = { s -> applySettings(s) },
                            coreReady = coreReady,
                            stateFilter = stateFilter,
                            onStateFilter = { stateFilter = it },
                            categoryFilter = categoryFilter,
                            onCategoryFilter = { categoryFilter = it },
                            onDarkToggle = { onDarkChange(!dark) },
                            onOpenSearch = { showSearch = true },
                            onOpenTask = { detailId = it },
                            onTaskAction = { id, a -> manualTaskAction(id, a) },
                            onPauseAll = {
                                // P0-21：走核心批量端点一次停完（下载中/排队/定时/做种），
                                // 不再逐个 pause（暂停一个拉起排队一个、定时漏暂停）。
                                // 乐观更新先变状态，核心回条数对账：失败退回，条数对不上
                                // 以核心为准刷新并明说实际停了几个。手动暂停摘守护名单。
                                val ids = tasks.filter {
                                    it.active || it.state == "scheduled" || it.seeding
                                }.map { it.id }
                                val before = tasks
                                tasks = tasks.map { t ->
                                    when {
                                        t.id !in ids -> t
                                        t.seeding && t.state == "done" ->
                                            t.copy(seedingFlag = false, speed = 0.0, upSpeed = 0.0)
                                        else -> t.copy(state = "paused", speed = 0.0)
                                    }
                                }
                                ids.forEach { GuardStore.manualTouch(context, it, resumed = false) }
                                scope.launch {
                                    val count = withContext(Dispatchers.IO) { CoreApi.pauseAll() }
                                    when {
                                        count < 0 -> {
                                            tasks = before
                                            Toast.makeText(context, "全部暂停没成功，状态已退回。核心可能没响应。", Toast.LENGTH_LONG).show()
                                        }
                                        count != ids.size -> Toast.makeText(
                                            context,
                                            "全部暂停：核心实际停了 $count 个（界面原有 ${ids.size} 个待暂停），状态以核心为准。",
                                            Toast.LENGTH_LONG,
                                        ).show()
                                    }
                                    refresh()
                                }
                            },
                            onResumeAll = {
                                // P0-21：走核心批量端点（已暂停/失败都继续，定时尊重原定时间），
                                // 乐观更新+条数对账同全部暂停。
                                val ids = tasks.filter { it.state == "paused" || it.state == "error" }
                                    .map { it.id }
                                val before = tasks
                                tasks = tasks.map { if (it.id in ids) it.copy(state = "downloading") else it }
                                ids.forEach { GuardStore.manualTouch(context, it, resumed = true) }
                                scope.launch {
                                    val count = withContext(Dispatchers.IO) { CoreApi.resumeAll() }
                                    when {
                                        count < 0 -> {
                                            tasks = before
                                            Toast.makeText(context, "全部继续没成功，状态已退回。核心可能没响应。", Toast.LENGTH_LONG).show()
                                        }
                                        count != ids.size -> Toast.makeText(
                                            context,
                                            "全部继续：核心实际继续了 $count 个（界面原有 ${ids.size} 个待继续），状态以核心为准。",
                                            Toast.LENGTH_LONG,
                                        ).show()
                                    }
                                    refresh()
                                }
                                DownloadService.ensureRunning(context)
                            },
                            onDeleteTask = { id, deleteFile -> deleteOptimistic(id, deleteFile) },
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
                                    pendingClip?.let { ClipboardGuard.ignore(context, it) }
                                    pendingClip = null
                                    act { CoreApi.clipboardDismiss() }
                                }) { Text("忽略") }
                                Spacer(Modifier.width(8.dp))
                                Button(
                                    onClick = {
                                        val link = pendingClip ?: ""
                                        ClipboardGuard.ignore(context, link)
                                        pendingClip = null
                                        scope.launch {
                                            val err = withContext(Dispatchers.IO) {
                                                val e = CoreApi.add(link)
                                                CoreApi.clipboardDismiss()
                                                e
                                            }
                                            if (err != null) Toast.makeText(context, err, Toast.LENGTH_LONG).show()
                                            else DownloadService.ensureRunning(context)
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

                // 剪贴板本地轻提示：链接认出来了，只是已下过/类型不在监视范围/以前忽略过，
                // 和「没识别」区分开（v0.2.10 修复制 .dat 链接切回没反应分不清原因）
                if (clipLocalNotice != null && pendingClip == null && detailTask == null) {
                    val notice = clipLocalNotice
                    val ext = ClipboardLogic.extensionOf(notice.link)
                    val (title, body) = if (notice.links.size > 1) {
                        "检测到 ${notice.links.size} 条链接" to
                            "点「全部下载」批量添加（已下过的会自动跳过，旧文件保留）；不想下点「知道了」。"
                    } else when (notice.kind) {
                        ClipboardLogic.Decision.ALREADY_USED ->
                            "这个链接已经下过了" to "任务列表里已经有它了，所以没再弹添加框。想再下一份点「再下一份」。"
                        ClipboardLogic.Decision.EXT_BLOCKED ->
                            "链接认出来了，类型不在监视范围" to
                                (if (ext.isNotEmpty()) "「.$ext」不在剪贴板监视的类型里（设置→剪贴板识别可加），所以没自动弹添加框。点「仍然下载」直接下。"
                                else "这个链接没有文件扩展名，不在剪贴板监视范围里，所以没自动弹添加框。点「仍然下载」直接下。")
                        else ->
                            "这个链接以前忽略过" to "你之前点过忽略，所以没再弹添加框。改主意了点「添加下载」。"
                    }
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
                            Text(title, color = pal.text, fontWeight = FontWeight.Bold, fontSize = 15.sp)
                            Text(
                                notice.links.take(3).joinToString("\n") +
                                    if (notice.links.size > 3) "\n…" else "",
                                color = pal.sub, fontSize = 12.sp, maxLines = 4,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.padding(top = 4.dp),
                            )
                            Text(body, color = pal.sub, fontSize = 13.sp, modifier = Modifier.padding(top = 4.dp))
                            Row(
                                modifier = Modifier.padding(top = 10.dp),
                                horizontalArrangement = Arrangement.End,
                            ) {
                                TextButton(onClick = {
                                    // 点知道了就记忽略，同一链接不再反复提醒；重新复制会再轻提示
                                    notice.links.forEach { ClipboardGuard.ignore(context, it) }
                                    onClipLocalNoticeConsumed()
                                }) { Text("知道了") }
                                Spacer(Modifier.width(8.dp))
                                Button(
                                    onClick = {
                                        val batch = notice.links
                                        batch.forEach { ClipboardGuard.ignore(context, it) }
                                        onClipLocalNoticeConsumed()
                                        scope.launch {
                                            if (batch.size > 1) {
                                                val okCount = withContext(Dispatchers.IO) {
                                                    batch.count { CoreApi.add(it) == null }
                                                }
                                                Toast.makeText(
                                                    context, "已添加 $okCount/${batch.size} 条（重复的已跳过）",
                                                    Toast.LENGTH_LONG,
                                                ).show()
                                                if (okCount > 0) DownloadService.ensureRunning(context)
                                            } else {
                                                // 已下过/类型不在范围点仍然下载：新建一份，旧任务旧文件保留、冲突自动加后缀
                                                val err = withContext(Dispatchers.IO) { CoreApi.addDuplicate(batch.first()) }
                                                Toast.makeText(
                                                    context, err ?: "已开始下载（旧文件保留）",
                                                    if (err == null) Toast.LENGTH_SHORT else Toast.LENGTH_LONG,
                                                ).show()
                                                if (err == null) DownloadService.ensureRunning(context)
                                            }
                                            refresh()
                                        }
                                    },
                                    shape = RoundedCornerShape(14.dp),
                                ) {
                                    Text(
                                        if (notice.links.size > 1) "全部下载" else when (notice.kind) {
                                            ClipboardLogic.Decision.ALREADY_USED -> "再下一份"
                                            ClipboardLogic.Decision.EXT_BLOCKED -> "仍然下载"
                                            else -> "添加下载"
                                        },
                                    )
                                }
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
                    Box {
                        Box(
                            modifier = Modifier
                                .size(60.dp)
                                .shadow(10.dp, CircleShape)
                                .clip(CircleShape)
                                .background(gradientOf(pal.primary))
                                .clickable { showAddMenu = true },
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(BdIcons.Add, contentDescription = "新建下载", tint = Color.White, modifier = Modifier.size(30.dp))
                        }
                        // 菜单归位：新建/导入链接/打开种子都在 + 里，右上角不再有三点菜单
                        DropdownMenu(expanded = showAddMenu, onDismissRequest = { showAddMenu = false }) {
                            DropdownMenuItem(
                                text = { Text("新建下载") },
                                onClick = { showAddMenu = false; showAdd = true },
                            )
                            DropdownMenuItem(
                                text = { Text("导入链接（粘贴多行）") },
                                onClick = {
                                    showAddMenu = false; tab = 0; detailId = null
                                    pendingAddAction = "import_paste"
                                },
                            )
                            DropdownMenuItem(
                                text = { Text("导入链接（选文本文件）") },
                                onClick = {
                                    showAddMenu = false; tab = 0; detailId = null
                                    pendingAddAction = "import_file"
                                },
                            )
                            DropdownMenuItem(
                                text = { Text("打开 .torrent 种子文件") },
                                onClick = {
                                    showAddMenu = false; tab = 0; detailId = null
                                    pendingAddAction = "open_torrent"
                                },
                            )
                        }
                    }
                }
            }
        }

        if (showAdd) {
            AddDialog(
                pal = pal,
                onDismiss = { showAdd = false },
                existingUrls = tasks.associate {
                    ImportPreviewLogic.dedupeKey(it.url) to it.state
                },
                onAddWithHash = { link, hash ->
                    showAdd = false
                    tab = 0
                    (context as? MainActivity)?.maybeAskNotificationPermission()
                    scope.launch {
                        val err = withContext(Dispatchers.IO) {
                            CoreApi.addWithHash(link, hash)
                        }
                        Toast.makeText(
                            context, err ?: "已开始下载，下完自动校验哈希",
                            if (err == null) Toast.LENGTH_SHORT else Toast.LENGTH_LONG,
                        ).show()
                        if (err == null) DownloadService.ensureRunning(context)
                        refresh()
                    }
                },
                onAdd = { link, delayMinutes ->
                    (context as? MainActivity)?.maybeAskNotificationPermission()
                    showAdd = false
                    tab = 0
                    if (delayMinutes > 0) {
                        val at = System.currentTimeMillis() + delayMinutes * 60_000L
                        val fmt = SimpleDateFormat("MM-dd HH:mm", Locale.getDefault())
                        scope.launch {
                            // 定时以核心 scheduled_at 为准；核心没接住才退本地名单 + 闹钟唤醒
                            val err = withContext(Dispatchers.IO) { CoreApi.addScheduled(link, at) }
                            if (err != null) {
                                ScheduledStore.add(context, ScheduledItem(link, at))
                                scheduled = ScheduledStore.list(context)
                            }
                            ScheduleAlarm.scheduleNext(context, listOf(at))
                            DownloadService.ensureRunning(context)
                            Toast.makeText(
                                context, "已定时：${fmt.format(Date(at))} 开始下载",
                                Toast.LENGTH_LONG,
                            ).show()
                            logLine(context, "新建定时下载 ${fmt.format(Date(at))}")
                            refresh()
                        }
                    } else {
                        scope.launch {
                            val err = withContext(Dispatchers.IO) { CoreApi.add(link) }
                            Toast.makeText(context, err ?: "已开始下载", if (err == null) Toast.LENGTH_SHORT else Toast.LENGTH_LONG).show()
                            if (err == null) DownloadService.ensureRunning(context)
                            refresh()
                        }
                    }
                },
            )
        }

        // 外部分享确认：点了添加才下；核心未就绪时保留弹窗不丢链接
        val confirmLink = shareConfirmLink
        if (confirmLink != null) {
            AlertDialog(
                onDismissRequest = {
                    shareConfirmLink = null
                    shareConfirmTorrent = null
                    onShareLinkConsumed()
                },
                containerColor = pal.card,
                title = { Text("添加这个下载？", color = pal.text, fontWeight = FontWeight.Bold) },
                text = {
                    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        shareConfirmTorrent?.name?.let {
                            Text(it, color = pal.text, fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
                        }
                        if (shareConfirmTorrent?.isPrivate == true) {
                            Text(
                                "这是私有种子：只用自带 Tracker，不外加公开列表，也别再分享出去。",
                                color = Color(0xFFEF4444), fontSize = 13.sp,
                            )
                        }
                        val shareLinks = confirmLink.lines().filter { it.isNotBlank() }
                        if (shareLinks.size > 1) {
                            Text("共 ${shareLinks.size} 条链接，确认后逐条添加（重复的跳过）。",
                                color = pal.sub, fontSize = 13.sp)
                        }
                        Text(
                            shareLinks.joinToString("\n") { ShareLinkLogic.maskSensitive(it) },
                            color = pal.sub, fontSize = 12.sp,
                            maxLines = 4, overflow = TextOverflow.Ellipsis,
                        )
                        if (!coreReady) {
                            Text("下载核心还在启动，稍等一下再点添加，链接不会丢。", color = pal.sub, fontSize = 12.sp)
                        }
                    }
                },
                confirmButton = {
                    Button(
                        onClick = {
                            val torrent = shareConfirmTorrent
                            scope.launch {
                                val err = withContext(Dispatchers.IO) {
                                    if (torrent != null) CoreApi.addTorrent(torrent)
                                    else {
                                        val links = confirmLink.lines()
                                            .filter { it.isNotBlank() }
                                        var firstErr: String? = null
                                        var okCount = 0
                                        for (link in links) {
                                            val e = CoreApi.add(link)
                                            if (e == null) okCount++
                                            else if (firstErr == null) firstErr = e
                                        }
                                        if (okCount > 0) null else firstErr
                                    }
                                }
                                if (err == null) {
                                    shareConfirmLink = null
                                    shareConfirmTorrent = null
                                    onShareLinkConsumed()
                                    DownloadService.ensureRunning(context)
                                    Toast.makeText(context, "已开始下载", Toast.LENGTH_SHORT).show()
                                    refresh()
                                } else {
                                    // 没加上就留着弹窗，核心就绪后可再点，不丢链接
                                    Toast.makeText(context, err, Toast.LENGTH_LONG).show()
                                }
                            }
                        },
                        shape = RoundedCornerShape(14.dp),
                    ) { Text("添加下载") }
                },
                dismissButton = {
                    TextButton(onClick = {
                        shareConfirmLink = null
                        shareConfirmTorrent = null
                        onShareLinkConsumed()
                    }) { Text("取消") }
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
            // 背景下底部导航衬底在 pal.card（淡底），选中态再加深一层主色才看得清
            .background(
                if (selected) pal.primary.copy(alpha = if (UiPrefs.hasBg) 0.30f else 0.12f)
                else Color.Transparent,
            )
            .clickable { onClick() }
            .padding(vertical = 8.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(icon, contentDescription = label, tint = if (selected) pal.primary else pal.text, modifier = Modifier.size(24.dp))
        Text(
            label, color = if (selected) pal.primary else pal.text, fontSize = 12.sp,
            fontWeight = if (selected) FontWeight.Bold else FontWeight.SemiBold,
        )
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
    var showShare by remember { mutableStateOf(false) }
    BackHandler { onBack() }
    if (showShare) ShareLinkDialog(pal, task) { showShare = false }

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
            Text("任务详情", color = pal.text, fontSize = 22.sp, fontWeight = FontWeight.Bold, fontFamily = FontFamily.Cursive)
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
                // 已完成不显示残留 error（核心也会清，这里兜底）
                val shownDetailError = task.error?.takeUnless {
                    task.state == "done" ||
                        (task.state == "downloading" && task.speed > 0 && it.contains("正在自动重试"))
                }
                if (!shownDetailError.isNullOrEmpty()) {
                    Text(shownDetailError, color = Color(0xFFEF4444), fontSize = 13.sp, modifier = Modifier.padding(top = 12.dp))
                } else if (!task.notice.isNullOrEmpty()) {
                    Text(task.notice, color = pal.sub, fontSize = 13.sp, modifier = Modifier.padding(top = 12.dp))
                }
                Spacer(Modifier.height(18.dp))
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    DetailButton(pal, when (task.state) {
                            "done" -> BdIcons.File
                            "paused", "error" -> BdIcons.Play
                            else -> BdIcons.Pause
                        },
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
                if (task.seeding) {
                    Spacer(Modifier.height(10.dp))
                    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        DetailButton(pal, BdIcons.Pause, "停止做种", Modifier.weight(1f)) {
                            onAction("pause")
                        }
                        DetailButton(pal, BdIcons.File, "打开文件", Modifier.weight(1f)) {
                            openTaskFile(context, task)
                        }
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
                                if (task.kind == "http") {
                                    // 活跃连接/分段/模式都用核心真实下发值
                                    val limit = task.threadsLimit.takeIf { it > 0 } ?: task.segments
                                    InfoLine(pal, "活跃连接", "${task.activeConnections} / 上限 $limit")
                                    val totalSegs = task.totalSegments.takeIf { it > 0 } ?: task.segments
                                    InfoLine(pal, "活跃分段", "${task.activeSegments} / 总分段 $totalSegs")
                                    InfoLine(
                                        pal, "分段模式",
                                        when (task.segmentMode) {
                                            "max" -> "极速分段"
                                            "fixed" -> "固定分段"
                                            "smart" -> "智能分段"
                                            else -> "智能分段"
                                        },
                                    )
                                }
                                if (task.scheduledAtMillis > 0 && task.state == "scheduled") {
                                    val fmt = SimpleDateFormat("MM-dd HH:mm", Locale.getDefault())
                                    InfoLine(pal, "定时开始", fmt.format(Date(task.scheduledAtMillis)))
                                }
                                if (task.active) {
                                    // 传速度：低速时 eta 是天文数字，fmtEta 显示「计算中」；
                                    // eta 为 0 且低速也照样显示这一行，不再整行消失
                                    InfoLine(
                                        pal, "预计剩余",
                                        fmtEta(task.eta, speedBps = task.speed, finished = task.state == "done"),
                                    )
                                }
                                if (task.total > task.downloaded && task.total > 0) {
                                    InfoLine(pal, "还剩", fmtSize(task.total - task.downloaded))
                                }
                                if (task.autoRetryCount > 0) {
                                    InfoLine(pal, "已自动重试", "${task.autoRetryCount} 次")
                                }
                                if (task.nextRetryAtMillis > System.currentTimeMillis()) {
                                    val fmt = SimpleDateFormat("HH:mm:ss", Locale.getDefault())
                                    InfoLine(pal, "下次重试", fmt.format(Date(task.nextRetryAtMillis)))
                                }
                                if (task.createdAtMillis > 0) {
                                    val fmt = SimpleDateFormat("yyyy-MM-dd HH:mm", Locale.getDefault())
                                    InfoLine(pal, "添加时间", fmt.format(Date(task.createdAtMillis)))
                                }
                                if (task.kind == "torrent") {
                                    InfoLine(pal, "已上传", fmtSize(task.uploaded))
                                    val ratio = TaskUiLogic.shareRatio(task.uploaded, task.total)
                                    if (ratio != null) {
                                        InfoLine(pal, "分享率", "%.2f".format(ratio))
                                    }
                                    if (task.active && task.speed <= 0.0 && task.downloaded == 0L) {
                                        Text(
                                            ImportPreviewLogic.magnetStageText(
                                                if (task.createdAtMillis > 0) {
                                                    (System.currentTimeMillis() - task.createdAtMillis) / 1000
                                                } else 0,
                                            ),
                                            color = pal.sub, fontSize = 12.sp,
                                        )
                                    }
                                }
                                if (task.note.isNotEmpty()) InfoLine(pal, "备注", task.note)
                                if (task.tags.isNotEmpty()) {
                                    InfoLine(pal, "标签", task.tags.joinToString(" #", "#"))
                                }
                            }
                        }
                        if (task.segDetail.isNotEmpty() && task.total > 0) {
                            Spacer(Modifier.height(18.dp))
                            val segSummary = SegmentCellsLogic.summarize(task.segDetail)
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Text("分段进度", color = pal.text, fontWeight = FontWeight.SemiBold, fontSize = 14.sp)
                                Spacer(Modifier.weight(1f))
                                Text(
                                    "共 ${segSummary.total} 段",
                                    color = pal.sub, fontSize = 12.sp, fontWeight = FontWeight.SemiBold,
                                )
                            }
                            Spacer(Modifier.height(8.dp))
                            // v0.2.10 一段一格留缝数得清；段太多自动合并（每格约 n 段）
                            SegmentCells(pal, task.segDetail, height = 18.dp)
                            val merged = segSummary.total > SegmentCellsLogic.MAX_CELLS
                            Text(
                                "已完成 ${segSummary.done} 段 · 下载中 ${segSummary.active} 段 · 未开始 ${segSummary.pending} 段" +
                                    if (merged) "（段太多，格子每格合并约 ${(segSummary.total + SegmentCellsLogic.MAX_CELLS - 1) / SegmentCellsLogic.MAX_CELLS} 段）" else "（一格一段，数格子就是段数）",
                                color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 8.dp),
                            )
                            Row(
                                modifier = Modifier.padding(top = 6.dp),
                                horizontalArrangement = Arrangement.spacedBy(14.dp),
                            ) {
                                LegendDot(Color(0xFF1D4ED8), "已完成", pal)
                                LegendDot(Color(0xFF38BDF8), "下载中", pal)
                                LegendDot(Color(0xFF9CA3AF), "未开始", pal)
                            }
                            Text(
                                "段会边下边自动切细，哪慢补哪，所以段数会变多。",
                                color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 6.dp),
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
                                val ceil = TaskUiLogic.niceCeil(peak)
                                val stepX = size.width / (history.size - 1)
                                val path = Path()
                                history.forEachIndexed { i, v ->
                                    val x = i * stepX
                                    val y = size.height - (v / ceil).toFloat() * (size.height - 16f) - 8f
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
                        InfoLine(
                            pal, "完整性",
                            TaskUiLogic.hashState(task.expectedSha256, task.hashSha256, task.hashOk),
                        )
                        if (task.state == "done") {
                            val f = task.path?.takeIf { it.isNotEmpty() && it != "null" }
                                ?.let { java.io.File(it) }
                            val integrity = ToolsLogic.integrityState(
                                hasBaseline = task.total > 0,
                                exists = f?.exists() == true,
                                sizeMatches = f != null && task.total > 0 &&
                                    f.length() == task.total,
                                mtimeMatches = true,
                            )
                            InfoLine(pal, "文件状态", ToolsLogic.integrityText(integrity))
                        }
                        if (!task.expectedSha256.isNullOrEmpty()) {
                            Spacer(Modifier.height(6.dp))
                            Text("期望 SHA-256", color = pal.sub, fontSize = 12.sp)
                            Text(task.expectedSha256, color = pal.text, fontSize = 11.sp, modifier = Modifier.padding(top = 2.dp))
                        }
                        if (!task.hashSha256.isNullOrEmpty()) {
                            Spacer(Modifier.height(6.dp))
                            Text("实际 SHA-256", color = pal.sub, fontSize = 12.sp)
                            Text(task.hashSha256, color = pal.text, fontSize = 11.sp, modifier = Modifier.padding(top = 2.dp))
                        }
                        if (task.sequentialMode) {
                            Text(
                                GuardNetworkLogic.rangeNotice(true, false, true) ?: "",
                                color = pal.sub, fontSize = 12.sp,
                                modifier = Modifier.padding(top = 6.dp),
                            )
                        }
                        if (!UiPrefs.hideSource) {
                            Spacer(Modifier.height(6.dp))
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Text("来源地址", color = pal.sub, fontSize = 12.sp, modifier = Modifier.weight(1f))
                                TextButton(onClick = { showShare = true }) { Text("分享链接") }
                                TextButton(onClick = {
                                    if (!copyLinkSmart(context, task)) showShare = true
                                }) { Text("复制") }
                            }
                            Text(
                                if (UiPrefs.privacyDisplay(context)) {
                                    ShareLinkLogic.maskSensitive(task.url)
                                } else task.url,
                                color = pal.text, fontSize = 12.sp,
                                modifier = Modifier.padding(top = 2.dp),
                            )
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
                        Text(ToolsLogic.deleteRecordLabel(task.state))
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
fun LegendDot(color: Color, label: String, pal: Pal) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Box(
            modifier = Modifier.size(10.dp).clip(RoundedCornerShape(3.dp))
                .background(color),
        )
        Spacer(Modifier.width(4.dp))
        Text(label, color = pal.sub, fontSize = 11.sp)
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

