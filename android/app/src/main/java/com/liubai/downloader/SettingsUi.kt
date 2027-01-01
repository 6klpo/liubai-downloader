package com.liubai.downloader

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.PowerManager
import android.provider.Settings as AndroidSettings
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.ui.graphics.toArgb
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.spring
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.offset
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.FileProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File

// ---------- 设置页（v0.2.3 重组）----------
data class SettingItem(
    val page: String,
    val group: String,
    val title: String,
    val subtitle: String,
    val icon: ImageVector,
)

/** 版本号动态读 PackageInfo（P1-2）：发版只改 build.gradle.kts，不再写死两处。 */
fun appVersionName(context: Context): String = try {
    context.packageManager.getPackageInfo(context.packageName, 0).versionName
        ?.takeIf { it.isNotBlank() } ?: "未知"
} catch (e: Exception) {
    "未知"
}

fun appVersionCode(context: Context): Long = try {
    val info = context.packageManager.getPackageInfo(context.packageName, 0)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) info.longVersionCode
    else @Suppress("DEPRECATION") info.versionCode.toLong()
} catch (e: Exception) {
    0L
}

/**
 * A6：设置保存只回写 tracker 手填层，绝不把合并有效列表整表发回。
 * settings.btTrackers 是核心镜像的订阅层+手填层合并列表；任何一页拨开关都会
 * 把整个 Settings 发回保存，若原样带上合并列表，订阅条目会被核心写进手填层，
 * 之后一键更新订阅也删不掉。本机已知手填层时，这里统一替换成手填层再上交；
 * 未知时原样上交（不拿空串冒充手填层、免得清掉核心里以前手填的），
 * 等用户在种子页明确保存一次手填层后即进入已知状态。
 */
private fun guardedSettingsChange(
    context: Context,
    onSettingsChange: (CoreApi.Settings) -> Unit,
): (CoreApi.Settings) -> Unit = { next ->
    val manual = UiPrefs.trackerManual(context)
    onSettingsChange(
        if (manual != null && next.btTrackers != manual) next.copy(btTrackers = manual)
        else next,
    )
}

/**
 * A8：本地偏好保存失败要回滚界面并报错，不假成功。
 * 先改状态再同步落盘；落盘失败执行 rollback 把状态改回去并弹提示。
 */
private fun saveUiPrefsOrRollback(context: Context, rollback: () -> Unit) {
    if (!UiPrefs.save(context)) {
        rollback()
        Toast.makeText(context, "设置没保存上（本机存储写入失败），已恢复原样", Toast.LENGTH_LONG).show()
    }
}

/**
 * C5：Android 16 高级保护是否开启（反射查，低版本/查不到一律当未开启）。
 * 只用于给侧载更新加针对性提示，不引导绕过、不申请重权限。
 */
private fun advancedProtectionEnabled(context: Context): Boolean {
    if (Build.VERSION.SDK_INT < 36) return false
    return try {
        val cls = Class.forName("android.security.advancedprotection.AdvancedProtectionManager")
        val mgr = context.getSystemService(cls) ?: return false
        val m = cls.getMethod("isAdvancedProtectionEnabled")
        m.invoke(mgr) as? Boolean ?: false
    } catch (e: Throwable) {
        false
    }
}

/**
 * 设置保存读回对账的持久红字状态行：有未存进核心/未确认的改动时
 * 在设置首页和子页顶部一直挂着（不靠 Toast），下一次保存读回一致
 * 由 MainActivity 清除传 null 进来，这里就不渲染。
 */
@Composable
private fun SettingsVerifyWarningLine(warning: String?) {
    if (warning.isNullOrEmpty()) return
    Surface(
        shape = RoundedCornerShape(16.dp),
        color = Color(0xFFD64545).copy(alpha = 0.12f),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Text(
            warning,
            color = Color(0xFFD64545),
            fontSize = 13.sp,
            fontWeight = FontWeight.SemiBold,
            modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp),
        )
    }
}

@Composable
fun SettingsScreen(
    pal: Pal,
    dark: Boolean,
    themeMode: Int,
    accent: Int,
    settings: CoreApi.Settings,
    page: String?,
    hasActiveTasks: Boolean,
    tasks: List<CoreApi.Task>,
    onRefresh: () -> Unit,
    onPage: (String?) -> Unit,
    onThemeModeChange: (Int) -> Unit,
    onAccentChange: (Int) -> Unit,
    onDarkChange: (Boolean) -> Unit,
    onSettingsChange: (CoreApi.Settings) -> Unit,
    verifyWarning: String? = null,
) {
    if (page != null) {
        BackHandler { onPage(null) }
        SettingsSubPage(
            pal, dark, themeMode, accent, settings, page, hasActiveTasks, tasks, onRefresh,
            onBack = { onPage(null) }, onThemeModeChange, onAccentChange, onSettingsChange,
            verifyWarning = verifyWarning,
        )
        return
    }
    var query by remember { mutableStateOf("") }
    val context = LocalContext.current
    val themeLabel = when (themeMode) { 0 -> "跟随系统"; 2 -> "深色模式"; else -> "浅色模式" }
    val packLabel = ThemePacks.getOrElse(UiPrefs.themePack) { ThemePacks[0] }.name
    val accentLabel = AccentColors.getOrElse(accent) { AccentColors[0] }.first
    val items = listOf(
        SettingItem(
            "appearance", "通用", "外观",
            "$themeLabel · $packLabel" + if (UiPrefs.themePack == 0) " · 主题色$accentLabel" else "",
            BdIcons.Moon,
        ),
        SettingItem(
            "clipboard", "通用", "剪贴板识别",
            when {
                !settings.clipboardWatch -> "已关闭，不监听剪贴板"
                settings.clipboardExtensionsSet && settings.clipboardExtensions.isEmpty() ->
                    "全部链接都提示"
                settings.clipboardExtensions.isNotEmpty() ->
                    "只提示 ${settings.clipboardExtensions} 等类型"
                else -> "复制链接自动提示添加"
            },
            BdIcons.Check,
        ),
        SettingItem(
            "download", "下载", "下载设置",
            "${when (settings.segmentMode) { "max" -> "极速分段"; "fixed" -> "固定 ${settings.fixedSegments} 段"; else -> "智能分段" }} · 连接上限 ${settings.threads} · 同时 ${settings.maxConcurrent} 个" +
                (if (settings.speedLimitKbps > 0) " · 限速 ${settings.speedLimitKbps} KB/s" else " · 不限速") +
                (if (settings.mirrorEnabled) " · 自动镜像" else ""),
            BdIcons.Download,
        ),
        SettingItem(
            "classify", "下载", "分类",
            if (settings.classify) "按类型自动分文件夹 · ${settings.categories.size} 个分类" else "全部放一个文件夹",
            BdIcons.Folder,
        ),
        SettingItem("storage", "下载", "存储", settings.downloadDir.ifEmpty { "Download/LiubaiDownloads" }, BdIcons.File),
        SettingItem(
            "network", "网络", "网络与代理",
            if (settings.proxyUrl.isEmpty()) "直连（跟随系统）· 超时 ${settings.connectTimeoutSecs} 秒 · 重试 ${settings.retryCount} 次"
            else "代理 ${SecretVault.redactProxy(settings.proxyUrl)} · 超时 ${settings.connectTimeoutSecs} 秒",
            BdIcons.Search,
        ),
        SettingItem(
            "torrent", "BitTorrent", "种子与磁力",
            when {
                !settings.btEnabled -> "已关闭"
                settings.btSeedEnabled -> "下完自动做种" +
                    if (settings.btSeedRatioX100 > 0) " · 分享率 ${settings.btSeedRatioX100 / 100.0}" else ""
                else -> "下完不做种"
            },
            BdIcons.Magnet,
        ),
        SettingItem(
            "system", "系统", "系统与后台",
            // v0.2.13 通知与系统后台整成一块，通知单独一页删掉
            listOfNotNull(
                if (settings.notifyProgress) "常驻进度" else null,
                if (settings.notifyOnComplete) "完成提醒" else null,
                if (settings.wifiOnly) "仅 WiFi" else null,
                if (settings.lowBatteryPercent > 0) "低电量 ${settings.lowBatteryPercent}% 停" else null,
            ).joinToString(" · ").ifEmpty { "通知 / 保活 / 电池优化 / 仅 WiFi" },
            BdIcons.Settings,
        ),
        SettingItem(
            "backup", "系统", "备份与清理",
            "导出/恢复任务与设置 · 清理已完成记录",
            BdIcons.File,
        ),
        SettingItem(
            "privacy", "系统", "隐私",
            "远程日志同意 · 隐私政策 · 应用锁 · 隐私显示",
            BdIcons.Check,
        ),
        SettingItem(
            "tools", "系统", "工具",
            "文件校验 · 运行日志 · 统计 · 存储清理 · 反馈 · 检查更新",
            BdIcons.Settings,
        ),
        SettingItem("about", "关于", "关于 BlankDown", "版本 ${appVersionName(context)} · AGPL-3.0", BdIcons.Search),
    )
    // 设置搜索单项索引（批7 P1-45）：搜具体设置项直达所在页
    val searchHits = if (query.isBlank()) emptyList() else SettingsSearchIndex.search(query)
    val visibleItems = if (query.isBlank()) items else items.filter { item ->
        searchHits.any { it.page == item.page } ||
            item.title.contains(query) || item.subtitle.contains(query)
    }

    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 12.dp, bottom = 16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        item { Text("设置", color = pal.text, fontSize = 34.sp, fontWeight = FontWeight.Bold, fontFamily = FontFamily.Cursive) }
        if (!verifyWarning.isNullOrEmpty()) {
            item { SettingsVerifyWarningLine(verifyWarning) }
        }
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
        val groups = visibleItems.groupBy { it.group }
        for ((group, groupItems) in groups) {
            item {
                Text(
                    group, color = pal.sub, fontSize = 13.sp, fontWeight = FontWeight.SemiBold,
                    modifier = Modifier.padding(start = 6.dp, top = 4.dp),
                )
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
                                Icon(
                                    BdIcons.Back, contentDescription = null, tint = pal.sub,
                                    modifier = Modifier.size(20.dp).graphicsLayer(rotationZ = 180f),
                                )
                            }
                            if (i < groupItems.lastIndex) {
                                Box(modifier = Modifier.fillMaxWidth().padding(start = 70.dp).height(1.dp).background(pal.line))
                            }
                        }
                    }
                }
            }
        }
        if (searchHits.isNotEmpty()) {
            item {
                Text("具体设置项", color = pal.sub, fontSize = 13.sp, fontWeight = FontWeight.SemiBold,
                    modifier = Modifier.padding(start = 6.dp, top = 4.dp))
            }
            item {
                Surface(shape = RoundedCornerShape(26.dp), color = pal.card, modifier = Modifier.fillMaxWidth()) {
                    Column {
                        searchHits.take(12).forEachIndexed { i, hit ->
                            Row(
                                modifier = Modifier.fillMaxWidth().clickable { onPage(hit.page) }
                                    .padding(horizontal = 16.dp, vertical = 12.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(hit.title, color = pal.text, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                                    Text("在「${items.firstOrNull { it.page == hit.page }?.title ?: hit.page}」里",
                                        color = pal.sub, fontSize = 12.sp)
                                }
                                Icon(BdIcons.Back, contentDescription = null, tint = pal.sub,
                                    modifier = Modifier.size(20.dp).graphicsLayer(rotationZ = 180f))
                            }
                            if (i < minOf(searchHits.size, 12) - 1) {
                                Box(modifier = Modifier.fillMaxWidth().padding(start = 70.dp).height(1.dp).background(pal.line))
                            }
                        }
                    }
                }
            }
        }
        if (visibleItems.isEmpty() && searchHits.isEmpty()) {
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
    hasActiveTasks: Boolean,
    tasks: List<CoreApi.Task>,
    onRefresh: () -> Unit,
    onBack: () -> Unit,
    onThemeModeChange: (Int) -> Unit,
    onAccentChange: (Int) -> Unit,
    onSettingsChange: (CoreApi.Settings) -> Unit,
    verifyWarning: String? = null,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    // A6：所有子页的设置变更先过手填层守卫，合并有效列表不许整表回写
    val guardedChange = guardedSettingsChange(context, onSettingsChange)
    val title = when (page) {
        "appearance" -> "外观"
        "clipboard" -> "剪贴板识别"
        "download" -> "下载设置"
        "classify" -> "分类"
        "storage" -> "存储"
        "network" -> "网络与代理"
        "torrent" -> "种子与磁力"
        "system" -> "系统与后台"
        "backup" -> "备份与清理"
        "privacy" -> "隐私"
        "tools" -> "工具"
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
            Text(title, color = pal.text, fontSize = 24.sp, fontWeight = FontWeight.Bold, fontFamily = FontFamily.Cursive)
        }
        SettingsVerifyWarningLine(verifyWarning)
        Surface(shape = RoundedCornerShape(26.dp), color = pal.card, modifier = Modifier.fillMaxWidth()) {
            Column(modifier = Modifier.padding(20.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
                when (page) {
                    "appearance" -> AppearancePage(pal, themeMode, accent, onThemeModeChange, onAccentChange)
                    "clipboard" -> ClipboardPage(pal, settings, guardedChange)
                    "download" -> DownloadSettingsPage(pal, settings, guardedChange)
                    "classify" -> ClassifyPage(pal, settings, guardedChange)
                    "storage" -> StoragePage(pal, settings, guardedChange)
                    "network" -> NetworkPage(pal, settings, guardedChange)
                    "torrent" -> TorrentPage(pal, settings, guardedChange)
                    "system" -> SystemPage(pal, settings, hasActiveTasks, guardedChange)
                    "backup" -> BackupPage(pal, tasks, settings, guardedChange, onRefresh)
                    "privacy" -> PrivacyPage(pal)
                    "tools" -> ToolsPage(pal, tasks, settings, onRefresh)
                    else -> AboutPage(pal)
                }
            }
        }
    }
}

/** 剪贴板监视扩展名分类卡片：点选整类，手动补充，全部提示/恢复预置。 */
val ClipboardExtGroups = listOf(
    "安装包" to listOf("apk", "xapk", "apks"),
    "压缩包" to listOf("zip", "rar", "7z", "tar", "gz", "xz", "bz2", "zst"),
    "视频" to listOf("mp4", "mkv", "avi", "mov", "webm", "flv", "ts", "rmvb", "m4v"),
    "音乐" to listOf("mp3", "flac", "wav", "aac", "ogg", "m4a", "opus"),
    "文档" to listOf("pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "epub", "mobi"),
    "镜像" to listOf("iso", "img", "dmg"),
    "程序" to listOf("exe", "msi", "dmg"),
    "数据文件" to listOf("dat", "bin"),
    "种子" to listOf("torrent"),
)

@Composable
private fun ClipboardPage(
    pal: Pal,
    settings: CoreApi.Settings,
    onSettingsChange: (CoreApi.Settings) -> Unit,
) {
    val context = LocalContext.current
    SwitchRow(
        pal, "剪贴板识别链接",
        "打开后复制下载链接会提示添加，只看像链接的内容；关掉立刻停止监听剪贴板，不再读取。代价：复制链接时多一次弹窗确认。",
        settings.clipboardWatch,
    ) {
        onSettingsChange(settings.copy(clipboardWatch = it))
    }
    val currentExts = settings.clipboardExtensions.split(',', ' ', ';')
        .map { it.trim().trimStart('.').lowercase() }.filter { it.isNotEmpty() }.toSet()
    val allGroupExts = ClipboardExtGroups.flatMap { it.second }.toSet()
    val manualExts = currentExts - allGroupExts
    val allPrompt = settings.clipboardExtensionsSet && currentExts.isEmpty()

    Text("只提示这些类型", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        when {
            allPrompt -> "当前：全部链接都提示（包括没有扩展名的网页链接）。"
            !settings.clipboardExtensionsSet ->
                "当前：核心默认预置的常用类型，点下面的分类卡片即可改成自己的选择。"
            else -> "当前：只提示选中的类型，磁力链接不受影响。"
        },
        color = pal.sub, fontSize = 12.sp,
    )
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        ClipboardExtGroups.chunked(2).forEach { rowGroups ->
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                rowGroups.forEach { (label, exts) ->
                    val selected = !allPrompt && exts.all { it in currentExts }
                    Surface(
                        shape = RoundedCornerShape(16.dp),
                        color = if (selected) pal.primary else pal.chipBg,
                        modifier = Modifier.weight(1f).clickable {
                            val next = if (selected) currentExts - exts.toSet()
                            else currentExts + exts
                            onSettingsChange(
                                settings.copy(
                                    clipboardExtensions = next.sorted().joinToString(","),
                                    clipboardExtensionsSet = true,
                                ),
                            )
                        },
                    ) {
                        Column(
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                        ) {
                            Text(
                                label,
                                color = if (selected) Color.White else pal.text,
                                fontSize = 14.sp, fontWeight = FontWeight.SemiBold,
                                textAlign = TextAlign.Center,
                            )
                            Text(
                                exts.take(4).joinToString(" ") + if (exts.size > 4) " …" else "",
                                color = if (selected) Color.White.copy(alpha = 0.85f) else pal.sub,
                                fontSize = 11.sp, textAlign = TextAlign.Center,
                            )
                        }
                    }
                }
                if (rowGroups.size == 1) Spacer(Modifier.weight(1f))
            }
        }
    }
    var manualText by remember(settings.clipboardExtensions) {
        mutableStateOf(manualExts.sorted().joinToString(","))
    }
    Text("手动添加扩展名", color = pal.text, fontWeight = FontWeight.SemiBold)
    OutlinedTextField(
        value = manualText,
        onValueChange = { manualText = it },
        placeholder = { Text("分类里没有的，如 exe,dmg；逗号分隔", color = pal.sub, fontSize = 13.sp) },
        shape = RoundedCornerShape(16.dp),
        modifier = Modifier.fillMaxWidth(),
    )
    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Button(
            onClick = {
                val manual = manualText.split(',', ' ', ';', '\n')
                    .map { it.trim().trimStart('.').lowercase() }
                    .filter { it.isNotEmpty() }.toSet()
                val kept = currentExts.intersect(allGroupExts)
                onSettingsChange(
                    settings.copy(
                        clipboardExtensions = (kept + manual).sorted().joinToString(","),
                        clipboardExtensionsSet = true,
                    ),
                )
                Toast.makeText(context, "已保存", Toast.LENGTH_SHORT).show()
            },
            shape = RoundedCornerShape(14.dp),
        ) { Text("保存手动扩展名") }
    }
    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        TextButton(onClick = {
            onSettingsChange(
                settings.copy(clipboardExtensions = "", clipboardExtensionsSet = true),
            )
        }) { Text("全部链接都提示") }
        TextButton(onClick = {
            // 恢复核心预置：清掉手动标记，下次取设置时核心下发预置表
            onSettingsChange(
                settings.copy(clipboardExtensions = "", clipboardExtensionsSet = false),
            )
            Toast.makeText(context, "已恢复默认预置，重新打开设置页查看", Toast.LENGTH_SHORT).show()
        }) { Text("恢复默认预置") }
    }
    Text(
        "填了类型后，剪贴板里只有对应文件链接才自动弹窗；不在范围内的链接（如 .dat 测试文件）会轻提示一句并给「仍然下载」，不会装作没识别。已经下过的、以前忽略过的链接重新复制也会轻提示。自己在应用里复制的链接不会反弹。",
        color = pal.sub, fontSize = 13.sp,
    )
    SwitchRow(pal, "静默下载", "打开后剪贴板识别到链接直接开始下、不弹窗确认；代价是复制到不想下的链接也会被下下来。", settings.silentDownload) {
        onSettingsChange(settings.copy(silentDownload = it))
    }

}

@Composable
private fun AppearancePage(
    pal: Pal,
    themeMode: Int,
    accent: Int,
    onThemeModeChange: (Int) -> Unit,
    onAccentChange: (Int) -> Unit,
) {
    val context = LocalContext.current
    Text("主题模式", color = pal.text, fontWeight = FontWeight.SemiBold)
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        listOf(0 to "跟随系统", 1 to "浅色", 2 to "深色").forEach { (mode, label) ->
            val selected = themeMode == mode
            Surface(
                shape = RoundedCornerShape(16.dp),
                color = if (selected) pal.primary else pal.chipBg,
                modifier = Modifier.clickable { onThemeModeChange(mode) },
            ) {
                Text(
                    label, color = if (selected) Color.White else pal.sub, fontSize = 13.sp,
                    fontWeight = if (selected) FontWeight.Bold else FontWeight.Normal,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 9.dp),
                )
            }
        }
    }
    Text("主题包", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text("整套配色，背景、卡片、主色一起换；选「默认」时用下面的主题色。", color = pal.sub, fontSize = 12.sp)
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        ThemePacks.chunked(3).forEach { rowPacks ->
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                rowPacks.forEach { pack ->
                    val idx = ThemePacks.indexOf(pack)
                    val selected = UiPrefs.themePack == idx
                    Surface(
                        shape = RoundedCornerShape(16.dp),
                        color = if (selected) pal.primary.copy(alpha = 0.14f) else pal.chipBg,
                        modifier = Modifier.weight(1f).clickable {
                            val prevPack = UiPrefs.themePack
                            UiPrefs.themePack = idx
                            saveUiPrefsOrRollback(context) { UiPrefs.themePack = prevPack }
                        },
                    ) {
                        Column(
                            modifier = Modifier.padding(vertical = 10.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                        ) {
                            Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                                Box(Modifier.size(16.dp).clip(CircleShape).background(pack.primary))
                                Box(Modifier.size(16.dp).clip(CircleShape).background(pack.lightBg))
                                Box(Modifier.size(16.dp).clip(CircleShape).background(pack.darkBg))
                            }
                            Text(
                                pack.name,
                                color = if (selected) pal.primary else pal.sub,
                                fontSize = 12.sp,
                                fontWeight = if (selected) FontWeight.Bold else FontWeight.Normal,
                                modifier = Modifier.padding(top = 6.dp),
                            )
                        }
                    }
                }
                repeat(3 - rowPacks.size) { Spacer(Modifier.weight(1f)) }
            }
        }
    }
    if (UiPrefs.themePack == 0) {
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
                            Icon(BdIcons.Check, contentDescription = label, tint = Color.White, modifier = Modifier.size(22.dp))
                        }
                    }
                    Text(label, color = pal.sub, fontSize = 11.sp, modifier = Modifier.padding(top = 4.dp))
                }
            }
        }
    }
    if (UiPrefs.themePack == THEME_PACK_CUSTOM) {
        CustomColorPicker(pal)
    }
    BackgroundPicker(pal)
    SwitchRow(
        pal, "文件大小用 KiB/MiB",
        if (UiPrefs.sizeUnitBinary) "1024 进制，如 1.50 MiB（关掉用 1000 进制的 MB）"
        else "1000 进制，如 1.57 MB（打开用 1024 进制的 MiB）",
        UiPrefs.sizeUnitBinary,
    ) {
        val prev = UiPrefs.sizeUnitBinary
        UiPrefs.sizeUnitBinary = it
        saveUiPrefsOrRollback(context) { UiPrefs.sizeUnitBinary = prev }
    }
    // 滑杆拖动只改状态、松手才落盘（旧版每帧全量写 16 个键）；落盘失败回滚到上次保存值
    var savedFontScale by remember { mutableStateOf(UiPrefs.fontScale) }
    Text("字体大小：${(UiPrefs.fontScale * 100).toInt()}%", color = pal.text, fontWeight = FontWeight.SemiBold)
    NiceSlider(pal,
        value = UiPrefs.fontScale,
        onValueChange = { UiPrefs.fontScale = it },
        onValueChangeFinished = {
            if (UiPrefs.save(context)) savedFontScale = UiPrefs.fontScale
            else {
                UiPrefs.fontScale = savedFontScale
                Toast.makeText(context, "字体大小没保存上，已恢复原样", Toast.LENGTH_LONG).show()
            }
        },
        valueRange = 0.85f..1.3f, steps = 8,
    )
    var savedUiScale by remember { mutableStateOf(UiPrefs.uiScale) }
    Text("界面缩放：${(UiPrefs.uiScale * 100).toInt()}%（间距和图标一起变）", color = pal.text, fontWeight = FontWeight.SemiBold)
    NiceSlider(pal,
        value = UiPrefs.uiScale,
        onValueChange = { UiPrefs.uiScale = it },
        onValueChangeFinished = {
            if (UiPrefs.save(context)) savedUiScale = UiPrefs.uiScale
            else {
                UiPrefs.uiScale = savedUiScale
                Toast.makeText(context, "界面缩放没保存上，已恢复原样", Toast.LENGTH_LONG).show()
            }
        },
        valueRange = 0.85f..1.2f, steps = 6,
    )
    SwitchRow(pal, "紧凑列表", "打开后任务卡片更矮、一屏看更多；关掉是舒适密度，字大一点。", UiPrefs.compactList) {
        val prev = UiPrefs.compactList
        UiPrefs.compactList = it
        saveUiPrefsOrRollback(context) { UiPrefs.compactList = prev }
    }
    SwitchRow(pal, "隐藏任务来源", "打开后列表不显示 HTTP/BT、详情不显示来源地址，截图分享时不泄漏链接。", UiPrefs.hideSource) {
        val prev = UiPrefs.hideSource
        UiPrefs.hideSource = it
        saveUiPrefsOrRollback(context) { UiPrefs.hideSource = prev }
    }
    Text("动画", color = pal.text, fontWeight = FontWeight.SemiBold)
    val motion = UiPrefs.motionSettingState
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        listOf("full" to "完整动画", "reduced" to "减少动画").forEach { (value, label) ->
            val selected = motion == value
            Surface(
                shape = RoundedCornerShape(16.dp),
                color = if (selected) pal.primary else pal.chipBg,
                modifier = Modifier.clickable {
                    UiPrefs.saveMotionSetting(context, value)
                },
            ) {
                Text(
                    label, color = if (selected) Color.White else pal.sub, fontSize = 13.sp,
                    fontWeight = if (selected) FontWeight.Bold else FontWeight.Normal,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 9.dp),
                )
            }
        }
    }
    Text(
        "减少动画会真停滑杆弹簧动画和视频背景播放；系统关了动画缩放或开省电模式时也自动降档。",
        color = pal.sub, fontSize = 13.sp,
    )
}

@Composable
private fun DownloadSettingsPage(pal: Pal, settings: CoreApi.Settings, onSettingsChange: (CoreApi.Settings) -> Unit) {
    val context = LocalContext.current
    Text("分段模式", color = pal.text, fontWeight = FontWeight.SemiBold)
    val segmentModes = listOf(
        Triple("smart", "智能分段（推荐）", "至少保持 8 条连接同时下（连接上限更低时按上限），速度涨了再往上加到上限；服务器限流或报错时会临时减少，恢复后自动回到 8 条。"),
        Triple("max", "极速分段", "尽量切最多段抢速度，保留最小段长；代价是连接多、更费电，服务器可能限流。"),
        Triple("fixed", "固定分段", "每个文件固定切成你选的段数；段数太高对小文件没用，还可能被服务器拒绝。"),
    )
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        segmentModes.forEach { (value, label, desc) ->
            val selected = settings.segmentMode == value
            Surface(
                shape = RoundedCornerShape(16.dp),
                color = if (selected) pal.primary.copy(alpha = 0.14f) else pal.chipBg,
                modifier = Modifier.fillMaxWidth().clickable {
                    onSettingsChange(settings.copy(segmentMode = value))
                },
            ) {
                Column(modifier = Modifier.padding(horizontal = 14.dp, vertical = 10.dp)) {
                    Text(
                        label,
                        color = if (selected) pal.primary else pal.text,
                        fontSize = 14.sp, fontWeight = FontWeight.SemiBold,
                    )
                    Text(desc, color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 2.dp))
                }
            }
        }
    }
    if (settings.segmentMode == "fixed") {
        Text("固定段数：${settings.fixedSegments} 段", color = pal.text, fontWeight = FontWeight.SemiBold)
        NiceSlider(pal, 
            value = settings.fixedSegments.toFloat(),
            onValueChange = {
                onSettingsChange(settings.copy(fixedSegments = it.toInt().coerceIn(1, 128)))
            },
            valueRange = 1f..128f, steps = 126,
        )
    }
    SwitchRow(
        pal, "智能选择线程",
        "打开后连接数自己选：至少 8 条，速度涨就往上加（最多 16 条），涨不动或服务器限流就收回来；关掉后用下面滑杆手动固定。",
        settings.threadsAuto,
    ) { onSettingsChange(settings.copy(threadsAuto = it)) }
    if (!settings.threadsAuto) {
        Text("并发连接上限：${settings.threads}", color = pal.text, fontWeight = FontWeight.SemiBold)
        NiceSlider(pal,
            value = settings.threads.toFloat(),
            onValueChange = { onSettingsChange(settings.copy(threads = it.toInt().coerceIn(1, 128))) },
            valueRange = 1f..128f, steps = 126,
        )
        Text(
            "这是单个任务最多同时开的连接数（1–128）。开太高可能被服务器限流或断开。",
            color = pal.sub, fontSize = 13.sp,
        )
    }
    Text("同时下载任务：${settings.maxConcurrent} 个", color = pal.text, fontWeight = FontWeight.SemiBold)
    NiceSlider(pal, 
        value = settings.maxConcurrent.toFloat(),
        onValueChange = { onSettingsChange(settings.copy(maxConcurrent = it.toInt().coerceIn(1, 10))) },
        valueRange = 1f..10f, steps = 8,
    )
    Text("同时开太多会互相抢带宽、更费电；超出的任务排队等待，前面的下完自动接上。", color = pal.sub, fontSize = 13.sp)
    Text(
        if (settings.speedLimitKbps == 0L) "全局限速：不限速" else "全局限速：${settings.speedLimitKbps} KB/s",
        color = pal.text, fontWeight = FontWeight.SemiBold,
    )
    val speedOptions = listOf(0L, 256L, 512L, 1024L, 2048L, 5120L, 10240L, 51200L)
    val speedIndex = speedOptions.indexOf(settings.speedLimitKbps).coerceAtLeast(0)
    NiceSlider(pal, 
        value = speedIndex.toFloat(),
        onValueChange = {
            onSettingsChange(settings.copy(speedLimitKbps = speedOptions[it.toInt().coerceIn(0, speedOptions.lastIndex)]))
        },
        valueRange = 0f..speedOptions.lastIndex.toFloat(),
        steps = speedOptions.size - 2,
    )
    Text("限速对直链和种子下载合计生效，滑到最左是不限速；开着能给其他应用留带宽，代价是下得慢。单个任务的限速在任务长按菜单里设。", color = pal.sub, fontSize = 13.sp)

    SwitchRow(pal, "下载完校验完整性", "下完做哈希校验并和期望值对照，文件损坏会明确提示；代价是大文件要多花一点时间读盘。", settings.hashCheck) {
        onSettingsChange(settings.copy(hashCheck = it))
    }
    Text("点下载立刻开下，文件大小、分类这些信息在下载同时慢慢补全，不用等探测。", color = pal.sub, fontSize = 13.sp)

    // ---- 自动镜像（v0.2.21）：默认关，开启前先明示代价、确认才开 ----
    Text("自动镜像", color = pal.text, fontWeight = FontWeight.SemiBold)
    var showMirrorConfirm by remember { mutableStateOf(false) }
    SwitchRow(
        pal, "自动镜像",
        "打开后，命中镜像规则的下载链接会自动换到镜像站下载，通常更快、更稳；默认关。打开前会先说明代价，你确认后才开；只对命中规则的链接生效。",
        settings.mirrorEnabled,
    ) { want ->
        if (want) showMirrorConfirm = true
        else onSettingsChange(settings.copy(mirrorEnabled = false))
    }
    if (showMirrorConfirm) {
        AlertDialog(
            onDismissRequest = { showMirrorConfirm = false },
            containerColor = pal.card,
            title = { Text("打开自动镜像？", color = pal.text, fontWeight = FontWeight.Bold) },
            text = {
                Text(
                    "镜像站是第三方服务器：打开后，命中规则的下载会改走镜像站，它能看到你要下的链接和你的 IP 地址。\n\n" +
                        "下载到的文件会做哈希校验，和原文件对不上会自动换源重下，不会把错文件当好文件留着。\n\n" +
                        "只对命中规则的链接生效，其他下载照旧直连；随时可以在这里关掉。",
                    color = pal.sub, fontSize = 13.sp,
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        showMirrorConfirm = false
                        onSettingsChange(settings.copy(mirrorEnabled = true))
                    },
                    shape = RoundedCornerShape(14.dp),
                ) { Text("知道了，打开") }
            },
            dismissButton = {
                TextButton(onClick = { showMirrorConfirm = false }) { Text("先不开") }
            },
        )
    }
    SwitchRow(
        pal, "预置镜像规则",
        "用应用内置的常见站点镜像规则；只在上面的自动镜像打开时生效，关掉就只用下面你自己填的规则。",
        settings.mirrorPresetEnabled,
    ) { onSettingsChange(settings.copy(mirrorPresetEnabled = it)) }
    Text("自定义镜像规则", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "每行一条，格式：名称|匹配|模板。「匹配」写原链接的域名或带 * 的链接样式；「模板」是镜像链接的写法，{url} 代表整个原链接、{path} 代表链接的路径部分。" +
            "# 开头是注释，空行忽略；写错的行会被跳过，不影响其他规则。\n" +
            "示例：\n我的镜像|https://github.com/*/releases/download/*|https://镜像站.example/{url}",
        color = pal.sub, fontSize = 12.sp,
    )
    var mirrorRulesText by remember(settings.mirrorRules) { mutableStateOf(settings.mirrorRules) }
    OutlinedTextField(
        value = mirrorRulesText,
        onValueChange = { mirrorRulesText = it },
        placeholder = { Text("每行一条：名称|匹配|模板", color = pal.sub, fontSize = 13.sp) },
        shape = RoundedCornerShape(16.dp),
        modifier = Modifier.fillMaxWidth().heightIn(min = 96.dp),
    )
    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Button(
            onClick = {
                onSettingsChange(settings.copy(mirrorRules = mirrorRulesText))
                Toast.makeText(context, "已保存", Toast.LENGTH_SHORT).show()
            },
            shape = RoundedCornerShape(14.dp),
        ) { Text("保存镜像规则") }
        if (mirrorRulesText.isNotEmpty() || settings.mirrorRules.isNotEmpty()) {
            TextButton(onClick = {
                mirrorRulesText = ""
                onSettingsChange(settings.copy(mirrorRules = ""))
            }) { Text("清空规则") }
        }
    }
    if (!settings.mirrorEnabled) {
        Text("自动镜像现在是关的：上面的规则先存着，打开总开关后才生效。", color = pal.sub, fontSize = 13.sp)
    }

    // ---- 全局连接上限（v0.2.21）：所有任务合计，8..512 步进 8 ----
    Text("全局连接上限：${settings.globalConnLimit}", color = pal.text, fontWeight = FontWeight.SemiBold)
    NiceSlider(pal,
        value = settings.globalConnLimit.toFloat(),
        onValueChange = { onSettingsChange(settings.copy(globalConnLimit = it.toInt().coerceIn(8, 512))) },
        valueRange = 8f..512f, steps = 62,
    )
    Text(
        "所有任务加起来最多同时开这么多条连接（8–512，每档 8 条），默认 96。防止多任务×多分段把连接数撑爆、被服务器限流或把手机网络拖垮；调太低时多任务会互相排队、变慢。",
        color = pal.sub, fontSize = 13.sp,
    )
}

@Composable
private fun ClassifyPage(pal: Pal, settings: CoreApi.Settings, onSettingsChange: (CoreApi.Settings) -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var editing by remember { mutableStateOf<Int?>(null) } // -1 = 新增
    SwitchRow(pal, "自动分类", "打开后按下面的分类表把文件分文件夹放，找文件方便；关掉全部放下载目录根下。只对新任务生效。", settings.classify) {
        onSettingsChange(settings.copy(classify = it))
    }
    Text("分类表（从上到下匹配，顺序即优先级）", color = pal.text, fontWeight = FontWeight.SemiBold)
    settings.categories.forEachIndexed { i, cat ->
        val dirText = when {
            cat.dir.startsWith("/") -> cat.dir
            cat.dir.isNotEmpty() -> "${settings.downloadDir.ifEmpty { "Download/LiubaiDownloads" }}/${cat.dir}"
            else -> "${settings.downloadDir.ifEmpty { "Download/LiubaiDownloads" }}/${cat.name}"
        }
        Surface(shape = RoundedCornerShape(16.dp), color = pal.chipBg, modifier = Modifier.fillMaxWidth()) {
            Row(modifier = Modifier.padding(14.dp), verticalAlignment = Alignment.CenterVertically) {
                Box(
                    modifier = Modifier.size(36.dp).clip(RoundedCornerShape(11.dp))
                        .background(categoryColor(cat.name).copy(alpha = 0.16f)),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(BdIcons.Folder, contentDescription = null, tint = categoryColor(cat.name), modifier = Modifier.size(20.dp))
                }
                Spacer(Modifier.width(10.dp))
                Column(modifier = Modifier.weight(1f)) {
                    Text(cat.name, color = pal.text, fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
                    Text(
                        if (cat.extensions.isEmpty()) "没匹配上的都归这里" else cat.extensions.joinToString(", "),
                        color = pal.sub, fontSize = 11.sp, maxLines = 2, overflow = TextOverflow.Ellipsis,
                    )
                    Text(dirText, color = pal.sub, fontSize = 11.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
                TextButton(onClick = { editing = i }) { Text("编辑") }
                if (settings.categories.size > 1 &&
                    !ImportPreviewLogic.isFallbackCategory(settings.categories, i)
                ) {
                    TextButton(onClick = {
                        onSettingsChange(settings.copy(categories = settings.categories.filterIndexed { j, _ -> j != i }))
                    }) { Text("删除", color = Color(0xFFEF4444)) }
                } else if (ImportPreviewLogic.isFallbackCategory(settings.categories, i)) {
                    Text("兜底类", color = pal.sub, fontSize = 11.sp)
                }
            }
        }
    }
    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Button(onClick = { editing = -1 }, shape = RoundedCornerShape(14.dp)) { Text("添加分类") }
        TextButton(onClick = {
            scope.launch {
                val msg = withContext(Dispatchers.IO) { CoreApi.createCategoryDirs() }
                Toast.makeText(context, msg, Toast.LENGTH_LONG).show()
            }
        }) { Text("一键建分类目录") }
    }
    Text("目录留空就用分类名当子文件夹；填相对名拼在下载目录下，填 / 开头的是绝对路径。改完对新任务生效，老文件不搬家。", color = pal.sub, fontSize = 13.sp)

    val editIndex = editing
    if (editIndex != null) {
        val existing = if (editIndex >= 0) settings.categories.getOrNull(editIndex) else null
        var name by remember(editIndex) { mutableStateOf(existing?.name ?: "") }
        var exts by remember(editIndex) { mutableStateOf(existing?.extensions?.joinToString(",") ?: "") }
        var dir by remember(editIndex) { mutableStateOf(existing?.dir ?: "") }
        AlertDialog(
            onDismissRequest = { editing = null },
            containerColor = pal.card,
            title = { Text(if (existing == null) "添加分类" else "编辑分类", color = pal.text, fontWeight = FontWeight.Bold) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    OutlinedTextField(
                        value = name, onValueChange = { name = it },
                        label = { Text("分类名") }, singleLine = true,
                        shape = RoundedCornerShape(14.dp), modifier = Modifier.fillMaxWidth(),
                    )
                    OutlinedTextField(
                        value = exts, onValueChange = { exts = it },
                        label = { Text("扩展名（逗号分隔，如 apk,xapk）") },
                        shape = RoundedCornerShape(14.dp), modifier = Modifier.fillMaxWidth(),
                    )
                    OutlinedTextField(
                        value = dir, onValueChange = { dir = it },
                        label = { Text("保存目录（留空用分类名）") }, singleLine = true,
                        shape = RoundedCornerShape(14.dp), modifier = Modifier.fillMaxWidth(),
                    )
                }
            },
            confirmButton = {
                Button(
                    onClick = {
                        val cleanName = name.trim()
                        if (cleanName.isEmpty()) {
                            Toast.makeText(context, "分类名不能为空", Toast.LENGTH_SHORT).show()
                            return@Button
                        }
                        val dup = settings.categories.withIndex()
                            .any { (j, c) -> j != editIndex && c.name == cleanName }
                        if (dup) {
                            Toast.makeText(context, "已经有叫「$cleanName」的分类了", Toast.LENGTH_SHORT).show()
                            return@Button
                        }
                        val rawExts = exts.split(',', ' ', ';', '\n')
                            .map { it.trim() }.filter { it.isNotEmpty() }
                        val invalid = ImportPreviewLogic.invalidExtensions(rawExts)
                        if (invalid.isNotEmpty()) {
                            Toast.makeText(
                                context,
                                "这些扩展名没保存：" + invalid.joinToString("；") { "${it.first}（${it.second}）" },
                                Toast.LENGTH_LONG,
                            ).show()
                        }
                        val cleanExts = rawExts
                            .filter { raw -> invalid.none { it.first == raw } }
                            .map { it.trimStart('.').lowercase() }
                            .filter { it.isNotEmpty() }.distinct()
                        val conflicts = ImportPreviewLogic.categoryConflicts(
                            settings.categories,
                            if (editIndex >= 0) editIndex else settings.categories.size,
                            cleanExts,
                        )
                        if (conflicts.isNotEmpty()) {
                            Toast.makeText(
                                context,
                                "注意：" + conflicts.joinToString("、") {
                                    "${it.ext} 已被前面的「${it.occupiedBy}」占用，轮不到这个分类"
                                },
                                Toast.LENGTH_LONG,
                            ).show()
                        }
                        val cat = CoreApi.Category(cleanName, cleanExts, dir.trim())
                        val newCats = if (editIndex >= 0) {
                            settings.categories.mapIndexed { j, c -> if (j == editIndex) cat else c }
                        } else {
                            // 新分类插到「其他」前面，匹配优先级才轮得到它
                            val idx = settings.categories.indexOfFirst { it.name == "其他" }
                            if (idx < 0) settings.categories + cat
                            else settings.categories.toMutableList().apply { add(idx, cat) }
                        }
                        onSettingsChange(settings.copy(categories = newCats))
                        editing = null
                    },
                    shape = RoundedCornerShape(14.dp),
                ) { Text("保存") }
            },
            dismissButton = { TextButton(onClick = { editing = null }) { Text("取消") } },
        )
    }
}

@Composable
private fun StoragePage(pal: Pal, settings: CoreApi.Settings, onSettingsChange: (CoreApi.Settings) -> Unit) {
    val context = LocalContext.current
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
    var customDir by remember { mutableStateOf("") }
    OutlinedTextField(
        value = customDir,
        onValueChange = { customDir = it },
        placeholder = { Text("自定义目录，如 $downloadRoot/我的下载", color = pal.sub, fontSize = 13.sp) },
        singleLine = true,
        shape = RoundedCornerShape(16.dp),
        modifier = Modifier.fillMaxWidth(),
    )
    Button(
        onClick = {
            val path = customDir.trim()
            if (path.isEmpty()) {
                Toast.makeText(context, "先填目录路径", Toast.LENGTH_SHORT).show()
            } else {
                onSettingsChange(settings.copy(downloadDir = path))
                customDir = ""
            }
        },
        shape = RoundedCornerShape(14.dp),
    ) { Text("用这个目录") }
    SwitchRow(pal, "跟随上次目录", "打开后新建下载默认用上次选的保存目录，省得每次选；关掉每次用上面的保存目录。", settings.followLastDir) {
        onSettingsChange(settings.copy(followLastDir = it))
    }
    Text("同名文件已存在时", color = pal.text, fontWeight = FontWeight.SemiBold)
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        listOf("rename" to "自动改名", "overwrite" to "覆盖", "skip" to "跳过").forEach { (value, label) ->
            val selected = settings.fileExists == value
            Surface(
                shape = RoundedCornerShape(16.dp),
                color = if (selected) pal.primary else pal.chipBg,
                modifier = Modifier.clickable { onSettingsChange(settings.copy(fileExists = value)) },
            ) {
                Text(
                    label, color = if (selected) Color.White else pal.sub, fontSize = 13.sp,
                    fontWeight = if (selected) FontWeight.Bold else FontWeight.Normal,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 9.dp),
                )
            }
        }
    }

    Text("新任务下到新目录，老任务文件不搬家。开启自动分类时文件进类型子文件夹。目录建不了会直接报错，不会偷偷换地方。", color = pal.sub, fontSize = 13.sp)
    val spaceText = remember(settings.downloadDir) {
        try {
            val dir = File(settings.downloadDir.ifEmpty {
                Environment.getExternalStoragePublicDirectory(
                    Environment.DIRECTORY_DOWNLOADS,
                ).absolutePath + "/LiubaiDownloads"
            })
            val stat = android.os.StatFs(dir.absolutePath)
            val available = stat.availableBytes
            val level = ToolsLogic.spaceLevel(available, 0)
            "可用空间 ${fmtSize(available)}" + when (level) {
                ToolsLogic.SpaceLevel.RED -> "（很紧张，大文件可能下不完）"
                ToolsLogic.SpaceLevel.ORANGE -> "（偏紧，注意大文件）"
                ToolsLogic.SpaceLevel.YELLOW -> "（还行）"
                ToolsLogic.SpaceLevel.GREEN -> "（充足）"
            }
        } catch (e: Exception) {
            "可用空间读不到"
        }
    }
    Text(spaceText, color = pal.sub, fontSize = 13.sp)
    Text(
        "目录迁移（把老文件搬到新目录并更新记录）当前版本还没做，改目录只对新任务生效。",
        color = pal.sub, fontSize = 13.sp,
    )
}

@Composable
private fun NetworkPage(pal: Pal, settings: CoreApi.Settings, onSettingsChange: (CoreApi.Settings) -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var proxyText by remember(settings.proxyUrl) { mutableStateOf(settings.proxyUrl) }
    var testingProxy by remember { mutableStateOf(false) }
    // 代理里带账号密码时默认密码样式遮住，可手动显示
    var proxyVisible by remember { mutableStateOf(false) }
    val proxyHasPassword = proxyText.contains("@") &&
        proxyText.substringBefore("@").substringAfter("://", "").contains(":")
    Text("代理服务器", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "直链下载走哪个代理。跟随系统就是用手机/魔法软件开的系统代理；" +
            "本机端口是给手机上开着的代理软件用的，点卡片直接填好。填错会连不上下载。",
        color = pal.sub, fontSize = 12.sp,
    )
    // 跟随系统 + 本机常用端口卡片
    val proxyCards = listOf(
        Triple("跟随系统", "留空", ""),
        Triple("本机 7890", "http", "http://127.0.0.1:7890"),
        Triple("本机 1080", "socks5h", "socks5h://127.0.0.1:1080"),
        Triple("本机 7891", "http", "http://127.0.0.1:7891"),
        Triple("本机 10809", "socks5h", "socks5h://127.0.0.1:10809"),
        Triple("本机 10808", "socks5h", "socks5h://127.0.0.1:10808"),
    )
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        proxyCards.chunked(3).forEach { rowCards ->
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                rowCards.forEach { (label, sub, value) ->
                    val selected = settings.proxyUrl == value
                    Surface(
                        shape = RoundedCornerShape(16.dp),
                        color = if (selected) pal.primary else pal.chipBg,
                        modifier = Modifier.weight(1f).clickable {
                            proxyText = value
                            onSettingsChange(settings.copy(proxyUrl = value))
                        },
                    ) {
                        Column(
                            modifier = Modifier.padding(vertical = 9.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                        ) {
                            Text(
                                label,
                                color = if (selected) Color.White else pal.text,
                                fontSize = 13.sp, fontWeight = FontWeight.SemiBold,
                                textAlign = TextAlign.Center,
                            )
                            Text(
                                sub,
                                color = if (selected) Color.White.copy(alpha = 0.85f) else pal.sub,
                                fontSize = 11.sp, textAlign = TextAlign.Center,
                            )
                        }
                    }
                }
            }
        }
    }
    OutlinedTextField(
        value = proxyText,
        onValueChange = { proxyText = it },
        placeholder = { Text("手动填，如 http://127.0.0.1:7890", color = pal.sub, fontSize = 13.sp) },
        singleLine = true,
        visualTransformation = if (proxyHasPassword && !proxyVisible) {
            PasswordVisualTransformation()
        } else {
            VisualTransformation.None
        },
        trailingIcon = if (proxyHasPassword) {
            {
                TextButton(onClick = { proxyVisible = !proxyVisible }) {
                    Text(if (proxyVisible) "隐藏" else "显示", fontSize = 12.sp)
                }
            }
        } else {
            null
        },
        shape = RoundedCornerShape(16.dp),
        modifier = Modifier.fillMaxWidth(),
    )
    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Button(
            onClick = { onSettingsChange(settings.copy(proxyUrl = proxyText.trim())) },
            shape = RoundedCornerShape(14.dp),
        ) { Text("保存代理") }
        Button(
            onClick = {
                if (testingProxy) return@Button
                testingProxy = true
                scope.launch {
                    val msg = withContext(Dispatchers.IO) {
                        CoreApi.testProxy(proxyText.trim())
                    }
                    testingProxy = false
                    Toast.makeText(context, msg, Toast.LENGTH_LONG).show()
                }
            },
            shape = RoundedCornerShape(14.dp),
        ) { Text(if (testingProxy) "测试中…" else "测试代理连接") }
        TextButton(onClick = {
            proxyText = ""
            onSettingsChange(settings.copy(proxyUrl = ""))
        }) { Text("清除（跟随系统）") }
    }
    Text(
        GuardNetworkLogic.vpnStatusText(DownloadService.isVpnActive(context)) +
            "。开魔法下国内文件卡/403 时：把魔法切到规则模式（国内直连），" +
            "或在魔法软件的分应用代理里把 BlankDown 排除；下国外文件再切回来。",
        color = pal.sub, fontSize = 13.sp,
    )
    SwitchRow(
        pal, "断网自动重试",
        "断网/切网后自动接着下，不用手动点继续；关掉断网就停在失败等你处理。",
        settings.networkAutoRetry,
    ) { onSettingsChange(settings.copy(networkAutoRetry = it)) }
    if (settings.proxyPasswordNeedsRefill) {
        Text(
            "代理密码解不开了（换机或系统密钥失效），请把带密码的完整代理地址重新填一遍再保存；不重填的话代理会因没密码连不上。",
            color = Color(0xFFEF4444), fontSize = 13.sp, fontWeight = FontWeight.SemiBold,
        )
    }
    Text(
        "支持 http://、socks5:// 和 socks5h:// 代理（本机卡片用 socks5h，域名交给代理软件解析，开魔法时更稳），可带账号密码（输入框会遮住密码）；只影响直链下载，种子连接不走这里。" +
            "密码用系统 Keystore 加密存在本机（不可导出、不进备份和导出文件），换手机后要重新填。",
        color = pal.sub, fontSize = 13.sp,
    )
    Text("连接超时：${settings.connectTimeoutSecs} 秒", color = pal.text, fontWeight = FontWeight.SemiBold)
    NiceSlider(pal, 
        value = settings.connectTimeoutSecs.toFloat(),
        onValueChange = { onSettingsChange(settings.copy(connectTimeoutSecs = it.toInt().coerceIn(3, 120))) },
        valueRange = 3f..60f, steps = 56,
    )
    Text("失败重试：${settings.retryCount} 次", color = pal.text, fontWeight = FontWeight.SemiBold)
    NiceSlider(pal, 
        value = settings.retryCount.toFloat(),
        onValueChange = { onSettingsChange(settings.copy(retryCount = it.toInt().coerceIn(0, 20))) },
        valueRange = 0f..20f, steps = 19,
    )
    Text("重试间隔：${settings.retryIntervalSecs} 秒", color = pal.text, fontWeight = FontWeight.SemiBold)
    NiceSlider(pal, 
        value = settings.retryIntervalSecs.toFloat(),
        onValueChange = { onSettingsChange(settings.copy(retryIntervalSecs = it.toInt().coerceIn(1, 60))) },
        valueRange = 1f..60f, steps = 58,
    )
    Text("一段下载失败后等这么久再重试，网络抖动时别太频繁。", color = pal.sub, fontSize = 13.sp)
    Text(
        "关于 WiFi+移动数据双通道（聚合网卡）：安卓应用层没法把两个网络绑成一条连接一起下，那是系统/厂商层的功能，应用里加开关也是假的，所以不加。咱们靠多段并发把单条网络跑满；想双通道加速，开手机系统自带的双通道/网络加速功能即可。",
        color = pal.sub, fontSize = 13.sp,
    )
    Text("浏览器标识（User-Agent）", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "有些站点按标识给不同文件或限速。智能适配自带测速：大文件时把 5 个标识并行各拉一小段选最快的，" +
            "记住这个站点 7 天；小文件不测，不浪费流量。",
        color = pal.sub, fontSize = 12.sp,
    )
    val uaOptions = listOf(
        "chrome" to "Chrome", "firefox" to "Firefox", "edge" to "Edge",
        "safari" to "Safari", "blankdown" to "BlankDown", "custom" to "自定义",
    )
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        // 智能适配置顶整行
        val smartSelected = settings.userAgent == "smart"
        Surface(
            shape = RoundedCornerShape(16.dp),
            color = if (smartSelected) pal.primary else pal.chipBg,
            modifier = Modifier.fillMaxWidth().clickable {
                onSettingsChange(settings.copy(userAgent = "smart"))
            },
        ) {
            Text(
                "智能适配（推荐）",
                color = if (smartSelected) Color.White else pal.sub, fontSize = 13.sp,
                fontWeight = if (smartSelected) FontWeight.Bold else FontWeight.Normal,
                textAlign = TextAlign.Center,
                modifier = Modifier.fillMaxWidth().padding(vertical = 10.dp),
            )
        }
        uaOptions.chunked(3).forEach { rowOptions ->
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                rowOptions.forEach { (value, label) ->
                    val selected = settings.userAgent == value
                    Surface(
                        shape = RoundedCornerShape(16.dp),
                        color = if (selected) pal.primary else pal.chipBg,
                        modifier = Modifier.weight(1f).clickable {
                            onSettingsChange(settings.copy(userAgent = value))
                        },
                    ) {
                        Text(
                            label, color = if (selected) Color.White else pal.sub, fontSize = 13.sp,
                            fontWeight = if (selected) FontWeight.Bold else FontWeight.Normal,
                            textAlign = TextAlign.Center,
                            modifier = Modifier.fillMaxWidth().padding(vertical = 9.dp),
                        )
                    }
                }
            }
        }
    }
    if (settings.userAgent == "custom") {
        var uaText by remember(settings.userAgentCustom) { mutableStateOf(settings.userAgentCustom) }
        OutlinedTextField(
            value = uaText,
            onValueChange = { uaText = it },
            placeholder = { Text("粘贴完整的 User-Agent", color = pal.sub, fontSize = 13.sp) },
            shape = RoundedCornerShape(16.dp),
            modifier = Modifier.fillMaxWidth(),
        )
        Button(
            onClick = { onSettingsChange(settings.copy(userAgentCustom = uaText.trim())) },
            shape = RoundedCornerShape(14.dp),
        ) { Text("保存自定义标识") }
    }


}

@Composable
private fun TorrentPage(pal: Pal, settings: CoreApi.Settings, onSettingsChange: (CoreApi.Settings) -> Unit) {
    val context = LocalContext.current
    SwitchRow(pal, "启用种子/磁力", "打开才能下磁力和 .torrent；关掉后添加会直接报已关闭，已在下的种子任务也会停。", settings.btEnabled) {
        onSettingsChange(settings.copy(btEnabled = it))
    }
    SwitchRow(pal, "下完自动做种", "打开后下完继续上传分享给别人；代价是费流量费电，关掉下完就停。", settings.btSeedEnabled) {
        onSettingsChange(settings.copy(btSeedEnabled = it))
    }
    Text(
        "计费网络（移动数据/计费热点）默认暂停做种，连回不计费网络自动继续；" +
            "想在计费网络硬做种，暂停后手动点继续即可（本次不再被守护覆盖）。",
        color = pal.sub, fontSize = 13.sp,
    )
    Text(
        if (settings.btSeedRatioX100 == 0L) "分享率上限：不限"
        else "分享率上限：${settings.btSeedRatioX100 / 100.0}（上传量达到文件大小的 ${settings.btSeedRatioX100 / 100.0} 倍停）",
        color = pal.text, fontWeight = FontWeight.SemiBold,
    )
    val ratioOptions = listOf(0L, 50L, 100L, 150L, 200L, 300L, 500L)
    val ratioIndex = ratioOptions.indexOf(settings.btSeedRatioX100).coerceAtLeast(0)
    NiceSlider(pal, 
        value = ratioIndex.toFloat(),
        onValueChange = {
            onSettingsChange(settings.copy(btSeedRatioX100 = ratioOptions[it.toInt().coerceIn(0, ratioOptions.lastIndex)]))
        },
        valueRange = 0f..ratioOptions.lastIndex.toFloat(),
        steps = ratioOptions.size - 2,
    )
    Text(
        if (settings.btSeedTimeMins == 0L) "做种时长上限：不限"
        else "做种时长上限：${settings.btSeedTimeMins} 分钟（从下完算起）",
        color = pal.text, fontWeight = FontWeight.SemiBold,
    )
    val timeOptions = listOf(0L, 30L, 60L, 180L, 360L, 720L, 1440L)
    val timeIndex = timeOptions.indexOf(settings.btSeedTimeMins).coerceAtLeast(0)
    NiceSlider(pal, 
        value = timeIndex.toFloat(),
        onValueChange = {
            onSettingsChange(settings.copy(btSeedTimeMins = timeOptions[it.toInt().coerceIn(0, timeOptions.lastIndex)]))
        },
        valueRange = 0f..timeOptions.lastIndex.toFloat(),
        steps = timeOptions.size - 2,
    )
    Text(
        if (settings.btUploadLimitKbps == 0L) "上传限速：不限速"
        else "上传限速：${settings.btUploadLimitKbps} KB/s",
        color = pal.text, fontWeight = FontWeight.SemiBold,
    )
    val upOptions = listOf(0L, 128L, 256L, 512L, 1024L, 2048L, 5120L)
    val upIndex = upOptions.indexOf(settings.btUploadLimitKbps).coerceAtLeast(0)
    NiceSlider(pal, 
        value = upIndex.toFloat(),
        onValueChange = {
            onSettingsChange(settings.copy(btUploadLimitKbps = upOptions[it.toInt().coerceIn(0, upOptions.lastIndex)]))
        },
        valueRange = 0f..upOptions.lastIndex.toFloat(),
        steps = upOptions.size - 2,
    )
    SwitchRow(pal, "DHT 找源", "打开后不用 tracker 也能找到 peer，冷门种子更容易下；代价是多一点网络开销，改完重启应用生效。", settings.btDht) {
        onSettingsChange(settings.copy(btDht = it))
    }
    // A6：手填层与订阅层分开。编辑框只装手填层，保存只回写手填层；
    // settings.btTrackers 是订阅+手填合并的有效列表，只读展示，绝不整表发回，
    // 否则订阅条目会被复制进手填层、一键更新后也删不掉旧的。
    var manualKnown by remember { mutableStateOf(UiPrefs.trackerManual(context) != null) }
    var trackers by remember {
        mutableStateOf(UiPrefs.trackerManual(context) ?: "")
    }
    Text("我手填的 Tracker（每行一个）", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "手填的和一键更新拉来的订阅列表是两层：一键更新只换订阅层，不会冲掉手填的；" +
            "保存这里也只改手填层。私有种子只用自带 Tracker，不外加这两层。",
        color = pal.sub, fontSize = 13.sp,
    )
    if (!manualKnown) {
        Text(
            "还没在本机保存过手填层：以前手填的（如有）混在下面生效列表里分不出来。" +
                "点「保存手填 Tracker」后以框里内容为准，所以保存前先把要保留的手填条目填进来；" +
                "只想用订阅列表就保持空框保存。订阅层不受这里影响。",
            color = pal.sub, fontSize = 13.sp,
        )
    }
    OutlinedTextField(
        value = trackers,
        onValueChange = { trackers = it },
        placeholder = { Text("udp://tracker.example.com:6969/announce", color = pal.sub, fontSize = 13.sp) },
        shape = RoundedCornerShape(16.dp),
        modifier = Modifier.fillMaxWidth(),
        minLines = 3,
    )
    val scope = rememberCoroutineScope()
    var updatingTrackers by remember { mutableStateOf(false) }
    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Button(
            onClick = {
                val report = ImportPreviewLogic.validateTrackers(trackers)
                if (report.badLines.isNotEmpty()) {
                    // A8：有坏行就不提交、不报成功，原文留在框里改
                    Toast.makeText(
                        context,
                        "没保存：第 ${report.badLines.joinToString("、")} 行格式不对，改好再保存",
                        Toast.LENGTH_LONG,
                    ).show()
                    return@Button
                }
                val (capped, over) = ImportPreviewLogic.capTrackers(report.valid)
                val manualText = capped.joinToString("\n")
                if (!UiPrefs.saveTrackerManual(context, manualText)) {
                    Toast.makeText(
                        context, "手填 Tracker 没保存上（本机存储写入失败），没提交给下载核心",
                        Toast.LENGTH_LONG,
                    ).show()
                    return@Button
                }
                manualKnown = true
                trackers = manualText
                onSettingsChange(settings.copy(btTrackers = manualText))
                Toast.makeText(
                    context,
                    "手填 Tracker 已提交保存（${report.summary()}" +
                        if (over > 0) "，超 64 条截断 $over 条" else "" +
                        "）。核心没确认保存时会提示并回滚；重启应用后新会话生效",
                    Toast.LENGTH_LONG,
                ).show()
            },
            shape = RoundedCornerShape(14.dp),
        ) { Text("保存手填 Tracker") }
        Button(
            onClick = {
                if (updatingTrackers) return@Button
                updatingTrackers = true
                scope.launch {
                    val (msg, fresh) = withContext(Dispatchers.IO) { CoreApi.updateTrackers() }
                    updatingTrackers = false
                    // A6：一键更新只换核心的订阅层。fresh 是合并有效列表，
                    // 绝不写进编辑框、绝不 onSettingsChange 整表发回（那会污染手填层）。
                    Toast.makeText(
                        context,
                        msg + if (fresh != null) " 手填层没动，生效列表重新打开本页刷新。" else "",
                        Toast.LENGTH_LONG,
                    ).show()
                }
            },
            shape = RoundedCornerShape(14.dp),
        ) { Text(if (updatingTrackers) "更新中…" else "一键更新订阅 Tracker") }
    }
    val effectiveLines = settings.btTrackers.lines().filter { it.isNotBlank() }
    var showEffective by remember { mutableStateOf(false) }
    // 刚保存过设置时本地 btTrackers 暂时是手填层（守卫只回写手填层），
    // 合并列表要等核心下次下发才刷新；订阅层仍在核心里，没被删，别误报条数。
    val effectiveStale = manualKnown && settings.btTrackers == trackers
    Text(
        if (effectiveStale) "生效列表待核心刷新（订阅层+手填层合并，只读；订阅层没被删）"
        else "当前生效 ${effectiveLines.size} 条（订阅层+手填层合并，只读）",
        color = pal.text, fontWeight = FontWeight.SemiBold,
        modifier = Modifier.clickable { showEffective = !showEffective },
    )
    if (showEffective) {
        Text(
            effectiveLines.joinToString("\n").ifEmpty { "（空：新种子只靠 DHT 和自带 Tracker）" },
            color = pal.sub, fontSize = 12.sp,
        )
    }
    Text(
        "已内置一批公开 Tracker，一键更新会联网拉最新列表替换订阅层；手动填的保存后重启应用（新会话）生效。" +
            "安卓版走 DHT 和 HTTP tracker，HTTPS tracker 保留但不生效。",
        color = pal.sub, fontSize = 13.sp,
    )
}

@Composable
private fun SystemPage(pal: Pal, settings: CoreApi.Settings, hasActiveTasks: Boolean, onSettingsChange: (CoreApi.Settings) -> Unit) {
    val context = LocalContext.current
    SwitchRow(pal, "下载时保持屏幕常亮", "打开后下载中屏幕不自动熄；锁屏/后台防休眠的唤醒锁下载中始终持有，不用开这个。代价是明显费电。", settings.keepAwake) {
        onSettingsChange(settings.copy(keepAwake = it))
    }
    SwitchRow(pal, "仅 WiFi 下载", "按计费口径判：计费网络（移动数据/计费热点）自动暂停、连回不计费网络自动继续；无外网的 WiFi 也会暂停等待。不限量套餐系统报不计费会放行。做种也一并停。", settings.wifiOnly) {
        onSettingsChange(settings.copy(wifiOnly = it))
        if (it) DownloadService.ensureRunning(context)
    }
    Text(
        if (settings.lowBatteryPercent == 0) "低电量自动停止：关闭（电量再低也继续下）"
        else "低电量自动停止：电量低于 ${settings.lowBatteryPercent}% 且没充电时暂停，充电或电量恢复后继续（手动继续的不覆盖）",
        color = pal.text, fontWeight = FontWeight.SemiBold,
    )
    val batteryOptions = listOf(0, 5, 10, 15, 20, 30, 50)
    val batteryIndex = batteryOptions.indexOf(settings.lowBatteryPercent).coerceAtLeast(0)
    NiceSlider(pal, 
        value = batteryIndex.toFloat(),
        onValueChange = {
            val v = batteryOptions[it.toInt().coerceIn(0, batteryOptions.lastIndex)]
            onSettingsChange(settings.copy(lowBatteryPercent = v))
            if (v > 0) DownloadService.ensureRunning(context)
        },
        valueRange = 0f..batteryOptions.lastIndex.toFloat(),
        steps = batteryOptions.size - 2,
    )
    SwitchRow(pal, "启动时继续未完成", "打开后打开应用自动继续上次暂停的任务（失败的不自动重试）；代价是可能一开应用就开始费流量。", settings.resumeOnStart) {
        onSettingsChange(settings.copy(resumeOnStart = it))
    }
    // 电池优化：只显示状态 + 跳转按钮 + 一句说明（用户定：不做整页诊断）
    var tick by remember { mutableStateOf(0) }
    LaunchedEffect(Unit) {
        while (true) {
            delay(2000)
            tick++
        }
    }
    val ignoringBattery = remember(tick) {
        try {
            val pm = context.getSystemService(PowerManager::class.java)
            pm?.isIgnoringBatteryOptimizations(context.packageName) ?: false
        } catch (e: Exception) {
            false
        }
    }
    Text("后台下载", color = pal.text, fontWeight = FontWeight.SemiBold)
    Row(verticalAlignment = Alignment.CenterVertically) {
        Column(modifier = Modifier.weight(1f)) {
            Text(
                if (ignoringBattery) "电池优化：已允许后台运行" else "电池优化：未放行",
                color = pal.text, fontSize = 14.sp, fontWeight = FontWeight.SemiBold,
            )
            Text(
                "没放行时系统可能在后台杀掉下载，放行后后台下载更稳。",
                color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 2.dp),
            )
        }
        if (!ignoringBattery) {
            Button(onClick = { openBatterySettings(context) }, shape = RoundedCornerShape(14.dp)) {
                Text("打开电池设置")
            }
        }
    }



    // v0.2.13 通知开关并入系统与后台（通知单独一页已删）
    Text("通知与自动打开", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "权限都推迟到用到时才问：通知在第一次下载时问，安装未知应用在打开自动安装时问，" +
            "电池放行只在这里引导。拒绝也能正常下载，只是通知栏看不到进度和完成提醒。",
        color = pal.sub, fontSize = 13.sp,
    )
    val notifyGranted = remember(tick) {
        Build.VERSION.SDK_INT < 33 ||
            context.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) ==
            android.content.pm.PackageManager.PERMISSION_GRANTED
    }
    Row(verticalAlignment = Alignment.CenterVertically) {
        Column(modifier = Modifier.weight(1f)) {
            Text(
                if (notifyGranted) "通知权限：已允许" else "通知权限：未允许",
                color = pal.text, fontSize = 14.sp, fontWeight = FontWeight.SemiBold,
            )
            Text(
                if (notifyGranted) "下载中常驻进度和完成提醒能正常显示。"
                else "没允许的话通知栏什么都看不到，点右边去允许。",
                color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 2.dp),
            )
        }
        if (!notifyGranted) {
            // C5：权限不在首启硬弹，只在用到时情境申请；问过且被永久拒绝
            // （不再显示说明）时系统框点了也没反应，直接去系统设置。
            val act = context as? android.app.Activity
            val permanentlyDenied = act != null && Build.VERSION.SDK_INT >= 33 &&
                UiPrefs.notifyAsked(context) &&
                !act.shouldShowRequestPermissionRationale(
                    android.Manifest.permission.POST_NOTIFICATIONS,
                )
            Button(
                onClick = {
                    if (act != null && Build.VERSION.SDK_INT >= 33 && !permanentlyDenied) {
                        UiPrefs.markNotifyAsked(context)
                        act.requestPermissions(
                            arrayOf(android.Manifest.permission.POST_NOTIFICATIONS), 1,
                        )
                    } else {
                        openNotificationSettings(context)
                    }
                },
                shape = RoundedCornerShape(14.dp),
            ) { Text(if (permanentlyDenied) "去系统设置允许" else "允许通知") }
        }
    }
    // 功课第 2 件（2026-12-29）通知自检行：权限给了但通知栏还是没有，多半是
    // 应用级通知或下载进度渠道被用户在系统设置里关了（createNotificationChannel
    // 再调也打不开，用户设置优先）。自检一眼定位，被关时给直达设置真按钮。
    val notifyHealth = remember(tick) { notifyHealthOf(context) }
    Row(verticalAlignment = Alignment.CenterVertically) {
        Column(modifier = Modifier.weight(1f)) {
            Text(
                "通知自检：" + GuardNetworkLogic.notifyHealthText(notifyHealth),
                color = pal.text, fontSize = 14.sp, fontWeight = FontWeight.SemiBold,
            )
            Text(
                when (notifyHealth) {
                    GuardNetworkLogic.NotifyHealth.OK ->
                        "应用通知和各渠道都没被系统关，通知栏能正常显示。"
                    GuardNetworkLogic.NotifyHealth.PROGRESS_CHANNEL_FOLDED,
                    GuardNetworkLogic.NotifyHealth.EVENT_CHANNEL_FOLDED ->
                        "渠道被改成静默/折叠，通知会进静默区看着像没发。点右边直达渠道设置改回默认。"
                    else -> "点右边直达系统设置打开。"
                },
                color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 2.dp),
            )
        }
        if (notifyHealth != GuardNetworkLogic.NotifyHealth.OK) {
            Button(
                onClick = {
                    if (notifyHealth == GuardNetworkLogic.NotifyHealth.APP_DISABLED) {
                        openNotificationSettings(context)
                    } else {
                        openChannelNotificationSettings(context)
                    }
                },
                shape = RoundedCornerShape(14.dp),
            ) { Text("去打开") }
        }
    }
    val exactGranted = remember(tick) { exactAlarmGranted(context) }
    Row(verticalAlignment = Alignment.CenterVertically) {
        Column(modifier = Modifier.weight(1f)) {
            Text(
                if (exactGranted) "精确闹钟：已允许" else "精确闹钟：未允许",
                color = pal.text, fontSize = 14.sp, fontWeight = FontWeight.SemiBold,
            )
            Text(
                if (exactGranted) "定时下载能准时开始。"
                else "没允许时定时下载可能晚几分钟开始（普通闹钟），点右边去允许。",
                color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 2.dp),
            )
        }
        if (!exactGranted) {
            Button(onClick = { openExactAlarmSettings(context) }, shape = RoundedCornerShape(14.dp)) {
                Text("去允许")
            }
        }
    }
    SwitchRow(pal, "常驻进度通知", "下载中在通知栏常驻显示总进度和速度；关掉只留系统要求的最低保活通知，完成/失败提醒照常。", settings.notifyProgress) {
        onSettingsChange(settings.copy(notifyProgress = it))
        if (it && hasActiveTasks) DownloadService.ensureRunning(context)
    }
    SwitchRow(pal, "下载完成通知", "任务下完时发一条系统通知，应用在后台也能收到；关掉就只能打开应用看。", settings.notifyOnComplete) {
        onSettingsChange(settings.copy(notifyOnComplete = it))
    }
    SwitchRow(pal, "下完自动打开", "普通文件下完自动用对应应用打开。只在 BlankDown 前台时跳，后台下完只在通知里给「打开」按钮，不打断你。默认关。", settings.autoOpenOnComplete) {
        onSettingsChange(settings.copy(autoOpenOnComplete = it))
    }
    SwitchRow(pal, "APK 下完自动安装", "APK 下完自动拉起系统安装器，最后一步仍由你在系统界面确认，不会静默安装。后台下完只在通知里给「安装」按钮。默认关。", settings.autoInstallApk) {
        onSettingsChange(settings.copy(autoInstallApk = it))
        // 打开时就查安装权限，没给当场引导，别等下完才发现没触发（v0.2.13）
        if (it && Build.VERSION.SDK_INT >= 26 && !context.packageManager.canRequestPackageInstalls()) {
            Toast.makeText(context, "还要允许 BlankDown 安装未知应用，自动安装才能拉起安装器", Toast.LENGTH_LONG).show()
            try {
                context.startActivity(
                    Intent(AndroidSettings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:${context.packageName}"))
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                )
            } catch (e: Exception) { openAppDetails(context) }
        }
    }
    if (advancedProtectionEnabled(context)) {
        Text(
            "检测到系统高级保护已开启：它会拦侧载安装和更新，APK 下完也可能装不上，" +
                "已装的 BlankDown 不受影响。要装新版，先在系统设置里暂停高级保护再安装，" +
                "装完记得恢复；不要为装应用去关 Play Protect。",
            color = pal.sub, fontSize = 13.sp,
        )
    }
    SwitchRow(pal, "下载失败通知", "任务失败时发一条系统通知并带失败原因，方便及时重试；关掉失败了也不提醒。", settings.notifyOnError) {
        onSettingsChange(settings.copy(notifyOnError = it))
    }
    SwitchRow(pal, "提示音", "完成/失败通知响一声（常驻进度不响）；关掉只弹通知不响。", UiPrefs.notifySound) {
        val prev = UiPrefs.notifySound
        UiPrefs.notifySound = it
        saveUiPrefsOrRollback(context) { UiPrefs.notifySound = prev }
    }
    SwitchRow(pal, "震动", "完成/失败通知震一下；关掉不震。", UiPrefs.notifyVibrate) {
        val prev = UiPrefs.notifyVibrate
        UiPrefs.notifyVibrate = it
        saveUiPrefsOrRollback(context) { UiPrefs.notifyVibrate = prev }
    }
    SwitchRow(pal, "远程日志", "默认开（同意后）：每次下载的关键事件脱敏后上传改进下载。链接只记域名；关掉立刻停止并删本地队列。同意状态和隐私政策在「隐私」页。", UiPrefs.remoteLogEnabled) {
        val prev = UiPrefs.remoteLogEnabled
        UiPrefs.remoteLogEnabled = it
        if (UiPrefs.save(context)) {
            if (it) RemoteLog.maybeFlush(context) else RemoteLog.clearQueue(context)
        } else {
            UiPrefs.remoteLogEnabled = prev
            Toast.makeText(context, "远程日志开关没保存上，已恢复原样", Toast.LENGTH_LONG).show()
        }
    }

}

fun openNotificationSettings(context: Context) {
    try {
        context.startActivity(
            Intent(AndroidSettings.ACTION_APP_NOTIFICATION_SETTINGS)
                .putExtra(AndroidSettings.EXTRA_APP_PACKAGE, context.packageName)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        )
    } catch (e: Exception) {
        openAppDetails(context)
    }
}

/** 直达「下载进度」渠道的系统设置（渠道被关时用）；打不开退应用级通知设置。 */
fun openChannelNotificationSettings(context: Context) {
    try {
        if (Build.VERSION.SDK_INT < 26) {
            openNotificationSettings(context)
            return
        }
        context.startActivity(
            Intent(AndroidSettings.ACTION_CHANNEL_NOTIFICATION_SETTINGS)
                .putExtra(AndroidSettings.EXTRA_APP_PACKAGE, context.packageName)
                .putExtra(AndroidSettings.EXTRA_CHANNEL_ID, DownloadService.CHANNEL_PROGRESS)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        )
    } catch (e: Exception) {
        openNotificationSettings(context)
    }
}

fun openAppDetails(context: Context) {
    try {
        context.startActivity(
            Intent(
                AndroidSettings.ACTION_APPLICATION_DETAILS_SETTINGS,
                Uri.parse("package:${context.packageName}"),
            ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        )
    } catch (e: Exception) {
        Toast.makeText(context, "打不开系统设置，手动去设置里找 BlankDown", Toast.LENGTH_LONG).show()
    }
}

/** 打开电池优化设置：先试直接请求放行，不行退到电池优化列表页，再不行退应用详情。 */
fun openBatterySettings(context: Context) {
    val intents = listOf(
        Intent(
            AndroidSettings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
            Uri.parse("package:${context.packageName}"),
        ),
        Intent(AndroidSettings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS),
        Intent(
            AndroidSettings.ACTION_APPLICATION_DETAILS_SETTINGS,
            Uri.parse("package:${context.packageName}"),
        ),
    )
    for (intent in intents) {
        try {
            context.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            return
        } catch (e: Exception) {
            // 试下一个
        }
    }
    Toast.makeText(context, "这个环境打不开电池设置，去系统设置里搜「电池优化」给 BlankDown 放行", Toast.LENGTH_LONG).show()
}

/**
 * 导出日志（P0-4）：绝不直接分享活文件 blankdown.log（分享期间还在写、
 * 且原文可能带文件名/链接/账号）。先逐行过 RemoteLogLogic.sanitize 生成
 * 脱敏快照副本到 cacheDir，只分享副本；调用前界面弹窗提醒（AboutPage）。
 */
fun shareLog(context: Context) {
    try {
        val f = File(context.filesDir, "blankdown.log")
        if (!f.exists() || f.length() == 0L) {
            logLine(context, "导出日志（此前暂无记录）")
        }
        val snapshot = try {
            if (f.exists()) f.readText() else ""
        } catch (e: Exception) {
            ""
        }
        val sanitized = snapshot.lineSequence()
            .joinToString("\n") { RemoteLogLogic.sanitize(it, maxLength = 2000) }
        val copy = File(context.cacheDir, "blankdown-log-sanitized.txt")
        copy.writeText(
            "BlankDown 脱敏日志副本（文件名/链接/账号/令牌已隐藏，原文未分享）\n" + sanitized,
        )
        val uri = FileProvider.getUriForFile(context, "com.liubai.downloader.fileprovider", copy)
        val intent = Intent(Intent.ACTION_SEND).apply {
            type = "text/plain"
            putExtra(Intent.EXTRA_STREAM, uri)
            putExtra(Intent.EXTRA_SUBJECT, "BlankDown 脱敏日志")
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        context.startActivity(Intent.createChooser(intent, "导出日志").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    } catch (e: Exception) {
        Toast.makeText(context, "日志导出失败", Toast.LENGTH_SHORT).show()
    }
}

/**
 * 备份与清理（从下载页三点菜单归位到设置）：
 * 导出含任务链接与全部设置，可能含代理账号密码，导出前明确提醒。
 */
@Composable
private fun BackupPage(
    pal: Pal,
    tasks: List<CoreApi.Task>,
    settings: CoreApi.Settings,
    onSettingsChange: (CoreApi.Settings) -> Unit,
    onRefresh: () -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var confirmExport by remember { mutableStateOf(false) }
    var confirmClear by remember { mutableStateOf(false) }
    var pendingImport by remember { mutableStateOf<BackupData?>(null) }
    var importStrategy by remember { mutableStateOf(BackupLogic.Strategy.SMART_MERGE) }
    var hasSnapshot by remember {
        mutableStateOf(File(context.filesDir, "backup-snapshot.json").exists())
    }

    val exportLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.CreateDocument("application/json"),
    ) { uri: Uri? ->
        if (uri != null) {
            scope.launch {
                // openOutputStream 拿不到流（返回 null）旧版也报导出成功，
                // 用户拿着空文件当备份。现在流为 null/写失败都如实报失败，
                // 成功报实际写出的字节数，导出完能对上文件大小。
                val written = withContext(Dispatchers.IO) {
                    try {
                        val bytes = buildBackupJson(tasks, settings).toByteArray(Charsets.UTF_8)
                        val out = context.contentResolver.openOutputStream(uri, "wt")
                            ?: return@withContext -1
                        out.use {
                            it.write(bytes)
                            it.flush()
                        }
                        bytes.size
                    } catch (e: Exception) {
                        -1
                    }
                }
                Toast.makeText(
                    context,
                    if (written >= 0) {
                        "备份已导出（${tasks.size} 个任务链接 + 设置，$written 字节）"
                    } else {
                        "备份导出失败，文件没写进去，换个位置再试"
                    },
                    Toast.LENGTH_LONG,
                ).show()
            }
        }
    }
    val importLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.GetContent(),
    ) { uri: Uri? ->
        if (uri != null) {
            scope.launch {
                // 读取设上限（备份正常几十 KB）：选错大文件不整份读进内存；
                // 解析也放 IO 线程，不在主线程啃 JSON。
                val parsed = withContext(Dispatchers.IO) {
                    val text = try {
                        context.contentResolver.openInputStream(uri)?.use { input ->
                            val out = java.io.ByteArrayOutputStream()
                            val chunk = ByteArray(64 * 1024)
                            var total = 0
                            while (true) {
                                val n = input.read(chunk)
                                if (n < 0) break
                                total += n
                                if (total > 10 * 1024 * 1024) return@use null
                                out.write(chunk, 0, n)
                            }
                            out.toString(Charsets.UTF_8.name())
                        }
                    } catch (e: Exception) {
                        null
                    }
                    if (text.isNullOrEmpty()) null else parseBackupJson(text, settings)
                }
                if (parsed == null) {
                    Toast.makeText(
                        context, "这不是 BlankDown 备份文件，或文件读不出来/太大了",
                        Toast.LENGTH_LONG,
                    ).show()
                    return@launch
                }
                pendingImport = parsed
                importStrategy = BackupLogic.Strategy.SMART_MERGE
            }
        }
    }

    fun executeImport(parsed: BackupData, strategy: BackupLogic.Strategy) {
        scope.launch {
            // 快照写失败就中止导入：旧版吞掉失败照样导入，撤销时拿的是
            // 上一次的旧快照，设置/任务回滚全错位。
            val snapshotOk = withContext(Dispatchers.IO) {
                try {
                    File(context.filesDir, "backup-snapshot.json")
                        .writeText(buildBackupJson(tasks, settings))
                    true
                } catch (e: Exception) {
                    false
                }
            }
            if (!snapshotOk) {
                Toast.makeText(
                    context, "导入前快照没存上，已中止导入（没动任何设置和任务）",
                    Toast.LENGTH_LONG,
                ).show()
                return@launch
            }
            hasSnapshot = true
            val restoredSettings = parsed.settings
            var settingsErr: String? = null
            if (restoredSettings != null && strategy != BackupLogic.Strategy.TASKS_ONLY) {
                // 目录回落与预览文案同口径：不存在的目录不写进设置
                val sanitized = BackupLogic.sanitizeRestoredDirs(
                    settings, restoredSettings,
                ) { dir -> File(dir).let { it.isDirectory && it.canWrite() } }
                val merged = BackupLogic.applyStrategy(settings, sanitized, strategy)
                // A6：备份文件里只有合并列表、分不清层。本机已知手填层就保留本机手填层
                // 不被备份的合并列表污染；本机未知（多半换机恢复）才把备份列表明确
                // 记为手填层保住条目，订阅层另行一键更新。之后保存只回写手填层。
                val localManual = UiPrefs.trackerManual(context)
                val effective = if (localManual != null) {
                    merged.copy(btTrackers = localManual)
                } else {
                    UiPrefs.saveTrackerManual(context, merged.btTrackers)
                    merged
                }
                settingsErr = withContext(Dispatchers.IO) { CoreApi.saveSettings(effective) }
                if (settingsErr != null) {
                    Toast.makeText(
                        context, "设置恢复失败：$settingsErr，任务没导入。可撤销或重试。",
                        Toast.LENGTH_LONG,
                    ).show()
                    return@launch
                }
                onSettingsChange(effective)
            }
            var ok = 0
            var bad = 0
            var skippedDone = 0
            var skippedExisting = 0
            val importedUrls = mutableListOf<String>()
            val existingKeys = tasks.map { ImportPreviewLogic.dedupeKey(it.url) }.toSet()
            withContext(Dispatchers.IO) {
                for (task in parsed.tasks) {
                    val fileExists = task.path?.let { File(it).isFile } ?: false
                    if (!shouldRestoreBackupTask(task.state, task.path, fileExists)) {
                        skippedDone++
                        continue
                    }
                    if (ImportPreviewLogic.dedupeKey(task.url) in existingKeys) {
                        skippedExisting++
                        continue
                    }
                    val err = CoreApi.add(task.url)
                    if (err == null) {
                        ok++
                        importedUrls += task.url
                        if (task.state in setOf("paused", "error", "scheduled")) {
                            val added = CoreApi.fetchTasks(light = true)
                                ?.filter { it.url == task.url }
                                ?.maxByOrNull { it.id }
                            if (added != null) CoreApi.taskAction(added.id, "pause")
                        }
                    } else bad++
                }
            }
            // 记下这次真导入的链接：撤销只删这些，不误删导入后手动加的任务
            context.getSharedPreferences("blankdown", Context.MODE_PRIVATE).edit()
                .putString("backup_imported_urls", importedUrls.joinToString("\n"))
                .apply()
            if (ok > 0) DownloadService.ensureRunning(context)
            Toast.makeText(
                context,
                "恢复完成：添加任务 $ok 个" +
                    (if (skippedDone > 0) "，已下完跳过 $skippedDone 个" else "") +
                    (if (skippedExisting > 0) "，已存在跳过 $skippedExisting 个" else "") +
                    (if (bad > 0) "，$bad 个没加上" else "") +
                    (if (parsed.strippedCount > 0) "，${parsed.strippedCount} 条剥过令牌可能下不了" else "") +
                    "。不满意可在本页撤销导入。",
                Toast.LENGTH_LONG,
            ).show()
            logLine(context, "导入备份 添加 $ok 跳过已完成 $skippedDone 已存在 $skippedExisting 失败 $bad")
            onRefresh()
        }
    }

    Text("备份导出", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "把任务链接和全部设置导出成 JSON 文件，换手机或重装后可恢复。" +
            "导出时签名令牌、私有 Tracker 通行证和代理密码已剥除/脱敏；但链接本身仍是隐私，别发给不信任的人。剥过的任务恢复后可能下不了、代理密码需重填。",
        color = pal.sub, fontSize = 13.sp,
    )
    Button(onClick = { confirmExport = true }, shape = RoundedCornerShape(14.dp)) {
        Text("导出备份（JSON）")
    }
    Text("备份恢复", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "选之前导出的 JSON：先出预览（设置变更、任务新增/跳过、剥除条数），选策略确认后才导入；导入前自动存快照，可撤销。",
        color = pal.sub, fontSize = 13.sp,
    )
    Button(onClick = { importLauncher.launch("*/*") }, shape = RoundedCornerShape(14.dp)) {
        Text("恢复备份（选 JSON）")
    }
    Text(
        if (settings.autoCleanDoneDays == 0L) "已完成记录保留：一直保留（记录会越积越多）"
        else "已完成记录保留：${settings.autoCleanDoneDays} 天后自动删记录，文件保留不动",
        color = pal.text, fontWeight = FontWeight.SemiBold,
    )
    val cleanOptions = listOf(0L, 7L, 30L, 90L, 365L)
    val cleanIndex = cleanOptions.indexOf(settings.autoCleanDoneDays).coerceAtLeast(0)
    NiceSlider(pal, 
        value = cleanIndex.toFloat(),
        onValueChange = {
            onSettingsChange(settings.copy(autoCleanDoneDays = cleanOptions[it.toInt().coerceIn(0, cleanOptions.lastIndex)]))
        },
        valueRange = 0f..cleanOptions.lastIndex.toFloat(),
        steps = cleanOptions.size - 2,
    )

    Text("清理已完成记录", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "只删已完成任务的记录，下好的文件保留不动。做种中的不清理（先停做种再清）。",
        color = pal.sub, fontSize = 13.sp,
    )
    Button(
        onClick = { confirmClear = true },
        shape = RoundedCornerShape(14.dp),
    ) { Text("清理已完成记录") }

    if (confirmExport) {
        AlertDialog(
            onDismissRequest = { confirmExport = false },
            containerColor = pal.card,
            title = { Text("导出备份", color = pal.text, fontWeight = FontWeight.Bold) },
            text = {
                Text(
                    "备份含全部下载链接和设置。签名令牌、私有通行证、代理密码导出时已剥除/脱敏，但链接本身仍是隐私。" +
                        "请只存在自己手里，不要发到群里或公开网盘。",
                    color = pal.sub, fontSize = 13.sp,
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        confirmExport = false
                        val stamp = java.text.SimpleDateFormat(
                            "yyyyMMdd-HHmm", java.util.Locale.getDefault(),
                        ).format(java.util.Date())
                        exportLauncher.launch("blankdown-backup-$stamp.json")
                    },
                    shape = RoundedCornerShape(14.dp),
                ) { Text("知道了，导出") }
            },
            dismissButton = {
                TextButton(onClick = { confirmExport = false }) { Text("取消") }
            },
        )
    }
    if (confirmClear) {
        AlertDialog(
            onDismissRequest = { confirmClear = false },
            containerColor = pal.card,
            title = { Text("清理已完成记录", color = pal.text, fontWeight = FontWeight.Bold) },
            text = {
                Text("只删记录、文件保留；做种中的不清理。确定清理？", color = pal.sub, fontSize = 13.sp)
            },
            confirmButton = {
                Button(
                    onClick = {
                        confirmClear = false
                        scope.launch {
                            val n = withContext(Dispatchers.IO) { CoreApi.clearDone(false) }
                            Toast.makeText(
                                context,
                                if (n >= 0) "已清理 $n 条记录，文件保留" else "清理失败，核心没响应",
                                Toast.LENGTH_SHORT,
                            ).show()
                            onRefresh()
                        }
                    },
                    shape = RoundedCornerShape(14.dp),
                ) { Text("清理") }
            },
            dismissButton = {
                TextButton(onClick = { confirmClear = false }) { Text("取消") }
            },
        )
    }
    if (hasSnapshot) {
        Text("撤销上次导入", color = pal.text, fontWeight = FontWeight.SemiBold)
        Text(
            "设置/分类回导入前；导入新增的任务只删记录不删文件；导入前已有的任务保留当前进度。",
            color = pal.sub, fontSize = 13.sp,
        )
        Button(onClick = {
            scope.launch {
                val snapshotText = withContext(Dispatchers.IO) {
                    try {
                        File(context.filesDir, "backup-snapshot.json").readText()
                    } catch (e: Exception) {
                        null
                    }
                }
                val snapshot = snapshotText?.let { parseBackupJson(it, settings) }
                if (snapshot == null) {
                    Toast.makeText(context, "快照读不出来，没法撤销", Toast.LENGTH_LONG).show()
                    return@launch
                }
                val snapshotUrls = snapshot.tasks.map { it.url }.toSet()
                val currentUrls = tasks.map { it.url }.toSet()
                // 只删上次导入真加进来的：旧版把「当前全部链接」当导入
                // 名单，撤销会删掉导入后手动加的所有任务记录。
                val importedUrls = (
                    context.getSharedPreferences("blankdown", Context.MODE_PRIVATE)
                        .getString("backup_imported_urls", "") ?: ""
                    ).split('\n').filter { it.isNotEmpty() }.toSet()
                val (toDeleteUrls, _) = BackupLogic.undoPlan(
                    snapshotUrls, importedUrls, currentUrls,
                )
                var deleted = 0
                var settingsErr: String? = null
                withContext(Dispatchers.IO) {
                    // A6：快照里的 btTrackers 是合并有效列表，已知手填层时只回写手填层
                    val undoSettings = snapshot.settings?.let { snap ->
                        UiPrefs.trackerManual(context)?.let { snap.copy(btTrackers = it) } ?: snap
                    }
                    settingsErr = undoSettings?.let { CoreApi.saveSettings(it) }
                    if (settingsErr == null) {
                        tasks.filter { it.url in toDeleteUrls }.forEach {
                            if (CoreApi.deleteTask(it.id, false)) deleted++
                        }
                        // 撤销成功后清快照与导入名单，按钮消失，不留着日后误删
                        try {
                            File(context.filesDir, "backup-snapshot.json").delete()
                        } catch (e: Exception) { }
                        context.getSharedPreferences("blankdown", Context.MODE_PRIVATE)
                            .edit().remove("backup_imported_urls").apply()
                    }
                }
                if (settingsErr != null) {
                    Toast.makeText(
                        context, "撤销失败：设置没回滚（$settingsErr），任务没删，快照保留可重试",
                        Toast.LENGTH_LONG,
                    ).show()
                    return@launch
                }
                hasSnapshot = false
                snapshot.settings?.let { onSettingsChange(it) }
                Toast.makeText(
                    context, "已撤销导入：设置已回滚，删了 $deleted 条导入新增记录（文件保留）",
                    Toast.LENGTH_LONG,
                ).show()
                onRefresh()
            }
        }, shape = RoundedCornerShape(14.dp)) { Text("撤销上次导入") }
    }

    pendingImport?.let { parsed ->
        val existingKeys = tasks.associate {
            ImportPreviewLogic.dedupeKey(it.url) to it.state
        }
        var newCount = 0
        var existingSkip = 0
        var doneSkip = 0
        for (task in parsed.tasks) {
            val fileExists = task.path?.let { File(it).isFile } ?: false
            when {
                !shouldRestoreBackupTask(task.state, task.path, fileExists) -> doneSkip++
                ImportPreviewLogic.dedupeKey(task.url) in existingKeys -> existingSkip++
                else -> newCount++
            }
        }
        val changed = if (parsed.settings != null) {
            BackupLogic.changedSettingFields(settings, parsed.settings)
        } else emptySet()
        val preview = BackupLogic.Preview(
            exportedAtMillis = parsed.exportedAtMillis,
            version = parsed.version,
            fromNewerVersion = parsed.version > BackupLogic.KNOWN_BACKUP_VERSION,
            unknownFieldCount = parsed.unknownFieldCount,
            taskTotal = parsed.tasks.size,
            taskNew = newCount,
            taskExistingSkip = existingSkip,
            taskDoneSkip = doneSkip,
            strippedCount = parsed.strippedCount,
            settingChanges = BackupLogic.groupChanges(changed),
            proxyNote = BackupLogic.proxyNote(settings, parsed.settings, importStrategy),
            invalidDirs = listOfNotNull(
                parsed.settings?.downloadDir?.takeIf {
                    it.isNotEmpty() && !File(it).exists()
                },
            ),
            inFlightWarning = tasks.any { it.active } &&
                changed.any { it in setOf("speedLimitKbps", "maxConcurrent", "proxyUrl") },
        )
        AlertDialog(
            onDismissRequest = { pendingImport = null },
            containerColor = pal.card,
            title = { Text("导入预览", color = pal.text, fontWeight = FontWeight.Bold) },
            text = {
                Column(
                    modifier = Modifier.heightIn(max = 440.dp)
                        .verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    preview.summaryLines().forEach {
                        Text(it, color = pal.sub, fontSize = 13.sp)
                    }
                    Text("导入策略", color = pal.text, fontWeight = FontWeight.SemiBold, fontSize = 14.sp)
                    listOf(
                        BackupLogic.Strategy.SMART_MERGE to "智能合并（推荐）：设置用备份，目录/代理保留本机",
                        BackupLogic.Strategy.ALL to "全部用备份的（代理密码已脱敏仍保留本机）",
                        BackupLogic.Strategy.TASKS_ONLY to "只导任务，不动设置",
                    ).forEach { (strategy, label) ->
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            modifier = Modifier.fillMaxWidth()
                                .clickable { importStrategy = strategy }
                                .padding(vertical = 4.dp),
                        ) {
                            androidx.compose.material3.RadioButton(
                                selected = importStrategy == strategy,
                                onClick = { importStrategy = strategy },
                            )
                            Text(label, color = pal.text, fontSize = 13.sp)
                        }
                    }
                }
            },
            confirmButton = {
                Button(onClick = {
                    val toImport = parsed
                    val strategy = importStrategy
                    pendingImport = null
                    executeImport(toImport, strategy)
                }, shape = RoundedCornerShape(14.dp)) { Text("确认导入") }
            },
            dismissButton = {
                TextButton(onClick = { pendingImport = null }) { Text("取消") }
            },
        )
    }
}

@Composable
private fun AboutPage(pal: Pal) {
    val context = LocalContext.current
    var confirmShareLog by remember { mutableStateOf(false) }
    var showPolicy by remember { mutableStateOf(false) }
    Text("BlankDown", color = pal.text, fontSize = 17.sp, fontWeight = FontWeight.Bold)
    Text(
        "版本 ${appVersionName(context)} · 构建 ${appVersionCode(context)}（测试版）",
        color = pal.sub, fontSize = 13.sp,
    )
    InfoLine(pal, "开发者", "留白（6klpo）")
    InfoLine(pal, "许可证", "AGPL-3.0（全文见仓库 LICENSE，应用内全文待打包）")
    Text("项目地址", color = pal.sub, fontSize = 12.sp)
    Text(
        "https://github.com/6klpo/liubai-downloader",
        color = pal.primary, fontSize = 13.sp,
        modifier = Modifier.clickable {
            try {
                context.startActivity(
                    Intent(Intent.ACTION_VIEW, Uri.parse("https://github.com/6klpo/liubai-downloader"))
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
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
    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Button(
            onClick = {
                try {
                    context.startActivity(
                        Intent(
                            Intent.ACTION_VIEW,
                            Uri.parse("https://github.com/6klpo/liubai-downloader/releases"),
                        ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                    )
                } catch (e: Exception) {
                    Toast.makeText(context, "打不开浏览器，去 GitHub 搜 6klpo/liubai-downloader", Toast.LENGTH_LONG).show()
                }
            },
            shape = RoundedCornerShape(14.dp),
        ) { Text("检查更新") }
        TextButton(onClick = { confirmShareLog = true }) { Text("导出日志") }
        TextButton(onClick = { showPolicy = true }) { Text("隐私政策") }
    }
    if (showPolicy) PrivacyPolicyDialog(pal) { showPolicy = false }
    Text("检查更新跳到 GitHub 发布页看最新版；导出日志把安卓层运行记录分享出去，排查后台被杀等问题时用。", color = pal.sub, fontSize = 13.sp)
    Text(
        if (advancedProtectionEnabled(context)) {
            "检测到系统高级保护已开启：新版 APK 下载没问题，但侧载安装/更新会被它拦下，" +
                "已装版本照常能用。要更新，先在系统设置里暂停高级保护再安装，装完恢复。"
        } else {
            "安卓 16 高级保护开启时，侧载安装/更新会被系统拦下（已装版本不受影响）；" +
                "装不上新版时先查它，在系统设置里暂停后再装，装完恢复。"
        },
        color = pal.sub, fontSize = 13.sp,
    )
    if (confirmShareLog) {
        AlertDialog(
            onDismissRequest = { confirmShareLog = false },
            title = { Text("导出脱敏日志？") },
            text = {
                Text(
                    "不会分享正在写的日志原文件。会先生成一份脱敏副本（文件名、完整链接、" +
                        "账号密码、令牌、手机号等隐藏）再分享；副本仍可能含下载域名和错误信息，" +
                        "发给别人前请自己再看一眼，确认没问题再发。",
                )
            },
            confirmButton = {
                TextButton(onClick = {
                    confirmShareLog = false
                    shareLog(context)
                }) { Text("生成脱敏副本并分享") }
            },
            dismissButton = {
                TextButton(onClick = { confirmShareLog = false }) { Text("取消") }
            },
        )
    }
}


/**
 * v0.2.9 自写滑杆（学 FluxDown 弹簧手感，代码自写）：
 * 粗圆轨道 + 主色填充 + 大圆拇指带阴影，拖动时拇指弹簧放大、松手回弹；
 * 有刻度时轨道上画小圆点。点击任意位置直接跳到该值。
 */
@Composable
fun NiceSlider(
    pal: Pal,
    value: Float,
    onValueChange: (Float) -> Unit,
    valueRange: ClosedFloatingPointRange<Float> = 0f..1f,
    steps: Int = 0,
    modifier: Modifier = Modifier,
    onValueChangeFinished: (() -> Unit)? = null,
) {
    var dragging by remember { mutableStateOf(false) }
    // 动画档位真生效（批A）：减少动画时拇指缩放直接到位，不跑弹簧
    val reducedMotion = UiPrefs.motionReduced(LocalContext.current)
    val thumbScale by animateFloatAsState(
        targetValue = if (dragging && !reducedMotion) 1.35f else 1f,
        animationSpec = if (reducedMotion) snap() else spring(dampingRatio = 0.45f, stiffness = 420f),
        label = "thumbScale",
    )
    val span = (valueRange.endInclusive - valueRange.start).coerceAtLeast(0.0001f)
    fun snap(v: Float): Float {
        val clamped = v.coerceIn(valueRange.start, valueRange.endInclusive)
        if (steps <= 0) return clamped
        val stepSize = span / (steps + 1)
        val idx = ((clamped - valueRange.start) / stepSize + 0.5f).toInt().coerceIn(0, steps + 1)
        return valueRange.start + idx * stepSize
    }
    Box(
        modifier = modifier
            .fillMaxWidth()
            .height(48.dp)
            .pointerInput(valueRange, steps) {
                detectHorizontalDragGestures(
                    onDragStart = { offset ->
                        dragging = true
                        onValueChange(snap(valueRange.start + span * (offset.x / size.width).coerceIn(0f, 1f)))
                    },
                    onDragEnd = { dragging = false; onValueChangeFinished?.invoke() },
                    onDragCancel = { dragging = false; onValueChangeFinished?.invoke() },
                ) { change, _ ->
                    change.consume()
                    onValueChange(snap(valueRange.start + span * (change.position.x / size.width).coerceIn(0f, 1f)))
                }
            }
            .pointerInput(valueRange, steps) {
                detectTapGestures { offset ->
                    onValueChange(snap(valueRange.start + span * (offset.x / size.width).coerceIn(0f, 1f)))
                    onValueChangeFinished?.invoke()
                }
            },
        contentAlignment = Alignment.CenterStart,
    ) {
        val frac = ((value - valueRange.start) / span).coerceIn(0f, 1f)
        // 轨道
        Box(
            Modifier.fillMaxWidth().height(6.dp).clip(RoundedCornerShape(3.dp))
                .background(pal.chipBg),
        )
        // 填充
        Box(
            Modifier.fillMaxWidth(frac.coerceAtLeast(0.001f)).height(6.dp)
                .clip(RoundedCornerShape(3.dp))
                .background(Brush.horizontalGradient(listOf(pal.primary.copy(alpha = 0.75f), pal.primary))),
        )
        // 拇指
        BoxWithConstraints(Modifier.fillMaxWidth()) {
            val thumbX = (maxWidth - 20.dp) * frac
            Box(
                Modifier
                    .offset(x = thumbX)
                    .size(20.dp)
                    .graphicsLayer { scaleX = thumbScale; scaleY = thumbScale }
                    .shadow(4.dp, CircleShape)
                    .clip(CircleShape)
                    .background(pal.primary)
                    .padding(6.dp)
                    .clip(CircleShape)
                    .background(Color.White),
            )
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

/** 自定义颜色选择器：色相/饱和/明度三滑杆 + 常用色 + 十六进制色值。 */
@Composable
private fun CustomColorPicker(pal: Pal) {
    val context = LocalContext.current
    var savedColor by remember { mutableStateOf(UiPrefs.customColor) }
    var hue by remember {
        mutableStateOf(
            run {
                val hsv = FloatArray(3)
                android.graphics.Color.colorToHSV(UiPrefs.customColor, hsv)
                hsv[0]
            },
        )
    }
    var sat by remember {
        mutableStateOf(
            run {
                val hsv = FloatArray(3)
                android.graphics.Color.colorToHSV(UiPrefs.customColor, hsv)
                hsv[1].coerceIn(0.1f, 1f)
            },
        )
    }
    var value by remember {
        mutableStateOf(
            run {
                val hsv = FloatArray(3)
                android.graphics.Color.colorToHSV(UiPrefs.customColor, hsv)
                hsv[2].coerceIn(0.2f, 1f)
            },
        )
    }
    fun apply(h: Float, s: Float, v: Float) {
        hue = h; sat = s; value = v
        UiPrefs.customColor = Color.hsv(h, s, v).toArgb()
        // 拖动中不落盘，松手由 onValueChangeFinished 保存（旧版每帧全量写）
    }
    fun saveColorOrRollback() {
        if (UiPrefs.save(context)) {
            savedColor = UiPrefs.customColor
        } else {
            UiPrefs.customColor = savedColor
            Toast.makeText(context, "自定义颜色没保存上，已恢复原样", Toast.LENGTH_LONG).show()
        }
    }
    val current = Color(UiPrefs.customColor)
    Row(verticalAlignment = Alignment.CenterVertically) {
        Box(
            modifier = Modifier.size(44.dp).clip(CircleShape).background(current),
            contentAlignment = Alignment.Center,
        ) {
            Icon(BdIcons.Check, contentDescription = null, tint = Color.White, modifier = Modifier.size(22.dp))
        }
        Spacer(Modifier.width(12.dp))
        Column {
            Text("自定义颜色", color = pal.text, fontWeight = FontWeight.SemiBold)
            Text(
                "#%06X".format(UiPrefs.customColor and 0xFFFFFF),
                color = pal.sub, fontSize = 12.sp,
            )
        }
    }
    Text("色相", color = pal.sub, fontSize = 12.sp)
    // 色相条预览
    Box(
        modifier = Modifier.fillMaxWidth().height(14.dp).clip(RoundedCornerShape(7.dp))
            .background(
                androidx.compose.ui.graphics.Brush.horizontalGradient(
                    (0..6).map { Color.hsv(it * 60f, sat, value) },
                ),
            ),
    )
    NiceSlider(pal, value = hue, onValueChange = { apply(it, sat, value) }, valueRange = 0f..360f, onValueChangeFinished = { saveColorOrRollback() })
    Text("鲜艳程度", color = pal.sub, fontSize = 12.sp)
    NiceSlider(pal, value = sat, onValueChange = { apply(hue, it, value) }, valueRange = 0.1f..1f, onValueChangeFinished = { saveColorOrRollback() })
    Text("明暗", color = pal.sub, fontSize = 12.sp)
    NiceSlider(pal, value = value, onValueChange = { apply(hue, sat, it) }, valueRange = 0.2f..1f, onValueChangeFinished = { saveColorOrRollback() })
    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        listOf(
            0xFF2563EB, 0xFF7C3AED, 0xFF059669, 0xFFEA580C,
            0xFFDC2626, 0xFF0891B2, 0xFFDB2777, 0xFF475569,
        ).forEach { argb ->
            Box(
                modifier = Modifier.size(34.dp).clip(CircleShape).background(Color(argb))
                    .clickable {
                        UiPrefs.customColor = argb.toInt()
                        val hsv = FloatArray(3)
                        android.graphics.Color.colorToHSV(argb.toInt(), hsv)
                        hue = hsv[0]; sat = hsv[1]; value = hsv[2]
                        saveColorOrRollback()
                    },
            )
        }
    }
    var hexText by remember { mutableStateOf("") }
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        OutlinedTextField(
            value = hexText,
            onValueChange = { hexText = it.filter { c -> c.isLetterOrDigit() || c == '#' }.take(7) },
            placeholder = { Text("色值如 #FF6600", color = pal.sub, fontSize = 13.sp) },
            singleLine = true,
            shape = RoundedCornerShape(14.dp),
            modifier = Modifier.weight(1f),
        )
        Button(
            onClick = {
                val parsed = try {
                    android.graphics.Color.parseColor(
                        if (hexText.startsWith("#")) hexText else "#$hexText",
                    )
                } catch (e: Exception) {
                    null
                }
                if (parsed == null) {
                    Toast.makeText(context, "色值不对，要像 #FF6600", Toast.LENGTH_SHORT).show()
                } else {
                    UiPrefs.customColor = parsed
                    val hsv = FloatArray(3)
                    android.graphics.Color.colorToHSV(parsed, hsv)
                    hue = hsv[0]; sat = hsv[1].coerceIn(0.1f, 1f); value = hsv[2].coerceIn(0.2f, 1f)
                    saveColorOrRollback()
                }
            },
            shape = RoundedCornerShape(14.dp),
        ) { Text("应用") }
    }
}

/** 背景：默认 / 上传图片 / 上传视频（静音循环、切后台暂停，上面有遮罩保可读性）。 */
@Composable
private fun BackgroundPicker(pal: Pal) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()

    fun saveBackground(uri: Uri, type: Int) {
        val prevType = UiPrefs.bgType
        val prevPath = UiPrefs.bgPath
        scope.launch {
            val ok = withContext(Dispatchers.IO) {
                try {
                    val ext = if (type == 1) "img" else "mp4"
                    val target = File(context.filesDir, "background.$ext")
                    val input = context.contentResolver.openInputStream(uri) ?: return@withContext false
                    input.use { ins ->
                        target.outputStream().use { outs -> ins.copyTo(outs) }
                    }
                    if (target.length() == 0L) return@withContext false
                    // 换背景时清掉另一种旧文件
                    File(context.filesDir, if (type == 1) "background.mp4" else "background.img").delete()
                    UiPrefs.bgPath = target.absolutePath
                    UiPrefs.bgType = type
                    true
                } catch (e: Exception) {
                    false
                }
            }
            if (ok && UiPrefs.save(context)) {
                Toast.makeText(
                    context,
                    if (type == 1) "背景图片已设置" else "背景视频已设置（静音循环）",
                    Toast.LENGTH_SHORT,
                ).show()
            } else if (ok) {
                UiPrefs.bgType = prevType
                UiPrefs.bgPath = prevPath
                Toast.makeText(context, "背景没保存上，已恢复原样", Toast.LENGTH_LONG).show()
            } else {
                Toast.makeText(context, "这个文件读不进来，换一个试试", Toast.LENGTH_LONG).show()
            }
        }
    }

    val imageLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.GetContent(),
    ) { uri -> if (uri != null) saveBackground(uri, 1) }
    val videoLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.GetContent(),
    ) { uri -> if (uri != null) saveBackground(uri, 2) }

    Text("背景", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        when (UiPrefs.bgType) {
            1 -> "当前：自定义图片（已加遮罩，文字看得清）"
            2 -> "当前：自定义视频（静音循环，切后台自动暂停）"
            else -> "当前：默认背景"
        },
        color = pal.sub, fontSize = 12.sp,
    )
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Surface(
            shape = RoundedCornerShape(16.dp),
            color = if (UiPrefs.bgType == 0) pal.primary else pal.chipBg,
            modifier = Modifier.clickable {
                val prev = UiPrefs.bgType
                UiPrefs.bgType = 0
                saveUiPrefsOrRollback(context) { UiPrefs.bgType = prev }
            },
        ) {
            Text(
                "默认", color = if (UiPrefs.bgType == 0) Color.White else pal.sub, fontSize = 13.sp,
                modifier = Modifier.padding(horizontal = 16.dp, vertical = 9.dp),
            )
        }
        Surface(
            shape = RoundedCornerShape(16.dp), color = pal.chipBg,
            modifier = Modifier.clickable { imageLauncher.launch("image/*") },
        ) {
            Text("上传图片", color = pal.sub, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 16.dp, vertical = 9.dp))
        }
        Surface(
            shape = RoundedCornerShape(16.dp), color = pal.chipBg,
            modifier = Modifier.clickable { videoLauncher.launch("video/*") },
        ) {
            Text("上传视频", color = pal.sub, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 16.dp, vertical = 9.dp))
        }
    }
    Text("视频背景费电一些，短视频循环效果最好；文件会拷进应用里，原文件删了也不影响。", color = pal.sub, fontSize = 12.sp)
}
