package com.liubai.downloader

import java.net.URLDecoder

/**
 * 分享/复制链接敏感检查纯逻辑（批2 P0-28，备份剥除 P0-26 与二维码 P2-25 共用同一份清单）。
 * 宁可误报多问一句、不可漏报；绝不提供静默脱敏版（删签名/passkey 对方下不了）。
 */
object ShareLinkLogic {

    enum class Risk { NORMAL, SIGNED, SECRET }

    data class Result(
        val risk: Risk,
        val reasons: List<String>,
        /** 公开磁力超长时的精简版（只留 xt+dn）；私有磁力/直链为 null，禁止精简。 */
        val simplified: String?,
        /** 签名过期时刻（毫秒），解析不出为 null。 */
        val expiresAtMillis: Long? = null,
    )

    /** 敏感参数名清单（小写比对；key 等短名只在值较长时报，防误报）。 */
    val SENSITIVE_PARAMS = setOf(
        "token", "sign", "signature", "expires", "auth", "apikey", "api_key",
        "password", "pwd", "secret", "passkey", "torrent_pass", "pid", "authkey",
        "access_token", "session", "cookie", "credential",
    )
    private val SHORT_PARAMS = setOf("key", "sig", "auth", "pid", "pwd")
    private const val SHORT_VALUE_MIN = 16

    private fun decode(s: String): String = try {
        URLDecoder.decode(s, "UTF-8")
    } catch (e: Exception) {
        s
    }

    /** 查询串拆成 (小写参数名, 解码后值) 列表。 */
    fun queryParams(query: String): List<Pair<String, String>> =
        query.split('&').filter { it.isNotEmpty() }.map { part ->
            val eq = part.indexOf('=')
            if (eq < 0) decode(part).lowercase() to ""
            else decode(part.substring(0, eq)).lowercase() to decode(part.substring(eq + 1))
        }

    private fun isSensitiveParam(name: String, value: String): Boolean {
        val n = name.lowercase()
        if (n.startsWith("x-amz-") || n.startsWith("x-goog-")) return true
        if (n in SHORT_PARAMS) return value.length >= SHORT_VALUE_MIN
        return n in SENSITIVE_PARAMS
    }

    /** 路径型 passkey：32 位以上 hex/随机段且路径含 announce。 */
    private fun hasPathPasskey(url: String): Boolean {
        val lower = url.lowercase()
        if (!lower.contains("announce")) return false
        val path = url.substringBefore('?').substringBefore('#')
        return path.split('/').any { seg ->
            seg.length >= 32 && seg.all { it.isLetterOrDigit() || it == '-' || it == '_' } &&
                seg.any { it.isDigit() } && seg.any { it.isLetter() }
        }
    }

    private fun userinfoPassword(url: String): Boolean {
        val schemeEnd = url.indexOf("://")
        if (schemeEnd < 0) return false
        val rest = url.substring(schemeEnd + 3)
        val authority = rest.substringBefore('/').substringBefore('?').substringBefore('#')
        val at = authority.lastIndexOf('@')
        if (at <= 0) return false
        return authority.substring(0, at).contains(':')
    }

    /** 直链过期时刻解析（批4 P1-50 解析层）：expires/Expires 秒级、X-Amz-Date+Expires、Azure se。 */
    fun parseExpiryMillis(url: String, nowMillis: Long): Long? {
        val query = url.substringAfter('?', "").substringBefore('#')
        if (query.isEmpty()) return null
        val params = queryParams(query).toMap()
        // S3 预签名：X-Amz-Date=yyyyMMdd'T'HHmmss'Z' + X-Amz-Expires 秒
        val amzDate = params["x-amz-date"]
        val amzExpires = params["x-amz-expires"]?.toLongOrNull()
        if (amzDate != null && amzExpires != null) {
            parseAmzDate(amzDate)?.let { return it + amzExpires * 1000 }
        }
        // Azure SAS：se=ISO8601
        params["se"]?.let { parseIso8601(it)?.let { v -> return v } }
        // 通用 expires/expire/Expires：秒或毫秒级 epoch
        for (key in listOf("expires", "expire", "expiry", "validuntil")) {
            val v = params[key]?.toLongOrNull() ?: continue
            if (v > 0) return if (v < 100_000_000_000L) v * 1000 else v
        }
        return null
    }

    private fun parseAmzDate(s: String): Long? = try {
        val fmt = java.text.SimpleDateFormat("yyyyMMdd'T'HHmmss'Z'", java.util.Locale.US)
        fmt.timeZone = java.util.TimeZone.getTimeZone("UTC")
        fmt.parse(s)?.time
    } catch (e: Exception) {
        null
    }

    private fun parseIso8601(s: String): Long? {
        for (pattern in listOf(
            "yyyy-MM-dd'T'HH:mm:ss'Z'", "yyyy-MM-dd'T'HH:mm:ss.SSS'Z'",
            "yyyy-MM-dd'T'HH:mm:ssXXX", "yyyy-MM-dd HH:mm:ss",
        )) {
            try {
                val fmt = java.text.SimpleDateFormat(pattern, java.util.Locale.US)
                fmt.timeZone = java.util.TimeZone.getTimeZone("UTC")
                fmt.parse(s)?.let { return it.time }
            } catch (e: Exception) { }
        }
        return null
    }

    /**
     * 检查一条待分享/复制的链接。
     * @param hasHeaders 任务靠 Cookie/请求头才能下（核心只下发有没有，绝不下发值）
     * @param isPrivate 已知私有种子（核心下发；存量未知靠文本检测兜底）
     */
    fun check(
        url: String,
        hasHeaders: Boolean = false,
        isPrivate: Boolean = false,
        nowMillis: Long = System.currentTimeMillis(),
    ): Result {
        val reasons = mutableListOf<String>()
        var risk = Risk.NORMAL
        fun raise(r: Risk, reason: String) {
            if (r.ordinal > risk.ordinal) risk = r
            reasons += reason
        }
        val isMagnet = url.startsWith("magnet:?", ignoreCase = true)
        if (isPrivate) raise(Risk.SECRET, "这是私有种子，链接带你的通行证，谁拿到谁能用你的身份下载")
        // D5 链接私网判定补全：分享出去的局域网/本机地址对方下不了，
        // 还暴露内网结构；磁力看 tr=/ws= 里的 tracker 地址。
        when (ImportPreviewLogic.hostClass(url)) {
            ImportPreviewLogic.HostClass.LOOPBACK ->
                raise(Risk.SIGNED, "这是本机地址（回环），分享出去对方下不了")
            ImportPreviewLogic.HostClass.PRIVATE ->
                raise(Risk.SIGNED, "这是局域网/私网地址，对方不在你家网络里多半下不了，还会暴露内网地址")
            ImportPreviewLogic.HostClass.PUBLIC -> Unit
        }
        if (hasHeaders) raise(Risk.SIGNED, "这个任务靠登录状态（Cookie）才能下，分享出去对方可能下不了")
        if (isMagnet) {
            val query = url.substringAfter('?', "")
            for ((name, value) in queryParams(query)) {
                if (name == "tr" || name == "ws") {
                    val inner = value
                    val innerQuery = inner.substringAfter('?', "")
                    val hit = queryParams(innerQuery).any { (n, v) -> isSensitiveParam(n, v) }
                    if (hit || hasPathPasskey(inner)) {
                        raise(Risk.SECRET, "磁力里带的 Tracker 地址含通行证（passkey），分享等于把账号借出去")
                    }
                    if (userinfoPassword(inner)) {
                        raise(Risk.SECRET, "磁力里带的地址含账号密码")
                    }
                }
            }
        } else {
            if (userinfoPassword(url)) raise(Risk.SECRET, "链接里带账号密码，谁拿到谁能登")
            val query = url.substringAfter('?', "").substringBefore('#')
            val hits = queryParams(query).filter { (n, v) -> isSensitiveParam(n, v) }
            if (hits.isNotEmpty()) {
                raise(Risk.SIGNED, "链接带通行证（签名参数），谁拿到谁能下，别发群里")
            }
            if (hasPathPasskey(url)) raise(Risk.SECRET, "链接路径里像带通行证（passkey）")
        }
        val expires = if (isMagnet) null else parseExpiryMillis(url, nowMillis)
        if (expires != null) {
            when {
                expires <= nowMillis -> raise(Risk.SIGNED, "链接的签名已经过期，对方多半下不了")
                expires - nowMillis < 24 * 3600_000L ->
                    raise(Risk.SIGNED, "链接的签名 24 小时内过期，要分享尽快")
            }
        }
        val simplified = if (isMagnet && risk != Risk.SECRET && url.length > 400) {
            simplifyMagnet(url)
        } else null
        return Result(risk, reasons.distinct(), simplified, expires)
    }

    /** 公开磁力精简：只留 xt（双 xt 都留）+ dn。私有磁力禁止调用（会丢 passkey 误导双方）。 */
    fun simplifyMagnet(url: String): String? {
        if (!url.startsWith("magnet:?", ignoreCase = true)) return null
        val params = url.substringAfter('?').split('&').filter { it.isNotEmpty() }
        val kept = params.filter {
            val key = decode(it.substringBefore('=')).lowercase()
            key == "xt" || key == "dn"
        }
        if (kept.none { decode(it.substringBefore('=')).equals("xt", true) }) return null
        return "magnet:?" + kept.joinToString("&")
    }

    /** 分享文本拼装：文件名一行（可选）+ 链接单独一行无前后缀标点，接收侧能原样抠回。 */
    fun composeShareText(name: String?, url: String, includeName: Boolean): String =
        if (includeName && !name.isNullOrBlank()) "${name.trim()}\n$url" else url

    /** 接收确认框打码：敏感参数值打码、userinfo 密码打码，其余原样。 */
    fun maskSensitive(url: String): String {
        var out = url
        // userinfo 密码
        val schemeEnd = out.indexOf("://")
        if (schemeEnd >= 0) {
            val rest = out.substring(schemeEnd + 3)
            val authority = rest.substringBefore('/').substringBefore('?').substringBefore('#')
            val at = authority.lastIndexOf('@')
            if (at > 0 && authority.substring(0, at).contains(':')) {
                val user = authority.substring(0, authority.indexOf(':'))
                out = out.substring(0, schemeEnd + 3) + user + ":***" + out.substring(schemeEnd + 3 + at)
            }
        }
        val qIndex = out.indexOf('?')
        if (qIndex < 0) return out
        val head = out.substring(0, qIndex + 1)
        val tail = out.substring(qIndex + 1)
        val fragIndex = tail.indexOf('#')
        val query = if (fragIndex >= 0) tail.substring(0, fragIndex) else tail
        val frag = if (fragIndex >= 0) tail.substring(fragIndex) else ""
        val masked = query.split('&').joinToString("&") { part ->
            val eq = part.indexOf('=')
            if (eq < 0) part else {
                val name = decode(part.substring(0, eq)).lowercase()
                val value = decode(part.substring(eq + 1))
                when {
                    name == "tr" || name == "ws" -> part.substring(0, eq + 1) + maskSensitive(value)
                    isSensitiveParam(name, value) -> part.substring(0, eq + 1) + "***"
                    else -> part
                }
            }
        }
        return head + masked + frag
    }

    /**
     * 备份剥除（P0-26）：剥签名/passkey 参数与 userinfo 密码，返回 (剥后链接, 是否剥过)。
     * 磁力 tr=/ws= 解码后同样剥；剥完可能下不了，调用方必须在报告里明说条数。
     */
    fun stripSensitive(url: String): Pair<String, Boolean> {
        var changed = false
        var out = url
        // userinfo 密码剥除（保留用户名）
        val schemeEnd = out.indexOf("://")
        if (schemeEnd >= 0) {
            val rest = out.substring(schemeEnd + 3)
            val authority = rest.substringBefore('/').substringBefore('?').substringBefore('#')
            val at = authority.lastIndexOf('@')
            if (at > 0 && authority.substring(0, at).contains(':')) {
                val user = authority.substring(0, authority.indexOf(':'))
                out = out.substring(0, schemeEnd + 3) + user + out.substring(schemeEnd + 3 + at)
                changed = true
            }
        }
        val qIndex = out.indexOf('?')
        if (qIndex < 0) return out to changed
        val head = out.substring(0, qIndex + 1)
        val tail = out.substring(qIndex + 1)
        val fragIndex = tail.indexOf('#')
        val query = if (fragIndex >= 0) tail.substring(0, fragIndex) else tail
        val frag = if (fragIndex >= 0) tail.substring(fragIndex) else ""
        val kept = query.split('&').filter { part ->
            if (part.isEmpty()) return@filter false
            val eq = part.indexOf('=')
            if (eq < 0) return@filter true
            val name = decode(part.substring(0, eq)).lowercase()
            val value = decode(part.substring(eq + 1))
            when {
                name == "tr" || name == "ws" -> {
                    val (strippedInner, strippedChanged) = stripSensitive(value)
                    val innerChanged = strippedChanged || hasPathPasskey(value)
                    if (innerChanged) changed = true
                    // 内层被剥过就整条 tr 丢弃（私有 tracker 地址本身即通行证）
                    !innerChanged
                }
                isSensitiveParam(name, value) -> {
                    changed = true
                    false
                }
                else -> true
            }
        }
        if (kept.size != query.split('&').count { it.isNotEmpty() }) changed = true
        val rebuilt = if (kept.isEmpty()) head.removeSuffix("?") + frag
        else head + kept.joinToString("&") + frag
        return rebuilt to changed
    }
}
