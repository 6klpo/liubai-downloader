package com.liubai.downloader

/**
 * 批量导入预览 + 剪贴板意图/去重 + 磁力分阶段 + Tracker 校验 + 分类冲突纯逻辑
 * （批6 P1-19/P1-10、批3 P1-13/P1-26、批7 P1-4 安卓侧）。
 */
object ImportPreviewLogic {

    const val MAX_IMPORT_LINKS = 500
    const val MAX_IMPORT_FILE_BYTES = 2 * 1024 * 1024
    const val MAX_CLIPBOARD_LINKS = 50

    enum class RowStatus { NEW, DUP_IN_BATCH, DUP_EXISTING, DUP_UNFINISHED, INVALID, COMMENT }

    data class Row(
        val raw: String,
        val url: String?,
        val kind: String, // http / magnet / invalid / comment
        val nameGuess: String,
        val status: RowStatus,
        val reason: String = "",
    )

    data class Preview(
        val rows: List<Row>,
        val truncatedCount: Int,
    ) {
        val newCount get() = rows.count { it.status == RowStatus.NEW }
        val dupCount get() = rows.count {
            it.status == RowStatus.DUP_IN_BATCH || it.status == RowStatus.DUP_EXISTING ||
                it.status == RowStatus.DUP_UNFINISHED
        }
        val invalidCount get() = rows.count { it.status == RowStatus.INVALID }
        val commentCount get() = rows.count { it.status == RowStatus.COMMENT }
        fun summary(): String =
            "共 ${rows.size} 条：新 $newCount、重复 $dupCount、无效 $invalidCount、说明行跳过 $commentCount" +
                if (truncatedCount > 0) "，超上限截断 $truncatedCount 条" else ""
    }

    /** 去重键：主机小写、去默认端口、去 fragment、http/https 同键、磁力只取 info-hash。query 不剥。 */
    fun dedupeKey(url: String): String {
        val t = url.trim()
        if (t.startsWith("magnet:?", ignoreCase = true)) {
            val hash = Regex("xt=urn:btih:([A-Za-z0-9]+)", RegexOption.IGNORE_CASE)
                .find(t)?.groupValues?.get(1)?.lowercase()
            return if (hash != null) "magnet:$hash" else t.lowercase()
        }
        val noFrag = t.substringBefore('#')
        val schemeEnd = noFrag.indexOf("://")
        if (schemeEnd < 0) return noFrag.lowercase()
        val rest = noFrag.substring(schemeEnd + 3)
        val authority = rest.substringBefore('/').substringBefore('?')
        val tail = rest.removePrefix(authority)
        val hostPort = authority.substringAfterLast('@')
        val host = hostPort.substringBefore(':').lowercase()
        val port = hostPort.substringAfter(':', "")
        val portPart = if (port.isEmpty() || port == "80" || port == "443") "" else ":$port"
        return "http://$host$portPart$tail"
    }

    fun nameGuess(url: String): String {
        if (url.startsWith("magnet:?", ignoreCase = true)) {
            val dn = Regex("[?&]dn=([^&]+)").find(url)?.groupValues?.get(1)
            if (!dn.isNullOrEmpty()) {
                return try {
                    java.net.URLDecoder.decode(dn, "UTF-8")
                } catch (e: Exception) {
                    dn
                }
            }
            return "磁力链接"
        }
        val path = url.substringBefore('?').substringBefore('#')
        val last = path.substringAfterLast('/').ifEmpty { path.substringAfter("://").substringBefore('/') }
        return try {
            java.net.URLDecoder.decode(last, "UTF-8").ifEmpty { url }
        } catch (e: Exception) {
            last.ifEmpty { url }
        }
    }

    /**
     * 解析导入文本成预览行。existing: 去重键 -> 任务状态（done/进行中/未下完分型）。
     * 一行多条、中文说明混排、注释行计数、超限截断明示。
     */
    fun preview(
        text: String,
        existing: Map<String, String>,
        extract: (String) -> List<String>,
        isValid: (String) -> Boolean,
        limit: Int = MAX_IMPORT_LINKS,
    ): Preview {
        val rows = mutableListOf<Row>()
        val seenInBatch = mutableSetOf<String>()
        var truncated = 0
        for (line in text.lines()) {
            val trimmed = line.trim()
            if (trimmed.isEmpty()) continue
            if (trimmed.startsWith("#") || trimmed.startsWith("//")) {
                rows += Row(trimmed, null, "comment", trimmed, RowStatus.COMMENT, "说明行")
                continue
            }
            val links = extract(trimmed)
            if (links.isEmpty()) {
                // 像链接但抠不出合格的 = 无效；纯说明文字 = 说明行
                val looksLink = trimmed.contains("://") || trimmed.contains("magnet:", true) ||
                    trimmed.startsWith("www.", true)
                rows += if (looksLink) {
                    Row(trimmed, null, "invalid", trimmed.take(60), RowStatus.INVALID, "不是有效的下载链接")
                } else {
                    Row(trimmed, null, "comment", trimmed.take(60), RowStatus.COMMENT, "说明行")
                }
                continue
            }
            for (link in links) {
                if (rows.count { it.status != RowStatus.COMMENT } >= limit) {
                    truncated++
                    continue
                }
                if (!isValid(link)) {
                    rows += Row(link, null, "invalid", link.take(60), RowStatus.INVALID, "链接不完整或格式不对")
                    continue
                }
                val key = dedupeKey(link)
                val kind = if (link.startsWith("magnet:", true)) "magnet" else "http"
                val existingState = existing[key]
                val status = when {
                    key in seenInBatch -> RowStatus.DUP_IN_BATCH
                    existingState == "done" -> RowStatus.DUP_EXISTING
                    existingState != null && existingState in setOf("paused", "error", "queued", "scheduled") ->
                        RowStatus.DUP_UNFINISHED
                    existingState != null -> RowStatus.DUP_EXISTING
                    else -> RowStatus.NEW
                }
                val reason = when (status) {
                    RowStatus.DUP_IN_BATCH -> "本批里重复"
                    RowStatus.DUP_EXISTING -> "已经下过了"
                    RowStatus.DUP_UNFINISHED -> "已有未下完任务"
                    else -> ""
                }
                seenInBatch += key
                rows += Row(link, link, kind, nameGuess(link), status, reason)
            }
        }
        return Preview(rows, truncated)
    }

    // ---- P1-10 剪贴板意图分级 ----
    enum class ClipIntent { STRONG, WEAK }

    /** trim 后与链接相等（或链接占绝大部分）= 强意图；长文夹链接 = 弱意图不弹窗。批量多链接按强意图。 */
    fun clipIntent(rawText: String, links: List<String>): ClipIntent {
        if (links.size > 1) return ClipIntent.STRONG
        val link = links.firstOrNull() ?: return ClipIntent.WEAK
        val trimmed = rawText.trim()
        if (trimmed == link) return ClipIntent.STRONG
        // 链接占绝大部分（标题几个字）仍算专程复制
        return if (link.length * 10 >= trimmed.length * 8) ClipIntent.STRONG else ClipIntent.WEAK
    }

    /** 已下过分型文案：Done 且文件存在 / 进行中 / 上次没下完。 */
    fun knownTaskNotice(state: String, fileExists: Boolean): String = when {
        state == "done" && fileExists -> "已经下过了"
        state == "done" -> "下过但文件不在了"
        state in setOf("downloading", "probing", "queued") -> "正在下"
        else -> "上次没下完"
    }

    /** 私网/回环地址剪贴板通道不自动探测（手动粘贴照常）。 */
    fun isPrivateHost(url: String): Boolean {
        val host = url.substringAfter("://", "").substringBefore('/').substringBefore(':')
            .substringAfterLast('@').lowercase()
        if (host == "localhost" || host.endsWith(".local")) return true
        val parts = host.split('.').mapNotNull { it.toIntOrNull() }
        if (parts.size != 4) return false
        return parts[0] == 10 || parts[0] == 127 ||
            (parts[0] == 192 && parts[1] == 168) ||
            (parts[0] == 172 && parts[1] in 16..31) ||
            (parts[0] == 169 && parts[1] == 254)
    }

    // ---- P1-13 磁力分阶段提示（不许把话说死成没人做种）----
    fun magnetStageText(waitedSec: Long): String = when {
        waitedSec < 30 -> "正在找做种的人…"
        waitedSec < 120 -> "正在找做种的人，已等 ${waitedSec} 秒。冷门种子找人慢，再等一会儿。"
        waitedSec < 600 -> "找了 ${waitedSec / 60} 分钟还没找到人。可能是没人做种，也可能是网络挡了种子连接（开魔法/移动数据常见），换 WiFi 试试。"
        else -> "找了 ${waitedSec / 60} 分钟了。先别删：换个网络、或等有做种的人上线再继续；详情里能看到连接数。"
    }

    fun magnetNoSourceText(dhtOn: Boolean, hasTracker: Boolean): String? =
        if (!dhtOn && !hasTracker) {
            "DHT 关着、这个链接也没带 Tracker，没法找人。去设置「种子与磁力」打开 DHT 再继续。"
        } else null

    // ---- P1-26 Tracker 保存校验回报 ----
    data class TrackerReport(
        val valid: List<String>,
        val badLines: List<Int>,
        val duplicateCount: Int,
        val httpsCount: Int,
    ) {
        fun summary(): String = buildString {
            append("有效 ${valid.size} 条")
            if (badLines.isNotEmpty()) append("，${badLines.size} 行格式不对（第 ${badLines.joinToString("、")} 行，已保留在文本框里）")
            if (duplicateCount > 0) append("，重复 $duplicateCount 条已去重")
            if (httpsCount > 0) append("，$httpsCount 条 https 本机用不了已保留但不生效")
            if (valid.size > 40) append("。条数偏多，反而容易被限流")
        }
    }

    fun validateTrackers(text: String): TrackerReport {
        val valid = mutableListOf<String>()
        val seen = mutableSetOf<String>()
        val bad = mutableListOf<Int>()
        var dup = 0
        var https = 0
        text.lines().forEachIndexed { index, raw ->
            val line = raw.trim()
            if (line.isEmpty()) return@forEachIndexed
            val scheme = line.substringBefore("://", "").lowercase()
            val host = line.substringAfter("://", "").substringBefore('/').substringBefore(':')
            val ok = scheme in setOf("udp", "http", "https", "ws", "wss") &&
                host.isNotEmpty() && host.contains('.') && !line.contains(' ')
            if (!ok) {
                bad += index + 1
                return@forEachIndexed
            }
            val key = line.lowercase().trimEnd('/')
            if (key in seen) {
                dup++
                return@forEachIndexed
            }
            seen += key
            valid += line
            if (scheme == "https" || scheme == "wss") https++
        }
        return TrackerReport(valid, bad, dup, https)
    }

    /** 有效 tracker 列表封顶 64，超限截断并提示（private 只用自带一个，核心闸门）。 */
    fun capTrackers(list: List<String>, cap: Int = 64): Pair<List<String>, Int> =
        list.take(cap) to (list.size - cap).coerceAtLeast(0)

    // ---- P1-4 分类冲突 ----
    data class CategoryConflict(val ext: String, val occupiedBy: String)

    /** 新建/编辑分类的扩展名被前面分类占用时报冲突（顺序即优先级）。 */
    fun categoryConflicts(
        categories: List<CoreApi.Category>,
        editingIndex: Int,
        newExts: List<String>,
    ): List<CategoryConflict> {
        val before = categories.take(editingIndex.coerceAtLeast(0))
        return newExts.map { it.trim().trimStart('.').lowercase() }.filter { it.isNotEmpty() }
            .mapNotNull { ext ->
                before.firstOrNull { ext in it.extensions.map { e -> e.lowercase() } }
                    ?.let { CategoryConflict(ext, it.name) }
            }
    }

    /** 非法扩展名回告：带点/超长/非 ASCII 保存时说清哪条被丢、为什么。 */
    fun invalidExtensions(exts: List<String>): List<Pair<String, String>> =
        exts.map { it.trim() }.filter { it.isNotEmpty() }.mapNotNull { raw ->
            val ext = raw.trimStart('.')
            when {
                raw.contains('.') && !raw.startsWith(".") ->
                    raw to "扩展名不能带点（复合扩展名如 tar.gz 暂不支持）"
                ext.length > 16 -> raw to "扩展名太长"
                ext.any { it.code > 127 } -> raw to "扩展名只能用英文和数字"
                ext.any { !it.isLetterOrDigit() && it != '+' && it != '-' } ->
                    raw to "扩展名有不支持的字符"
                else -> null
            }
        }

    /** 兜底类保护：名为「其他」或扩展名为空的最后一类不可删，可改名。 */
    fun isFallbackCategory(categories: List<CoreApi.Category>, index: Int): Boolean {
        val cat = categories.getOrNull(index) ?: return false
        return cat.name == "其他" || (index == categories.lastIndex && cat.extensions.isEmpty())
    }
}
