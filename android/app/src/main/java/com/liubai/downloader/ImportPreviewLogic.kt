package com.liubai.downloader

/**
 * 批量导入预览 + 剪贴板意图/去重 + 磁力分阶段 + Tracker 校验 + 分类冲突纯逻辑
 * （批6 P1-19/P1-10、批3 P1-13/P1-26、批7 P1-4 安卓侧）。
 */
object ImportPreviewLogic {

    const val MAX_IMPORT_LINKS = 500
    const val MAX_IMPORT_FILE_BYTES = 2 * 1024 * 1024
    const val MAX_CLIPBOARD_LINKS = 50

    /** 未下完状态（含进行中）：预览里算「已有未下完」，不误报「已经下过了」。 */
    val UNFINISHED_STATES = setOf(
        "downloading", "probing", "queued", "paused", "error", "scheduled",
    )

    enum class RowStatus {
        NEW, DUP_IN_BATCH, DUP_EXISTING, DUP_UNFINISHED,
        /** 私网/局域网地址：可勾选导入，但默认不勾（自动来源需用户逐条确认，C7）。 */
        PRIVATE_CONFIRM,
        INVALID, COMMENT,
    }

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
        val privateCount get() = rows.count { it.status == RowStatus.PRIVATE_CONFIRM }
        fun summary(): String =
            "共 ${rows.size} 条：新 $newCount、重复 $dupCount、无效 $invalidCount、说明行跳过 $commentCount" +
                (if (privateCount > 0) "，私网需确认 $privateCount（默认不勾）" else "") +
                if (truncatedCount > 0) "，超上限截断 $truncatedCount 条" else ""
    }

    /**
     * 去重键，对齐核心 link_dedup_key（B8）：
     * - 磁力只认精确有效的 btih（40 位 hex / 32 位 base32），base32 转 hex，
     *   两者同键；坏 hash/无 hash/双冲突 hash 回落整串小写（与核心同形）；
     * - 直链 host 小写 + 去尾点、默认端口按 scheme 去（http 只去 80、
     *   https 只去 443，http:443 与 https:80 是真端口保留）、去 fragment；
     * - IPv6 host 带方括号规范化（压缩/去前导零/内嵌 IPv4），怪形 IPv4
     *   （0x7f000001、2130706433、0177.0.0.1、127.1）规范成点分十进制；
     * - userinfo 参与区分（不同账号不误认同一任务），但密码只放 SHA-256
     *   摘要——去重键会落盘进「自己复制」名单，明文密码不许进键；
     * - 路径百分号统一（十六进制大写、未保留字符解回原字，%2F 不解）、
     *   query 只统一十六进制大小写不剥不排序（签名参数顺序可能参与签名）。
     * 与核心一处有意不同：http/https 同键（导入预览里 https 版与已有 http
     * 任务算重复提醒，核心建任务时仍按原 scheme 分开判，宁可预览多提醒）。
     * 解析不了的串原样返回（与核心 Err 回落同口径，不再整串小写把路径
     * 大小写不同的两个文件误认成一个）。
     */
    fun dedupeKey(url: String): String {
        val t = url.trim()
        if (t.startsWith("magnet:", ignoreCase = true)) return magnetDedupeKey(t)
        val schemeEnd = t.indexOf("://")
        if (schemeEnd <= 0) return t
        val scheme = t.substring(0, schemeEnd).lowercase()
        if (!scheme.all { it.isLetterOrDigit() || it == '+' || it == '-' || it == '.' } ||
            !scheme.first().isLetter()
        ) return t
        val noFrag = t.substringBefore('#')
        val rest = noFrag.substring(schemeEnd + 3)
        val authority = rest.substringBefore('/').substringBefore('?')
        if (authority.isEmpty()) return t
        val tail = rest.removePrefix(authority)
        val at = authority.lastIndexOf('@')
        val userinfo = if (at >= 0) authority.substring(0, at) else null
        val hostPort = if (at >= 0) authority.substring(at + 1) else authority
        val (hostRaw, portRaw) = splitHostPort(hostPort) ?: return t
        if (hostRaw.isEmpty()) return t
        val host = canonicalHost(hostRaw) ?: return t
        val port: Int? = when {
            portRaw == null || portRaw.isEmpty() -> null
            portRaw.all { it.isDigit() } -> portRaw.toIntOrNull()?.takeIf { it in 0..65535 }
                ?: return t
            else -> return t
        }
        val defaultPort = when (scheme) {
            "http", "ws" -> 80
            "https", "wss" -> 443
            "ftp" -> 21
            else -> -1
        }
        val portPart = if (port == null || port == defaultPort) "" else ":$port"
        val userPart = userinfo?.let { ui ->
            val colon = ui.indexOf(':')
            if (colon < 0) normalizePercent(ui, decodeUnreserved = false) + "@"
            else {
                val user = normalizePercent(ui.substring(0, colon), decodeUnreserved = false)
                val pass = ui.substring(colon + 1)
                // 密码只进摘要：不同密码不同键，明文不落盘
                val digest = java.security.MessageDigest.getInstance("SHA-256")
                    .digest(pass.toByteArray(Charsets.UTF_8))
                    .joinToString("") { "%02x".format(it) }
                "$user:sha256:$digest@"
            }
        } ?: ""
        val path = tail.substringBefore('?')
        val query = if (tail.contains('?')) tail.substringAfter('?') else null
        val normPath = normalizePercent(resolveDotSegments(path), decodeUnreserved = true)
        val canonScheme = if (scheme == "https") "http" else scheme
        return buildString {
            append(canonScheme).append("://").append(userPart).append(host).append(portPart)
            append(normPath.ifEmpty { "/" })
            if (query != null) append('?').append(normalizePercent(query, decodeUnreserved = false))
        }
    }

    /** 磁力去重键：与核心 sanitize_magnet + link_dedup_key 同口径。 */
    private fun magnetDedupeKey(t: String): String {
        val fallback = "magnet:" + t.lowercase()
        var s = t.replace("&amp;", "&")
            .trimEnd('。', '，', '；', '）', '】', '」', '、', ' ')
        if (!s.startsWith("magnet:?", ignoreCase = true)) return fallback
        s = s.substring(8)
        var seen: String? = null
        for (seg in s.split('&')) {
            if (seg.isEmpty()) continue
            // 参数段反复百分号解码（最多 3 轮）防 xt=urn%3Abtih%3A 编码绕过，与核心同
            var decoded = seg
            repeat(3) {
                val next = percentDecodeLoose(decoded)
                if (next == decoded) return@repeat
                decoded = next
            }
            val key = decoded.substringBefore('=').lowercase()
            if (key != "xt") continue
            val value = decoded.substringAfter('=', "").trim().lowercase()
            if (!value.startsWith("urn:btih:")) continue
            val h = value.removePrefix("urn:btih:")
            if (!validBtih(h)) continue // 坏 btih 剥掉，有效的照常（核心口径）
            val norm = if (h.length == 32) {
                base32ToHex(h) ?: continue
            } else h
            if (seen != null && seen != norm) return fallback // 双冲突 hash，核心整条拒
            seen = norm
        }
        return seen?.let { "magnet:$it" } ?: fallback
    }

    /** btih 精确校验：40 位 hex 或 32 位 base32（a-z2-7），全零拒（与核心 valid_btih_hash 同）。 */
    private fun validBtih(h: String): Boolean = when (h.length) {
        40 -> h.all { it in '0'..'9' || it in 'a'..'f' } && h.any { it != '0' }
        32 -> h.all { it in 'a'..'z' || it in '2'..'7' } && h.any { it != 'a' }
        else -> false
    }

    /** base32（A-Z2-7，大小写不敏感）解成小写 hex；32 位 -> 20 字节。 */
    private fun base32ToHex(s: String): String? {
        var bits = 0
        var nbits = 0
        val out = StringBuilder()
        for (c in s.uppercase()) {
            val v = when (c) {
                in 'A'..'Z' -> c - 'A'
                in '2'..'7' -> c - '2' + 26
                else -> return null
            }
            bits = (bits shl 5) or v
            nbits += 5
            if (nbits >= 8) {
                nbits -= 8
                out.append("%02x".format((bits shr nbits) and 0xFF))
            }
        }
        return out.toString()
    }

    private fun percentDecodeLoose(s: String): String {
        if (!s.contains('%')) return s
        val bytes = java.io.ByteArrayOutputStream()
        var i = 0
        while (i < s.length) {
            val c = s[i]
            if (c == '%' && i + 2 < s.length) {
                val v = s.substring(i + 1, i + 3).toIntOrNull(16)
                if (v != null) {
                    bytes.write(v)
                    i += 3
                    continue
                }
            }
            bytes.write(c.toString().toByteArray(Charsets.UTF_8))
            i++
        }
        return String(bytes.toByteArray(), Charsets.UTF_8)
    }

    /** 百分号规范化（与核心 normalize_percent 同）：%XX 大写；可选把未保留字符编码解回原字。 */
    private fun normalizePercent(s: String, decodeUnreserved: Boolean): String {
        if (!s.contains('%')) return s
        val out = StringBuilder(s.length)
        var i = 0
        while (i < s.length) {
            val c = s[i]
            if (c == '%' && i + 2 < s.length) {
                val hex = s.substring(i + 1, i + 3)
                val v = hex.toIntOrNull(16)
                if (v != null) {
                    val ch = v.toChar()
                    if (decodeUnreserved && v < 128 &&
                        (ch.isLetterOrDigit() || ch == '-' || ch == '.' || ch == '_' || ch == '~')
                    ) out.append(ch) else out.append('%').append(hex.uppercase())
                    i += 3
                    continue
                }
            }
            out.append(c)
            i++
        }
        return out.toString()
    }

    /** 路径 . / .. 段消解（核心 Url::parse 自带）；空路径回 "/" 由调用方补。 */
    private fun resolveDotSegments(path: String): String {
        if (!path.contains('.')) return path
        val trailingSlash = path.endsWith("/") || path.endsWith("/.") || path.endsWith("/..")
        val stack = mutableListOf<String>()
        for (seg in path.split('/')) {
            when (seg) {
                "", "." -> Unit
                ".." -> if (stack.isNotEmpty()) stack.removeAt(stack.lastIndex)
                else -> stack += seg
            }
        }
        val joined = "/" + stack.joinToString("/")
        return if (trailingSlash && !joined.endsWith("/")) "$joined/" else joined
    }

    /** authority 的 host[:port] 拆分：IPv6 方括号内冒号不是端口分隔。失败返回 null。 */
    private fun splitHostPort(hostPort: String): Pair<String, String?>? {
        if (hostPort.startsWith("[")) {
            val close = hostPort.indexOf(']')
            if (close < 0) return null
            val host = hostPort.substring(0, close + 1)
            val rest = hostPort.substring(close + 1)
            return when {
                rest.isEmpty() -> host to null
                rest.startsWith(":") -> host to rest.substring(1)
                else -> null
            }
        }
        val colon = hostPort.lastIndexOf(':')
        if (colon < 0) return hostPort to null
        // 非方括号 host 里多个冒号 = 裸 IPv6，核心 Url::parse 会拒，原样回落
        if (hostPort.indexOf(':') != colon) return null
        return hostPort.substring(0, colon) to hostPort.substring(colon + 1)
    }

    /**
     * host 规范形：IPv6 压缩小写带括号、怪形 IPv4 转点分十进制、
     * 域名小写去尾点（中文域名转 punycode）。认不出的返回 null（调用方原样回落）。
     */
    private fun canonicalHost(hostRaw: String): String? {
        if (hostRaw.startsWith("[")) {
            val inner = hostRaw.removePrefix("[").removeSuffix("]")
            val zone = inner.substringAfter("%25", "").ifEmpty {
                inner.substringAfter('%', "")
            }
            val addr = if (zone.isEmpty()) inner else inner.substringBefore('%')
            val groups = parseIpv6(addr) ?: return null
            val zonePart = if (zone.isEmpty()) "" else "%25" + zone.lowercase()
            return "[" + formatIpv6(groups) + zonePart + "]"
        }
        var host = percentDecodeLoose(hostRaw).lowercase().trimEnd('.')
        if (host.isEmpty()) return null
        parseIpv4Loose(host)?.let { return it.joinToString(".") }
        if (host.any { it.code > 127 }) {
            host = try {
                java.net.IDN.toASCII(host)
            } catch (e: Exception) {
                return null
            }
        }
        return host
    }

    /**
     * 怪形 IPv4 解析（inet_aton / 核心 Url 口径）：1~4 段，每段十进制/
     * 0x 十六进制/0 前导八进制；末段占剩余字节。不是 IP 形态返回 null。
     */
    internal fun parseIpv4Loose(host: String): IntArray? {
        val parts = host.split('.')
        if (parts.size !in 1..4) return null
        val nums = LongArray(parts.size)
        for ((i, p) in parts.withIndex()) {
            if (p.isEmpty()) return null
            val v = when {
                p.startsWith("0x", true) -> p.substring(2).takeIf { it.isNotEmpty() }
                    ?.toLongOrNull(16)
                p.length > 1 && p.startsWith("0") -> p.toLongOrNull(8)
                p.all { it.isDigit() } -> p.toLongOrNull()
                else -> null
            } ?: return null
            if (v < 0) return null
            nums[i] = v
        }
        // 非末段每段一字节；末段占剩下所有字节
        for (i in 0 until nums.lastIndex) if (nums[i] > 255) return null
        val lastMax = (1L shl (8 * (4 - nums.lastIndex))) - 1
        if (nums.last() > lastMax) return null
        val out = IntArray(4)
        for (i in 0 until nums.lastIndex) out[i] = nums[i].toInt()
        var last = nums.last()
        for (i in 3 downTo nums.lastIndex) {
            out[i] = (last and 0xFF).toInt()
            last = last shr 8
        }
        return out
    }

    /** IPv6 解析成 8 组 16 位；支持 :: 压缩与内嵌点分 IPv4。失败返回 null。 */
    internal fun parseIpv6(addr: String): IntArray? {
        var s = addr.lowercase()
        if (s.contains('.')) {
            val lastColon = s.lastIndexOf(':')
            if (lastColon < 0) return null
            val v4 = parseIpv4Loose(s.substring(lastColon + 1)) ?: return null
            // 内嵌 IPv4 必须点分四段十进制（怪形不算，核心 Url 同样拒）
            if (s.substring(lastColon + 1).split('.').size != 4) return null
            val hi = (v4[0] shl 8) or v4[1]
            val lo = (v4[2] shl 8) or v4[3]
            s = s.substring(0, lastColon + 1) + hi.toString(16) + ":" + lo.toString(16)
        }
        val halves = s.split("::")
        if (halves.size > 2) return null
        fun parseSide(side: String): List<Int>? {
            if (side.isEmpty()) return emptyList()
            return side.split(':').map { g ->
                if (g.isEmpty() || g.length > 4) return null
                g.toIntOrNull(16) ?: return null
            }
        }
        val head = parseSide(halves[0]) ?: return null
        if (halves.size == 1) {
            return if (head.size == 8) head.toIntArray() else null
        }
        val tail = parseSide(halves[1]) ?: return null
        if (head.size + tail.size >= 8) return null
        val out = IntArray(8)
        head.forEachIndexed { i, v -> out[i] = v }
        tail.forEachIndexed { i, v -> out[8 - tail.size + i] = v }
        return out
    }

    /** IPv6 规范文本：最长零段（>=2 组）压成 ::，小写去前导零（与核心 Url 输出同形）。 */
    private fun formatIpv6(g: IntArray): String {
        var bestStart = -1
        var bestLen = 0
        var i = 0
        while (i < 8) {
            if (g[i] == 0) {
                var j = i
                while (j < 8 && g[j] == 0) j++
                if (j - i > bestLen) {
                    bestLen = j - i
                    bestStart = i
                }
                i = j
            } else i++
        }
        if (bestLen < 2) bestStart = -1
        val out = StringBuilder()
        var idx = 0
        while (idx < 8) {
            if (idx == bestStart) {
                if (out.isEmpty() || out.last() != ':') out.append(':')
                out.append(':')
                idx += bestLen
                continue
            }
            if (out.isNotEmpty() && out.last() != ':') out.append(':')
            out.append(g[idx].toString(16))
            idx++
        }
        return out.toString()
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
        var linkRows = 0 // 非说明行计数（旧版每条链接重扫 rows 数一遍，500 条时白扫）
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
                if (looksLink) {
                    if (linkRows >= limit) {
                        truncated++
                        continue
                    }
                    linkRows++
                    rows += Row(trimmed, null, "invalid", trimmed.take(60), RowStatus.INVALID, "不是有效的下载链接")
                } else {
                    rows += Row(trimmed, null, "comment", trimmed.take(60), RowStatus.COMMENT, "说明行")
                }
                continue
            }
            for (link in links) {
                if (linkRows >= limit) {
                    truncated++
                    continue
                }
                linkRows++
                if (!isValid(link)) {
                    rows += Row(link, null, "invalid", link.take(60), RowStatus.INVALID, "链接不完整或格式不对")
                    continue
                }
                // SSRF 分级（C7）：回环一律拒（防打本机核心端口），不可勾选；
                // 私网可导入但默认不勾，用户逐条确认才下（文件/分享来的批量
                // 链接不许默认全勾打进局域网）。
                when (hostClass(link)) {
                    HostClass.LOOPBACK -> {
                        rows += Row(
                            link, null, "invalid", nameGuess(link), RowStatus.INVALID,
                            "指向本机（回环地址），拒绝导入",
                        )
                        continue
                    }
                    else -> Unit
                }
                val key = dedupeKey(link)
                val kind = if (link.startsWith("magnet:", true)) "magnet" else "http"
                val existingState = existing[key]?.lowercase()
                val status = when {
                    key in seenInBatch -> RowStatus.DUP_IN_BATCH
                    existingState == "done" -> RowStatus.DUP_EXISTING
                    existingState != null && existingState in UNFINISHED_STATES ->
                        RowStatus.DUP_UNFINISHED
                    existingState != null -> RowStatus.DUP_EXISTING
                    hostClass(link) == HostClass.PRIVATE -> RowStatus.PRIVATE_CONFIRM
                    else -> RowStatus.NEW
                }
                val reason = when (status) {
                    RowStatus.DUP_IN_BATCH -> "本批里重复"
                    RowStatus.DUP_EXISTING -> "已经下过了"
                    RowStatus.DUP_UNFINISHED ->
                        if (existingState in setOf("downloading", "probing", "queued")) {
                            "正在下，不用重复添加"
                        } else "已有未下完任务"
                    RowStatus.PRIVATE_CONFIRM -> "局域网/私网地址，确认是你自己的设备再勾"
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

    // ---- C7/D5 SSRF 分级：手动私网放行、自动来源需确认、回环拒绝 ----
    enum class HostClass { PUBLIC, PRIVATE, LOOPBACK }

    /** 链接来源：手动输入（用户自己粘贴/键入）与自动来源（分享/深链/扫码/剪贴板/批量文件）。 */
    enum class LinkSource { MANUAL, AUTOMATIC }

    enum class SsrfDecision { ALLOW, NEEDS_CONFIRM, REJECT_LOOPBACK }

    /**
     * SSRF 分级裁决（C7）：
     * - 回环（localhost/127/8/::1/0.0.0.0 等）一律拒绝——本机核心就监听
     *   127.0.0.1，任何来源的回环下载链接都可能是打核心端口，不给确认机会；
     * - 私网/局域网：手动输入放行（下自己 NAS 的文件是正经用途），
     *   自动来源需用户确认（分享/深链/剪贴板/批量文件里的私网链接
     *   可能是别人塞的，不许默认开下）；
     * - 公网放行。
     * 注意：这里只判链接文本里的 host；公网域名解析到私网（DNS rebinding）
     * 文本层判不出，要靠核心连接时复查解析结果，本层不冒充已防。
     */
    fun ssrfDecision(url: String, source: LinkSource): SsrfDecision =
        when (hostClass(url)) {
            HostClass.LOOPBACK -> SsrfDecision.REJECT_LOOPBACK
            HostClass.PRIVATE ->
                if (source == LinkSource.MANUAL) SsrfDecision.ALLOW
                else SsrfDecision.NEEDS_CONFIRM
            HostClass.PUBLIC -> SsrfDecision.ALLOW
        }

    /** 私网或回环（剪贴板通道不自动探测用，口径含回环，与旧版兼容）。 */
    fun isPrivateHost(url: String): Boolean = hostClass(url) != HostClass.PUBLIC

    fun isLoopbackHost(url: String): Boolean = hostClass(url) == HostClass.LOOPBACK

    /**
     * 链接 host 分类。直链看 authority（userinfo 里的冒号/@ 不许骗过判定，
     * 旧版先按冒号截断再找 @，http://user:pass@192.168.1.5 直接漏判）；
     * 磁力看 tr=/ws= 里带的 tracker/webseed 地址，取最严一档。
     */
    fun hostClass(url: String): HostClass {
        val t = url.trim()
        if (t.startsWith("magnet:", ignoreCase = true)) {
            var worst = HostClass.PUBLIC
            val query = t.substringAfter('?', "")
            for (seg in query.split('&')) {
                val eq = seg.indexOf('=')
                if (eq < 0) continue
                val name = percentDecodeLoose(seg.substring(0, eq)).lowercase()
                if (name != "tr" && name != "ws" && name != "xs" && name != "as") continue
                val inner = percentDecodeLoose(seg.substring(eq + 1))
                val cls = hostClass(inner)
                if (cls.ordinal > worst.ordinal) worst = cls
            }
            return worst
        }
        val host = extractHost(t) ?: return HostClass.PUBLIC
        return classifyHost(host)
    }

    /** 从 scheme://authority 里抠 host（去 userinfo、去端口、IPv6 去括号）。抠不出返回 null。 */
    internal fun extractHost(url: String): String? {
        val schemeEnd = url.indexOf("://")
        if (schemeEnd < 0) return null
        val rest = url.substring(schemeEnd + 3)
        val authority = rest.substringBefore('/').substringBefore('?').substringBefore('#')
        if (authority.isEmpty()) return null
        val hostPort = authority.substringAfterLast('@')
        val (host, _) = splitHostPort(hostPort) ?: return hostPort
        return host.removePrefix("[").removeSuffix("]")
    }

    internal fun classifyHost(hostRaw: String): HostClass {
        var host = percentDecodeLoose(hostRaw.trim()).lowercase().trimEnd('.')
        if (host.isEmpty()) return HostClass.PUBLIC
        // IPv6（含 zone id）
        if (host.contains(':')) {
            val addr = host.substringBefore('%')
            val g = parseIpv6(addr) ?: return HostClass.PRIVATE // 认不出的 IPv6 按私网从严
            return classifyIpv6(g)
        }
        if (host == "localhost" || host.endsWith(".localhost")) return HostClass.LOOPBACK
        parseIpv4Loose(host)?.let { return classifyIpv4(it) }
        // 域名：内网后缀与单标签主机名（无点，多半是局域网设备名）按私网
        if (host.endsWith(".local") || host.endsWith(".internal") ||
            host.endsWith(".lan") || host.endsWith(".home") || host.endsWith(".intranet") ||
            host.endsWith(".corp")
        ) return HostClass.PRIVATE
        if (!host.contains('.')) return HostClass.PRIVATE
        return HostClass.PUBLIC
    }

    private fun classifyIpv4(p: IntArray): HostClass = when {
        p[0] == 127 -> HostClass.LOOPBACK // 127.0.0.0/8
        p[0] == 0 -> HostClass.LOOPBACK // 0.0.0.0/8 本机/未指定，连接时落本机
        p[0] == 10 -> HostClass.PRIVATE
        p[0] == 172 && p[1] in 16..31 -> HostClass.PRIVATE
        p[0] == 192 && p[1] == 168 -> HostClass.PRIVATE
        p[0] == 169 && p[1] == 254 -> HostClass.PRIVATE // 链路本地
        p[0] == 100 && p[1] in 64..127 -> HostClass.PRIVATE // CGNAT 100.64/10
        p[0] == 192 && p[1] == 0 && p[2] == 0 -> HostClass.PRIVATE // 192.0.0.0/24 特殊用途
        p[0] == 192 && p[1] == 0 && p[2] == 2 -> HostClass.PRIVATE // TEST-NET-1
        p[0] == 198 && p[1] == 51 && p[2] == 100 -> HostClass.PRIVATE // TEST-NET-2
        p[0] == 203 && p[1] == 0 && p[2] == 113 -> HostClass.PRIVATE // TEST-NET-3
        p[0] == 198 && p[1] in 18..19 -> HostClass.PRIVATE // 基准测试 198.18/15
        p[0] in 224..255 -> HostClass.PRIVATE // 组播/保留/广播
        else -> HostClass.PUBLIC
    }

    private fun classifyIpv6(g: IntArray): HostClass {
        // ::1 回环、:: 未指定
        if (g.all { it == 0 }) return HostClass.LOOPBACK
        if (g.slice(0..6).all { it == 0 } && g[7] == 1) return HostClass.LOOPBACK
        // IPv4 映射 ::ffff:a.b.c.d 按内嵌 IPv4 判
        if (g.slice(0..4).all { it == 0 } && g[5] == 0xFFFF) {
            return classifyIpv4(
                intArrayOf(g[6] shr 8, g[6] and 0xFF, g[7] shr 8, g[7] and 0xFF),
            )
        }
        // 6to4 2002::/16 内嵌 IPv4 同理
        if (g[0] == 0x2002) {
            val inner = classifyIpv4(
                intArrayOf(g[1] shr 8, g[1] and 0xFF, g[2] shr 8, g[2] and 0xFF),
            )
            if (inner != HostClass.PUBLIC) return inner
        }
        return when {
            g[0] and 0xFE00 == 0xFC00 -> HostClass.PRIVATE // ULA fc00::/7
            g[0] and 0xFFC0 == 0xFE80 -> HostClass.PRIVATE // 链路本地 fe80::/10
            g[0] and 0xFF00 == 0xFF00 -> HostClass.PRIVATE // 组播 ff00::/8
            g[0] == 0x2001 && g[1] == 0x0DB8 -> HostClass.PRIVATE // 文档 2001:db8::/32
            g[0] == 0x0100 -> HostClass.PRIVATE // 丢弃 100::/64
            else -> HostClass.PUBLIC
        }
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
