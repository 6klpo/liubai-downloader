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
import androidx.compose.material3.Slider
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

// ---------- 设置页（v0.2.3 重组）----------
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
    hasActiveTasks: Boolean,
    onPage: (String?) -> Unit,
    onThemeModeChange: (Int) -> Unit,
    onAccentChange: (Int) -> Unit,
    onDarkChange: (Boolean) -> Unit,
    onSettingsChange: (CoreApi.Settings) -> Unit,
) {
    if (page != null) {
        BackHandler { onPage(null) }
        SettingsSubPage(
            pal, dark, themeMode, accent, settings, page, hasActiveTasks,
            onBack = { onPage(null) }, onThemeModeChange, onAccentChange, onSettingsChange,
        )
        return
    }
    var query by remember { mutableStateOf("") }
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
                !settings.clipboardWatch -> "已关闭"
                settings.clipboardExtensions.isNotEmpty() -> "只提示 ${settings.clipboardExtensions} 等扩展名"
                else -> "复制链接自动提示添加"
            },
            BdIcons.Check,
        ),
        SettingItem(
            "notify", "通用", "通知",
            listOfNotNull(
                if (settings.notifyProgress) "常驻进度" else null,
                if (settings.notifyOnComplete) "完成提醒" else null,
                if (settings.notifyOnError) "失败提醒" else null,
            ).joinToString(" · ").ifEmpty { "已全部关闭" },
            BdIcons.Check,
        ),
        SettingItem(
            "download", "下载", "下载设置",
            "线程 ${settings.threads} · 同时 ${settings.maxConcurrent} 个" +
                if (settings.speedLimitKbps > 0) " · 限速 ${settings.speedLimitKbps} KB/s" else " · 不限速",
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
            else "代理 ${settings.proxyUrl} · 超时 ${settings.connectTimeoutSecs} 秒",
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
            listOfNotNull(
                if (settings.wifiOnly) "仅 WiFi" else null,
                if (settings.lowBatteryPercent > 0) "低电量 ${settings.lowBatteryPercent}% 停" else null,
                if (settings.resumeOnStart) "启动继续未完成" else null,
            ).joinToString(" · ").ifEmpty { "保持唤醒 / 仅 WiFi / 电池优化 / 检查更新" },
            BdIcons.Settings,
        ),
        SettingItem("about", "关于", "关于 BlankDown", "版本 0.2.3 · AGPL-3.0", BdIcons.Search),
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
    hasActiveTasks: Boolean,
    onBack: () -> Unit,
    onThemeModeChange: (Int) -> Unit,
    onAccentChange: (Int) -> Unit,
    onSettingsChange: (CoreApi.Settings) -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val title = when (page) {
        "appearance" -> "外观"
        "clipboard" -> "剪贴板识别"
        "notify" -> "通知"
        "download" -> "下载设置"
        "classify" -> "分类"
        "storage" -> "存储"
        "network" -> "网络与代理"
        "torrent" -> "种子与磁力"
        "system" -> "系统与后台"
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
                    "appearance" -> AppearancePage(pal, themeMode, accent, onThemeModeChange, onAccentChange)
                    "clipboard" -> {
                        SwitchRow(pal, "剪贴板识别链接", "复制下载链接后提示添加，只看像链接的内容", settings.clipboardWatch) {
                            onSettingsChange(settings.copy(clipboardWatch = it))
                        }
                        var extText by remember(settings.clipboardExtensions) {
                            mutableStateOf(settings.clipboardExtensions)
                        }
                        Text("只监视这些扩展名", color = pal.text, fontWeight = FontWeight.SemiBold)
                        OutlinedTextField(
                            value = extText,
                            onValueChange = { extText = it },
                            placeholder = { Text("如 zip,apk,mp4；留空 = 所有链接都提示", color = pal.sub, fontSize = 13.sp) },
                            shape = RoundedCornerShape(16.dp),
                            modifier = Modifier.fillMaxWidth(),
                        )
                        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                            Button(
                                onClick = {
                                    val cleaned = extText.split(',', ' ', ';', '\n')
                                        .map { it.trim().trimStart('.').lowercase() }
                                        .filter { it.isNotEmpty() }.distinct().joinToString(",")
                                    extText = cleaned
                                    onSettingsChange(settings.copy(clipboardExtensions = cleaned))
                                    Toast.makeText(context, "已保存", Toast.LENGTH_SHORT).show()
                                },
                                shape = RoundedCornerShape(14.dp),
                            ) { Text("保存扩展名") }
                            TextButton(onClick = {
                                extText = ""
                                onSettingsChange(settings.copy(clipboardExtensions = ""))
                            }) { Text("清空（全部提示）") }
                        }
                        Text(
                            "填了扩展名后，剪贴板里只有对应类型的文件链接才弹窗，磁力链接不受影响。网页链接本身没有扩展名时不会提示。",
                            color = pal.sub, fontSize = 13.sp,
                        )
                    }
                    "notify" -> {
                        SwitchRow(pal, "常驻进度通知", "下载中在通知栏常驻显示总进度和速度，后台也不容易被杀", settings.notifyProgress) {
                            onSettingsChange(settings.copy(notifyProgress = it))
                            if (it && hasActiveTasks) DownloadService.ensureRunning(context)
                        }
                        SwitchRow(pal, "下载完成通知", "任务下完时发一条系统通知", settings.notifyOnComplete) {
                            onSettingsChange(settings.copy(notifyOnComplete = it))
                        }
                        SwitchRow(pal, "下载失败通知", "任务失败时发一条系统通知，带失败原因", settings.notifyOnError) {
                            onSettingsChange(settings.copy(notifyOnError = it))
                        }
                        SwitchRow(pal, "提示音", "完成/失败通知响一声（常驻进度不响）", UiPrefs.notifySound) {
                            UiPrefs.notifySound = it; UiPrefs.save(context)
                        }
                        SwitchRow(pal, "震动", "完成/失败通知震一下", UiPrefs.notifyVibrate) {
                            UiPrefs.notifyVibrate = it; UiPrefs.save(context)
                        }
                        Text("第一次打开应用时会请求通知权限；如果拒绝了，去系统设置里给 BlankDown 打开通知。", color = pal.sub, fontSize = 13.sp)
                    }
                    "download" -> DownloadSettingsPage(pal, settings, onSettingsChange)
                    "classify" -> ClassifyPage(pal, settings, onSettingsChange)
                    "storage" -> StoragePage(pal, settings, onSettingsChange)
                    "network" -> NetworkPage(pal, settings, onSettingsChange)
                    "torrent" -> TorrentPage(pal, settings, onSettingsChange)
                    "system" -> SystemPage(pal, settings, onSettingsChange)
                    else -> AboutPage(pal)
                }
            }
        }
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
                            UiPrefs.themePack = idx; UiPrefs.save(context)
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
    if (UiPrefs.themePack == THEME_PACK_RAINBOW) {
        Text("彩虹流彩：主色和渐变会自己慢慢变色。", color = pal.sub, fontSize = 13.sp)
    }
    BackgroundPicker(pal)
    SwitchRow(
        pal, "文件大小用 KiB/MiB",
        if (UiPrefs.sizeUnitBinary) "1024 进制，如 1.50 MiB（关掉用 1000 进制的 MB）"
        else "1000 进制，如 1.57 MB（打开用 1024 进制的 MiB）",
        UiPrefs.sizeUnitBinary,
    ) {
        UiPrefs.sizeUnitBinary = it; UiPrefs.save(context)
    }
    Text("字体大小：${(UiPrefs.fontScale * 100).toInt()}%", color = pal.text, fontWeight = FontWeight.SemiBold)
    Slider(
        value = UiPrefs.fontScale,
        onValueChange = { UiPrefs.fontScale = it; UiPrefs.save(context) },
        valueRange = 0.85f..1.3f, steps = 8,
    )
    Text("界面缩放：${(UiPrefs.uiScale * 100).toInt()}%（间距和图标一起变）", color = pal.text, fontWeight = FontWeight.SemiBold)
    Slider(
        value = UiPrefs.uiScale,
        onValueChange = { UiPrefs.uiScale = it; UiPrefs.save(context) },
        valueRange = 0.85f..1.2f, steps = 6,
    )
    SwitchRow(pal, "紧凑列表", "任务卡片更矮，一屏看更多；关掉是舒适密度", UiPrefs.compactList) {
        UiPrefs.compactList = it; UiPrefs.save(context)
    }
    SwitchRow(pal, "隐藏任务来源", "列表不显示 HTTP/BT，详情不显示来源地址", UiPrefs.hideSource) {
        UiPrefs.hideSource = it; UiPrefs.save(context)
    }
    Text("状态栏和导航栏会跟界面背景同色。", color = pal.sub, fontSize = 13.sp)
}

@Composable
private fun DownloadSettingsPage(pal: Pal, settings: CoreApi.Settings, onSettingsChange: (CoreApi.Settings) -> Unit) {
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
        if (settings.speedLimitKbps == 0L) "全局限速：不限速" else "全局限速：${settings.speedLimitKbps} KB/s",
        color = pal.text, fontWeight = FontWeight.SemiBold,
    )
    val speedOptions = listOf(0L, 256L, 512L, 1024L, 2048L, 5120L, 10240L, 51200L)
    val speedIndex = speedOptions.indexOf(settings.speedLimitKbps).coerceAtLeast(0)
    Slider(
        value = speedIndex.toFloat(),
        onValueChange = {
            onSettingsChange(settings.copy(speedLimitKbps = speedOptions[it.toInt().coerceIn(0, speedOptions.lastIndex)]))
        },
        valueRange = 0f..speedOptions.lastIndex.toFloat(),
        steps = speedOptions.size - 2,
    )
    Text("限速对直链和种子下载合计生效，滑到最左是不限速。单个任务的限速在任务长按菜单里设。", color = pal.sub, fontSize = 13.sp)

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

    Text("浏览器标识（User-Agent）", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text("有些站点按标识给不同文件或限速，换一个试试。", color = pal.sub, fontSize = 12.sp)
    val uaOptions = listOf(
        "chrome" to "Chrome", "firefox" to "Firefox", "edge" to "Edge",
        "safari" to "Safari", "blankdown" to "BlankDown", "custom" to "自定义",
    )
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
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
                            modifier = Modifier.padding(vertical = 9.dp),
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

    SwitchRow(pal, "静默下载", "剪贴板识别到链接直接开始下，不弹窗确认", settings.silentDownload) {
        onSettingsChange(settings.copy(silentDownload = it))
    }
    SwitchRow(pal, "下载完校验完整性", "下完做哈希校验，文件损坏会提示（大文件要多花一点时间）", settings.hashCheck) {
        onSettingsChange(settings.copy(hashCheck = it))
    }
    Text("点下载立刻开下，文件大小、分类这些信息在下载同时慢慢补全，不用等探测。", color = pal.sub, fontSize = 13.sp)
}

@Composable
private fun ClassifyPage(pal: Pal, settings: CoreApi.Settings, onSettingsChange: (CoreApi.Settings) -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var editing by remember { mutableStateOf<Int?>(null) } // -1 = 新增
    SwitchRow(pal, "自动分类", "按下面的分类表把文件分文件夹放；关掉全部放下载目录", settings.classify) {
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
                if (settings.categories.size > 1) {
                    TextButton(onClick = {
                        onSettingsChange(settings.copy(categories = settings.categories.filterIndexed { j, _ -> j != i }))
                    }) { Text("删除", color = Color(0xFFEF4444)) }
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
                        val cat = CoreApi.Category(
                            cleanName,
                            exts.split(',', ' ', ';', '\n')
                                .map { it.trim().trimStart('.').lowercase() }
                                .filter { it.isNotEmpty() }.distinct(),
                            dir.trim(),
                        )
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
    SwitchRow(pal, "跟随上次目录", "新建下载默认用上次选的保存目录", settings.followLastDir) {
        onSettingsChange(settings.copy(followLastDir = it))
    }
    Text("新任务下到新目录，老任务文件不搬家。开启自动分类时文件进类型子文件夹。目录建不了会直接报错，不会偷偷换地方。", color = pal.sub, fontSize = 13.sp)
}

@Composable
private fun NetworkPage(pal: Pal, settings: CoreApi.Settings, onSettingsChange: (CoreApi.Settings) -> Unit) {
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
    Text("重试间隔：${settings.retryIntervalSecs} 秒", color = pal.text, fontWeight = FontWeight.SemiBold)
    Slider(
        value = settings.retryIntervalSecs.toFloat(),
        onValueChange = { onSettingsChange(settings.copy(retryIntervalSecs = it.toInt().coerceIn(1, 60))) },
        valueRange = 1f..60f, steps = 58,
    )
    Text("一段下载失败后等这么久再重试，网络抖动时别太频繁。", color = pal.sub, fontSize = 13.sp)
    Text(
        "关于 WiFi+移动数据双通道（聚合网卡）：安卓应用层没法把两个网络绑成一条连接一起下，那是系统/厂商层的功能，应用里加开关也是假的，所以不加。咱们靠多段并发把单条网络跑满；想双通道加速，开手机系统自带的双通道/网络加速功能即可。",
        color = pal.sub, fontSize = 13.sp,
    )
}

@Composable
private fun TorrentPage(pal: Pal, settings: CoreApi.Settings, onSettingsChange: (CoreApi.Settings) -> Unit) {
    val context = LocalContext.current
    SwitchRow(pal, "启用种子/磁力", "关掉后磁力和 .torrent 添加会直接报已关闭", settings.btEnabled) {
        onSettingsChange(settings.copy(btEnabled = it))
    }
    SwitchRow(pal, "下完自动做种", "下完继续上传分享；关掉下完就停", settings.btSeedEnabled) {
        onSettingsChange(settings.copy(btSeedEnabled = it))
    }
    Text(
        if (settings.btSeedRatioX100 == 0L) "分享率上限：不限"
        else "分享率上限：${settings.btSeedRatioX100 / 100.0}（上传量达到文件大小的 ${settings.btSeedRatioX100 / 100.0} 倍停）",
        color = pal.text, fontWeight = FontWeight.SemiBold,
    )
    val ratioOptions = listOf(0L, 50L, 100L, 150L, 200L, 300L, 500L)
    val ratioIndex = ratioOptions.indexOf(settings.btSeedRatioX100).coerceAtLeast(0)
    Slider(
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
    Slider(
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
    Slider(
        value = upIndex.toFloat(),
        onValueChange = {
            onSettingsChange(settings.copy(btUploadLimitKbps = upOptions[it.toInt().coerceIn(0, upOptions.lastIndex)]))
        },
        valueRange = 0f..upOptions.lastIndex.toFloat(),
        steps = upOptions.size - 2,
    )
    SwitchRow(pal, "DHT 找源", "不用 tracker 也能找到 peer；改完重启应用（新会话）生效", settings.btDht) {
        onSettingsChange(settings.copy(btDht = it))
    }
    Text(
        if (settings.btMaxConnections == 0) "最大连接数：引擎默认"
        else "最大连接数：${settings.btMaxConnections}",
        color = pal.text, fontWeight = FontWeight.SemiBold,
    )
    val connOptions = listOf(0, 50, 100, 200, 300, 500)
    val connIndex = connOptions.indexOf(settings.btMaxConnections).coerceAtLeast(0)
    Slider(
        value = connIndex.toFloat(),
        onValueChange = {
            onSettingsChange(settings.copy(btMaxConnections = connOptions[it.toInt().coerceIn(0, connOptions.lastIndex)]))
        },
        valueRange = 0f..connOptions.lastIndex.toFloat(),
        steps = connOptions.size - 2,
    )
    Text("连接数改完重启应用（新会话）生效。连太多会费电费流量，手机上 100~200 够用。", color = pal.sub, fontSize = 13.sp)
    var trackers by remember(settings.btTrackers) { mutableStateOf(settings.btTrackers) }
    Text("额外 Tracker（每行一个）", color = pal.text, fontWeight = FontWeight.SemiBold)
    OutlinedTextField(
        value = trackers,
        onValueChange = { trackers = it },
        placeholder = { Text("udp://tracker.example.com:6969/announce", color = pal.sub, fontSize = 13.sp) },
        shape = RoundedCornerShape(16.dp),
        modifier = Modifier.fillMaxWidth(),
        minLines = 3,
    )
    Button(
        onClick = {
            onSettingsChange(settings.copy(btTrackers = trackers.trim()))
            Toast.makeText(context, "已保存，重启应用后新会话生效", Toast.LENGTH_SHORT).show()
        },
        shape = RoundedCornerShape(14.dp),
    ) { Text("保存 Tracker") }
    Text(
        "安卓版走 DHT 和 HTTP tracker；HTTPS tracker 暂时用不了，个别种子找 peer 会慢。",
        color = pal.sub, fontSize = 13.sp,
    )
}

@Composable
private fun SystemPage(pal: Pal, settings: CoreApi.Settings, onSettingsChange: (CoreApi.Settings) -> Unit) {
    val context = LocalContext.current
    SwitchRow(pal, "下载时保持屏幕常亮", "有任务在下时屏幕不自动熄，费电", settings.keepAwake) {
        onSettingsChange(settings.copy(keepAwake = it))
    }
    SwitchRow(pal, "仅 WiFi 下载", "切到移动数据自动暂停全部，连回 WiFi 自动继续（只继续被它暂停的）", settings.wifiOnly) {
        onSettingsChange(settings.copy(wifiOnly = it))
        if (it) DownloadService.ensureRunning(context)
    }
    Text(
        if (settings.lowBatteryPercent == 0) "低电量自动停止：关闭"
        else "低电量自动停止：电量低于 ${settings.lowBatteryPercent}% 且没充电时暂停，恢复后继续",
        color = pal.text, fontWeight = FontWeight.SemiBold,
    )
    val batteryOptions = listOf(0, 5, 10, 15, 20, 30, 50)
    val batteryIndex = batteryOptions.indexOf(settings.lowBatteryPercent).coerceAtLeast(0)
    Slider(
        value = batteryIndex.toFloat(),
        onValueChange = {
            val v = batteryOptions[it.toInt().coerceIn(0, batteryOptions.lastIndex)]
            onSettingsChange(settings.copy(lowBatteryPercent = v))
            if (v > 0) DownloadService.ensureRunning(context)
        },
        valueRange = 0f..batteryOptions.lastIndex.toFloat(),
        steps = batteryOptions.size - 2,
    )
    SwitchRow(pal, "启动时继续未完成", "打开应用自动继续上次暂停的任务（失败的不自动重试）", settings.resumeOnStart) {
        onSettingsChange(settings.copy(resumeOnStart = it))
    }
    Text(
        if (settings.autoCleanDoneDays == 0L) "已完成记录保留：一直保留"
        else "已完成记录保留：${settings.autoCleanDoneDays} 天（只删记录，文件保留）",
        color = pal.text, fontWeight = FontWeight.SemiBold,
    )
    val cleanOptions = listOf(0L, 7L, 30L, 90L, 365L)
    val cleanIndex = cleanOptions.indexOf(settings.autoCleanDoneDays).coerceAtLeast(0)
    Slider(
        value = cleanIndex.toFloat(),
        onValueChange = {
            onSettingsChange(settings.copy(autoCleanDoneDays = cleanOptions[it.toInt().coerceIn(0, cleanOptions.lastIndex)]))
        },
        valueRange = 0f..cleanOptions.lastIndex.toFloat(),
        steps = cleanOptions.size - 2,
    )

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
        TextButton(onClick = { shareLog(context) }) { Text("导出日志") }
    }
    Text("检查更新跳到 GitHub 发布页看最新版；导出日志把安卓层运行记录分享出去，排查后台被杀等问题时用。", color = pal.sub, fontSize = 13.sp)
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

fun shareLog(context: Context) {
    try {
        val f = File(context.filesDir, "blankdown.log")
        if (!f.exists() || f.length() == 0L) {
            logLine(context, "导出日志（此前暂无记录）")
        }
        val uri = FileProvider.getUriForFile(context, "com.liubai.downloader.fileprovider", f)
        val intent = Intent(Intent.ACTION_SEND).apply {
            type = "text/plain"
            putExtra(Intent.EXTRA_STREAM, uri)
            putExtra(Intent.EXTRA_SUBJECT, "BlankDown 日志")
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        context.startActivity(Intent.createChooser(intent, "导出日志").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    } catch (e: Exception) {
        Toast.makeText(context, "日志导出失败", Toast.LENGTH_SHORT).show()
    }
}

@Composable
private fun AboutPage(pal: Pal) {
    val context = LocalContext.current
    Text("BlankDown 留白下载器", color = pal.text, fontSize = 17.sp, fontWeight = FontWeight.Bold)
    Text("版本 0.2.3（测试版）", color = pal.sub, fontSize = 13.sp)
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
    val initial = remember { Color(UiPrefs.customColor) }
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
        UiPrefs.save(context)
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
    Slider(value = hue, onValueChange = { apply(it, sat, value) }, valueRange = 0f..360f)
    Text("鲜艳程度", color = pal.sub, fontSize = 12.sp)
    Slider(value = sat, onValueChange = { apply(hue, it, value) }, valueRange = 0.1f..1f)
    Text("明暗", color = pal.sub, fontSize = 12.sp)
    Slider(value = value, onValueChange = { apply(hue, sat, it) }, valueRange = 0.2f..1f)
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
                        UiPrefs.save(context)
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
                    UiPrefs.save(context)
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
            if (ok) {
                UiPrefs.save(context)
                Toast.makeText(
                    context,
                    if (type == 1) "背景图片已设置" else "背景视频已设置（静音循环）",
                    Toast.LENGTH_SHORT,
                ).show()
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
                UiPrefs.bgType = 0
                UiPrefs.save(context)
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
