package com.liubai.downloader

import java.security.MessageDigest

/**
 * 工具与维护纯逻辑（批8 8b + 批4/7 零散判定安卓侧）：
 * 校验工具、应用锁、动画档位、批量适用、Boost 计划、模板、迁移归属、
 * 完整性、孤儿识别、预览类型、HLS/网盘识别、浏览器记录解析、反馈拼装、
 * 更新检查、日志轮转、崩溃指纹、解压安全、自适应影子、测速预算、空间预警。
 * 核心侧大件（HLS 下载/FTP/网盘解析/局域网服务等）不在这里假装实现。
 */
object ToolsLogic {

    // ---- P2-37 校验工具：期望值解析 ----
    enum class HashVerdict { MATCH, MISMATCH, UNRECOGNIZED }

    data class ExpectedHash(val algorithm: String, val hex: String)

    /** 按长度认算法；宽容 GNU（hash  filename）/BSD（SHA256 (file) = hash）/带空格大写。 */
    fun parseExpectedHash(raw: String): ExpectedHash? {
        val text = raw.trim()
        // BSD: SHA256 (file) = abc...
        Regex("(?i)^(MD5|SHA-?1|SHA-?256|SHA-?512)\\s*\\(.*\\)\\s*=\\s*([0-9a-fA-F ]+)$")
            .find(text)?.let { m ->
                val algo = normalizeAlgo(m.groupValues[1])
                val hex = m.groupValues[2].replace(" ", "").lowercase()
                return if (hex.length == algoHexLength(algo)) ExpectedHash(algo, hex) else null
            }
        // GNU / 纯哈希：取第一个像哈希的 token
        val token = text.split(Regex("\\s+")).firstOrNull { it.matches(Regex("[0-9a-fA-F]+")) }
            ?: return null
        val hex = token.lowercase()
        val algo = when (hex.length) {
            32 -> "MD5"
            40 -> "SHA-1"
            64 -> "SHA-256"
            128 -> "SHA-512"
            else -> return null
        }
        return ExpectedHash(algo, hex)
    }

    private fun normalizeAlgo(s: String): String = when (s.uppercase().replace("-", "")) {
        "MD5" -> "MD5"
        "SHA1" -> "SHA-1"
        "SHA256" -> "SHA-256"
        "SHA512" -> "SHA-512"
        else -> s.uppercase()
    }

    private fun algoHexLength(algo: String): Int = when (algo) {
        "MD5" -> 32
        "SHA-1" -> 40
        "SHA-256" -> 64
        "SHA-512" -> 128
        else -> -1
    }

    fun hashVerdict(expectedRaw: String, computed: Map<String, String>): HashVerdict {
        val expected = parseExpectedHash(expectedRaw) ?: return HashVerdict.UNRECOGNIZED
        val actual = computed[expected.algorithm]?.lowercase() ?: return HashVerdict.UNRECOGNIZED
        return if (actual == expected.hex) HashVerdict.MATCH else HashVerdict.MISMATCH
    }

    /** 代次防竞态：旧任务结果丢弃。 */
    class GenerationGate {
        private var current = 0
        fun next(): Int = ++current
        fun isCurrent(gen: Int): Boolean = gen == current
        fun invalidate() { current++ }
    }

    // ---- P2-16 应用锁 PIN ----
    fun pinError(pin: String): String? = when {
        pin.length < 6 -> "PIN 至少 6 位"
        pin.any { !it.isDigit() } -> "PIN 只能是数字"
        pin.all { it == pin[0] } -> "不能全是同一个数字"
        isSequential(pin) -> "不能用顺子（如 123456）"
        pin.length % 2 == 0 && pin.substring(0, pin.length / 2) == pin.substring(pin.length / 2) ->
            "不能用重复段（如 123123）"
        else -> null
    }

    private fun isSequential(pin: String): Boolean {
        val diffs = pin.zipWithNext { a, b -> b - a }
        return diffs.all { it == 1 } || diffs.all { it == -1 }
    }

    /** PIN 只存加盐哈希，不存明文、不进备份/日志。 */
    fun pinHash(pin: String, salt: String): String {
        val digest = MessageDigest.getInstance("SHA-256")
        return digest.digest("$salt:$pin".toByteArray(Charsets.UTF_8))
            .joinToString("") { "%02x".format(it) }
    }

    fun pinMatches(pin: String, salt: String, storedHash: String): Boolean =
        storedHash.isNotEmpty() && pinHash(pin, salt) == storedHash

    /** 锁定状态机：切后台超时锁；改锁/关锁先验。 */
    fun shouldLock(
        lockEnabled: Boolean,
        backgroundedAtMillis: Long,
        nowMillis: Long,
        timeoutMs: Long = 60_000L,
    ): Boolean = lockEnabled && backgroundedAtMillis > 0 && nowMillis - backgroundedAtMillis >= timeoutMs

    // ---- P2-15 动画档位 ----
    enum class MotionMode { FULL, REDUCED, POWER_SAVE }

    fun motionMode(userSetting: String, systemReduced: Boolean, powerSave: Boolean): MotionMode = when {
        userSetting == "reduced" || systemReduced -> MotionMode.REDUCED
        powerSave -> MotionMode.POWER_SAVE
        else -> MotionMode.FULL
    }

    // ---- 批A 快捷方式点击消费：extra 是外部可伪造入口，白名单解析 ----
    /** new→新建下载弹窗，import→导入链接（粘贴多行）；未知/空值返回 null 忽略。 */
    fun shortcutTarget(action: String?): String? = when (action) {
        "new" -> "new_download_dialog"
        "import" -> "import_paste"
        else -> null
    }

    // ---- P2-18 批量适用数 ----
    fun batchApplicable(action: String, states: List<Pair<String, Boolean>>): Int =
        states.count { (state, seeding) ->
            when (action) {
                "pause" -> state in setOf("downloading", "probing", "queued") || seeding
                "resume" -> state == "paused" || state == "error"
                "delete" -> true
                "move" -> state != "downloading" && state != "probing"
                else -> false
            }
        }

    // ---- P2-32 Boost 计划（核心调度未落地前只算计划，界面明说）----
    data class BoostPlan(val yieldIds: List<Long>, val exemptIds: List<Long>)

    /** 让路集合：活跃下载且剩余 ≥32MB；做种不暂停；快下完豁免。 */
    fun boostPlan(
        targetId: Long,
        tasks: List<Triple<Long, String, Long>>, // id, state, remainingBytes
        seedingIds: Set<Long>,
        exemptBelowBytes: Long = 32L * 1024 * 1024,
    ): BoostPlan {
        val yield = mutableListOf<Long>()
        val exempt = mutableListOf<Long>()
        for ((id, state, remaining) in tasks) {
            if (id == targetId || id in seedingIds) continue
            if (state != "downloading" && state != "probing") continue
            if (remaining in 1 until exemptBelowBytes) exempt += id else yield += id
        }
        return BoostPlan(yield, exempt)
    }

    // ---- P2-39 模板（只收真能单任务生效的字段）----
    data class TaskTemplate(
        val name: String,
        val delayMinutes: Int = 0,
        val speedLimitKbps: Long = 0,
        val categoryLabel: String = "",
    )

    fun templateError(t: TaskTemplate): String? = when {
        t.name.isBlank() -> "模板名不能为空"
        t.name.length > 20 -> "模板名最多 20 字"
        t.delayMinutes < 0 -> "延迟不能为负"
        t.speedLimitKbps < 0 -> "限速不能为负"
        else -> null
    }

    // ---- P2-40 目录迁移归属 ----
    fun migrationRelativePath(path: String, oldRoot: String): String? {
        val root = oldRoot.trimEnd('/')
        if (root.isEmpty()) return null
        return if (path == root) ""
        else if (path.startsWith("$root/")) path.removePrefix("$root/")
        else null
    }

    fun spaceShortfall(neededBytes: Long, availableBytes: Long): Long =
        (neededBytes - availableBytes).coerceAtLeast(0)

    // ---- P1-51/P2-41 完整性 L0 ----
    enum class IntegrityState { OK, MISSING, CHANGED, UNVERIFIED, VOLUME_UNAVAILABLE }

    fun integrityState(
        hasBaseline: Boolean,
        exists: Boolean,
        sizeMatches: Boolean,
        mtimeMatches: Boolean,
        volumeAvailable: Boolean = true,
    ): IntegrityState = when {
        !volumeAvailable -> IntegrityState.VOLUME_UNAVAILABLE
        !exists -> IntegrityState.MISSING
        !hasBaseline -> IntegrityState.UNVERIFIED
        !sizeMatches || !mtimeMatches -> IntegrityState.CHANGED
        else -> IntegrityState.OK
    }

    fun integrityText(state: IntegrityState): String = when (state) {
        IntegrityState.OK -> "大小和修改时间没变（没读内容，不保证内容没被改）"
        IntegrityState.MISSING -> "文件不在了，可能被移动或删除"
        IntegrityState.CHANGED -> "文件和完成时不一样（大小或时间变了）"
        IntegrityState.UNVERIFIED -> "未验证（老任务没有完成时指纹）"
        IntegrityState.VOLUME_UNAVAILABLE -> "存储卷暂时不可用，稍后再查"
    }

    // ---- P2-42 孤儿识别：只认带任务 id 命名的无主残留 ----
    fun orphanTaskId(fileName: String): Long? {
        // .liubai.{id}.json / .part.{id} / .liubai.{id}.json.bak 等
        Regex("""\.liubai\.(\d+)\.json(\.bak)?$""").find(fileName)?.let {
            return it.groupValues[1].toLongOrNull()
        }
        Regex("""\.part\.(\d+)$""").find(fileName)?.let {
            return it.groupValues[1].toLongOrNull()
        }
        Regex("""\.tmp\.(\d+)""").find(fileName)?.let {
            return it.groupValues[1].toLongOrNull()
        }
        return null
    }

    fun isOrphan(fileName: String, knownTaskIds: Set<Long>): Boolean {
        val id = orphanTaskId(fileName) ?: return false
        return id !in knownTaskIds
    }

    // ---- P2-26 预览类型 ----
    enum class PreviewKind { IMAGE, TEXT, VIDEO, PDF_FIRST_PAGE, NONE }

    fun previewKind(extension: String): PreviewKind = when (extension.lowercase().trimStart('.')) {
        "jpg", "jpeg", "png", "gif", "webp", "bmp", "heic", "heif" -> PreviewKind.IMAGE
        "txt", "md", "log", "srt", "ass", "json", "csv" -> PreviewKind.TEXT
        "mp4", "mkv", "webm", "mov", "m4v", "3gp" -> PreviewKind.VIDEO
        "pdf" -> PreviewKind.PDF_FIRST_PAGE
        else -> PreviewKind.NONE
    }

    /** 大图降采样倍率：长边压到 maxDim 以内，2 的幂。 */
    fun downsampleFactor(width: Int, height: Int, maxDim: Int = 2048): Int {
        var factor = 1
        var w = width
        var h = height
        while (w / 2 >= maxDim || h / 2 >= maxDim) {
            w /= 2
            h /= 2
            factor *= 2
            if (factor >= 64) break
        }
        return factor
    }

    // ---- P2-3 HLS 识别（只识别不假装能下）----
    enum class LinkKind { DIRECT, HLS, DASH, MAGNET, WEBPAGE, NETDISK, UNKNOWN }

    fun linkKind(url: String): LinkKind {
        val lower = url.lowercase()
        val path = lower.substringBefore('?').substringBefore('#')
        return when {
            lower.startsWith("magnet:?") -> LinkKind.MAGNET
            path.endsWith(".m3u8") -> LinkKind.HLS
            path.endsWith(".mpd") -> LinkKind.DASH
            netdiskName(url) != null -> LinkKind.NETDISK
            path.endsWith(".html") || path.endsWith(".htm") || path.endsWith("/") -> LinkKind.WEBPAGE
            path.contains('.') -> LinkKind.DIRECT
            else -> LinkKind.UNKNOWN
        }
    }

    fun hlsNotice(kind: LinkKind): String? = when (kind) {
        LinkKind.HLS -> "这是 HLS 播放列表（.m3u8），不是文件直链。当前版本还不能下载 HLS，下下来只会是个文本文件，已拦下。"
        LinkKind.DASH -> "这是 DASH 播放列表（.mpd），当前版本还不能下载，已拦下。"
        else -> null
    }

    // ---- P2-22 网盘识别（只识别+提取码成对提取，不绕门槛）----
    fun netdiskName(url: String): String? {
        val host = url.substringAfter("://", "").substringBefore('/').lowercase()
        return when {
            host.contains("lanzou") -> "蓝奏云"
            host.contains("123pan") || host.contains("123684") || host.contains("123865") -> "123云盘"
            host.contains("quark.cn") -> "夸克网盘"
            host.contains("aliyundrive") || host.contains("alipan") -> "阿里云盘"
            host.contains("pan.baidu") -> "百度网盘"
            else -> null
        }
    }

    /** 分享文本链接+提取码成对提取：?pwd= 内嵌码、文案里的提取码。 */
    fun extractShareCode(text: String): String? {
        Regex("[?&]pwd=([A-Za-z0-9]{4,8})").find(text)?.let { return it.groupValues[1] }
        Regex("提取码[:：\\s]*([A-Za-z0-9]{4,8})").find(text)?.let { return it.groupValues[1] }
        Regex("密码[:：\\s]*([A-Za-z0-9]{4,8})").find(text)?.let { return it.groupValues[1] }
        return null
    }

    // ---- P2-33 浏览器记录导入解析（JSON/CSV，畸形行计数不静默丢）----
    data class RecordImport(val urls: List<String>, val badRows: Int)

    fun parseBrowserRecords(text: String, extract: (String) -> List<String>): RecordImport {
        val urls = mutableListOf<String>()
        var bad = 0
        val trimmed = text.trim()
        if (trimmed.startsWith("[") || trimmed.startsWith("{")) {
            // JSON：抠所有 url 字段值
            val found = Regex(""""url"\s*:\s*"([^"]+)"""").findAll(trimmed)
                .map { it.groupValues[1].replace("\\/", "/") }.toList()
            if (found.isEmpty()) {
                val links = extract(trimmed)
                if (links.isEmpty()) bad++ else urls += links
            } else {
                for (u in found) {
                    val links = extract(u)
                    if (links.isEmpty()) bad++ else urls += links
                }
            }
        } else {
            for (line in trimmed.lines()) {
                if (line.isBlank()) continue
                val links = extract(line)
                if (links.isEmpty()) bad++ else urls += links
            }
        }
        return RecordImport(urls.distinct(), bad)
    }

    // ---- P1-39 反馈拼装 ----
    fun feedbackEnvironment(
        versionName: String,
        versionCode: Long,
        model: String,
        sdkInt: Int,
        networkType: String,
        proxyOn: Boolean,
    ): String = listOf(
        "版本：$versionName（构建 $versionCode）",
        "机型：$model / 安卓 SDK $sdkInt",
        "网络：$networkType，代理：${if (proxyOn) "开" else "关"}",
    ).joinToString("\n")

    fun feedbackUrl(environment: String, title: String = ""): String {
        fun enc(s: String) = java.net.URLEncoder.encode(s, "UTF-8").replace("+", "%20")
        val base = "https://github.com/6klpo/liubai-downloader/issues/new?template=bug_report.yml"
        return base + "&environment=" + enc(environment) +
            if (title.isNotBlank()) "&title=" + enc(title) else ""
    }

    fun feedbackCopyText(environment: String, problem: String): String =
        "【BlankDown 反馈】\n问题：$problem\n$environment\n（不要贴完整下载链接/磁力/账号密码，链接只写域名）"

    // ---- P1-12 更新检查 ----
    data class UpdateInfo(
        val versionCode: Long,
        val versionName: String,
        val apkUrl: String,
        val sha256: String,
        val channel: String,
        val notes: String,
    )

    /** 渠道过滤：beta 装默认测试渠道、正式装默认正式渠道；只认 versionCode 更高。 */
    fun updateAvailable(
        currentVersionCode: Long,
        currentIsBeta: Boolean,
        info: UpdateInfo,
        channelOverride: String? = null,
    ): Boolean {
        if (info.versionCode <= currentVersionCode) return false
        val channel = channelOverride ?: if (currentIsBeta) "beta" else "stable"
        return info.channel == channel || (channel == "beta" && info.channel == "stable")
    }

    fun updateCheckDue(lastCheckAtMillis: Long, nowMillis: Long, manual: Boolean): Boolean {
        val cooldown = if (manual) 60_000L else 24 * 3600_000L
        return lastCheckAtMillis <= 0 || nowMillis - lastCheckAtMillis >= cooldown
    }

    // ---- 批A A7：版本比较（含 beta 序号）+ digest 真比对 + 验签真调用 ----
    /**
     * 解析版本号：返回 (数字段, 预发布标签, 预发布序号)。
     * 认 v0.2.18-beta.12 / 0.2.18-beta12 / 0.2.18-beta / 0.2.17 正式版；
     * 无预发布后缀 = 正式版。解析不出数字段返回 null。
     */
    fun parseVersion(raw: String): Triple<List<Int>, String, Int>? {
        val t = raw.trim().removePrefix("v").removePrefix("V")
        if (t.isEmpty()) return null
        val base = t.substringBefore('-').substringBefore('+')
        val parts = base.split('.').map { seg ->
            seg.filter { it.isDigit() }.takeIf { it.isNotEmpty() }?.toIntOrNull() ?: return null
        }
        if (parts.isEmpty()) return null
        val pre = t.substringAfter('-', "").substringBefore('+').lowercase()
        if (pre.isEmpty()) return Triple(parts, "", 0)
        val label = pre.takeWhile { it.isLetter() }
        val num = pre.dropWhile { it.isLetter() }.trimStart('.', '-')
            .takeWhile { it.isDigit() }.toIntOrNull() ?: 0
        return Triple(parts, label.ifEmpty { pre }, num)
    }

    private fun preReleaseRank(label: String): Int = when (label) {
        "" -> 100 // 正式版最高：同基正式版 > beta，stable 不被推同基 beta
        "alpha" -> 10
        "beta" -> 20
        "rc" -> 30
        else -> 15
    }

    /**
     * 版本比较：>0 candidate 更新，<0 更旧，0 同版。
     * 同基 beta 比序号（beta.11 < beta.12，旧 isNewer 永远查不到）；
     * 同基正式版 > beta。任一解析不了返回 0（不瞎推更新）。
     */
    fun compareVersions(candidate: String, current: String): Int {
        val a = parseVersion(candidate) ?: return 0
        val b = parseVersion(current) ?: return 0
        for (i in 0 until maxOf(a.first.size, b.first.size)) {
            val x = a.first.getOrElse(i) { 0 }
            val y = b.first.getOrElse(i) { 0 }
            if (x != y) return x.compareTo(y)
        }
        val rankDiff = preReleaseRank(a.second).compareTo(preReleaseRank(b.second))
        if (rankDiff != 0) return rankDiff
        if (a.second != b.second) return a.second.compareTo(b.second)
        return a.third.compareTo(b.third)
    }

    /** candidate 是否比 current 新（ToolsUi 应改调本函数，删本地 versionParts/isNewer）。 */
    fun isNewerVersion(candidate: String, current: String): Boolean =
        compareVersions(candidate, current) > 0

    /**
     * 按版本名+渠道判有没有更新：stable 渠道只认正式版，beta 渠道认
     * beta 与正式版；版本必须真更新（同基 beta 序号/正式版序见 compareVersions）。
     */
    fun updateAvailableByName(
        currentVersionName: String,
        candidateTag: String,
        candidateIsPrerelease: Boolean,
        wantChannel: String,
    ): Boolean {
        if (wantChannel == "stable" && candidateIsPrerelease) return false
        return isNewerVersion(candidateTag, currentVersionName)
    }

    /**
     * 解析 GitHub asset digest（"sha256:<64hex>"）或裸 64 位 hex；
     * 其它算法/格式不对/为空返回 null（= 没法验，不当通过）。
     */
    fun parseDigest(raw: String?): String? {
        val t = raw?.trim()?.lowercase()?.takeIf { it.isNotEmpty() } ?: return null
        val hex = when {
            t.startsWith("sha256:") -> t.removePrefix("sha256:")
            ':' in t -> return null
            else -> t
        }
        return hex.takeIf { it.length == 64 && it.all { c -> c in '0'..'9' || c in 'a'..'f' } }
    }

    /** digest 真比对：期望解析不了返回 null（没法验），能比对返回是否一致。 */
    fun digestMatches(expectedDigest: String?, actualSha256: String?): Boolean? {
        val expected = parseDigest(expectedDigest) ?: return null
        val actual = actualSha256?.trim()?.lowercase()?.takeIf { it.isNotEmpty() } ?: return false
        return expected == actual
    }

    fun sha256Hex(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(bytes)
            .joinToString("") { "%02x".format(it) }

    /** 流式算文件 SHA-256（更新包几 MB，不整包读内存）；读不了返回 null。 */
    fun sha256Hex(file: java.io.File): String? = try {
        val digest = MessageDigest.getInstance("SHA-256")
        file.inputStream().use { input ->
            val buf = ByteArray(64 * 1024)
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                digest.update(buf, 0, n)
            }
        }
        digest.digest().joinToString("") { "%02x".format(it) }
    } catch (e: Exception) {
        null
    }

    /**
     * 从 release assets 里挑 APK：优先 universal/无 ABI 后缀，其次与本机
     * ABI 匹配的；都匹配不上返回 null（界面明说去发布页手动选，不下错包）。
     */
    fun selectUpdateApkAsset(assetNames: List<String>, supportedAbis: List<String>): String? {
        val apks = assetNames.filter { it.endsWith(".apk", ignoreCase = true) }
        if (apks.isEmpty()) return null
        // 官方更新包固定名优先（闭环只认它，有它就不挑别的 APK）
        apks.firstOrNull { it.equals("liubai-downloader.apk", ignoreCase = true) }
            ?.let { return it }
        if (apks.size == 1) return apks[0]
        val abiTokens = listOf("arm64-v8a", "armeabi-v7a", "x86_64", "x86")
        apks.firstOrNull { name ->
            val lower = name.lowercase()
            "universal" in lower || abiTokens.none { it in lower }
        }?.let { return it }
        for (abi in supportedAbis) {
            apks.firstOrNull { abi.lowercase() in it.lowercase() }?.let { return it }
        }
        return null
    }

    /**
     * 下载完的更新包安装前真验（批A A7 接线点）：算文件 SHA-256 与发布页
     * digest 真比对，再走 verifyUpdatePackage 三验。返回 null 才可安装；
     * digest 缺失/格式不对 = 没法验，按不安装处理并明说，不假装验过。
     * 界面在点安装前必须调本函数（ToolsUi/任务安装入口），不能只展示 digest。
     */
    fun verifyDownloadedUpdate(
        apkFile: java.io.File,
        expectedDigest: String?,
        packageMatches: Boolean,
        versionHigher: Boolean,
        signatureMatches: Boolean,
    ): String? {
        if (!apkFile.isFile) return "更新包文件不在了，不安装"
        val expected = parseDigest(expectedDigest)
            ?: return "发布页没给可比对的校验和（digest），没法验包，不安装。去发布页核对后再手动安装。"
        val actual = sha256Hex(apkFile) ?: return "更新包读不出来算校验和，不安装"
        return verifyUpdatePackage(
            shaMatches = expected == actual,
            packageMatches = packageMatches,
            versionHigher = versionHigher,
            signatureMatches = signatureMatches,
        )
    }

    /** 安装前三验：sha256 一致、包名一致且 versionCode 更高、签名摘要一致。 */
    fun verifyUpdatePackage(
        shaMatches: Boolean,
        packageMatches: Boolean,
        versionHigher: Boolean,
        signatureMatches: Boolean,
    ): String? = when {
        !shaMatches -> "更新包校验和不对，已删包，不安装"
        !packageMatches -> "更新包包名对不上，不安装"
        !versionHigher -> "更新包版本不比当前新，不安装"
        !signatureMatches -> "更新包签名和已装的不一致，不安装（换签名要卸载重装）"
        else -> null
    }

    // ---- v0.2.20 更新检查闭环：发布挑选 / 查不到的人话 / 下载阶段判定 ----
    data class ReleaseAsset(val name: String, val url: String, val digest: String?)

    data class ReleaseCandidate(
        val tag: String,
        val prerelease: Boolean,
        val draft: Boolean,
        val assets: List<ReleaseAsset>,
        val notes: String = "",
    )

    enum class UpdateBlockReason { NO_RELEASES, NO_APK_ASSET, NO_DIGEST, BAD_URL }

    sealed interface UpdateSelection {
        /** 已是最新：latestTag 是渠道内查到的最高版本（可能低于当前，如回退装旧版）。 */
        data class UpToDate(val latestTag: String) : UpdateSelection

        /** 有新版且可自动下载：digest 已验格式（裸 hex 或 sha256: 前缀均可解析）。 */
        data class Available(
            val tag: String,
            val prerelease: Boolean,
            val asset: ReleaseAsset,
            val notes: String,
        ) : UpdateSelection

        /** 有新版（或没查到发布）但不能走闭环：tag 为 null 表示没查到任何发布。 */
        data class Blocked(val tag: String?, val reason: UpdateBlockReason) : UpdateSelection
    }

    /**
     * 从 GitHub releases 列表挑更新：跳草稿与解析不了的 tag；stable 渠道只认
     * 正式版，其余渠道（含 auto）预发布与正式版都认；取版本号最高的一条
     * （不按发布时间，防热修复旧基线后发被误当最新），同版正式版优先。
     * 最高版不比当前新 = 已最新。最高版的 APK 优先固定名
     * liubai-downloader.apk；没 APK / 直链不是 https / digest 缺失或格式
     * 不对一律 Blocked——尤其 digest 为空不许下载后直达安装器（批A旁路封堵），
     * 在下载前就拦下，也不退而求其次装低一档的版本。
     */
    fun selectLatestUpdate(
        currentVersionName: String,
        releases: List<ReleaseCandidate>,
        wantChannel: String,
        supportedAbis: List<String>,
    ): UpdateSelection {
        val usable = releases.filter {
            !it.draft && parseVersion(it.tag) != null &&
                (wantChannel != "stable" || !it.prerelease)
        }
        if (usable.isEmpty()) return UpdateSelection.Blocked(null, UpdateBlockReason.NO_RELEASES)
        val latest = usable.maxWithOrNull { a, b ->
            val byVersion = compareVersions(a.tag, b.tag)
            if (byVersion != 0) byVersion
            else b.prerelease.compareTo(a.prerelease) // 同版正式版排前
        }!!
        if (!isNewerVersion(latest.tag, currentVersionName)) {
            return UpdateSelection.UpToDate(latest.tag)
        }
        val pickedName = selectUpdateApkAsset(latest.assets.map { it.name }, supportedAbis)
            ?: return UpdateSelection.Blocked(latest.tag, UpdateBlockReason.NO_APK_ASSET)
        val asset = latest.assets.first { it.name == pickedName }
        if (!asset.url.startsWith("https://", ignoreCase = true)) {
            return UpdateSelection.Blocked(latest.tag, UpdateBlockReason.BAD_URL)
        }
        if (parseDigest(asset.digest) == null) {
            return UpdateSelection.Blocked(latest.tag, UpdateBlockReason.NO_DIGEST)
        }
        return UpdateSelection.Available(latest.tag, latest.prerelease, asset, latest.notes)
    }

    /**
     * 查不到更新时的人话（网络/限流/服务端）：一律明说没法确认是不是最新、
     * 可重试，绝不冒充「已是最新」。httpCode 与 exceptionName 二选一传入。
     */
    fun updateCheckErrorMessage(
        httpCode: Int?,
        retryAfterSec: Long?,
        exceptionName: String?,
    ): String {
        val wait = retryAfterSec?.takeIf { it > 0 }?.let {
            if (it < 120) "约 $it 秒后再试" else "约 ${(it + 59) / 60} 分钟后再试"
        }
        val cause = when {
            httpCode == 403 || httpCode == 429 ->
                "GitHub 限流了（请求太频繁）" + (wait?.let { "，$it" } ?: "，等一会儿再试")
            httpCode == 404 -> "GitHub 上没找到发布记录（404）"
            httpCode != null && httpCode >= 500 -> "GitHub 服务端出错（HTTP $httpCode），稍后再试"
            httpCode != null -> "GitHub 返回 HTTP $httpCode，换网络再试"
            exceptionName == "UnknownHostException" -> "连不上 GitHub（网络或 DNS 不通，开魔法/换网络再试）"
            exceptionName == "SocketTimeoutException" -> "连 GitHub 超时（网络太慢，换网络再试）"
            exceptionName?.contains("SSL") == true -> "连 GitHub 时加密连接失败（换网络再试）"
            exceptionName == "ConnectException" -> "连不上 GitHub（网络不通，开魔法/换网络再试）"
            else -> "检查时出错（${exceptionName ?: "未知"}），换网络再试"
        }
        return "检查失败：$cause。没法确认是不是最新，点「检查更新」可重试。"
    }

    /** 更新包下载任务阶段：界面轮询据此决定继续等/验包/报失败/提示继续。 */
    enum class UpdateTaskPhase { ACTIVE, DONE, PAUSED, FAILED, MISSING }

    fun updateTaskPhase(state: String?): UpdateTaskPhase = when (state) {
        null -> UpdateTaskPhase.MISSING
        "done" -> UpdateTaskPhase.DONE
        "paused" -> UpdateTaskPhase.PAUSED
        "error" -> UpdateTaskPhase.FAILED
        else -> UpdateTaskPhase.ACTIVE // downloading/probing/queued/未知活跃态都继续等
    }

    /** 下载进度文案：总量未知只报已下字节，不编百分比。 */
    fun updateProgressText(tag: String, downloaded: Long, total: Long): String {
        fun mb(bytes: Long) = "%.1f MB".format(bytes / 1024.0 / 1024.0)
        return if (total > 0) {
            val pct = (downloaded * 100 / total).coerceIn(0L, 100L)
            "正在用 BlankDown 下载更新包 $tag：$pct%（${mb(downloaded)} / ${mb(total)}），下完自动验包安装。"
        } else {
            "正在用 BlankDown 下载更新包 $tag：已下 ${mb(downloaded)}，下完自动验包安装。"
        }
    }

    // ---- P1-32 日志轮转/筛选 ----
    fun shouldRotate(currentBytes: Long, limitBytes: Long = 512 * 1024L): Boolean =
        currentBytes > limitBytes

    fun truncateLogLine(line: String, maxChars: Int = 4000): String =
        if (line.length <= maxChars) line
        else line.take(maxChars) + "…（单行超长已截断，原 ${line.length} 字）"

    fun filterLogLines(lines: List<String>, keyword: String, category: String?): List<String> =
        lines.filter { line ->
            (keyword.isBlank() || line.contains(keyword, ignoreCase = true)) &&
                (category == null || line.contains("[$category]") ||
                    (category == "错误" && (line.contains("失败") || line.contains("ERROR"))))
        }

    // ---- P1-33 崩溃指纹/保留/退出原因过滤 ----
    fun crashFingerprint(kind: String, exceptionClass: String, topFrames: List<String>): String {
        val raw = kind + "|" + exceptionClass + "|" + topFrames.take(3).joinToString("|")
        val digest = MessageDigest.getInstance("SHA-256")
        return digest.digest(raw.toByteArray(Charsets.UTF_8))
            .joinToString("") { "%02x".format(it) }.take(16)
    }

    /** 保留清理：最多 10 份/总计 2MB/超 14 天删；最新待处理一份永不自动删。 */
    fun crashFilesToDelete(
        files: List<Triple<String, Long, Long>>, // name, sizeBytes, modifiedAtMillis
        nowMillis: Long,
        keepNewestName: String?,
        maxCount: Int = 10,
        maxTotalBytes: Long = 2 * 1024 * 1024L,
        maxAgeMs: Long = 14 * 24 * 3600_000L,
    ): List<String> {
        val sorted = files.sortedByDescending { it.third }
        val delete = mutableListOf<String>()
        var total = 0L
        sorted.forEachIndexed { index, (name, size, modified) ->
            if (name == keepNewestName) {
                total += size
                return@forEachIndexed
            }
            val tooOld = nowMillis - modified > maxAgeMs
            val overCount = index >= maxCount
            total += size
            val overSize = total > maxTotalBytes
            if (tooOld || overCount || overSize) delete += name
        }
        return delete
    }

    /** ApplicationExitInfo 原因过滤：只认崩溃/ANR，其余只计数不提示。reason 码见 Android 文档。 */
    fun exitReasonIsCrash(reason: Int): Boolean =
        reason == 4 || reason == 5 || reason == 6 // REASON_CRASH / CRASH_NATIVE / ANR

    // ---- P2-17 解压安全 ----
    fun zipEntrySafe(entryName: String): Boolean {
        if (entryName.isBlank()) return false
        if (entryName.startsWith("/") || entryName.startsWith("\\")) return false
        if (Regex("^[A-Za-z]:").containsMatchIn(entryName)) return false
        val parts = entryName.replace('\\', '/').split('/')
        var depth = 0
        for (part in parts) {
            when (part) {
                "", "." -> {}
                ".." -> {
                    depth--
                    if (depth < 0) return false
                }
                else -> depth++
            }
        }
        return true
    }

    data class UnzipLimits(
        val maxTotalBytes: Long = 20L * 1024 * 1024 * 1024,
        val maxFiles: Int = 10_000,
        val maxRatio: Long = 200,
    )

    fun unzipBombCheck(
        totalUncompressed: Long,
        fileCount: Int,
        compressedBytes: Long,
        limits: UnzipLimits = UnzipLimits(),
    ): String? = when {
        totalUncompressed > limits.maxTotalBytes -> "解压后太大了（超过上限），已停下防写满盘"
        fileCount > limits.maxFiles -> "压缩包里文件太多（超过上限），已停下"
        compressedBytes > 0 && totalUncompressed / compressedBytes > limits.maxRatio ->
            "压缩比异常高，像压缩炸弹，已停下"
        else -> null
    }

    fun isArchive(extension: String): Boolean =
        extension.lowercase().trimStart('.') in setOf("zip", "tar", "gz", "tgz")

    // ---- P2-35 自适应影子评估（只算不执行，天花板不突破）----
    data class AdaptiveAdvice(val admitIds: List<Long>, val reason: String)

    fun adaptiveShadowAdvice(
        maxConcurrent: Int,
        runningCount: Int,
        queued: List<Triple<Long, String, Long>>, // id, host, totalBytes(0未知)
        rateLimitedHosts: Set<String>,
        runningHosts: Set<String>,
    ): AdaptiveAdvice {
        val slots = (maxConcurrent - runningCount).coerceAtLeast(0)
        if (slots == 0) return AdaptiveAdvice(emptyList(), "名额已满，影子模式不放行")
        val admit = mutableListOf<Long>()
        val hostsUsed = runningHosts.toMutableSet()
        // 小文件插队（大小已知且 <50MB）优先，其余按队列序；同域名串行化、429 冻结
        val ordered = queued.sortedWith(
            compareBy<Triple<Long, String, Long>> {
                if (it.third in 1 until 50L * 1024 * 1024) 0 else 1
            }.thenBy { it.first },
        )
        for ((id, host, _) in ordered) {
            if (admit.size >= slots) break
            if (host in rateLimitedHosts) continue
            if (host in hostsUsed && host.isNotEmpty()) continue
            admit += id
            hostsUsed += host
        }
        return AdaptiveAdvice(admit, "影子建议放行 ${admit.size} 条（天花板 $maxConcurrent 不突破）")
    }

    // ---- P2-38 测速预算 ----
    fun speedTestBudgetStop(usedBytes: Long, budgetBytes: Long): Boolean = usedBytes >= budgetBytes

    fun speedTestVerdict(singleBps: Double, multiBps: Double, multiConnections: Int): String = when {
        singleBps <= 0 -> "测速没测到数据，链接可能失效或被限流"
        multiBps > singleBps * 1.8 -> "多连接明显更快：服务器按连接限速，加连接有用"
        multiBps > singleBps * 1.2 -> "多连接略快，可以适当加连接"
        else -> "多连接（$multiConnections 条）和单连接差不多：瓶颈在总带宽或服务器总限速，加连接没用"
    }

    // ---- P1-6 空间预警四级 ----
    enum class SpaceLevel { GREEN, YELLOW, ORANGE, RED }

    fun spaceLevel(availableBytes: Long, committedRemainingBytes: Long): SpaceLevel {
        val projected = availableBytes - committedRemainingBytes
        return when {
            projected < 0 || availableBytes < 128L * 1024 * 1024 -> SpaceLevel.RED
            projected < 512L * 1024 * 1024 -> SpaceLevel.ORANGE
            projected < 2L * 1024 * 1024 * 1024 -> SpaceLevel.YELLOW
            else -> SpaceLevel.GREEN
        }
    }

    // ---- P0-11 Retry-After 解析（安卓显示/判定侧与核心同口径）----
    fun retryAfterSec(value: String?, nowMillis: Long): Long? {
        val v = value?.trim()?.takeIf { it.isNotEmpty() } ?: return null
        v.toLongOrNull()?.let { return it.coerceAtLeast(0) }
        for (pattern in listOf(
            "EEE, dd MMM yyyy HH:mm:ss 'GMT'",
            "EEEE, dd-MMM-yy HH:mm:ss 'GMT'",
            "EEE MMM d HH:mm:ss yyyy",
        )) {
            try {
                val fmt = java.text.SimpleDateFormat(pattern, java.util.Locale.US)
                fmt.timeZone = java.util.TimeZone.getTimeZone("GMT")
                val at = fmt.parse(v)?.time ?: continue
                return ((at - nowMillis) / 1000).coerceAtLeast(0)
            } catch (e: Exception) { }
        }
        return null
    }

    enum class RetryTier { SLEEP, SUSPEND_AUTO, SUSPEND_MANUAL }

    fun retryTier(seconds: Long): RetryTier = when {
        seconds <= 60 -> RetryTier.SLEEP
        seconds <= 3600 -> RetryTier.SUSPEND_AUTO
        else -> RetryTier.SUSPEND_MANUAL
    }

    // ---- P0-17 登录页拦截矩阵 ----
    fun isLoginPageHtml(contentType: String?, hasAttachmentCd: Boolean, targetExtension: String): Boolean {
        val ct = contentType?.lowercase()?.substringBefore(';')?.trim() ?: return false
        if (ct != "text/html" && ct != "application/xhtml+xml") return false
        if (hasAttachmentCd) return false
        val ext = targetExtension.lowercase().trimStart('.')
        return ext != "html" && ext != "htm"
    }

    // ---- P0-10 哈希门禁判定 ----
    enum class HashGate { DELIVER, DELIVER_ASYNC, BLOCK_MISMATCH, BLOCK_ERROR }

    fun hashGate(hasExpected: Boolean, matches: Boolean?, computeFailed: Boolean): HashGate = when {
        !hasExpected -> HashGate.DELIVER_ASYNC
        computeFailed -> HashGate.BLOCK_ERROR
        matches == true -> HashGate.DELIVER
        else -> HashGate.BLOCK_MISMATCH
    }

    // ---- P0-24 删除文案三态 ----
    fun deleteRecordLabel(state: String): String = when (state) {
        "done" -> "只删记录（文件保留）"
        else -> "删除任务和未完成文件"
    }

    // ---- P1-52 清理 L1 判据 ----
    fun isSafeCleanupTmp(fileName: String, modifiedAtMillis: Long, nowMillis: Long): Boolean =
        fileName.contains(".tmp.") && nowMillis - modifiedAtMillis > 24 * 3600_000L

    fun isBackgroundResidual(fileName: String, bgInUse: Boolean): Boolean =
        !bgInUse && fileName.startsWith("background.")

    /** 保险 .bak（tasks/settings）永不删。 */
    fun isInsuranceBackup(fileName: String): Boolean =
        fileName.startsWith("tasks") && fileName.contains(".bak") ||
            fileName.startsWith("settings") && fileName.contains(".bak")

    // ---- P2-24 种子文件选择进度口径 ----
    fun selectedProgress(selectedDone: Long, selectedTotal: Long): Float =
        if (selectedTotal <= 0) 0f else (selectedDone.toFloat() / selectedTotal).coerceIn(0f, 1f)

    fun fileSelectionError(selectedCount: Int, totalCount: Int): String? = when {
        totalCount <= 0 -> "这个种子没有文件列表"
        selectedCount <= 0 -> "至少选一个文件"
        else -> null
    }
}
