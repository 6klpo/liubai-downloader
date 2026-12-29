package com.liubai.downloader

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.webkit.MimeTypeMap
import android.widget.Toast
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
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
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.FileProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import kotlin.math.max

// ---------- 新建下载（含定时）----------
@Composable
fun AddDialog(pal: Pal, onDismiss: () -> Unit, onAdd: (String, Int) -> Unit) {
    val context = LocalContext.current
    var text by remember { mutableStateOf("") }
    var delayMinutes by remember { mutableStateOf(0) }
    var customDelay by remember { mutableStateOf("") }
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = pal.card,
        title = { Text("新建下载", color = pal.text, fontWeight = FontWeight.Bold) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                OutlinedTextField(
                    value = text,
                    onValueChange = { text = it },
                    placeholder = { Text("粘贴直链或磁力链接", color = pal.sub) },
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(16.dp),
                    minLines = 2,
                )
                Row {
                    TextButton(onClick = {
                        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                        val clipText = cm.primaryClip?.takeIf { it.itemCount > 0 }
                            ?.getItemAt(0)?.coerceToText(context)?.toString()?.trim()
                        if (!clipText.isNullOrEmpty()) text = clipText
                    }) { Text("从剪贴板粘贴") }
                }
                Text("开始时间", color = pal.text, fontWeight = FontWeight.SemiBold, fontSize = 14.sp)
                Row(
                    modifier = Modifier.horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    listOf(0 to "立即", 10 to "10 分钟后", 60 to "1 小时后", 360 to "6 小时后").forEach { (mins, label) ->
                        val selected = delayMinutes == mins && customDelay.isEmpty()
                        Surface(
                            shape = RoundedCornerShape(16.dp),
                            color = if (selected) pal.primary else pal.chipBg,
                            modifier = Modifier.clickable { delayMinutes = mins; customDelay = "" },
                        ) {
                            Text(
                                label, color = if (selected) Color.White else pal.sub, fontSize = 13.sp,
                                modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp),
                            )
                        }
                    }
                }
                OutlinedTextField(
                    value = customDelay,
                    onValueChange = { customDelay = it.filter { c -> c.isDigit() }.take(6) },
                    placeholder = { Text("或自定义延迟分钟数，如 90", color = pal.sub, fontSize = 13.sp) },
                    singleLine = true,
                    shape = RoundedCornerShape(16.dp),
                    modifier = Modifier.fillMaxWidth(),
                )
                Text(
                    if (delayMinutes == 0 && customDelay.isEmpty()) "点开始立刻下，文件信息边下边补全。"
                    else "到点自动开始；期间别把应用从最近任务划掉，常驻通知在就没事。",
                    color = pal.sub, fontSize = 12.sp,
                )
            }
        },
        confirmButton = {
            Button(
                onClick = {
                    val link = CoreApi.extractLink(text) ?: text.trim() // 带标题粘贴也能提取
                    if (CoreApi.isValidLink(link)) {
                        onAdd(link, customDelay.toIntOrNull() ?: delayMinutes)
                    } else {
                        Toast.makeText(context, "这不是有效的下载链接，没有创建任务。", Toast.LENGTH_LONG).show()
                    }
                },
                shape = RoundedCornerShape(14.dp),
            ) { Text(if (delayMinutes == 0 && customDelay.isEmpty()) "开始下载" else "定时下载") }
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
    settings: CoreApi.Settings,
    scheduled: List<ScheduledItem>,
    onCancelScheduled: (ScheduledItem) -> Unit,
    onCancelCoreScheduled: (CoreApi.Task) -> Unit,
    addAction: String?,
    onAddActionConsumed: () -> Unit,
    onSettingsChange: (CoreApi.Settings) -> Unit,
    coreReady: Boolean,
    stateFilter: String,
    onStateFilter: (String) -> Unit,
    categoryFilter: String,
    onCategoryFilter: (String) -> Unit,
    onDarkToggle: () -> Unit,
    onOpenSearch: () -> Unit,
    onOpenTask: (Long) -> Unit,
    onTaskAction: (Long, String) -> Unit,
    onPauseAll: () -> Unit,
    onResumeAll: () -> Unit,
    onDeleteTask: (Long, Boolean) -> Unit,
    onAct: (() -> Unit) -> Unit,
    onRefresh: () -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val totalSpeed = tasks.sumOf { it.speed }
    val totalUp = tasks.sumOf { it.upSpeed }
    val active = tasks.count { it.state == "downloading" || it.state == "probing" }
    val eta = tasks.filter { it.eta > 0 }.minOfOrNull { it.eta } ?: 0

    var showImportPaste by remember { mutableStateOf(false) }
    var menuTask by remember { mutableStateOf<CoreApi.Task?>(null) }
    var renameTask by remember { mutableStateOf<CoreApi.Task?>(null) }
    var limitTask by remember { mutableStateOf<CoreApi.Task?>(null) }
    var deleteTask by remember { mutableStateOf<CoreApi.Task?>(null) }
    var throughputExpanded by remember { mutableStateOf(false) }

    fun importLinks(raw: String, source: String) {
        // 每行提取链接：带标题/说明的行也能导入，纯链接照常
        val links = raw.lines().mapNotNull { line ->
            val t = line.trim()
            if (t.isEmpty()) null else CoreApi.extractLink(t) ?: t
        }
        if (links.isEmpty()) {
            Toast.makeText(context, "没有读到链接", Toast.LENGTH_SHORT).show()
            return
        }
        scope.launch {
            var ok = 0
            var bad = 0
            var firstErr: String? = null
            withContext(Dispatchers.IO) {
                for (link in links) {
                    val err = CoreApi.add(link)
                    if (err == null) ok++ else {
                        bad++
                        if (firstErr == null) firstErr = err
                    }
                }
            }
            Toast.makeText(
                context,
                "导入完成：成功 $ok 条" + if (bad > 0) "，失败 $bad 条（${firstErr ?: ""}）" else "",
                Toast.LENGTH_LONG,
            ).show()
            logLine(context, "导入链接($source) 成功 $ok 失败 $bad")
            onRefresh()
        }
    }

    val importFileLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.GetContent(),
    ) { uri: Uri? ->
        if (uri != null) {
            scope.launch {
                val text = withContext(Dispatchers.IO) {
                    try {
                        context.contentResolver.openInputStream(uri)?.bufferedReader()?.readText()
                    } catch (e: Exception) {
                        null
                    }
                }
                if (text.isNullOrEmpty()) {
                    Toast.makeText(context, "这个文件读不出文本", Toast.LENGTH_SHORT).show()
                } else {
                    importLinks(text, "文本文件")
                }
            }
        }
    }

    val torrentFileLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.GetContent(),
    ) { uri: Uri? ->
        if (uri != null) {
            scope.launch {
                val info = withContext(Dispatchers.IO) {
                    try {
                        val bytes = context.contentResolver.openInputStream(uri)?.use { input ->
                            val buf = ByteArray(TorrentMagnet.MAX_TORRENT_BYTES + 1)
                            var total = 0
                            while (true) {
                                val n = input.read(buf, total, buf.size - total)
                                if (n < 0) break
                                total += n
                                if (total > TorrentMagnet.MAX_TORRENT_BYTES) break
                            }
                            if (total > TorrentMagnet.MAX_TORRENT_BYTES) null else buf.copyOf(total)
                        }
                        bytes?.let { TorrentMagnet.parse(it) }
                    } catch (e: Exception) {
                        null
                    }
                }
                if (info == null) {
                    Toast.makeText(context, "这个 .torrent 文件读不懂或太大了，没添加。", Toast.LENGTH_LONG).show()
                } else {
                    // tracker/webseed/私有标记一并传核心
                    val err = withContext(Dispatchers.IO) { CoreApi.addTorrent(info) }
                    Toast.makeText(
                        context, err ?: "种子已添加",
                        if (err == null) Toast.LENGTH_SHORT else Toast.LENGTH_LONG,
                    ).show()
                    onRefresh()
                }
            }
        }
    }

    // + 菜单转交的动作：导入链接/打开种子
    androidx.compose.runtime.LaunchedEffect(addAction) {
        when (addAction) {
            "import_paste" -> { showImportPaste = true; onAddActionConsumed() }
            "import_file" -> { importFileLauncher.launch("text/*"); onAddActionConsumed() }
            "open_torrent" -> { torrentFileLauncher.launch("*/*"); onAddActionConsumed() }
        }
    }

    val stateTabs = listOf("全部", "下载中", "已完成", "做种中", "失败", "已暂停")
    fun countFor(tab: String): Int = when (tab) {
        "全部" -> tasks.size
        "下载中" -> tasks.count { it.active }
        "已完成" -> tasks.count { it.state == "done" && !it.seeding }
        "做种中" -> tasks.count { it.seeding }
        "失败" -> tasks.count { it.state == "error" }
        "已暂停" -> tasks.count { it.state == "paused" }
        else -> 0
    }
    // v0.2.11 分类动态：只显示列表实际存在的类型；只有一类时只显该类（不摆「全部」），
    // 多类才加「全部」。选中类消失（任务删光）时回落全部，不卡空列表。
    val actualCategories = tasks.map { it.category }.distinct()
    val categories = if (actualCategories.size > 1) listOf("全部") + actualCategories else actualCategories
    val effectiveCategory = if (categoryFilter in categories) categoryFilter else "全部"
    val shown = tasks.filter { t ->
        val stateOk = when (stateFilter) {
            "全部" -> true
            "下载中" -> t.active
            "已完成" -> t.state == "done" && !t.seeding
            "做种中" -> t.seeding
            "失败" -> t.state == "error"
            "已暂停" -> t.state == "paused"
            else -> true
        }
        val catOk = effectiveCategory == "全部" || t.category == effectiveCategory
        stateOk && catOk
    }.let { list ->
        val sorted = when (UiPrefs.sortMode) {
            "size" -> list.sortedBy { max(it.total, it.downloaded) }
            "name" -> list.sortedBy { it.name.lowercase() }
            else -> list.sortedBy { it.id } // id 递增即创建时间
        }
        if (UiPrefs.sortDesc) sorted.reversed() else sorted
    }

    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 12.dp, bottom = 16.dp),
        verticalArrangement = Arrangement.spacedBy(if (UiPrefs.compactList) 8.dp else 12.dp),
    ) {
        item {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("下载", color = pal.text, fontSize = 34.sp, fontWeight = FontWeight.Bold, fontFamily = FontFamily.Cursive, modifier = Modifier.weight(1f))
                Surface(
                    shape = CircleShape, color = pal.card,
                    modifier = Modifier.size(44.dp).shadow(4.dp, CircleShape),
                ) {
                    IconButton(onClick = onOpenSearch) {
                        Icon(BdIcons.Search, contentDescription = "搜索下载", tint = pal.text)
                    }
                }
                Spacer(Modifier.width(10.dp))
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
                    .background(
                        // v0.2.13 有背景时吞吐卡局部底加实到 0.80，白字才看得清；
                        // 只实这一张卡，整屏背景不遮。
                        if (UiPrefs.hasBg) gradientOf(pal.primary.copy(alpha = 0.80f))
                        else gradientOf(pal.primary),
                    )
                    .clickable { throughputExpanded = !throughputExpanded }
                    .padding(20.dp),
            ) {
                Column {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text("实时吞吐", color = Color.White.copy(alpha = 0.85f), fontSize = 13.sp, modifier = Modifier.weight(1f))
                    }
                    Row(verticalAlignment = Alignment.Bottom) {
                        val parts = fmtSpeed(totalSpeed).split(" ")
                        Text(parts[0], color = Color.White, fontSize = 44.sp, fontWeight = FontWeight.Bold)
                        Spacer(Modifier.width(6.dp))
                        Text(
                            parts.getOrElse(1) { "B/s" }, color = Color.White.copy(alpha = 0.9f),
                            fontSize = 18.sp, modifier = Modifier.padding(bottom = 8.dp),
                        )
                    }
                    Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.padding(top = 6.dp)) {
                        Text("↑ 上传 ${fmtSpeed(totalUp)}", color = Color.White.copy(alpha = 0.9f), fontSize = 13.sp)
                        Spacer(Modifier.width(16.dp))
                        Text("活跃 $active", color = Color.White.copy(alpha = 0.9f), fontSize = 13.sp)
                        Spacer(Modifier.width(16.dp))
                        Text("剩余 ${fmtEta(eta)}", color = Color.White.copy(alpha = 0.9f), fontSize = 13.sp)
                    }
                    if (throughputExpanded) {
                        Column(modifier = Modifier.padding(top = 10.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            Text(
                                "活跃连接 ${tasks.sumOf { it.activeConnections }} 条 · 活跃分段 ${tasks.sumOf { it.activeSegments }}/${tasks.sumOf { it.totalSegments }} · " +
                                    "下载中 ${tasks.count { it.state == "downloading" }} 个 · 已完成 ${tasks.count { it.state == "done" }} 个",
                                color = Color.White.copy(alpha = 0.92f), fontSize = 13.sp,
                            )
                            tasks.filter { it.active }.forEach { t ->
                                Text(
                                    "${t.name.ifEmpty { t.url }}：${fmtSpeed(t.speed)} · 连接 ${t.activeConnections}/${t.threadsLimit} · " +
                                        "分段 ${t.activeSegments}/${t.totalSegments} · 剩余 ${fmtEta(t.eta)}",
                                    color = Color.White.copy(alpha = 0.85f), fontSize = 12.sp,
                                    maxLines = 1, overflow = TextOverflow.Ellipsis,
                                )
                            }
                            if (tasks.none { it.active }) {
                                Text("现在没有正在下载的任务", color = Color.White.copy(alpha = 0.85f), fontSize = 12.sp)
                            }
                        }
                    }
                    Row(
                        modifier = Modifier.padding(top = 14.dp),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Surface(
                            shape = RoundedCornerShape(20.dp),
                            color = Color.White.copy(alpha = 0.22f),
                            modifier = Modifier.weight(1f).clickable { onPauseAll() },
                        ) {
                            Row(
                                modifier = Modifier.padding(vertical = 10.dp),
                                horizontalArrangement = Arrangement.Center,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Icon(BdIcons.Pause, contentDescription = null, tint = Color.White, modifier = Modifier.size(16.dp))
                                Spacer(Modifier.width(5.dp))
                                Text("全部暂停", color = Color.White, fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
                            }
                        }
                        Surface(
                            shape = RoundedCornerShape(20.dp),
                            color = Color.White.copy(alpha = 0.22f),
                            modifier = Modifier.weight(1f).clickable { onResumeAll() },
                        ) {
                            Row(
                                modifier = Modifier.padding(vertical = 10.dp),
                                horizontalArrangement = Arrangement.Center,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Icon(BdIcons.Play, contentDescription = null, tint = Color.White, modifier = Modifier.size(16.dp))
                                Spacer(Modifier.width(5.dp))
                                Text("全部继续", color = Color.White, fontSize = 14.sp, fontWeight = FontWeight.SemiBold)
                            }
                        }
                    }
                }
            }
        }
        val coreScheduled = tasks.filter {
            it.state == "scheduled" || it.scheduledAtMillis > System.currentTimeMillis()
        }
        if (scheduled.isNotEmpty() || coreScheduled.isNotEmpty()) {
            item {
                Surface(shape = RoundedCornerShape(24.dp), color = pal.card, modifier = Modifier.fillMaxWidth()) {
                    Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(
                            "定时下载（${scheduled.size + coreScheduled.size}）",
                            color = pal.text, fontWeight = FontWeight.Bold, fontSize = 15.sp,
                        )
                        val fmt = SimpleDateFormat("MM-dd HH:mm", Locale.getDefault())
                        // 核心 scheduled_at 为准的定时任务
                        coreScheduled.forEach { task ->
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        fmt.format(Date(task.scheduledAtMillis)) + " 开始",
                                        color = pal.primary, fontSize = 13.sp, fontWeight = FontWeight.SemiBold,
                                    )
                                    Text(
                                        task.name.ifEmpty { task.url }, color = pal.sub, fontSize = 11.sp,
                                        maxLines = 1, overflow = TextOverflow.Ellipsis,
                                    )
                                }
                                TextButton(onClick = { onCancelCoreScheduled(task) }) {
                                    Text("取消", color = Color(0xFFEF4444))
                                }
                            }
                        }
                        scheduled.forEach { item ->
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        fmt.format(Date(item.atMillis)) + " 开始",
                                        color = pal.primary, fontSize = 13.sp, fontWeight = FontWeight.SemiBold,
                                    )
                                    Text(
                                        item.url, color = pal.sub, fontSize = 11.sp,
                                        maxLines = 1, overflow = TextOverflow.Ellipsis,
                                    )
                                }
                                TextButton(onClick = { onCancelScheduled(item) }) {
                                    Text("取消", color = Color(0xFFEF4444))
                                }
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
                            color = if (selected) Color.White else pal.text,
                            fontSize = 13.sp,
                            fontWeight = if (selected) FontWeight.Bold else FontWeight.SemiBold,
                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp),
                        )
                    }
                }
            }
        }
        item {
            Row(
                modifier = Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                listOf("time" to "时间", "size" to "大小", "name" to "名称").forEach { (mode, label) ->
                    val selected = UiPrefs.sortMode == mode
                    Surface(
                        shape = RoundedCornerShape(16.dp),
                        color = if (selected) pal.primary.copy(alpha = if (UiPrefs.hasBg) 0.35f else 0.12f) else pal.chipBg,
                        modifier = Modifier.clickable {
                            if (selected) {
                                UiPrefs.sortDesc = !UiPrefs.sortDesc
                            } else {
                                UiPrefs.sortMode = mode
                                UiPrefs.sortDesc = mode != "name"
                            }
                            UiPrefs.save(context)
                        },
                    ) {
                        Text(
                            label + if (selected) (if (UiPrefs.sortDesc) " ↓" else " ↑") else "",
                            color = if (selected) pal.primary else pal.text,
                            fontSize = 12.sp,
                            fontWeight = if (selected) FontWeight.Bold else FontWeight.SemiBold,
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                        )
                    }
                }
                if (categories.isNotEmpty()) {
                    Text("|", color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(horizontal = 2.dp))
                    for (cat in categories) {
                        val selected = effectiveCategory == cat || (categories.size == 1)
                        Surface(
                            shape = RoundedCornerShape(16.dp),
                            color = if (selected) pal.primary.copy(alpha = if (UiPrefs.hasBg) 0.35f else 0.12f) else pal.chipBg,
                            modifier = Modifier.clickable { onCategoryFilter(cat) },
                        ) {
                            Text(
                                cat,
                                color = if (selected) pal.primary else pal.sub,
                                fontSize = 12.sp,
                                fontWeight = if (selected) FontWeight.Bold else FontWeight.Normal,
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
            TaskRow(
                pal, task,
                onClick = { onOpenTask(task.id) },
                onAction = { a -> onTaskAction(task.id, a) },
                onLongClick = { menuTask = task },
            )
        }
    }

    // 长按菜单
    val mt = menuTask
    if (mt != null) {
        AlertDialog(
            onDismissRequest = { menuTask = null },
            containerColor = pal.card,
            title = {
                Text(mt.name, color = pal.text, fontWeight = FontWeight.Bold, maxLines = 2, overflow = TextOverflow.Ellipsis)
            },
            text = {
                Column {
                    MenuLine(pal, "复制链接") {
                        menuTask = null
                        // 自己复制的链接剪贴板识别不反弹
                        ClipboardGuard.markSelfCopied(context, mt.url)
                        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                        cm.setPrimaryClip(ClipData.newPlainText("download link", mt.url))
                        Toast.makeText(context, "链接已复制", Toast.LENGTH_SHORT).show()
                    }
                    MenuLine(pal, "分享文件") { menuTask = null; shareTaskFile(context, mt) }
                    MenuLine(pal, "打开文件") { menuTask = null; openTaskFile(context, mt) }
                    MenuLine(pal, "重命名") { menuTask = null; renameTask = mt }
                    MenuLine(
                        pal,
                        if (mt.speedLimitKbps > 0) "单任务限速（当前 ${mt.speedLimitKbps} KB/s）" else "单任务限速",
                    ) { menuTask = null; limitTask = mt }
                    MenuLine(pal, "重新下载") {
                        menuTask = null
                        scope.launch {
                            val err = withContext(Dispatchers.IO) {
                                CoreApi.deleteTask(mt.id, false)
                                CoreApi.add(mt.url)
                            }
                            Toast.makeText(
                                context, err ?: "已重新开始下载",
                                if (err == null) Toast.LENGTH_SHORT else Toast.LENGTH_LONG,
                            ).show()
                            onRefresh()
                        }
                    }
                    if (mt.active) {
                        MenuLine(pal, "暂停") { menuTask = null; onTaskAction(mt.id, "pause") }
                    }
                    if (mt.seeding) {
                        MenuLine(pal, "停止做种") { menuTask = null; onTaskAction(mt.id, "pause") }
                    }
                    if (mt.state == "paused" || mt.state == "error") {
                        MenuLine(pal, "继续") { menuTask = null; onTaskAction(mt.id, "resume") }
                    }
                    MenuLine(pal, "删除任务（保留文件）") {
                        menuTask = null
                        onDeleteTask(mt.id, false)
                    }
                    MenuLine(pal, "删除任务和文件", danger = true) {
                        menuTask = null
                        deleteTask = mt
                    }
                }
            },
            confirmButton = {},
            dismissButton = { TextButton(onClick = { menuTask = null }) { Text("取消") } },
        )
    }

    val dt = deleteTask
    if (dt != null) {
        AlertDialog(
            onDismissRequest = { deleteTask = null },
            containerColor = pal.card,
            title = { Text("删除任务和文件", color = pal.text, fontWeight = FontWeight.Bold) },
            text = { Text("「${dt.name}」的记录和下好的文件都会删掉，找不回来。", color = pal.sub) },
            confirmButton = {
                Button(
                    onClick = { deleteTask = null; onDeleteTask(dt.id, true) },
                    colors = ButtonDefaults.buttonColors(containerColor = Color(0xFFEF4444)),
                    shape = RoundedCornerShape(14.dp),
                ) { Text("删除") }
            },
            dismissButton = { TextButton(onClick = { deleteTask = null }) { Text("取消") } },
        )
    }

    val rt = renameTask
    if (rt != null) {
        var newName by remember(rt.id) { mutableStateOf(rt.name) }
        AlertDialog(
            onDismissRequest = { renameTask = null },
            containerColor = pal.card,
            title = { Text("重命名", color = pal.text, fontWeight = FontWeight.Bold) },
            text = {
                OutlinedTextField(
                    value = newName,
                    onValueChange = { newName = it },
                    singleLine = true,
                    shape = RoundedCornerShape(14.dp),
                    modifier = Modifier.fillMaxWidth(),
                )
            },
            confirmButton = {
                Button(
                    onClick = {
                        val name = newName.trim()
                        renameTask = null
                        if (name.isEmpty() || name == rt.name) return@Button
                        scope.launch {
                            val msg = withContext(Dispatchers.IO) { renameTaskFile(rt, name) }
                            Toast.makeText(context, msg, Toast.LENGTH_LONG).show()
                            onRefresh()
                        }
                    },
                    shape = RoundedCornerShape(14.dp),
                ) { Text("保存") }
            },
            dismissButton = { TextButton(onClick = { renameTask = null }) { Text("取消") } },
        )
    }

    val lt = limitTask
    if (lt != null) {
        var limitText by remember(lt.id) {
            mutableStateOf(if (lt.speedLimitKbps > 0) lt.speedLimitKbps.toString() else "")
        }
        AlertDialog(
            onDismissRequest = { limitTask = null },
            containerColor = pal.card,
            title = { Text("单任务限速", color = pal.text, fontWeight = FontWeight.Bold) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text(lt.name, color = pal.sub, fontSize = 13.sp, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    OutlinedTextField(
                        value = limitText,
                        onValueChange = { limitText = it.filter { c -> c.isDigit() }.take(7) },
                        placeholder = { Text("KB/s，留空或 0 = 不限速", color = pal.sub, fontSize = 13.sp) },
                        singleLine = true,
                        shape = RoundedCornerShape(14.dp),
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        listOf(0L, 256L, 512L, 1024L, 5120L).forEach { v ->
                            Surface(
                                shape = RoundedCornerShape(14.dp), color = pal.chipBg,
                                modifier = Modifier.clickable { limitText = if (v == 0L) "" else v.toString() },
                            ) {
                                Text(
                                    if (v == 0L) "不限" else "$v",
                                    color = pal.sub, fontSize = 12.sp,
                                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 7.dp),
                                )
                            }
                        }
                    }
                }
            },
            confirmButton = {
                Button(
                    onClick = {
                        val kbps = limitText.toLongOrNull() ?: 0L
                        limitTask = null
                        scope.launch {
                            val ok = withContext(Dispatchers.IO) { CoreApi.setTaskSpeedLimit(lt.id, kbps) }
                            Toast.makeText(
                                context,
                                if (ok) {
                                    if (kbps == 0L) "已取消单任务限速" else "已限速 $kbps KB/s"
                                } else {
                                    "当前下载核心还不支持单任务限速，没生效（全局限速在设置里）"
                                },
                                Toast.LENGTH_LONG,
                            ).show()
                            onRefresh()
                        }
                    },
                    shape = RoundedCornerShape(14.dp),
                ) { Text("保存") }
            },
            dismissButton = { TextButton(onClick = { limitTask = null }) { Text("取消") } },
        )
    }

    if (showImportPaste) {
        var importText by remember { mutableStateOf("") }
        AlertDialog(
            onDismissRequest = { showImportPaste = false },
            containerColor = pal.card,
            title = { Text("导入链接列表", color = pal.text, fontWeight = FontWeight.Bold) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    OutlinedTextField(
                        value = importText,
                        onValueChange = { importText = it },
                        placeholder = { Text("一行一个链接，直链和磁力都行", color = pal.sub) },
                        modifier = Modifier.fillMaxWidth(),
                        shape = RoundedCornerShape(16.dp),
                        minLines = 5,
                    )
                    Text(
                        "共 ${importText.lines().count { it.isNotBlank() }} 行，无效的会跳过并报数。",
                        color = pal.sub, fontSize = 12.sp,
                    )
                }
            },
            confirmButton = {
                Button(
                    onClick = {
                        showImportPaste = false
                        importLinks(importText, "粘贴")
                    },
                    shape = RoundedCornerShape(14.dp),
                ) { Text("导入") }
            },
            dismissButton = { TextButton(onClick = { showImportPaste = false }) { Text("取消") } },
        )
    }
}

@Composable
private fun MenuLine(pal: Pal, label: String, danger: Boolean = false, onClick: () -> Unit) {
    Text(
        label,
        color = if (danger) Color(0xFFEF4444) else pal.text,
        fontSize = 15.sp,
        modifier = Modifier.fillMaxWidth().clickable { onClick() }.padding(vertical = 12.dp),
    )
}

/** 重命名：先试核心接口；核心不支持时，已下完的文件直接改磁盘文件名。返回给用户看的说明。 */
fun renameTaskFile(task: CoreApi.Task, newName: String): String {
    if (CoreApi.renameTask(task.id, newName)) return "已重命名为「$newName」"
    val path = task.path
    if (task.state == "done" && !path.isNullOrEmpty()) {
        val file = File(path)
        if (file.exists()) {
            val target = File(file.parentFile, newName)
            if (target.exists()) return "同目录已有叫「$newName」的文件，没改。"
            return if (file.renameTo(target)) {
                "文件已改名为「$newName」（任务记录里的名字下次打开可能还是旧的）"
            } else {
                "改名失败，文件可能被占用。"
            }
        }
    }
    return "当前核心不支持任务重命名，没下完的任务先不能改名。"
}

// ---------- 备份 JSON ----------
/** 备份里的一条任务：链接 + 导出时状态 + 已下完任务的文件路径（恢复时判断要不要重下）。 */
data class BackupTask(val url: String, val state: String, val path: String?)

/** 解析好的备份：任务列表 + 恢复的设置（旧备份没设置段时为 null）。 */
data class BackupData(val tasks: List<BackupTask>, val settings: CoreApi.Settings?)

fun buildBackupJson(tasks: List<CoreApi.Task>, settings: CoreApi.Settings): String {
    val root = JSONObject()
    root.put("app", "BlankDown")
    root.put("backup_version", 1)
    root.put("exported_at", System.currentTimeMillis())
    val arr = JSONArray()
    for (t in tasks) {
        arr.put(
            JSONObject()
                .put("url", t.url)
                .put("name", t.name)
                .put("kind", t.kind)
                .put("state", t.state)
                // 只给已下完的记路径：恢复时文件还在就不重复下（见
                // shouldRestoreBackupTask）；没下完的不记，少暴露一点路径信息
                .put("path", if (t.state == "done") (t.path ?: "") else ""),
        )
    }
    root.put("tasks", arr)
    val cats = JSONArray()
    for (c in settings.categories) {
        cats.put(
            JSONObject().put("name", c.name)
                .put("extensions", JSONArray(c.extensions))
                .put("dir", c.dir),
        )
    }
    root.put(
        "settings",
        JSONObject()
            .put("threads", settings.threads)
            .put("classify", settings.classify)
            .put("clipboard_watch", settings.clipboardWatch)
            .put("download_dir", settings.downloadDir)
            .put("max_concurrent", settings.maxConcurrent)
            .put("speed_limit_kbps", settings.speedLimitKbps)
            .put("proxy_url", SecretVault.redactProxy(settings.proxyUrl)) // 备份不带代理密码明文
            .put("connect_timeout_secs", settings.connectTimeoutSecs)
            .put("retry_count", settings.retryCount)
            .put("retry_interval_secs", settings.retryIntervalSecs)
            .put("notify_on_complete", settings.notifyOnComplete)
            .put("notify_progress", settings.notifyProgress)
            .put("notify_on_error", settings.notifyOnError)
            .put("keep_awake", settings.keepAwake)
            .put("resume_on_start", settings.resumeOnStart)
            .put("auto_clean_done_days", settings.autoCleanDoneDays)
            .put("file_exists", settings.fileExists)
            .put("user_agent", settings.userAgent)
            .put("user_agent_custom", settings.userAgentCustom)
            .put("follow_last_dir", settings.followLastDir)
            .put("silent_download", settings.silentDownload)
            .put("clipboard_extensions", settings.clipboardExtensions)
            .put("hash_check", settings.hashCheck)
            .put("wifi_only", settings.wifiOnly)
            .put("low_battery_percent", settings.lowBatteryPercent)
            .put("bt_enabled", settings.btEnabled)
            .put("bt_dht", settings.btDht)
            .put("bt_seed_enabled", settings.btSeedEnabled)
            .put("bt_seed_ratio_x100", settings.btSeedRatioX100)
            .put("bt_seed_time_mins", settings.btSeedTimeMins)
            .put("bt_upload_limit_kbps", settings.btUploadLimitKbps)
            .put("bt_trackers", settings.btTrackers)
            .put("segment_mode", settings.segmentMode)
            .put("fixed_segments", settings.fixedSegments)
            // 三个开关旧版备份漏了，恢复后被重置（智能线程/自动打开/APK 自动安装）
            .put("threads_auto", settings.threadsAuto)
            .put("auto_open_on_complete", settings.autoOpenOnComplete)
            .put("auto_install_apk", settings.autoInstallApk)
            .put("clipboard_extensions_set", settings.clipboardExtensionsSet)
            .put("categories", cats),
    )
    return root.toString(2)
}

/**
 * 解析备份；不是备份文件返回 null。
 * current 是当前设置：旧备份缺的字段（三个开关）保留当前值，
 * 不拿默认值把用户现有的开关冲掉。
 */
fun parseBackupJson(text: String, current: CoreApi.Settings? = null): BackupData? {
    return try {
        val root = JSONObject(text)
        if (root.optString("app") != "BlankDown" && !root.has("tasks")) return null
        val arr = root.optJSONArray("tasks") ?: JSONArray()
        val backupTasks = (0 until arr.length()).mapNotNull { i ->
            val item = arr.opt(i)
            val url = when (item) {
                is JSONObject -> item.optString("url")
                is String -> item
                else -> ""
            }.trim()
            if (!CoreApi.isValidLink(url)) return@mapNotNull null
            val state = if (item is JSONObject) item.optString("state") else ""
            val path = if (item is JSONObject) {
                item.optString("path").takeIf { it.isNotEmpty() && it != "null" }
            } else {
                null
            }
            BackupTask(url, state, path)
        }.distinctBy { it.url }
        val s = root.optJSONObject("settings")
        val restored = if (s == null) null else {
            val catsArr = s.optJSONArray("categories")
            val cats = if (catsArr == null || catsArr.length() == 0) CoreApi.defaultCategories()
            else (0 until catsArr.length()).mapNotNull { i ->
                val c = catsArr.optJSONObject(i) ?: return@mapNotNull null
                val name = c.optString("name").trim()
                if (name.isEmpty()) return@mapNotNull null
                val extArr = c.optJSONArray("extensions")
                val exts = if (extArr == null) emptyList()
                else (0 until extArr.length()).map { extArr.optString(it) }.filter { it.isNotEmpty() }
                CoreApi.Category(name, exts, c.optString("dir"))
            }.ifEmpty { CoreApi.defaultCategories() }
            CoreApi.Settings(
                threads = s.optInt("threads", 8),
                classify = s.optBoolean("classify", true),
                clipboardWatch = s.optBoolean("clipboard_watch", true),
                downloadDir = s.optString("download_dir"),
                maxConcurrent = s.optInt("max_concurrent", 3),
                speedLimitKbps = s.optLong("speed_limit_kbps", 0),
                proxyUrl = s.optString("proxy_url").takeUnless { it.contains("***") } ?: "", // 脱敏备份不带密码，恢复后需重填
                connectTimeoutSecs = s.optInt("connect_timeout_secs", 15),
                retryCount = s.optInt("retry_count", 5),
                retryIntervalSecs = s.optInt("retry_interval_secs", 3),
                notifyOnComplete = s.optBoolean("notify_on_complete", true),
                notifyProgress = s.optBoolean("notify_progress", true),
                notifyOnError = s.optBoolean("notify_on_error", true),
                keepAwake = s.optBoolean("keep_awake", false),
                resumeOnStart = s.optBoolean("resume_on_start", false),
                autoCleanDoneDays = s.optLong("auto_clean_done_days", 0),
                fileExists = s.optString("file_exists", "rename"),
                userAgent = s.optString("user_agent", "smart"),
                userAgentCustom = s.optString("user_agent_custom"),
                followLastDir = s.optBoolean("follow_last_dir", false),
                silentDownload = s.optBoolean("silent_download", false),
                clipboardExtensions = s.optString("clipboard_extensions"),
                hashCheck = s.optBoolean("hash_check", false),
                wifiOnly = s.optBoolean("wifi_only", false),
                lowBatteryPercent = s.optInt("low_battery_percent", 0),
                btEnabled = s.optBoolean("bt_enabled", true),
                btDht = s.optBoolean("bt_dht", true),
                btSeedEnabled = s.optBoolean("bt_seed_enabled", true),
                btSeedRatioX100 = s.optLong("bt_seed_ratio_x100", 0),
                btSeedTimeMins = s.optLong("bt_seed_time_mins", 0),
                btUploadLimitKbps = s.optLong("bt_upload_limit_kbps", 0),
                btTrackers = s.optString("bt_trackers"),
                segmentMode = s.optString("segment_mode", "smart")
                    .takeIf { it in listOf("smart", "max", "fixed") } ?: "smart",
                fixedSegments = s.optInt("fixed_segments", 8).coerceIn(1, 128),
                threadsAuto = s.optBoolean("threads_auto", current?.threadsAuto ?: true),
                autoOpenOnComplete = s.optBoolean(
                    "auto_open_on_complete", current?.autoOpenOnComplete ?: false,
                ),
                autoInstallApk = s.optBoolean(
                    "auto_install_apk", current?.autoInstallApk ?: false,
                ),
                clipboardExtensionsSet = s.optBoolean("clipboard_extensions_set", false),
                categories = cats,
            )
        }
        BackupData(backupTasks, restored)
    } catch (e: Exception) {
        null
    }
}

// ---------- 任务卡片 ----------
@OptIn(ExperimentalFoundationApi::class)
@Composable
fun TaskRow(
    pal: Pal,
    task: CoreApi.Task,
    onClick: () -> Unit,
    onAction: (String) -> Unit,
    onLongClick: () -> Unit = {},
) {
    val context = LocalContext.current
    val compact = UiPrefs.compactList
    Surface(
        shape = RoundedCornerShape(if (compact) 18.dp else 24.dp), color = pal.card,
        modifier = Modifier.fillMaxWidth().combinedClickable(
            onClick = onClick,
            onLongClick = onLongClick,
        ),
    ) {
        Column(modifier = Modifier.padding(if (compact) 12.dp else 16.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Box(
                    modifier = Modifier
                        .size(if (compact) 38.dp else 46.dp)
                        .clip(RoundedCornerShape(14.dp))
                        .background(categoryColor(task.category).copy(alpha = 0.14f)),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        if (task.kind == "torrent") BdIcons.Magnet else BdIcons.File,
                        contentDescription = null,
                        tint = categoryColor(task.category),
                        modifier = Modifier.size(if (compact) 20.dp else 24.dp),
                    )
                }
                Spacer(Modifier.width(12.dp))
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        task.name, color = pal.text, fontSize = 15.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = if (compact) 1 else 2, overflow = TextOverflow.Ellipsis,
                    )
                    val sizeText = if (task.total > 0) {
                        "${fmtSize(task.downloaded)} / ${fmtSize(task.total)}"
                    } else {
                        fmtSize(task.downloaded)
                    }
                    val meta = buildString {
                        append(sizeText)
                        if (!UiPrefs.hideSource) {
                            append(" · ")
                            append(if (task.kind == "torrent") "BT/磁力" else "HTTP")
                        }
                        append(" · ")
                        append(task.category)
                        if (task.speedLimitKbps > 0) append(" · 限速 ${task.speedLimitKbps} KB/s")
                    }
                    Text(meta, color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 2.dp))
                }
                when {
                    task.active -> {
                        IconButton(onClick = { onAction("pause") }) {
                            Icon(BdIcons.Pause, contentDescription = "暂停", tint = pal.primary)
                        }
                    }
                    task.state == "paused" || task.state == "error" -> {
                        IconButton(onClick = { onAction("resume") }) {
                            Icon(BdIcons.Play, contentDescription = "继续", tint = pal.primary)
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
            if (task.active || task.state == "paused") {
                Spacer(Modifier.height(if (compact) 8.dp else 12.dp))
                if (task.kind == "http" && task.segDetail.isNotEmpty()) {
                    // v0.2.10 分段格子：一格一段数得清（段多自动合并），详情页有三色计数
                    SegmentCells(pal, task.segDetail, height = 10.dp)
                } else {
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
                    if (task.kind == "http" && task.activeConnections > 0) {
                        Text(
                            "连接 ${task.activeConnections}/${task.threadsLimit.takeIf { it > 0 } ?: task.segments}",
                            color = pal.sub, fontSize = 12.sp,
                            modifier = Modifier.padding(start = 8.dp),
                        )
                    }
                    if (task.kind == "http" && task.segDetail.isNotEmpty()) {
                        val segSummary = SegmentCellsLogic.summarize(task.segDetail)
                        Text(
                            "分段 ${segSummary.done + segSummary.active}/${segSummary.total}",
                            color = pal.sub, fontSize = 12.sp,
                            modifier = Modifier.padding(start = 8.dp),
                        )
                    }
                }
            }
            val shownError = task.error?.takeUnless {
                task.state == "done" ||
                    (task.state == "downloading" && task.speed > 0 && it.contains("正在自动重试"))
            }
            if (!shownError.isNullOrEmpty()) {
                Text(shownError, color = Color(0xFFEF4444), fontSize = 12.sp, modifier = Modifier.padding(top = 8.dp))
            } else if (!task.notice.isNullOrEmpty() && task.state != "done") {
                Text(task.notice, color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 8.dp))
            }
        }
    }
}

fun openTaskFile(context: Context, task: CoreApi.Task, direct: Boolean = false) {
    val path = task.path
    if (path.isNullOrEmpty() || path == "null") {
        Toast.makeText(context, "还没拿到文件路径，文件在 Download/LiubaiDownloads 里找。", Toast.LENGTH_LONG).show()
        return
    }
    openFileByPath(context, path, direct)
}

/** 按路径打开完成文件（待自动打开补跳只有路径没有任务对象，共用同一套打开/安装逻辑）。 */
fun openFileByPath(context: Context, path: String, direct: Boolean = false) {
    val file = File(path)
    if (!file.exists()) {
        Toast.makeText(context, "文件不在了，可能被移动或删了。原路径：$path", Toast.LENGTH_LONG).show()
        return
    }
    // APK 安装：没给「安装未知应用」权限时先引导去开，别让系统安装器直接失败
    if (file.extension.lowercase() == "apk" &&
        android.os.Build.VERSION.SDK_INT >= 26 &&
        !context.packageManager.canRequestPackageInstalls()
    ) {
        Toast.makeText(
            context,
            "先允许 BlankDown 安装未知应用，打开后回来再点打开文件。",
            Toast.LENGTH_LONG,
        ).show()
        // v0.2.13 自动安装是用户自己开的开关：没权限就明确跳去授权，
        // 旧版 direct 时静默返回，用户只看到「没触发」不知道卡在哪。
        logLine(context, "自动安装未触发：未授予安装未知应用权限，已引导授权")
        try {
            context.startActivity(
                Intent(
                    android.provider.Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    Uri.parse("package:${context.packageName}"),
                ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
            )
        } catch (e: Exception) {
            try {
                context.startActivity(
                    Intent(android.provider.Settings.ACTION_SECURITY_SETTINGS)
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                )
            } catch (e2: Exception) { }
        }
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
            // ClipData 带 URI，授权能跟到最终打开的应用（选择器场景更稳）
            clipData = android.content.ClipData.newUri(context.contentResolver, file.name, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        if (direct) {
            try {
                context.startActivity(intent) // 先直达默认应用，少打断
            } catch (e: Exception) {
                context.startActivity(Intent.createChooser(intent, "打开文件").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            }
        } else {
            context.startActivity(Intent.createChooser(intent, "打开文件").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        }
    } catch (e: Exception) {
        Toast.makeText(
            context,
            "打不开：没有能打开 .${file.extension} 的应用。文件在：$path",
            Toast.LENGTH_LONG,
        ).show()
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

// ---------- 搜索页：先选分类（也可不选）再搜名字 ----------
@Composable
fun SearchScreen(
    pal: Pal,
    tasks: List<CoreApi.Task>,
    categoryNames: List<String>,
    onBack: () -> Unit,
    onOpenTask: (Long) -> Unit,
    onTaskAction: (Long, String) -> Unit,
) {
    var query by remember { mutableStateOf("") }
    var selectedCategory by remember { mutableStateOf("全部") }
    val categories = listOf("全部") + categoryNames.distinct()
    val results = tasks.filter { t ->
        (selectedCategory == "全部" || t.category == selectedCategory) &&
            (query.isBlank() ||
                t.name.contains(query.trim(), ignoreCase = true) ||
                t.url.contains(query.trim(), ignoreCase = true))
    }.sortedByDescending { it.id }

    androidx.activity.compose.BackHandler { onBack() }
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 12.dp, bottom = 16.dp),
        verticalArrangement = Arrangement.spacedBy(if (UiPrefs.compactList) 8.dp else 12.dp),
    ) {
        item {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Surface(shape = CircleShape, color = pal.card, modifier = Modifier.size(42.dp)) {
                    IconButton(onClick = onBack) {
                        Icon(BdIcons.Back, contentDescription = "返回", tint = pal.text)
                    }
                }
                Spacer(Modifier.width(12.dp))
                Text("搜索下载", color = pal.text, fontSize = 24.sp, fontWeight = FontWeight.Bold, fontFamily = FontFamily.Cursive)
            }
        }
        item {
            OutlinedTextField(
                value = query,
                onValueChange = { query = it },
                placeholder = { Text("搜文件名或链接，如 mp4、域名", color = pal.sub) },
                leadingIcon = { Icon(BdIcons.Search, contentDescription = null, tint = pal.sub) },
                trailingIcon = {
                    if (query.isNotEmpty()) {
                        TextButton(onClick = { query = "" }) { Text("清空") }
                    }
                },
                singleLine = true,
                shape = RoundedCornerShape(20.dp),
                modifier = Modifier.fillMaxWidth(),
            )
        }
        item {
            Text("先选分类（不选就是全部）", color = pal.sub, fontSize = 12.sp)
            Spacer(Modifier.height(8.dp))
            Row(
                modifier = Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                for (cat in categories) {
                    val count = if (cat == "全部") tasks.size else tasks.count { it.category == cat }
                    val selected = selectedCategory == cat
                    Surface(
                        shape = RoundedCornerShape(18.dp),
                        color = if (selected) pal.primary else pal.chipBg,
                        modifier = Modifier.clickable { selectedCategory = cat },
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 14.dp, vertical = 9.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            if (cat != "全部") {
                                Box(
                                    Modifier.size(9.dp).clip(CircleShape)
                                        .background(categoryColor(cat)),
                                )
                                Spacer(Modifier.width(6.dp))
                            }
                            Text(
                                "$cat $count",
                                color = if (selected) Color.White else pal.sub,
                                fontSize = 13.sp,
                                fontWeight = if (selected) FontWeight.Bold else FontWeight.Normal,
                            )
                        }
                    }
                }
            }
        }
        item {
            Text(
                when {
                    query.isBlank() && selectedCategory == "全部" -> "全部任务 ${results.size} 个，点一个进详情，下好的可直接打开"
                    query.isBlank() -> "「$selectedCategory」共 ${results.size} 个"
                    else -> "找到 ${results.size} 个"
                },
                color = pal.sub, fontSize = 13.sp,
            )
        }
        if (results.isEmpty()) {
            item {
                Surface(shape = RoundedCornerShape(28.dp), color = pal.card, modifier = Modifier.fillMaxWidth()) {
                    Column(
                        modifier = Modifier.padding(vertical = 40.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                    ) {
                        Text("没找到", color = pal.sub, fontSize = 15.sp)
                        Text(
                            "换个关键词，或先切到「全部」分类再搜",
                            color = pal.sub, fontSize = 13.sp,
                            modifier = Modifier.padding(top = 6.dp),
                        )
                    }
                }
            }
        }
        items(results, key = { it.id }) { task ->
            TaskRow(
                pal, task,
                onClick = { onOpenTask(task.id) },
                onAction = { a -> onTaskAction(task.id, a) },
            )
        }
    }
}
