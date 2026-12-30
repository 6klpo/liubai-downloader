package com.liubai.downloader

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.widget.Toast
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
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
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import java.security.MessageDigest

// ---------- 隐私政策弹窗（离线全文） ----------
@Composable
fun PrivacyPolicyDialog(pal: Pal, onDismiss: () -> Unit) {
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = pal.card,
        title = { Text("隐私政策", color = pal.text, fontWeight = FontWeight.Bold) },
        text = {
            Column(
                modifier = Modifier.heightIn(max = 480.dp)
                    .verticalScroll(rememberScrollState()),
            ) {
                Text(PrivacyConsent.policyText(), color = pal.sub, fontSize = 13.sp)
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("知道了") } },
    )
}

// ---------- 分享/复制链接敏感检查（批2 P0-28） ----------
fun copyLinkToClipboard(context: Context, url: String, sensitive: Boolean) {
    UiPrefs.markSelfCopiedKey(context, url)
    val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
    val clip = ClipData.newPlainText("download link", url)
    if (sensitive && Build.VERSION.SDK_INT >= 33) {
        clip.description.extras = android.os.PersistableBundle().apply {
            putBoolean(android.content.ClipDescription.EXTRA_IS_SENSITIVE, true)
        }
    }
    cm.setPrimaryClip(clip)
}

/** 普通链接直接复制返回 true；敏感返回 false，调用方弹确认框。 */
fun copyLinkSmart(context: Context, task: CoreApi.Task): Boolean {
    val result = ShareLinkLogic.check(task.url, task.hasHeaders, task.isPrivate)
    if (result.risk == ShareLinkLogic.Risk.NORMAL) {
        copyLinkToClipboard(context, task.url, sensitive = false)
        Toast.makeText(context, "链接已复制", Toast.LENGTH_SHORT).show()
        return true
    }
    return false
}

@Composable
fun ShareLinkDialog(pal: Pal, task: CoreApi.Task, onDismiss: () -> Unit) {
    val context = LocalContext.current
    val result = remember(task.id, task.url) {
        ShareLinkLogic.check(task.url, task.hasHeaders, task.isPrivate)
    }
    var includeName by remember { mutableStateOf(UiPrefs.shareIncludeName(context)) }
    var useSimplified by remember { mutableStateOf(result.simplified != null) }
    val shareUrl = if (useSimplified && result.simplified != null) result.simplified else task.url
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = pal.card,
        title = {
            Text(
                when (result.risk) {
                    ShareLinkLogic.Risk.SECRET -> "这条链接带通行证"
                    ShareLinkLogic.Risk.SIGNED -> "这条链接带签名"
                    ShareLinkLogic.Risk.NORMAL -> "分享链接"
                },
                color = pal.text, fontWeight = FontWeight.Bold,
            )
        },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                result.reasons.forEach {
                    Text("⚠ $it", color = Color(0xFFEF4444), fontSize = 13.sp)
                }
                if (result.risk != ShareLinkLogic.Risk.NORMAL) {
                    Text(
                        "不提供删掉通行证的版本：删了对方也下不了。要分享就整条发，只发给信得过的人，别发群里。",
                        color = pal.sub, fontSize = 12.sp,
                    )
                }
                Text(
                    ShareLinkLogic.maskSensitive(shareUrl),
                    color = pal.sub, fontSize = 12.sp, maxLines = 3,
                    overflow = TextOverflow.Ellipsis,
                )
                if (result.simplified != null) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Checkbox(checked = useSimplified, onCheckedChange = { useSimplified = it })
                        Text("用精简版磁力（只留哈希和名字，公开种子够用）", color = pal.text, fontSize = 13.sp)
                    }
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Checkbox(checked = includeName, onCheckedChange = {
                        includeName = it
                        UiPrefs.saveShareIncludeName(context, it)
                    })
                    Text("带文件名（备注/标签/路径不带）", color = pal.text, fontSize = 13.sp)
                }
            }
        },
        confirmButton = {
            Button(onClick = {
                val text = ShareLinkLogic.composeShareText(task.name, shareUrl, includeName)
                val intent = Intent(Intent.ACTION_SEND).apply {
                    type = "text/plain"
                    putExtra(Intent.EXTRA_TEXT, text)
                }
                try {
                    context.startActivity(Intent.createChooser(intent, "分享链接"))
                } catch (e: Exception) {
                    Toast.makeText(context, "没有能分享的应用", Toast.LENGTH_SHORT).show()
                }
                onDismiss()
            }, shape = RoundedCornerShape(14.dp)) {
                Text(if (result.risk == ShareLinkLogic.Risk.NORMAL) "分享" else "仍要分享")
            }
        },
        dismissButton = {
            Row {
                TextButton(onClick = {
                    copyLinkToClipboard(
                        context, shareUrl,
                        sensitive = result.risk != ShareLinkLogic.Risk.NORMAL,
                    )
                    Toast.makeText(context, "链接已复制", Toast.LENGTH_SHORT).show()
                    onDismiss()
                }) { Text(if (result.risk == ShareLinkLogic.Risk.NORMAL) "复制" else "仍要复制") }
                TextButton(onClick = onDismiss) { Text("取消") }
            }
        },
    )
}

// ---------- 批量导入预览（批6 P1-19） ----------
@Composable
fun ImportPreviewDialog(
    pal: Pal,
    preview: ImportPreviewLogic.Preview,
    onDismiss: () -> Unit,
    onConfirm: (List<String>) -> Unit,
) {
    val selectable = preview.rows.filter { it.url != null }
    var checked by remember(preview) {
        mutableStateOf(
            selectable.filter { it.status == ImportPreviewLogic.RowStatus.NEW }
                .mapNotNull { it.url }.toSet(),
        )
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = pal.card,
        title = { Text("导入预览", color = pal.text, fontWeight = FontWeight.Bold) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(preview.summary(), color = pal.sub, fontSize = 13.sp)
                Text(
                    "重复的默认不勾；勾上「已下过」会再下一份（旧文件保留）。",
                    color = pal.sub, fontSize = 12.sp,
                )
                Column(
                    modifier = Modifier.heightIn(max = 360.dp)
                        .verticalScroll(rememberScrollState()),
                ) {
                    preview.rows.take(100).forEach { row ->
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            modifier = Modifier.fillMaxWidth().padding(vertical = 2.dp),
                        ) {
                            if (row.url != null) {
                                Checkbox(
                                    checked = row.url in checked,
                                    onCheckedChange = {
                                        checked = if (it) checked + row.url else checked - row.url
                                    },
                                )
                            } else {
                                Spacer(Modifier.width(48.dp))
                            }
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    row.nameGuess, color = pal.text, fontSize = 13.sp,
                                    maxLines = 1, overflow = TextOverflow.Ellipsis,
                                )
                                Text(
                                    listOf(row.kind, row.reason).filter { it.isNotEmpty() }
                                        .joinToString(" · "),
                                    color = pal.sub, fontSize = 11.sp,
                                )
                            }
                        }
                    }
                    if (preview.rows.size > 100) {
                        Text("只显示前 100 条，其余按默认勾选（新链接）导入。", color = pal.sub, fontSize = 12.sp)
                    }
                }
            }
        },
        confirmButton = {
            Button(
                onClick = {
                    // 超出显示范围的新链接按默认勾选补上
                    val hiddenNew = preview.rows.drop(100)
                        .filter { it.status == ImportPreviewLogic.RowStatus.NEW }
                        .mapNotNull { it.url }
                    onConfirm((checked + hiddenNew).toList())
                },
                enabled = checked.isNotEmpty(),
                shape = RoundedCornerShape(14.dp),
            ) { Text("导入 ${checked.size} 条") }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("取消") } },
    )
}

// ---------- 隐私页（批2 P0-5 + 批8 P2-16/18 隐私显示） ----------
@Composable
fun PrivacyPage(pal: Pal) {
    val context = LocalContext.current
    var showPolicy by remember { mutableStateOf(false) }
    var tick by remember { mutableStateOf(0) }
    val consent = remember(tick) { UiPrefs.consentState(context) }
    Text("远程日志", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        when (consent) {
            PrivacyConsent.State.GRANTED ->
                "已同意（政策版本 ${UiPrefs.consentVersion(context)}）。默认开，脱敏后上传改进下载；关掉立刻停止记录并删本地队列。"
            PrivacyConsent.State.DECLINED ->
                "你选了暂不开启：一条都不记录、不上传，下载功能不受影响。想开随时点下面重新同意。"
            PrivacyConsent.State.UNASKED ->
                "还没问过你：同意前一条都不记录、不上传。"
        },
        color = pal.sub, fontSize = 13.sp,
    )
    if (consent == PrivacyConsent.State.GRANTED) {
        SwitchRow(
            pal, "远程日志开关",
            "链接只记域名，不记完整地址、文件名和账号信息。保存期限见隐私政策。",
            UiPrefs.remoteLogEnabled,
        ) {
            UiPrefs.remoteLogEnabled = it; UiPrefs.save(context)
            if (it) RemoteLog.maybeFlush(context) else RemoteLog.clearQueue(context)
            tick++
        }
    } else {
        Button(onClick = {
            UiPrefs.saveConsent(context, PrivacyConsent.State.GRANTED)
            UiPrefs.remoteLogEnabled = true; UiPrefs.save(context)
            RemoteLog.maybeFlush(context)
            tick++
            Toast.makeText(context, "已同意开启远程日志（默认开，设置里可关）", Toast.LENGTH_SHORT).show()
        }, shape = RoundedCornerShape(14.dp)) { Text("同意开启远程日志") }
    }
    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Button(onClick = { showPolicy = true }, shape = RoundedCornerShape(14.dp)) {
            Text("查看隐私政策")
        }
        if (consent == PrivacyConsent.State.GRANTED) {
            TextButton(onClick = {
                UiPrefs.saveConsent(context, PrivacyConsent.State.DECLINED)
                RemoteLog.clearQueue(context)
                tick++
                Toast.makeText(context, "已撤回同意，本地队列已删，下载照常", Toast.LENGTH_SHORT).show()
            }) { Text("撤回同意") }
        }
    }
    Text("显示隐私", color = pal.text, fontWeight = FontWeight.SemiBold)
    var privacyDisplay by remember(tick) { mutableStateOf(UiPrefs.privacyDisplay(context)) }
    SwitchRow(
        pal, "隐私显示",
        "完成/失败通知不带文件名，详情来源默认打码。关掉恢复正常显示。",
        privacyDisplay,
    ) {
        privacyDisplay = it
        UiPrefs.savePrivacyDisplay(context, it)
    }
    SwitchRow(
        pal, "隐藏任务来源",
        "列表不显示协议、详情不显示来源地址。",
        UiPrefs.hideSource,
    ) {
        UiPrefs.hideSource = it; UiPrefs.save(context)
    }
    var flagSecure by remember(tick) { mutableStateOf(UiPrefs.flagSecure(context)) }
    SwitchRow(
        pal, "防截屏/最近任务模糊",
        "打开后应用界面不能截屏、最近任务里是模糊的。代价：自己也截不了图反馈问题。改完重启应用生效。",
        flagSecure,
    ) {
        flagSecure = it
        UiPrefs.saveFlagSecure(context, it)
    }
    AppLockSection(pal)
    if (showPolicy) PrivacyPolicyDialog(pal) { showPolicy = false }
}

@Composable
private fun AppLockSection(pal: Pal) {
    val context = LocalContext.current
    var tick by remember { mutableStateOf(0) }
    val enabled = remember(tick) { UiPrefs.appLockEnabled(context) }
    var pin by remember { mutableStateOf("") }
    var pin2 by remember { mutableStateOf("") }
    var oldPin by remember { mutableStateOf("") }
    Text("应用锁", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        if (enabled) "已开启：切到后台超过 1 分钟回来要输 PIN。PIN 只存加盐哈希，不进备份和日志。忘了只能清应用数据（任务记录会没）。"
        else "给应用加个 PIN：切后台超过 1 分钟回来要输。下载不受影响，通知照常。",
        color = pal.sub, fontSize = 13.sp,
    )
    if (enabled) {
        OutlinedTextField(
            value = oldPin,
            onValueChange = { oldPin = it.filter { c -> c.isDigit() }.take(12) },
            placeholder = { Text("输入当前 PIN 验证", color = pal.sub, fontSize = 13.sp) },
            singleLine = true,
            visualTransformation = PasswordVisualTransformation(),
            shape = RoundedCornerShape(16.dp),
            modifier = Modifier.fillMaxWidth(),
        )
        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Button(onClick = {
                if (ToolsLogic.pinMatches(oldPin, UiPrefs.appLockSalt(context), UiPrefs.appLockHash(context))) {
                    UiPrefs.saveAppLock(context, false, "", "")
                    oldPin = ""; tick++
                    Toast.makeText(context, "应用锁已关闭", Toast.LENGTH_SHORT).show()
                } else {
                    Toast.makeText(context, "PIN 不对，没关闭", Toast.LENGTH_SHORT).show()
                }
            }, shape = RoundedCornerShape(14.dp)) { Text("关闭应用锁") }
        }
    } else {
        OutlinedTextField(
            value = pin,
            onValueChange = { pin = it.filter { c -> c.isDigit() }.take(12) },
            placeholder = { Text("设 PIN（至少 6 位数字）", color = pal.sub, fontSize = 13.sp) },
            singleLine = true,
            visualTransformation = PasswordVisualTransformation(),
            shape = RoundedCornerShape(16.dp),
            modifier = Modifier.fillMaxWidth(),
        )
        OutlinedTextField(
            value = pin2,
            onValueChange = { pin2 = it.filter { c -> c.isDigit() }.take(12) },
            placeholder = { Text("再输一遍确认", color = pal.sub, fontSize = 13.sp) },
            singleLine = true,
            visualTransformation = PasswordVisualTransformation(),
            shape = RoundedCornerShape(16.dp),
            modifier = Modifier.fillMaxWidth(),
        )
        Button(onClick = {
            val err = ToolsLogic.pinError(pin)
            when {
                err != null -> Toast.makeText(context, err, Toast.LENGTH_LONG).show()
                pin != pin2 -> Toast.makeText(context, "两次 PIN 不一样", Toast.LENGTH_SHORT).show()
                else -> {
                    val salt = java.util.UUID.randomUUID().toString()
                    UiPrefs.saveAppLock(context, true, salt, ToolsLogic.pinHash(pin, salt))
                    pin = ""; pin2 = ""; tick++
                    Toast.makeText(context, "应用锁已开启", Toast.LENGTH_SHORT).show()
                }
            }
        }, shape = RoundedCornerShape(14.dp)) { Text("开启应用锁") }
    }
}

// ---------- 工具页（批8 8b + 批7 P1-32/39/43/52） ----------
@Composable
fun ToolsPage(
    pal: Pal,
    tasks: List<CoreApi.Task>,
    settings: CoreApi.Settings,
    onRefresh: () -> Unit,
) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var section by remember { mutableStateOf("hash") }
    val sections = listOf(
        "hash" to "文件校验", "log" to "运行日志", "stats" to "统计",
        "cleanup" to "存储清理", "feedback" to "反馈", "update" to "检查更新",
    )
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        sections.forEach { (key, label) ->
            Surface(
                shape = RoundedCornerShape(14.dp),
                color = if (section == key) pal.primary else pal.chipBg,
                modifier = Modifier.weight(1f).clickable { section = key },
            ) {
                Text(
                    label,
                    color = if (section == key) Color.White else pal.sub,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.SemiBold,
                    modifier = Modifier.padding(vertical = 8.dp),
                    textAlign = androidx.compose.ui.text.style.TextAlign.Center,
                )
            }
        }
    }
    when (section) {
        "hash" -> HashToolSection(pal)
        "log" -> LogSection(pal)
        "stats" -> StatsSection(pal, tasks)
        "cleanup" -> CleanupSection(pal, tasks, onRefresh)
        "feedback" -> FeedbackSection(pal, settings)
        else -> UpdateSection(pal)
    }
    Spacer(Modifier.height(4.dp))
    Text(
        "二维码分享/扫码、局域网远程、HLS 下载等大件当前版本还没做，清单里标了未做，不假装有。",
        color = pal.sub, fontSize = 12.sp,
    )
}

@Composable
private fun HashToolSection(pal: Pal) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var fileName by remember { mutableStateOf("") }
    var computed by remember { mutableStateOf<Map<String, String>>(emptyMap()) }
    var expected by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    val gate = remember { ToolsLogic.GenerationGate() }
    val launcher = rememberLauncherForActivityResult(
        ActivityResultContracts.GetContent(),
    ) { uri: Uri? ->
        if (uri == null) return@rememberLauncherForActivityResult
        val gen = gate.next()
        busy = true
        computed = emptyMap()
        scope.launch {
            val result = withContext(Dispatchers.IO) {
                try {
                    val digests = listOf("MD5", "SHA-1", "SHA-256", "SHA-512")
                        .associateWith { MessageDigest.getInstance(it) }
                    context.contentResolver.openInputStream(uri)?.use { input ->
                        val buf = ByteArray(256 * 1024)
                        while (true) {
                            val n = input.read(buf)
                            if (n < 0) break
                            digests.values.forEach { it.update(buf, 0, n) }
                        }
                    } ?: return@withContext null
                    digests.mapValues { (_, d) ->
                        d.digest().joinToString("") { "%02x".format(it) }
                    }
                } catch (e: Exception) {
                    null
                }
            }
            if (!gate.isCurrent(gen)) return@launch
            busy = false
            fileName = uri.lastPathSegment ?: "所选文件"
            if (result == null) {
                Toast.makeText(context, "文件读不出来，没算成", Toast.LENGTH_LONG).show()
            } else {
                computed = result
            }
        }
    }
    Text("文件校验工具", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "选个文件流式算 MD5/SHA-1/SHA-256/SHA-512（大文件不整份读内存）。把发布页给的哈希粘下面自动比对，支持 GNU/BSD 格式。",
        color = pal.sub, fontSize = 13.sp,
    )
    Button(onClick = { launcher.launch("*/*") }, shape = RoundedCornerShape(14.dp)) {
        Text(if (busy) "计算中…" else "选文件算哈希")
    }
    if (fileName.isNotEmpty()) Text(fileName, color = pal.sub, fontSize = 12.sp)
    computed.forEach { (algo, hex) ->
        Column {
            Text(algo, color = pal.sub, fontSize = 12.sp)
            Text(
                hex, color = pal.text, fontSize = 11.sp,
                modifier = Modifier.clickable {
                    copyLinkToClipboard(context, hex, sensitive = false)
                    Toast.makeText(context, "$algo 已复制", Toast.LENGTH_SHORT).show()
                },
            )
        }
    }
    OutlinedTextField(
        value = expected,
        onValueChange = { expected = it },
        placeholder = { Text("粘贴期望哈希比对（可带文件名）", color = pal.sub, fontSize = 13.sp) },
        shape = RoundedCornerShape(16.dp),
        modifier = Modifier.fillMaxWidth(),
    )
    if (expected.isNotBlank() && computed.isNotEmpty()) {
        val verdict = ToolsLogic.hashVerdict(expected, computed)
        Text(
            when (verdict) {
                ToolsLogic.HashVerdict.MATCH -> "✓ 一致，文件没问题"
                ToolsLogic.HashVerdict.MISMATCH -> "✗ 不一致，文件可能坏了或下错了"
                ToolsLogic.HashVerdict.UNRECOGNIZED -> "认不出这是哪种哈希（长度对不上 MD5/SHA-1/SHA-256/SHA-512）"
            },
            color = when (verdict) {
                ToolsLogic.HashVerdict.MATCH -> Color(0xFF059669)
                ToolsLogic.HashVerdict.MISMATCH -> Color(0xFFEF4444)
                else -> pal.sub
            },
            fontSize = 14.sp, fontWeight = FontWeight.SemiBold,
        )
    }
}

@Composable
private fun LogSection(pal: Pal) {
    val context = LocalContext.current
    var tick by remember { mutableStateOf(0) }
    var keyword by remember { mutableStateOf("") }
    var category by remember { mutableStateOf<String?>(null) }
    var confirmClear by remember { mutableStateOf(false) }
    var confirmShare by remember { mutableStateOf(false) }
    val lines = remember(tick) { readLocalLog(context) }
    val filtered = ToolsLogic.filterLogLines(lines, keyword, category)
    val crashes = remember(tick) { CrashStore.list(context) }
    Text("运行日志", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "本地日志 ${lines.size} 行（双文件轮转，每份约 512KB）。导出的是脱敏副本，原文不分享。",
        color = pal.sub, fontSize = 13.sp,
    )
    OutlinedTextField(
        value = keyword,
        onValueChange = { keyword = it },
        placeholder = { Text("按关键词筛选", color = pal.sub, fontSize = 13.sp) },
        singleLine = true,
        shape = RoundedCornerShape(16.dp),
        modifier = Modifier.fillMaxWidth(),
    )
    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        listOf<String?>(null, "系统", "下载", "错误").forEach { cat ->
            Surface(
                shape = RoundedCornerShape(14.dp),
                color = if (category == cat) pal.primary else pal.chipBg,
                modifier = Modifier.clickable { category = cat },
            ) {
                Text(
                    cat ?: "全部",
                    color = if (category == cat) Color.White else pal.sub,
                    fontSize = 12.sp,
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 7.dp),
                )
            }
        }
    }
    Column(
        modifier = Modifier.heightIn(max = 320.dp).verticalScroll(rememberScrollState()),
    ) {
        filtered.takeLast(200).forEach {
            Text(it, color = pal.sub, fontSize = 11.sp)
        }
        if (filtered.isEmpty()) Text("没有符合的日志", color = pal.sub, fontSize = 12.sp)
    }
    if (crashes.isNotEmpty()) {
        Text("崩溃记录 ${crashes.size} 份（最新 ${crashes.first().name}）", color = pal.text, fontSize = 13.sp)
    }
    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Button(onClick = { confirmShare = true }, shape = RoundedCornerShape(14.dp)) {
            Text("导出脱敏日志")
        }
        TextButton(onClick = { confirmClear = true }) { Text("清空日志") }
        TextButton(onClick = { tick++ }) { Text("刷新") }
    }
    if (confirmShare) {
        AlertDialog(
            onDismissRequest = { confirmShare = false },
            containerColor = pal.card,
            title = { Text("导出脱敏日志？", color = pal.text, fontWeight = FontWeight.Bold) },
            text = {
                Text(
                    "生成脱敏副本（文件名/链接/账号/令牌隐藏）再分享，原文不分享。副本仍可能含域名和错误信息，发前自己看一眼。",
                    color = pal.sub, fontSize = 13.sp,
                )
            },
            confirmButton = {
                TextButton(onClick = { confirmShare = false; shareLog(context) }) {
                    Text("生成脱敏副本并分享")
                }
            },
            dismissButton = { TextButton(onClick = { confirmShare = false }) { Text("取消") } },
        )
    }
    if (confirmClear) {
        AlertDialog(
            onDismissRequest = { confirmClear = false },
            containerColor = pal.card,
            title = { Text("清空本地日志？", color = pal.text, fontWeight = FontWeight.Bold) },
            text = { Text("只清本机日志和崩溃记录，不影响任务和已上传的远程日志。", color = pal.sub) },
            confirmButton = {
                TextButton(onClick = {
                    confirmClear = false
                    clearLocalLog(context)
                    CrashStore.clear(context)
                    tick++
                }) { Text("清空") }
            },
            dismissButton = { TextButton(onClick = { confirmClear = false }) { Text("取消") } },
        )
    }
}

@Composable
private fun StatsSection(pal: Pal, tasks: List<CoreApi.Task>) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var coreStatsText by remember { mutableStateOf<String?>(null) }
    val stats = remember(tasks) { TaskUiLogic.existingStats(tasks, System.currentTimeMillis()) }
    val since = remember {
        java.text.SimpleDateFormat("yyyy-MM-dd", java.util.Locale.getDefault())
            .format(java.util.Date(UiPrefs.statsSince(context)))
    }
    Text("统计（现存记录口径）", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "下面按任务列表里现存的记录算（统计起始 $since），删掉的记录不算，不是累计流量。核心累计账本落地后这里会换成真累计。",
        color = pal.sub, fontSize = 13.sp,
    )
    InfoLine(pal, "任务总数", "${stats.taskCount}（已完成 ${stats.doneCount}）")
    InfoLine(pal, "已完成体积", fmtSize(stats.doneBytes))
    InfoLine(pal, "今日/7天/30天完成", "${stats.todayDone} / ${stats.last7Done} / ${stats.last30Done}")
    InfoLine(
        pal, "成功率",
        stats.successRate?.let { "${(it * 100).toInt()}%（样本够才显示）" } ?: "样本太少不显示",
    )
    if (stats.byCategory.isNotEmpty()) {
        InfoLine(pal, "按分类", stats.byCategory.entries.joinToString("、") { "${it.key} ${it.value}" })
    }
    if (stats.byKind.isNotEmpty()) {
        InfoLine(pal, "按类型", stats.byKind.entries.joinToString("、") { "${it.key} ${it.value}" })
    }
    Button(onClick = {
        scope.launch {
            val core = withContext(Dispatchers.IO) { CoreApi.coreStats() }
            coreStatsText = if (core == null) {
                "核心累计统计还没落地（接口没回），上面是现存记录口径。"
            } else {
                "核心累计：${core.toString()}"
            }
        }
    }, shape = RoundedCornerShape(14.dp)) { Text("查核心累计统计") }
    coreStatsText?.let { Text(it, color = pal.sub, fontSize = 13.sp) }
    val queued = tasks.filter { it.state == "queued" }
    if (queued.isNotEmpty()) {
        val advice = ToolsLogic.adaptiveShadowAdvice(
            maxConcurrent = 3,
            runningCount = tasks.count { it.active },
            queued = queued.map {
                Triple(it.id, RemoteLogLogic.hostOf(it.url), it.total)
            },
            rateLimitedHosts = emptySet(),
            runningHosts = tasks.filter { it.active }
                .map { RemoteLogLogic.hostOf(it.url) }.toSet(),
        )
        Text(
            "自适应调度影子评估（只算不执行）：${advice.reason}",
            color = pal.sub, fontSize = 13.sp,
        )
    }
}

@Composable
private fun CleanupSection(pal: Pal, tasks: List<CoreApi.Task>, onRefresh: () -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var tick by remember { mutableStateOf(0) }
    var confirmClean by remember { mutableStateOf(false) }
    var confirmClearRecords by remember { mutableStateOf(false) }
    val knownIds = tasks.map { it.id }.toSet()
    val candidates = remember(tick, tasks) {
        val now = System.currentTimeMillis()
        val out = mutableListOf<Pair<File, String>>()
        val dirs = listOfNotNull(
            context.filesDir, context.cacheDir,
            File(android.os.Environment.getExternalStoragePublicDirectory(
                android.os.Environment.DIRECTORY_DOWNLOADS), "LiubaiDownloads"),
        )
        for (dir in dirs) {
            dir.listFiles()?.forEach { f ->
                if (!f.isFile) return@forEach
                when {
                    ToolsLogic.isInsuranceBackup(f.name) -> Unit // 保险备份永不删
                    ToolsLogic.isSafeCleanupTmp(f.name, f.lastModified(), now) ->
                        out += f to "超过 24 小时的临时文件"
                    ToolsLogic.isOrphan(f.name, knownIds) ->
                        out += f to "无主残留（任务已不在）"
                    ToolsLogic.isBackgroundResidual(f.name, UiPrefs.hasBg) ->
                        out += f to "背景残留（当前没用背景）"
                }
            }
        }
        out
    }
    val totalBytes = candidates.sumOf { it.first.length() }
    Text("存储占用与清理", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "只清安全项：超 24 小时临时文件、无主残留、背景残留。任务文件、保险备份（tasks/settings 的 .bak）永不自动删。",
        color = pal.sub, fontSize = 13.sp,
    )
    if (candidates.isEmpty()) {
        Text("没有可安全清理的残留。", color = pal.sub, fontSize = 13.sp)
    } else {
        Text("可清理 ${candidates.size} 个文件，共 ${fmtSize(totalBytes)}：", color = pal.text, fontSize = 13.sp)
        candidates.take(20).forEach { (f, why) ->
            Text("· ${f.name}（${fmtSize(f.length())}，$why）", color = pal.sub, fontSize = 12.sp)
        }
        if (candidates.size > 20) {
            Text("…还有 ${candidates.size - 20} 个", color = pal.sub, fontSize = 12.sp)
        }
        Button(onClick = { confirmClean = true }, shape = RoundedCornerShape(14.dp)) {
            Text("清理这些残留")
        }
    }
    Text("清理任务记录", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "只删已完成/失败的记录，文件保留；做种中的不清理（先停做种）。",
        color = pal.sub, fontSize = 13.sp,
    )
    Button(onClick = { confirmClearRecords = true }, shape = RoundedCornerShape(14.dp)) {
        Text("清理已完成/失败记录")
    }
    if (confirmClean) {
        AlertDialog(
            onDismissRequest = { confirmClean = false },
            containerColor = pal.card,
            title = { Text("清理残留？", color = pal.text, fontWeight = FontWeight.Bold) },
            text = { Text("删 ${candidates.size} 个文件共 ${fmtSize(totalBytes)}，任务文件不动。", color = pal.sub) },
            confirmButton = {
                TextButton(onClick = {
                    confirmClean = false
                    scope.launch {
                        val n = withContext(Dispatchers.IO) {
                            candidates.count { it.first.delete() }
                        }
                        Toast.makeText(context, "已清理 $n 个残留文件", Toast.LENGTH_SHORT).show()
                        tick++
                    }
                }) { Text("清理") }
            },
            dismissButton = { TextButton(onClick = { confirmClean = false }) { Text("取消") } },
        )
    }
    if (confirmClearRecords) {
        AlertDialog(
            onDismissRequest = { confirmClearRecords = false },
            containerColor = pal.card,
            title = { Text("清理记录？", color = pal.text, fontWeight = FontWeight.Bold) },
            text = { Text("只删记录、文件保留，做种中的不清理。", color = pal.sub) },
            confirmButton = {
                TextButton(onClick = {
                    confirmClearRecords = false
                    scope.launch {
                        val n = withContext(Dispatchers.IO) { CoreApi.clearDone(true) }
                        Toast.makeText(
                            context,
                            if (n >= 0) "已清理 $n 条记录，文件保留" else "清理失败，核心没响应",
                            Toast.LENGTH_SHORT,
                        ).show()
                        onRefresh()
                    }
                }) { Text("清理") }
            },
            dismissButton = { TextButton(onClick = { confirmClearRecords = false }) { Text("取消") } },
        )
    }
}

@Composable
private fun FeedbackSection(pal: Pal, settings: CoreApi.Settings) {
    val context = LocalContext.current
    var problem by remember { mutableStateOf("") }
    val env = remember {
        ToolsLogic.feedbackEnvironment(
            versionName = appVersionName(context),
            versionCode = appVersionCode(context),
            model = "${Build.BRAND} ${Build.MODEL}",
            sdkInt = Build.VERSION.SDK_INT,
            networkType = when {
                DownloadService.defaultNetCaps(context) == null -> "无网/读不到"
                DownloadService.isVpnActive(context) == true -> "VPN"
                else -> "直连"
            },
            proxyOn = settings.proxyUrl.isNotEmpty(),
        )
    }
    Text("反馈问题", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "自动带版本/机型/网络环境（不带链接、文件名、账号）。不要贴完整下载链接、磁力或密码，链接只写域名。",
        color = pal.sub, fontSize = 13.sp,
    )
    OutlinedTextField(
        value = problem,
        onValueChange = { problem = it },
        placeholder = { Text("说清做了什么、看到什么、期望什么", color = pal.sub, fontSize = 13.sp) },
        shape = RoundedCornerShape(16.dp),
        modifier = Modifier.fillMaxWidth(),
        minLines = 3,
    )
    Text(env, color = pal.sub, fontSize = 12.sp)
    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Button(onClick = {
            try {
                context.startActivity(
                    Intent(Intent.ACTION_VIEW, Uri.parse(ToolsLogic.feedbackUrl(env)))
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                )
            } catch (e: Exception) {
                Toast.makeText(context, "打不开浏览器，用右边复制反馈文本", Toast.LENGTH_LONG).show()
            }
        }, shape = RoundedCornerShape(14.dp)) { Text("去 GitHub 提 Issue") }
        TextButton(onClick = {
            copyLinkToClipboard(
                context, ToolsLogic.feedbackCopyText(env, problem), sensitive = false,
            )
            Toast.makeText(context, "反馈文本已复制", Toast.LENGTH_SHORT).show()
        }) { Text("复制反馈文本") }
    }
}

@Composable
private fun UpdateSection(pal: Pal) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var checking by remember { mutableStateOf(false) }
    var result by remember { mutableStateOf<String?>(null) }
    var downloadUrl by remember { mutableStateOf<String?>(null) }
    var channel by remember { mutableStateOf(UiPrefs.updateChannel(context) ?: "auto") }
    Text("检查更新", color = pal.text, fontWeight = FontWeight.SemiBold)
    Text(
        "当前版本 ${appVersionName(context)}（构建 ${appVersionCode(context)}）。" +
            "只查 GitHub 发布页，不自动下载安装；下到更新包后安装前会验校验和/包名/签名。",
        color = pal.sub, fontSize = 13.sp,
    )
    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        listOf("auto" to "自动渠道", "stable" to "正式版", "beta" to "测试版").forEach { (key, label) ->
            Surface(
                shape = RoundedCornerShape(14.dp),
                color = if (channel == key) pal.primary else pal.chipBg,
                modifier = Modifier.clickable {
                    channel = key
                    UiPrefs.saveUpdateChannel(context, if (key == "auto") null else key)
                },
            ) {
                Text(
                    label,
                    color = if (channel == key) Color.White else pal.sub,
                    fontSize = 12.sp,
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 7.dp),
                )
            }
        }
    }
    Button(onClick = {
        if (checking) return@Button
        if (!ToolsLogic.updateCheckDue(UiPrefs.updateLastCheckAt(context), System.currentTimeMillis(), manual = true)) {
            Toast.makeText(context, "刚查过，1 分钟后再查", Toast.LENGTH_SHORT).show()
            return@Button
        }
        checking = true
        scope.launch {
            val (msg, url) = withContext(Dispatchers.IO) { checkGithubUpdate(context, channel) }
            checking = false
            UiPrefs.saveUpdateLastCheckAt(context, System.currentTimeMillis())
            result = msg
            downloadUrl = url
        }
    }, shape = RoundedCornerShape(14.dp)) {
        Text(if (checking) "检查中…" else "检查更新")
    }
    result?.let { Text(it, color = pal.sub, fontSize = 13.sp) }
    downloadUrl?.let { url ->
        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Button(onClick = {
                scope.launch {
                    val err = withContext(Dispatchers.IO) { CoreApi.add(url) }
                    Toast.makeText(
                        context, err ?: "更新包已开始下载，下完在任务里点安装",
                        if (err == null) Toast.LENGTH_SHORT else Toast.LENGTH_LONG,
                    ).show()
                    if (err == null) DownloadService.ensureRunning(context)
                }
            }, shape = RoundedCornerShape(14.dp)) { Text("用 BlankDown 下载更新包") }
            TextButton(onClick = {
                copyLinkToClipboard(context, url, sensitive = false)
                Toast.makeText(context, "下载直链已复制", Toast.LENGTH_SHORT).show()
            }) { Text("复制直链") }
        }
    }
}

/** 查 GitHub releases：渠道过滤+版本名比较；失败如实报，不编造「已是最新」。 */
private fun checkGithubUpdate(context: Context, channel: String): Pair<String, String?> {
    return try {
        val conn = java.net.URL(
            "https://api.github.com/repos/6klpo/liubai-downloader/releases?per_page=10",
        ).openConnection() as java.net.HttpURLConnection
        conn.connectTimeout = 10_000
        conn.readTimeout = 15_000
        conn.setRequestProperty(
            "User-Agent", PrivacyConsent.uploadUserAgent(appVersionName(context)),
        )
        conn.setRequestProperty("Accept", "application/vnd.github+json")
        val code = conn.responseCode
        if (code !in 200..299) {
            conn.disconnect()
            return "检查失败：GitHub 返回 HTTP $code（开魔法/换网络再试），没法确认是不是最新。" to null
        }
        val text = conn.inputStream.bufferedReader().readText()
        conn.disconnect()
        val arr = org.json.JSONArray(text)
        val current = appVersionName(context)
        val currentBeta = current.contains("beta", ignoreCase = true)
        val wantChannel = if (channel == "auto") {
            if (currentBeta) "beta" else "stable"
        } else channel
        fun versionParts(v: String): List<Int> =
            v.removePrefix("v").substringBefore("-").split(".")
                .map { it.filter { c -> c.isDigit() }.toIntOrNull() ?: 0 }
        fun isNewer(candidate: String): Boolean {
            val a = versionParts(candidate)
            val b = versionParts(current)
            for (i in 0 until maxOf(a.size, b.size)) {
                val x = a.getOrElse(i) { 0 }
                val y = b.getOrElse(i) { 0 }
                if (x != y) return x > y
            }
            return candidate.contains("beta", true) && !currentBeta
        }
        for (i in 0 until arr.length()) {
            val rel = arr.optJSONObject(i) ?: continue
            if (rel.optBoolean("draft", false)) continue
            val pre = rel.optBoolean("prerelease", false)
            val relChannel = if (pre) "beta" else "stable"
            if (wantChannel == "stable" && relChannel != "stable") continue
            val tag = rel.optString("tag_name")
            if (!isNewer(tag)) continue
            val assets = rel.optJSONArray("assets")
            var apkUrl: String? = null
            var digest = ""
            if (assets != null) {
                for (j in 0 until assets.length()) {
                    val asset = assets.optJSONObject(j) ?: continue
                    if (asset.optString("name").endsWith(".apk")) {
                        apkUrl = asset.optString("browser_download_url")
                        digest = asset.optString("digest")
                        break
                    }
                }
            }
            val notes = rel.optString("body").take(300)
            return "有新版本 $tag（$relChannel 渠道）" +
                (if (digest.isNotEmpty()) "\n校验和：$digest" else "") +
                (if (notes.isNotEmpty()) "\n$notes" else "") to apkUrl
        }
        "当前 $current 已是${if (wantChannel == "beta") "测试" else "正式"}渠道最新（刚查过 GitHub）。" to null
    } catch (e: Exception) {
        "检查失败：${e.javaClass.simpleName} ${e.message ?: ""}。没法确认是不是最新，换网络再试。" to null
    }
}
