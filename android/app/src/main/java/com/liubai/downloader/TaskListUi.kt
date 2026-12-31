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
import androidx.compose.foundation.BorderStroke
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
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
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
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Surface
import androidx.compose.material3.SwipeToDismissBox
import androidx.compose.material3.SwipeToDismissBoxValue
import androidx.compose.material3.minimumInteractiveComponentSize
import androidx.compose.material3.rememberSwipeToDismissBoxState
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
import androidx.compose.ui.draw.rotate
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
import kotlinx.coroutines.delay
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
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AddDialog(
    pal: Pal,
    onDismiss: () -> Unit,
    onAdd: (String, Int) -> Unit,
    onAddWithHash: (String, String) -> Unit = { link, _ -> onAdd(link, 0) },
    existingUrls: Map<String, String> = emptyMap(),
) {
    val context = LocalContext.current
    var text by remember { mutableStateOf("") }
    var delayMinutes by remember { mutableStateOf(0) }
    var customDelay by remember { mutableStateOf("") }
    var expectedHash by remember { mutableStateOf("") }
    var importPreview by remember { mutableStateOf<ImportPreviewLogic.Preview?>(null) }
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
                            modifier = Modifier.minimumInteractiveComponentSize()
                                .clickable { delayMinutes = mins; customDelay = "" },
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
                OutlinedTextField(
                    value = expectedHash,
                    onValueChange = { expectedHash = it.trim() },
                    placeholder = { Text("期望 SHA-256（可选，64 位；下完自动校验，不一致不交付）", color = pal.sub, fontSize = 13.sp) },
                    singleLine = true,
                    shape = RoundedCornerShape(16.dp),
                    modifier = Modifier.fillMaxWidth(),
                )
                val linkKind = CoreApi.extractLink(text)?.let { ToolsLogic.linkKind(it) }
                val kindNotice = linkKind?.let { ToolsLogic.hlsNotice(it) }
                    ?: CoreApi.extractLink(text)?.let { ToolsLogic.netdiskName(it) }
                        ?.let { name ->
                            val code = ToolsLogic.extractShareCode(text)
                            "这是${name}分享链接，不是文件直链，当前版本还不能解析网盘。" +
                                (if (code != null) "已识别提取码 $code，先存好。" else "") +
                                "去网盘应用里下，或拿到直链再粘这里。"
                        }
                if (kindNotice != null) {
                    Text(kindNotice, color = Color(0xFFEF4444), fontSize = 13.sp)
                }
                Text(
                    if (delayMinutes == 0 && customDelay.isEmpty()) "点开始立刻下，文件信息边下边补全。多条链接会先出预览勾选。"
                    else "到点自动开始；期间别把应用从最近任务划掉，常驻通知在就没事。",
                    color = pal.sub, fontSize = 12.sp,
                )
            }
        },
        confirmButton = {
            Button(
                onClick = {
                    val links = CoreApi.extractLinks(text, ImportPreviewLogic.MAX_IMPORT_LINKS)
                    val kind = links.firstOrNull()?.let { ToolsLogic.linkKind(it) }
                    when {
                        kind != null && ToolsLogic.hlsNotice(kind) != null ->
                            Toast.makeText(context, ToolsLogic.hlsNotice(kind), Toast.LENGTH_LONG).show()
                        links.size > 1 -> {
                            importPreview = ImportPreviewLogic.preview(
                                text, existingUrls,
                                extract = { CoreApi.extractLinks(it, ImportPreviewLogic.MAX_IMPORT_LINKS) },
                                isValid = { CoreApi.isValidLink(it) },
                            )
                        }
                        links.size == 1 && expectedHash.isNotEmpty() -> {
                            val hash = expectedHash.lowercase()
                            if (hash.length == 64 && hash.all { it in '0'..'9' || it in 'a'..'f' }) {
                                onAddWithHash(links.first(), hash)
                            } else {
                                Toast.makeText(context, "期望哈希格式不对：要 64 位十六进制 SHA-256，没有创建任务。", Toast.LENGTH_LONG).show()
                            }
                        }
                        links.size == 1 ->
                            onAdd(links.first(), customDelay.toIntOrNull() ?: delayMinutes)
                        else ->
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
    importPreview?.let { preview ->
        ImportPreviewDialog(
            pal = pal,
            preview = preview,
            onDismiss = { importPreview = null },
            onConfirm = { urls ->
                importPreview = null
                urls.forEach { onAdd(it, customDelay.toIntOrNull() ?: delayMinutes) }
            },
        )
    }
}

// ---------- 下载页 ----------
@OptIn(ExperimentalMaterial3Api::class)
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
    val eta = GuardNetworkLogic.topEtaSec(tasks.map { it.state to it.eta }) // 顶部剩余取最大值，排队不计

    var showImportPaste by remember { mutableStateOf(false) }
    var importPreview by remember { mutableStateOf<ImportPreviewLogic.Preview?>(null) }
    var shareTask by remember { mutableStateOf<CoreApi.Task?>(null) }
    var noteTask by remember { mutableStateOf<CoreApi.Task?>(null) }
    var replaceTask by remember { mutableStateOf<CoreApi.Task?>(null) }
    var multiSelect by remember { mutableStateOf(false) }
    var selectedIds by remember { mutableStateOf<Set<Long>>(emptySet()) }
    var menuTask by remember { mutableStateOf<CoreApi.Task?>(null) }
    var renameTask by remember { mutableStateOf<CoreApi.Task?>(null) }
    var limitTask by remember { mutableStateOf<CoreApi.Task?>(null) }
    var deleteTask by remember { mutableStateOf<CoreApi.Task?>(null) }
    var throughputExpanded by remember { mutableStateOf(false) }
    // C3 滑动软删除：先本地隐藏 + 撤销窗口，超时才真删记录（文件保留）；
    // 撤销=取消隐藏，核心从未动过。窗口内离开本页则不删、任务重现（安全侧）。
    var pendingDelete by remember { mutableStateOf<CoreApi.Task?>(null) }
    var confirmBatchDelete by remember { mutableStateOf(false) }
    // C2 顶部 ETA 平滑器（与任务行各自独立）
    val topEtaSmoother = remember { TaskUiLogic.EtaSmoother() }
    var shownTopEta by remember { mutableStateOf(eta) }
    LaunchedEffect(eta, active, tasks.sumOf { it.downloaded }) {
        shownTopEta = topEtaSmoother.update(eta, System.currentTimeMillis(), active > 0)
    }
    LaunchedEffect(pendingDelete?.id) {
        val pending = pendingDelete ?: return@LaunchedEffect
        delay(5_000)
        if (pendingDelete?.id == pending.id) {
            pendingDelete = null
            onDeleteTask(pending.id, false)
        }
    }

    fun importLinks(raw: String, source: String) {
        // 浏览器下载记录 JSON/CSV（批8 P2-33）：先解析成链接再走同一预览
        val trimmed = raw.trim()
        if (trimmed.startsWith("[") || trimmed.startsWith("{")) {
            val records = ToolsLogic.parseBrowserRecords(raw) {
                CoreApi.extractLinks(it, ImportPreviewLogic.MAX_IMPORT_LINKS)
            }
            if (records.urls.isNotEmpty()) {
                Toast.makeText(
                    context,
                    "浏览器记录解析出 ${records.urls.size} 条" +
                        if (records.badRows > 0) "，${records.badRows} 行没认出来" else "",
                    Toast.LENGTH_LONG,
                ).show()
                importLinks(records.urls.joinToString("\n"), source)
                return
            }
        }
        // 先预览后导入（批6 P1-19）：分类计数、重复默认不勾、超限截断明示
        val existing = tasks.associate {
            ImportPreviewLogic.dedupeKey(it.url) to it.state
        }
        val preview = ImportPreviewLogic.preview(
            raw, existing,
            extract = { CoreApi.extractLinks(it, ImportPreviewLogic.MAX_IMPORT_LINKS) },
            isValid = { CoreApi.isValidLink(it) },
        )
        if (preview.rows.none { it.url != null }) {
            Toast.makeText(context, "没有读到有效链接（${preview.summary()}）", Toast.LENGTH_LONG).show()
            return
        }
        importPreview = preview
        logLine(context, "导入预览($source) ${preview.summary()}")
    }

    fun addImported(urls: List<String>) {
        scope.launch {
            var ok = 0
            var bad = 0
            var firstErr: String? = null
            withContext(Dispatchers.IO) {
                for (link in urls) {
                    val err = CoreApi.add(link)
                    if (err == null) ok++ else {
                        bad++
                        if (firstErr == null) firstErr = err
                    }
                }
            }
            if (ok > 0) DownloadService.ensureRunning(context)
            Toast.makeText(
                context,
                "导入完成：成功 $ok 条" + if (bad > 0) "，失败 $bad 条（${firstErr ?: ""}）" else "",
                Toast.LENGTH_LONG,
            ).show()
            logLine(context, "导入链接 成功 $ok 失败 $bad")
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
                        context.contentResolver.openInputStream(uri)?.use { input ->
                            val out = java.io.ByteArrayOutputStream()
                            val chunk = ByteArray(64 * 1024)
                            var total = 0
                            while (true) {
                                val n = input.read(chunk)
                                if (n < 0) break
                                total += n
                                if (total > ImportPreviewLogic.MAX_IMPORT_FILE_BYTES) {
                                    return@use null // 超 2MB 不整份读入
                                }
                                out.write(chunk, 0, n)
                            }
                            out.toString(Charsets.UTF_8.name())
                        }
                    } catch (e: Exception) {
                        null
                    }
                }
                if (text.isNullOrEmpty()) {
                    Toast.makeText(
                        context, "这个文件读不出文本，或超过 2MB 上限",
                        Toast.LENGTH_LONG,
                    ).show()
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

    // 页签计数守恒（批7 P1-30）：每个任务恰好落进一个非「全部」页签，含「定时」
    val stateTabs = TaskUiLogic.STATE_TABS
    val nowForTabs = System.currentTimeMillis()
    fun tabOfTask(t: CoreApi.Task): String =
        TaskUiLogic.tabOf(t.state, t.seeding, t.scheduledAtMillis, nowForTabs)
    fun countFor(tab: String): Int =
        if (tab == "全部") tasks.size else tasks.count { tabOfTask(it) == tab }
    // v0.2.11 分类动态：只显示列表实际存在的类型；只有一类时只显该类（不摆「全部」），
    // 多类才加「全部」。选中类消失（任务删光）时回落全部，不卡空列表。
    val actualCategories = tasks.map { it.category }.distinct()
    val categories = if (actualCategories.size > 1) listOf("全部") + actualCategories else actualCategories
    val effectiveCategory = if (categoryFilter in categories) categoryFilter else "全部"
    val shown = tasks.filter { t ->
        val stateOk = stateFilter == "全部" || tabOfTask(t) == stateFilter
        val catOk = effectiveCategory == "全部" || t.category == effectiveCategory
        stateOk && catOk
    }.let { list ->
        // 稳定排序（批7 P1-30）：大小只按 total、自然名序、id 二级键不翻转
        TaskUiLogic.sortedTasks(
            list, UiPrefs.sortMode, UiPrefs.sortDesc,
            id = { it.id }, total = { it.total }, name = { it.name },
            queueOrder = UiPrefs.queueOrder(context),
        )
    }.filter { it.id != pendingDelete?.id } // C3 软删除隐藏中，撤销前不算可见

    Box(modifier = Modifier.fillMaxSize()) {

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
                    modifier = Modifier.size(48.dp).shadow(4.dp, CircleShape),
                ) {
                    IconButton(onClick = onOpenSearch, modifier = Modifier.size(48.dp)) {
                        Icon(BdIcons.Search, contentDescription = "搜索下载", tint = pal.text)
                    }
                }
                Spacer(Modifier.width(10.dp))
                Surface(
                    shape = CircleShape, color = pal.card,
                    modifier = Modifier.size(48.dp).shadow(4.dp, CircleShape),
                ) {
                    IconButton(onClick = onDarkToggle, modifier = Modifier.size(48.dp)) {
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
                        Text("剩余 ${fmtEta(shownTopEta)}", color = Color.White.copy(alpha = 0.9f), fontSize = 13.sp)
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
                            modifier = Modifier.weight(1f).heightIn(min = 48.dp).clickable { onPauseAll() },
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
                            modifier = Modifier.weight(1f).heightIn(min = 48.dp).clickable { onResumeAll() },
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
                                TextButton(onClick = { onCancelCoreScheduled(task) }, modifier = Modifier.minimumInteractiveComponentSize()) {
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
                                TextButton(onClick = { onCancelScheduled(item) }, modifier = Modifier.minimumInteractiveComponentSize()) {
                                    Text("取消", color = Color(0xFFEF4444))
                                }
                            }
                        }
                    }
                }
            }
        }
        if (multiSelect) {
            item {
                val selectedTasks = tasks.filter { it.id in selectedIds }
                val states = selectedTasks.map { it.state to it.seeding }
                Surface(shape = RoundedCornerShape(24.dp), color = pal.card, modifier = Modifier.fillMaxWidth()) {
                    Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(
                            "已选 ${selectedIds.size} 个（点任务勾选/取消）",
                            color = pal.text, fontWeight = FontWeight.Bold, fontSize = 15.sp,
                        )
                        // C3 全选只选当前可见（当前页签/分类下看得见的），隐藏项不带进来
                        Row(
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            val visibleIds = shown.map { it.id }
                            val allVisible = TaskUiLogic.allVisibleSelected(selectedIds, visibleIds)
                            Button(
                                onClick = {
                                    selectedIds = TaskUiLogic.toggleSelectVisible(selectedIds, visibleIds)
                                },
                                enabled = visibleIds.isNotEmpty(),
                                shape = RoundedCornerShape(14.dp),
                                modifier = Modifier.heightIn(min = 48.dp),
                            ) {
                                Text(
                                    if (allVisible) "取消全选当前页"
                                    else "全选当前页 ${visibleIds.size} 个",
                                )
                            }
                            TextButton(
                                onClick = { multiSelect = false; selectedIds = emptySet() },
                                modifier = Modifier.minimumInteractiveComponentSize(),
                            ) { Text("退出多选") }
                        }
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            val pauseN = ToolsLogic.batchApplicable("pause", states)
                            val resumeN = ToolsLogic.batchApplicable("resume", states)
                            Button(
                                onClick = {
                                    val ids = selectedTasks.filter {
                                        it.active || it.seeding
                                    }.map { it.id }
                                    scope.launch {
                                        val n = withContext(Dispatchers.IO) {
                                            CoreApi.batchAction(ids, "pause")
                                        }
                                        Toast.makeText(context, "已暂停 $n 个", Toast.LENGTH_SHORT).show()
                                        multiSelect = false; selectedIds = emptySet(); onRefresh()
                                    }
                                },
                                enabled = pauseN > 0,
                                shape = RoundedCornerShape(14.dp),
                                modifier = Modifier.heightIn(min = 48.dp),
                            ) { Text("暂停 $pauseN") }
                            Button(
                                onClick = {
                                    val ids = selectedTasks.filter {
                                        it.state == "paused" || it.state == "error"
                                    }.map { it.id }
                                    scope.launch {
                                        val n = withContext(Dispatchers.IO) {
                                            CoreApi.batchAction(ids, "resume")
                                        }
                                        Toast.makeText(context, "已继续 $n 个", Toast.LENGTH_SHORT).show()
                                        if (n > 0) DownloadService.ensureRunning(context)
                                        multiSelect = false; selectedIds = emptySet(); onRefresh()
                                    }
                                },
                                enabled = resumeN > 0,
                                shape = RoundedCornerShape(14.dp),
                                modifier = Modifier.heightIn(min = 48.dp),
                            ) { Text("继续 $resumeN") }
                            Button(
                                onClick = { confirmBatchDelete = true },
                                enabled = selectedIds.isNotEmpty(),
                                shape = RoundedCornerShape(14.dp),
                                modifier = Modifier.heightIn(min = 48.dp),
                            ) { Text("删记录 ${selectedIds.size}") }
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
                        modifier = Modifier.minimumInteractiveComponentSize()
                            .clickable { onStateFilter(tabName) },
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
                listOf("time" to "时间", "size" to "大小", "name" to "名称", "queue" to "队列").forEach { (mode, label) ->
                    val selected = UiPrefs.sortMode == mode
                    Surface(
                        shape = RoundedCornerShape(16.dp),
                        color = if (selected) pal.primary.copy(alpha = if (UiPrefs.hasBg) 0.35f else 0.12f) else pal.chipBg,
                        modifier = Modifier.minimumInteractiveComponentSize().clickable {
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
                            modifier = Modifier.minimumInteractiveComponentSize()
                                .clickable { onCategoryFilter(cat) },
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
                val kind = TaskUiLogic.emptyKind(
                    coreReady = coreReady,
                    coreFailed = CoreBootstrap.startError != null,
                    totalTasks = tasks.size,
                    shownTasks = 0,
                    query = "",
                    filterActive = stateFilter != "全部" || effectiveCategory != "全部",
                ) ?: TaskUiLogic.EmptyKind.TAB_EMPTY
                val (title, body) = TaskUiLogic.emptyText(kind)
                Surface(shape = RoundedCornerShape(28.dp), color = pal.card, modifier = Modifier.fillMaxWidth()) {
                    Column(
                        modifier = Modifier.padding(vertical = 44.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                    ) {
                        Text(title, color = pal.sub, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                        Text(
                            body,
                            color = pal.sub, fontSize = 13.sp,
                            modifier = Modifier.padding(top = 6.dp),
                        )
                        if (kind == TaskUiLogic.EmptyKind.FILTER_EMPTY ||
                            kind == TaskUiLogic.EmptyKind.TAB_EMPTY
                        ) {
                            TextButton(
                                onClick = {
                                    onStateFilter("全部"); onCategoryFilter("全部")
                                },
                                modifier = Modifier.minimumInteractiveComponentSize(),
                            ) { Text("看全部任务") }
                        }
                    }
                }
            }
        }
        items(shown, key = { it.id }) { task ->
            // C3 左滑删记录（文件保留）：滑到底不直接真删，先软隐藏进撤销窗口；
            // 多选模式下禁用滑动，免得勾选时误滑。多选批量删走确认框。
            val dismissState = rememberSwipeToDismissBoxState(
                confirmValueChange = { value ->
                    if (value == SwipeToDismissBoxValue.EndToStart && !multiSelect) {
                        // 已有待删的先落定，再挂新的，保证撤销条只对应一条
                        pendingDelete?.let { prev ->
                            if (prev.id != task.id) onDeleteTask(prev.id, false)
                        }
                        pendingDelete = task
                    }
                    false // 行本身不消失动画，靠软隐藏+撤销条接管，撤销时原位回来
                },
            )
            SwipeToDismissBox(
                state = dismissState,
                enableDismissFromStartToEnd = false,
                enableDismissFromEndToStart = !multiSelect,
                backgroundContent = {
                    Surface(
                        shape = RoundedCornerShape(if (UiPrefs.compactList) 18.dp else 24.dp),
                        color = Color(0xFFEF4444),
                        modifier = Modifier.fillMaxSize(),
                    ) {
                        // 背景行必须撑满整卡宽：只 wrap 内容时 Arrangement.End 不生效，
                        // 标签贴在左侧被滑开的卡面（及卡上「打开」按钮）压住截断。
                        Row(
                            modifier = Modifier.fillMaxSize().padding(horizontal = 20.dp),
                            horizontalArrangement = Arrangement.End,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Icon(
                                BdIcons.Delete, contentDescription = "删记录，文件保留",
                                tint = Color.White, modifier = Modifier.size(20.dp),
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                // 短文案单行不截断；「文件保留」在撤销条与无障碍描述里明说
                                "删记录", color = Color.White,
                                fontSize = 13.sp, fontWeight = FontWeight.SemiBold,
                                maxLines = 1, softWrap = false,
                            )
                        }
                    }
                },
            ) {
                TaskRow(
                    pal, task,
                    onClick = {
                        if (multiSelect) {
                            selectedIds = if (task.id in selectedIds) {
                                selectedIds - task.id
                            } else selectedIds + task.id
                        } else onOpenTask(task.id)
                    },
                    onAction = { a -> onTaskAction(task.id, a) },
                    onLongClick = { menuTask = task },
                    selected = multiSelect && task.id in selectedIds,
                    multiSelect = multiSelect,
                )
            }
        }
    }
    // C3 撤销条：5 秒内可撤销（核心未删，撤销即恢复显示）
    pendingDelete?.let { pending ->
        Surface(
            shape = RoundedCornerShape(20.dp),
            color = pal.text,
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .padding(horizontal = 16.dp, vertical = 12.dp)
                .shadow(8.dp, RoundedCornerShape(20.dp)),
        ) {
            Row(
                modifier = Modifier.padding(start = 16.dp, end = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    "已删记录「${pending.name}」（文件保留）",
                    color = pal.card, fontSize = 13.sp,
                    maxLines = 1, overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )
                TextButton(
                    onClick = { pendingDelete = null },
                    modifier = Modifier.minimumInteractiveComponentSize(),
                ) { Text("撤销", color = pal.primary, fontWeight = FontWeight.Bold) }
            }
        }
    }
    } // Box

    if (confirmBatchDelete) {
        AlertDialog(
            onDismissRequest = { confirmBatchDelete = false },
            containerColor = pal.card,
            title = { Text("删除 ${selectedIds.size} 条记录", color = pal.text, fontWeight = FontWeight.Bold) },
            text = { Text("只删任务记录，下好的文件保留。批量删除没有撤销，确认再删。", color = pal.sub) },
            confirmButton = {
                Button(
                    onClick = {
                        confirmBatchDelete = false
                        val ids = selectedIds.toList()
                        scope.launch {
                            val n = withContext(Dispatchers.IO) {
                                ids.count { CoreApi.deleteTask(it, false) }
                            }
                            Toast.makeText(
                                context, "已删 $n 条记录（文件保留）",
                                Toast.LENGTH_SHORT,
                            ).show()
                            multiSelect = false; selectedIds = emptySet(); onRefresh()
                        }
                    },
                    colors = ButtonDefaults.buttonColors(containerColor = Color(0xFFEF4444)),
                    shape = RoundedCornerShape(14.dp),
                    modifier = Modifier.heightIn(min = 48.dp),
                ) { Text("删除") }
            },
            dismissButton = {
                TextButton(
                    onClick = { confirmBatchDelete = false },
                    modifier = Modifier.minimumInteractiveComponentSize(),
                ) { Text("取消") }
            },
        )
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
                    // 顺序：分享链接、复制链接、分享文件（批2 P0-28）
                    MenuLine(pal, "分享链接") { menuTask = null; shareTask = mt }
                    MenuLine(pal, "复制链接") {
                        menuTask = null
                        if (!copyLinkSmart(context, mt)) shareTask = mt
                    }
                    MenuLine(pal, "分享文件") { menuTask = null; shareTaskFile(context, mt) }
                    MenuLine(pal, "打开文件") { menuTask = null; openTaskFile(context, mt) }
                    MenuLine(pal, "用其他应用打开") {
                        menuTask = null; openTaskFileChooser(context, mt)
                    }
                    MenuLine(pal, "打开文件夹") { menuTask = null; openTaskFolder(context, mt) }
                    MenuLine(pal, "克隆任务") {
                        menuTask = null
                        scope.launch {
                            val msg = withContext(Dispatchers.IO) { CoreApi.cloneTask(mt) }
                            Toast.makeText(
                                context, msg ?: "已克隆任务",
                                if (msg == null) Toast.LENGTH_SHORT else Toast.LENGTH_LONG,
                            ).show()
                            DownloadService.ensureRunning(context)
                            onRefresh()
                        }
                    }
                    MenuLine(pal, "备注/标签") { menuTask = null; noteTask = mt }
                    if (mt.state == "error" || mt.state == "paused") {
                        MenuLine(pal, "换链接继续") { menuTask = null; replaceTask = mt }
                    }
                    if (mt.active) {
                        MenuLine(pal, "优先下载（Boost）") {
                            menuTask = null
                            val plan = ToolsLogic.boostPlan(
                                mt.id,
                                tasks.map {
                                    Triple(
                                        it.id, it.state,
                                        if (it.total > 0) it.total - it.downloaded else Long.MAX_VALUE,
                                    )
                                },
                                tasks.filter { it.seeding }.map { it.id }.toSet(),
                            )
                            scope.launch {
                                withContext(Dispatchers.IO) {
                                    plan.yieldIds.forEach { CoreApi.taskAction(it, "pause") }
                                }
                                UiPrefs.saveBoostYieldIds(context, plan.yieldIds)
                                Toast.makeText(
                                    context,
                                    "已让 ${plan.yieldIds.size} 个任务让路" +
                                        if (plan.exemptIds.isNotEmpty()) {
                                            "，${plan.exemptIds.size} 个快下完不打断"
                                        } else "",
                                    Toast.LENGTH_LONG,
                                ).show()
                                onRefresh()
                            }
                        }
                    }
                    if (UiPrefs.boostYieldIds(context).isNotEmpty()) {
                        MenuLine(pal, "恢复 Boost 让路的任务") {
                            menuTask = null
                            val ids = UiPrefs.boostYieldIds(context)
                            scope.launch {
                                withContext(Dispatchers.IO) {
                                    ids.forEach { CoreApi.taskAction(it, "resume") }
                                }
                                UiPrefs.saveBoostYieldIds(context, emptyList())
                                Toast.makeText(context, "已恢复 ${ids.size} 个任务", Toast.LENGTH_SHORT).show()
                                DownloadService.ensureRunning(context)
                                onRefresh()
                            }
                        }
                    }
                    MenuLine(pal, "队列上移") {
                        menuTask = null
                        moveInQueue(context, tasks, mt.id, -1)
                        onRefresh()
                    }
                    MenuLine(pal, "队列下移") {
                        menuTask = null
                        moveInQueue(context, tasks, mt.id, 1)
                        onRefresh()
                    }
                    MenuLine(pal, "多选") {
                        menuTask = null
                        multiSelect = true
                        selectedIds = setOf(mt.id)
                    }
                    val ext = mt.name.substringAfterLast('.', "").lowercase()
                    if (ToolsLogic.previewKind(ext) != ToolsLogic.PreviewKind.NONE &&
                        mt.state == "done"
                    ) {
                        MenuLine(pal, "预览") { menuTask = null; previewTaskFile(context, mt) }
                    }
                    if (ToolsLogic.isArchive(ext) && mt.state == "done") {
                        MenuLine(pal, "解压到同目录") {
                            menuTask = null
                            scope.launch {
                                val msg = withContext(Dispatchers.IO) { unzipTaskFile(mt) }
                                Toast.makeText(context, msg, Toast.LENGTH_LONG).show()
                            }
                        }
                    }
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
                    MenuLine(pal, ToolsLogic.deleteRecordLabel(mt.state)) {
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
                                modifier = Modifier.minimumInteractiveComponentSize()
                                    .clickable { limitText = if (v == 0L) "" else v.toString() },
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
    shareTask?.let { st ->
        ShareLinkDialog(pal, st) { shareTask = null }
    }
    importPreview?.let { preview ->
        ImportPreviewDialog(
            pal = pal,
            preview = preview,
            onDismiss = { importPreview = null },
            onConfirm = { urls ->
                importPreview = null
                addImported(urls)
            },
        )
    }
    noteTask?.let { nt ->
        var note by remember(nt.id) { mutableStateOf(nt.note) }
        var tagsText by remember(nt.id) { mutableStateOf(nt.tags.joinToString("、")) }
        AlertDialog(
            onDismissRequest = { noteTask = null },
            containerColor = pal.card,
            title = { Text("备注/标签", color = pal.text, fontWeight = FontWeight.Bold) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    OutlinedTextField(
                        value = note, onValueChange = { note = it },
                        placeholder = { Text("备注（最多 500 字）", color = pal.sub, fontSize = 13.sp) },
                        shape = RoundedCornerShape(16.dp),
                        modifier = Modifier.fillMaxWidth(), minLines = 2,
                    )
                    OutlinedTextField(
                        value = tagsText, onValueChange = { tagsText = it },
                        placeholder = { Text("标签，顿号或空格分隔（最多 10 个）", color = pal.sub, fontSize = 13.sp) },
                        shape = RoundedCornerShape(16.dp),
                        modifier = Modifier.fillMaxWidth(), singleLine = true,
                    )
                }
            },
            confirmButton = {
                Button(onClick = {
                    val tags = tagsText.split('、', ' ', ',')
                        .map { it.trim() }.filter { it.isNotEmpty() }
                    val err = TaskUiLogic.noteTagsError(note, tags)
                    if (err != null) {
                        Toast.makeText(context, err, Toast.LENGTH_LONG).show()
                        return@Button
                    }
                    val clean = TaskUiLogic.normalizeNoteTags(note, tags)
                    noteTask = null
                    scope.launch {
                        val ok = withContext(Dispatchers.IO) {
                            CoreApi.setNoteTags(nt.id, clean.note, clean.tags)
                        }
                        Toast.makeText(
                            context,
                            if (ok) "备注/标签已保存" else "核心还没支持备注/标签，没存上",
                            Toast.LENGTH_LONG,
                        ).show()
                        onRefresh()
                    }
                }, shape = RoundedCornerShape(14.dp)) { Text("保存") }
            },
            dismissButton = { TextButton(onClick = { noteTask = null }) { Text("取消") } },
        )
    }
    replaceTask?.let { rt2 ->
        var newUrl by remember(rt2.id) { mutableStateOf("") }
        AlertDialog(
            onDismissRequest = { replaceTask = null },
            containerColor = pal.card,
            title = { Text("换链接继续", color = pal.text, fontWeight = FontWeight.Bold) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text(
                        "旧链接失效时粘新链接，核心会校验是同一个文件才保进度换。旧链接：" +
                            ShareLinkLogic.maskSensitive(rt2.url),
                        color = pal.sub, fontSize = 12.sp, maxLines = 3,
                        overflow = TextOverflow.Ellipsis,
                    )
                    OutlinedTextField(
                        value = newUrl, onValueChange = { newUrl = it },
                        placeholder = { Text("粘贴新链接", color = pal.sub, fontSize = 13.sp) },
                        shape = RoundedCornerShape(16.dp),
                        modifier = Modifier.fillMaxWidth(), minLines = 2,
                    )
                }
            },
            confirmButton = {
                Button(onClick = {
                    val link = CoreApi.extractLink(newUrl) ?: newUrl.trim()
                    replaceTask = null
                    scope.launch {
                        val err = withContext(Dispatchers.IO) { CoreApi.replaceUrl(rt2.id, link) }
                        Toast.makeText(
                            context, err ?: "已换链接，继续下载",
                            if (err == null) Toast.LENGTH_SHORT else Toast.LENGTH_LONG,
                        ).show()
                        if (err == null) DownloadService.ensureRunning(context)
                        onRefresh()
                    }
                }, shape = RoundedCornerShape(14.dp)) { Text("换链接") }
            },
            dismissButton = { TextButton(onClick = { replaceTask = null }) { Text("取消") } },
        )
    }
}

@Composable
private fun MenuLine(pal: Pal, label: String, danger: Boolean = false, onClick: () -> Unit) {
    Text(
        label,
        color = if (danger) Color(0xFFEF4444) else pal.text,
        fontSize = 15.sp,
        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable { onClick() }
            .padding(vertical = 14.dp),
    )
}

/**
 * 重命名只走核心（批7 P1-31）：旧版核心失败后直接改磁盘文件名，
 * 核心记录还是旧名，打开/做种/完整性全对不上。核心没回 ok 就明说没改。
 */
fun renameTaskFile(task: CoreApi.Task, newName: String): String {
    if (newName.contains('/') || newName.contains('\\')) return "名字里不能带斜杠，没改。"
    return if (CoreApi.renameTask(task.id, newName)) {
        "已重命名为「$newName」"
    } else {
        "核心重命名没生效，文件名和记录都没动（不单独改磁盘文件，免得记录对不上）。"
    }
}

/** 队列顺序本地保存 + 上报核心重排（批8 P2-19）；核心没回 ok 保留本地顺序。 */
fun moveInQueue(context: Context, tasks: List<CoreApi.Task>, id: Long, delta: Int) {
    val current = UiPrefs.queueOrder(context).ifEmpty { tasks.map { it.id } }
        .filter { tid -> tasks.any { it.id == tid } }
        .toMutableList()
    tasks.forEach { if (it.id !in current) current += it.id }
    val index = current.indexOf(id)
    val target = index + delta
    if (index < 0 || target !in current.indices) return
    val tmp = current[index]
    current[index] = current[target]
    current[target] = tmp
    UiPrefs.saveQueueOrder(context, current)
    Thread { CoreApi.reorderQueue(current) }.apply { isDaemon = true; start() }
    Toast.makeText(context, "队列顺序已调整（排序选「队列」查看）", Toast.LENGTH_SHORT).show()
}

/** 预览（批8 P2-26）：图片/文本/视频/PDF 交系统查看器，应用内不自绘大图。 */
fun previewTaskFile(context: Context, task: CoreApi.Task) {
    val path = task.path
    if (path.isNullOrEmpty() || !File(path).exists()) {
        Toast.makeText(context, "文件还没下好或不在了", Toast.LENGTH_SHORT).show()
        return
    }
    openFileByPath(context, path, direct = true, expectedDigest = task.expectedSha256, sourceUrl = task.url)
}

/**
 * 手动解压 zip/tar/gz（批8 P2-17）：路径穿越/符号链接/压缩炸弹三重拦，
 * 解到同目录新文件夹，不覆盖已有文件。
 */
fun unzipTaskFile(task: CoreApi.Task): String {
    val path = task.path ?: return "文件路径还没拿到，没解压。"
    val archive = File(path)
    if (!archive.isFile) return "文件不在了，没解压。"
    val ext = archive.extension.lowercase()
    val baseName = archive.name.removeSuffix(".$ext").removeSuffix(".tar")
    val destDir = File(archive.parentFile, "$baseName-解压")
    if (destDir.exists()) return "「${destDir.name}」已存在，没覆盖。先改名或删掉再解压。"
    destDir.mkdirs()
    var count = 0
    var totalBytes = 0L
    try {
        val input: java.io.InputStream = if (ext == "gz" || ext == "tgz") {
            java.util.zip.GZIPInputStream(archive.inputStream())
        } else archive.inputStream()
        if (ext == "zip") {
            java.util.zip.ZipInputStream(input).use { zip ->
                var entry = zip.nextEntry
                while (entry != null) {
                    if (!ToolsLogic.zipEntrySafe(entry.name)) {
                        destDir.deleteRecursively()
                        return "压缩包里有危险路径（${entry.name}），已停下并删掉解压目录。"
                    }
                    val outFile = File(destDir, entry.name)
                    if (entry.isDirectory) {
                        outFile.mkdirs()
                    } else {
                        outFile.parentFile?.mkdirs()
                        outFile.outputStream().use { out ->
                            val buf = ByteArray(64 * 1024)
                            while (true) {
                                val n = zip.read(buf)
                                if (n < 0) break
                                totalBytes += n
                                val bomb = ToolsLogic.unzipBombCheck(
                                    totalBytes, count + 1, archive.length(),
                                )
                                if (bomb != null) {
                                    destDir.deleteRecursively()
                                    return bomb
                                }
                                out.write(buf, 0, n)
                            }
                        }
                        count++
                    }
                    entry = zip.nextEntry
                }
            }
        } else {
            // tar（含 tar.gz）：512 字节块头解析，只处理普通文件/目录
            input.use { stream ->
                val header = ByteArray(512)
                while (true) {
                    var read = 0
                    while (read < 512) {
                        val n = stream.read(header, read, 512 - read)
                        if (n < 0) break
                        read += n
                    }
                    if (read < 512) break
                    val name = String(header, 0, 100, Charsets.UTF_8)
                        .trim('\u0000', ' ')
                    if (name.isEmpty()) break
                    val sizeText = String(header, 124, 12, Charsets.US_ASCII)
                        .trim('\u0000', ' ')
                    val size = sizeText.toLongOrNull(8) ?: 0L
                    val type = header[156].toInt().toChar()
                    if (!ToolsLogic.zipEntrySafe(name)) {
                        destDir.deleteRecursively()
                        return "压缩包里有危险路径（$name），已停下并删掉解压目录。"
                    }
                    val outFile = File(destDir, name)
                    if (type == '5') {
                        outFile.mkdirs()
                    } else if (type == '0' || type == '\u0000') {
                        outFile.parentFile?.mkdirs()
                        outFile.outputStream().use { out ->
                            var remaining = size
                            val buf = ByteArray(64 * 1024)
                            while (remaining > 0) {
                                val n = stream.read(buf, 0, minOf(buf.size.toLong(), remaining).toInt())
                                if (n < 0) break
                                totalBytes += n
                                val bomb = ToolsLogic.unzipBombCheck(
                                    totalBytes, count + 1, archive.length(),
                                )
                                if (bomb != null) {
                                    destDir.deleteRecursively()
                                    return bomb
                                }
                                out.write(buf, 0, n)
                                remaining -= n
                            }
                        }
                        count++
                    } else {
                        // 符号链接等特殊条目跳过并计数说明（不跟随，防穿越）
                        var remaining = size
                        val buf = ByteArray(64 * 1024)
                        while (remaining > 0) {
                            val n = stream.read(buf, 0, minOf(buf.size.toLong(), remaining).toInt())
                            if (n < 0) break
                            remaining -= n
                        }
                    }
                    val padding = (512 - (size % 512)) % 512
                    var skipped = 0L
                    while (skipped < padding) {
                        val n = stream.skip(padding - skipped)
                        if (n <= 0) break
                        skipped += n
                    }
                }
            }
        }
    } catch (e: Exception) {
        destDir.deleteRecursively()
        return "解压失败：${e.javaClass.simpleName} ${e.message ?: ""}，半成品已删。"
    }
    return "已解压 $count 个文件到「${destDir.name}」"
}

// ---------- 备份 JSON ----------
/** 备份里的一条任务：链接 + 导出时状态 + 已下完任务的文件路径（恢复时判断要不要重下）。 */
data class BackupTask(
    val url: String,
    val state: String,
    val path: String?,
    val name: String = "",
    val stripped: Boolean = false,
)

/** 解析好的备份：任务列表 + 恢复的设置（旧备份没设置段时为 null）。 */
data class BackupData(
    val tasks: List<BackupTask>,
    val settings: CoreApi.Settings?,
    val version: Int = 1,
    val exportedAtMillis: Long = 0,
    val unknownFieldCount: Int = 0,
    val strippedCount: Int = 0,
)

fun buildBackupJson(tasks: List<CoreApi.Task>, settings: CoreApi.Settings): String {
    val root = JSONObject()
    root.put("app", "BlankDown")
    root.put("backup_version", BackupLogic.KNOWN_BACKUP_VERSION)
    root.put("exported_at", System.currentTimeMillis())
    val arr = JSONArray()
    var strippedCount = 0
    for (t in tasks) {
        // 导出剥签名/passkey（批2 P0-26）：剥过的打标记，导入预览明说可能下不了
        val (strippedUrl, stripped) = ShareLinkLogic.stripSensitive(t.url)
        if (stripped) strippedCount++
        arr.put(
            JSONObject()
                .put("url", strippedUrl)
                .put("name", t.name)
                .put("kind", t.kind)
                .put("state", t.state)
                .put("stripped", stripped)
                .put("path", if (t.state == "done") (t.path ?: "") else ""),
        )
    }
    root.put("stripped_count", strippedCount)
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
            .put("bt_trackers", settings.btTrackers.lines().joinToString("\n") { ShareLinkLogic.stripSensitive(it.trim()).first })
            .put("segment_mode", settings.segmentMode)
            .put("fixed_segments", settings.fixedSegments)
            // 三个开关旧版备份漏了，恢复后被重置（智能线程/自动打开/APK 自动安装）
            .put("threads_auto", settings.threadsAuto)
            .put("auto_open_on_complete", settings.autoOpenOnComplete)
            .put("auto_install_apk", settings.autoInstallApk)
            .put("clipboard_extensions_set", settings.clipboardExtensionsSet)
            .put("network_auto_retry", settings.networkAutoRetry)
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
        // app 字段不对直接拒（批2 P0-30），不再「有 tasks 就放行」
        if (root.optString("app") != "BlankDown") return null
        val version = root.optInt("backup_version", 1)
        val exportedAt = root.optLong("exported_at", 0)
        val knownKeys = setOf(
            "app", "backup_version", "exported_at", "tasks", "settings", "stripped_count",
        )
        val unknownFieldCount = root.keys().asSequence().count { it !in knownKeys }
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
            BackupTask(
                url,
                BackupLogic.normalizeState(state),
                path,
                name = if (item is JSONObject) item.optString("name") else "",
                stripped = item is JSONObject && item.optBoolean("stripped", false),
            )
        } // 同链接多任务保留，不再 distinctBy 吃掉（批2 P0-30）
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
            // 缺字段保留本机现值（批2 P0-30），不拿硬编码默认冲掉用户设置
            val cur = current ?: CoreApi.Settings()
            CoreApi.Settings(
                threads = s.optInt("threads", cur.threads),
                classify = s.optBoolean("classify", cur.classify),
                clipboardWatch = s.optBoolean("clipboard_watch", cur.clipboardWatch),
                downloadDir = if (s.has("download_dir")) s.optString("download_dir") else cur.downloadDir,
                maxConcurrent = s.optInt("max_concurrent", cur.maxConcurrent),
                speedLimitKbps = s.optLong("speed_limit_kbps", cur.speedLimitKbps),
                proxyUrl = if (!s.has("proxy_url")) cur.proxyUrl
                    else s.optString("proxy_url").takeUnless { it.contains("***") }
                        ?.let { if (it.isEmpty()) cur.proxyUrl else it } ?: cur.proxyUrl,
                connectTimeoutSecs = s.optInt("connect_timeout_secs", cur.connectTimeoutSecs),
                retryCount = s.optInt("retry_count", cur.retryCount),
                retryIntervalSecs = s.optInt("retry_interval_secs", cur.retryIntervalSecs),
                notifyOnComplete = s.optBoolean("notify_on_complete", cur.notifyOnComplete),
                notifyProgress = s.optBoolean("notify_progress", cur.notifyProgress),
                notifyOnError = s.optBoolean("notify_on_error", cur.notifyOnError),
                keepAwake = s.optBoolean("keep_awake", cur.keepAwake),
                resumeOnStart = s.optBoolean("resume_on_start", cur.resumeOnStart),
                autoCleanDoneDays = s.optLong("auto_clean_done_days", cur.autoCleanDoneDays),
                fileExists = s.optString("file_exists", cur.fileExists),
                userAgent = s.optString("user_agent", cur.userAgent),
                userAgentCustom = if (s.has("user_agent_custom")) s.optString("user_agent_custom") else cur.userAgentCustom,
                followLastDir = s.optBoolean("follow_last_dir", cur.followLastDir),
                silentDownload = s.optBoolean("silent_download", cur.silentDownload),
                clipboardExtensions = if (s.has("clipboard_extensions")) s.optString("clipboard_extensions") else cur.clipboardExtensions,
                hashCheck = s.optBoolean("hash_check", cur.hashCheck),
                wifiOnly = s.optBoolean("wifi_only", cur.wifiOnly),
                lowBatteryPercent = s.optInt("low_battery_percent", cur.lowBatteryPercent),
                btEnabled = s.optBoolean("bt_enabled", cur.btEnabled),
                btDht = s.optBoolean("bt_dht", cur.btDht),
                btSeedEnabled = s.optBoolean("bt_seed_enabled", cur.btSeedEnabled),
                btSeedRatioX100 = s.optLong("bt_seed_ratio_x100", cur.btSeedRatioX100),
                btSeedTimeMins = s.optLong("bt_seed_time_mins", cur.btSeedTimeMins),
                btUploadLimitKbps = s.optLong("bt_upload_limit_kbps", cur.btUploadLimitKbps),
                btTrackers = if (s.has("bt_trackers")) s.optString("bt_trackers") else cur.btTrackers,
                segmentMode = s.optString("segment_mode", cur.segmentMode)
                    .takeIf { it in listOf("smart", "max", "fixed") } ?: cur.segmentMode,
                fixedSegments = s.optInt("fixed_segments", cur.fixedSegments).coerceIn(1, 128),
                threadsAuto = s.optBoolean("threads_auto", current?.threadsAuto ?: true),
                autoOpenOnComplete = s.optBoolean(
                    "auto_open_on_complete", current?.autoOpenOnComplete ?: false,
                ),
                autoInstallApk = s.optBoolean(
                    "auto_install_apk", current?.autoInstallApk ?: false,
                ),
                clipboardExtensionsSet = s.optBoolean(
                    "clipboard_extensions_set", cur.clipboardExtensionsSet,
                ),
                categories = if (catsArr == null) cur.categories else cats,
                networkAutoRetry = s.optBoolean("network_auto_retry", cur.networkAutoRetry),
            )
        }
        BackupData(
            backupTasks, restored,
            version = version,
            exportedAtMillis = exportedAt,
            unknownFieldCount = unknownFieldCount,
            strippedCount = root.optInt(
                "stripped_count", backupTasks.count { it.stripped },
            ),
        )
    } catch (e: Exception) {
        null
    }
}

/**
 * 任务卡亚克力底：把主题卡色往中性灰混掉大半饱和度再半透明，
 * 樱花等主题的粉实底不再整卡染色，壁纸/背景能透出来；
 * 有壁纸时 pal.card 本就是白 0.62/黑 0.55 半透明（与详情页卡一致），
 * 保留其 alpha 只去色。状态色只落在状态小色标上，不染整卡。
 */
private fun acrylicCardColor(base: Color): Color {
    val lum = 0.2126f * base.red + 0.7152f * base.green + 0.0722f * base.blue
    fun mix(c: Float) = c + (lum - c) * 0.72f
    val alpha = if (base.alpha < 0.99f) base.alpha else 0.78f
    return Color(mix(base.red), mix(base.green), mix(base.blue), alpha)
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
    selected: Boolean = false,
    multiSelect: Boolean = false,
) {
    val context = LocalContext.current
    val compact = UiPrefs.compactList
    // C2 本行 ETA 平滑（EWMA+不往回跳），原始 eta 只作输入不直接显示
    val etaSmoother = remember(task.id) { TaskUiLogic.EtaSmoother() }
    var shownEta by remember(task.id) { mutableStateOf(task.eta) }
    LaunchedEffect(task.id, task.eta, task.downloaded, task.state, task.seeding) {
        shownEta = etaSmoother.update(
            task.eta, System.currentTimeMillis(),
            active = task.active && !task.seeding,
        )
    }
    val statusKind = TaskUiLogic.statusKind(task.state, task.seeding)
    val statusColor = when (statusKind) {
        TaskUiLogic.StatusKind.DOWNLOADING, TaskUiLogic.StatusKind.PROBING -> pal.primary
        TaskUiLogic.StatusKind.DONE -> Color(0xFF22C55E)
        TaskUiLogic.StatusKind.ERROR -> Color(0xFFEF4444)
        TaskUiLogic.StatusKind.SEEDING -> Color(0xFF14B8A6)
        TaskUiLogic.StatusKind.QUEUED, TaskUiLogic.StatusKind.SCHEDULED -> Color(0xFFF59E0B)
        TaskUiLogic.StatusKind.PAUSED, TaskUiLogic.StatusKind.UNKNOWN -> pal.sub
    }
    Surface(
        shape = RoundedCornerShape(if (compact) 18.dp else 24.dp),
        // 半透明亚克力（同详情页卡的 pal.card 底、去饱和），选中只加主色描边+「已选」文字
        color = acrylicCardColor(pal.card),
        border = BorderStroke(
            if (selected) 1.5.dp else 1.dp,
            if (selected) pal.primary else pal.line,
        ),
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
                        if (task.seeding) {
                            val ratio = TaskUiLogic.shareRatio(task.uploaded, task.total)
                            if (ratio != null) append(" · 分享率 ${"%.2f".format(ratio)}")
                        }
                        if (task.tags.isNotEmpty()) append(" · " + task.tags.joinToString(" #", "#"))
                    }
                    Text(meta, color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 2.dp))
                    // C6 状态双编码：颜色点（形状也分）+ 文字标签，所有状态都显示，
                    // 不只靠颜色/进度条。多选选中另加勾+「已选」文字，不只靠底色。
                    Row(
                        modifier = Modifier.padding(top = 5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Row(
                            modifier = Modifier
                                .clip(RoundedCornerShape(999.dp))
                                .background(statusColor.copy(alpha = 0.12f))
                                .padding(horizontal = 8.dp, vertical = 3.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                        Box(
                            modifier = Modifier
                                .size(9.dp)
                                .then(
                                    when (TaskUiLogic.statusShape(statusKind)) {
                                        "diamond" -> Modifier.rotate(45f)
                                            .clip(RoundedCornerShape(2.dp))
                                        "square" -> Modifier.clip(RoundedCornerShape(2.dp))
                                        else -> Modifier.clip(CircleShape)
                                    },
                                )
                                .background(statusColor),
                        )
                        Text(
                            TaskUiLogic.statusLabel(statusKind),
                            color = statusColor, fontSize = 12.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1, softWrap = false,
                        )
                        }
                        if (multiSelect) {
                            if (selected) {
                                Icon(
                                    BdIcons.Check, contentDescription = null,
                                    tint = pal.primary, modifier = Modifier.size(16.dp),
                                )
                                Text(
                                    "已选", color = pal.primary, fontSize = 12.sp,
                                    fontWeight = FontWeight.Bold,
                                )
                            } else {
                                Text("未选", color = pal.sub, fontSize = 12.sp)
                            }
                        }
                    }
                }
                when {
                    task.active -> {
                        IconButton(onClick = { onAction("pause") }, modifier = Modifier.size(48.dp)) {
                            Icon(BdIcons.Pause, contentDescription = "暂停", tint = pal.primary)
                        }
                    }
                    task.state == "paused" || task.state == "error" -> {
                        IconButton(onClick = { onAction("resume") }, modifier = Modifier.size(48.dp)) {
                            Icon(BdIcons.Play, contentDescription = "继续", tint = pal.primary)
                        }
                    }
                    task.state == "done" -> {
                        Surface(
                            shape = RoundedCornerShape(16.dp),
                            color = pal.text.copy(alpha = 0.08f),
                            modifier = Modifier.widthIn(min = 68.dp).heightIn(min = 48.dp)
                                .clickable { openTaskFile(context, task) },
                        ) {
                            Box(
                                modifier = Modifier.padding(horizontal = 14.dp, vertical = 7.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    "打开", color = pal.text, fontSize = 13.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1, softWrap = false,
                                )
                            }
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
                        Text("${fmtSpeed(task.speed)} · 剩余 ${fmtEta(shownEta)}", color = pal.sub, fontSize = 12.sp)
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
            if (task.note.isNotEmpty()) {
                Text(
                    task.note, color = pal.sub, fontSize = 12.sp,
                    maxLines = 2, overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.padding(top = 6.dp),
                )
            }
            val shownError = task.error?.takeUnless {
                task.state == "done" ||
                    (task.state == "downloading" && task.speed > 0 && it.contains("正在自动重试"))
            }
            if (!shownError.isNullOrEmpty()) {
                Text(shownError, color = Color(0xFFEF4444), fontSize = 12.sp, modifier = Modifier.padding(top = 8.dp))
                val httpCode = Regex("\\b(4\\d\\d|5\\d\\d)\\b").find(shownError)
                    ?.groupValues?.get(1)?.toIntOrNull()
                val hint = httpCode?.let { TaskUiLogic.httpStatusText(it) }
                    ?: TaskUiLogic.certErrorText(shownError)
                    ?: GuardNetworkLogic.magicHint(
                        shownError,
                        DownloadService.isVpnActive(context) == true,
                    )
                if (hint != null && !shownError.contains(hint.take(12))) {
                    Text(hint, color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 4.dp))
                }
            } else if (!task.notice.isNullOrEmpty() && task.state != "done") {
                Text(task.notice, color = pal.sub, fontSize = 12.sp, modifier = Modifier.padding(top = 8.dp))
            }
        }
    }
}

fun openTaskFile(context: Context, task: CoreApi.Task, direct: Boolean = true) {
    val path = task.path
    if (path.isNullOrEmpty() || path == "null") {
        Toast.makeText(context, "还没拿到文件路径，文件在 Download/LiubaiDownloads 里找。", Toast.LENGTH_LONG).show()
        return
    }
    openFileByPath(
        context, path, direct,
        expectedDigest = task.expectedSha256, sourceUrl = task.url,
    )
}

/** 用其他应用打开：强制选择器（批7 P1-41）。 */
fun openTaskFileChooser(context: Context, task: CoreApi.Task) {
    val path = task.path
    if (path.isNullOrEmpty() || path == "null") {
        Toast.makeText(context, "还没拿到文件路径", Toast.LENGTH_SHORT).show()
        return
    }
    openFileByPath(
        context, path, direct = false,
        expectedDigest = task.expectedSha256, sourceUrl = task.url,
    )
}

/**
 * 打开文件前的更新验包判定（纯逻辑可单测）：APK 且包名与本应用相同，
 * 或来源是本仓库发布直链，就当自家更新包，必须先验包，
 * 不能从任务列表「打开」绕过工具页「验包并安装」的校验和/包名/版本/签名四验。
 * 普通 APK（别的包名、非本仓库来源）与非 APK 文件照常打开。
 */
object TaskOpenLogic {
    fun isOwnReleaseUrl(url: String?): Boolean =
        url?.lowercase()
            ?.contains("github.com/6klpo/liubai-downloader/releases/download/") == true

    fun needsUpdateVerify(
        ext: String,
        archivePackage: String?,
        ownPackage: String,
        sourceUrl: String?,
    ): Boolean =
        ext.equals("apk", ignoreCase = true) &&
            (archivePackage == ownPackage || isOwnReleaseUrl(sourceUrl))
}

/**
 * 按路径打开完成文件（待自动打开补跳只有路径没有任务对象，共用同一套打开/安装逻辑）。
 * 自家更新包先在后台线程验包（ToolsLogic.verifyDownloadedUpdate，
 * 期望校验和来自任务 expectedSha256；没有就拦下并指去工具页验包），
 * 验过才走普通打开/安装；其余文件行为不变。
 */
fun openFileByPath(
    context: Context,
    path: String,
    direct: Boolean = false,
    expectedDigest: String? = null,
    sourceUrl: String? = null,
) {
    val file = File(path)
    if (!file.exists() || !file.extension.equals("apk", ignoreCase = true)) {
        openFileUnchecked(context, path, direct)
        return
    }
    Thread {
        val archivePackage = try {
            context.packageManager.getPackageArchiveInfo(file.absolutePath, 0)?.packageName
        } catch (e: Exception) {
            null
        }
        val needsVerify = TaskOpenLogic.needsUpdateVerify(
            file.extension, archivePackage, context.packageName, sourceUrl,
        )
        val block = if (needsVerify) {
            verifySelfUpdateBlock(context, file, expectedDigest, archivePackage)
        } else {
            null
        }
        android.os.Handler(android.os.Looper.getMainLooper()).post {
            when {
                !needsVerify -> openFileUnchecked(context, path, direct)
                block != null -> Toast.makeText(context, block, Toast.LENGTH_LONG).show()
                else -> openFileUnchecked(context, path, direct)
            }
        }
    }.apply { isDaemon = true; start() }
}

/**
 * 自家更新包验包：与工具页「验包并安装」同一套判定
 * （校验和/包名/版本更高/签名一致），返回 null 才可安装。
 * 校验和不对的文案写了「已删包」，真删掉才不算假承诺，删失败明说。
 */
@Suppress("DEPRECATION") // API<28 的 GET_SIGNATURES/signatures/versionCode 兜底
private fun verifySelfUpdateBlock(
    context: Context,
    file: File,
    expectedDigest: String?,
    archivePackage: String?,
): String? {
    val pm = context.packageManager
    val flags = if (android.os.Build.VERSION.SDK_INT >= 28) {
        android.content.pm.PackageManager.GET_SIGNING_CERTIFICATES
    } else {
        android.content.pm.PackageManager.GET_SIGNATURES
    }
    fun signerDigests(info: android.content.pm.PackageInfo?): Set<String> {
        if (info == null) return emptySet()
        val certs = if (android.os.Build.VERSION.SDK_INT >= 28) {
            info.signingInfo?.apkContentsSigners?.map { it.toByteArray() }
        } else {
            info.signatures?.map { it.toByteArray() }
        }
        return certs.orEmpty().map { ToolsLogic.sha256Hex(it) }.toSet()
    }
    fun versionCodeOf(info: android.content.pm.PackageInfo?): Long? {
        if (info == null) return null
        return if (android.os.Build.VERSION.SDK_INT >= 28) info.longVersionCode
        else info.versionCode.toLong()
    }
    val archive = try {
        pm.getPackageArchiveInfo(file.absolutePath, flags)
    } catch (e: Exception) {
        null
    }
    val installed = try {
        pm.getPackageInfo(context.packageName, flags)
    } catch (e: Exception) {
        null
    }
    val archiveSigners = signerDigests(archive)
    val installedSigners = signerDigests(installed)
    val block = ToolsLogic.verifyDownloadedUpdate(
        apkFile = file,
        expectedDigest = expectedDigest,
        packageMatches = archivePackage == context.packageName,
        versionHigher = (versionCodeOf(archive) ?: 0L) >
            (versionCodeOf(installed) ?: appVersionCode(context)),
        signatureMatches = archiveSigners.isNotEmpty() && archiveSigners == installedSigners,
    ) ?: return null
    val guided = if (ToolsLogic.parseDigest(expectedDigest) == null) {
        "$block（回工具页「检查更新」点「验包并安装」走完整验包）"
    } else {
        block
    }
    if (block.contains("校验和不对") && file.exists() && !file.delete()) {
        return "$guided（删包失败，坏包还在：${file.absolutePath}，别手动装它）"
    }
    return guided
}

private fun openFileUnchecked(context: Context, path: String, direct: Boolean = false) {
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
    // MIME 补充表 + 特殊说明（批7 P1-41）：xapk/exe 直接说清，不甩选择器
    val ext = file.extension.lowercase()
    val systemMime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
    when (val plan = TaskUiLogic.openPlan(ext, systemMime)) {
        is TaskUiLogic.OpenPlan.Explain -> {
            Toast.makeText(context, plan.message + " 文件在：$path", Toast.LENGTH_LONG).show()
            return
        }
        else -> Unit
    }
    val mime = (TaskUiLogic.openPlan(ext, systemMime) as? TaskUiLogic.OpenPlan.View)?.mime ?: "*/*"
    try {
        val uri = FileProvider.getUriForFile(context, "com.liubai.downloader.fileprovider", file)
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, mime)
            clipData = android.content.ClipData.newUri(context.contentResolver, file.name, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        if (direct) {
            try {
                context.startActivity(intent) // 直达默认应用，少打断
            } catch (e: android.content.ActivityNotFoundException) {
                try {
                    context.startActivity(Intent.createChooser(intent, "打开文件").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                } catch (e2: Exception) {
                    Toast.makeText(
                        context,
                        TaskUiLogic.openErrorText(TaskUiLogic.OpenError.NO_APP, path),
                        Toast.LENGTH_LONG,
                    ).show()
                }
            }
        } else {
            context.startActivity(Intent.createChooser(intent, "打开文件").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        }
    } catch (e: IllegalArgumentException) {
        // FileProvider 范围外（自定义目录）：不是没应用，是路径不让共享
        Toast.makeText(
            context,
            TaskUiLogic.openErrorText(TaskUiLogic.OpenError.OUT_OF_SCOPE, path),
            Toast.LENGTH_LONG,
        ).show()
    } catch (e: SecurityException) {
        Toast.makeText(
            context,
            TaskUiLogic.openErrorText(TaskUiLogic.OpenError.PERMISSION, path),
            Toast.LENGTH_LONG,
        ).show()
    } catch (e: Exception) {
        Toast.makeText(
            context,
            TaskUiLogic.openErrorText(TaskUiLogic.OpenError.OTHER, path),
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
        val file = File(path)
        val uri = FileProvider.getUriForFile(context, "com.liubai.downloader.fileprovider", file)
        val intent = Intent(Intent.ACTION_SEND).apply {
            type = TaskUiLogic.MIME_OVERRIDES[file.extension.lowercase()]
                ?: MimeTypeMap.getSingleton().getMimeTypeFromExtension(file.extension.lowercase())
                ?: "*/*"
            putExtra(Intent.EXTRA_STREAM, uri)
            clipData = android.content.ClipData.newUri(context.contentResolver, file.name, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        context.startActivity(Intent.createChooser(intent, "分享文件"))
    } catch (e: Exception) {
        Toast.makeText(context, "分享失败", Toast.LENGTH_SHORT).show()
    }
}

// ---------- 搜索页：先选分类（也可不选）再搜名字 ----------
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SearchScreen(
    pal: Pal,
    tasks: List<CoreApi.Task>,
    categoryNames: List<String>,
    onBack: () -> Unit,
    onOpenTask: (Long) -> Unit,
    onTaskAction: (Long, String) -> Unit,
) {
    val context = LocalContext.current
    var query by remember { mutableStateOf(UiPrefs.searchQuery(context)) }
    var selectedCategory by remember { mutableStateOf("全部") }
    val categories = listOf("全部") + categoryNames.distinct()
    val results = tasks.filter { t ->
        (selectedCategory == "全部" || t.category == selectedCategory) &&
            TaskUiLogic.matchesQuery(
                query,
                listOf(t.name, t.url, t.note, t.category) + t.tags,
            )
    }.let { list ->
        TaskUiLogic.sortedTasks(
            list, UiPrefs.sortMode, UiPrefs.sortDesc,
            id = { it.id }, total = { it.total }, name = { it.name },
            queueOrder = UiPrefs.queueOrder(context),
        )
    }

    androidx.activity.compose.BackHandler { onBack() }
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 12.dp, bottom = 16.dp),
        verticalArrangement = Arrangement.spacedBy(if (UiPrefs.compactList) 8.dp else 12.dp),
    ) {
        item {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Surface(shape = CircleShape, color = pal.card, modifier = Modifier.size(48.dp)) {
                    IconButton(onClick = onBack, modifier = Modifier.size(48.dp)) {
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
                onValueChange = {
                    query = it
                    UiPrefs.saveSearchQuery(context, it)
                },
                placeholder = { Text("多词空格分隔：文件名/链接/备注/标签/分类", color = pal.sub) },
                leadingIcon = { Icon(BdIcons.Search, contentDescription = null, tint = pal.sub) },
                trailingIcon = {
                    if (query.isNotEmpty()) {
                        TextButton(
                            onClick = {
                                query = ""
                                UiPrefs.saveSearchQuery(context, "")
                            },
                            modifier = Modifier.minimumInteractiveComponentSize(),
                        ) { Text("清空") }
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
                        modifier = Modifier.minimumInteractiveComponentSize()
                            .clickable { selectedCategory = cat },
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
