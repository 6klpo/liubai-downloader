package com.liubai.downloader

import java.security.MessageDigest

/**
 * 批E 生态与内容纯逻辑（2026-12-31 上午功课，改轻版、零大依赖）。
 *
 * E1 HLS 清单识别/解析（只识别+计数+明确提示，不假装能下分片合并）
 * E2 Git LFS pointer 识别
 * E3 APK 验真纯逻辑（包名/版本/签名摘要比对与卡片文案；getPackageArchiveInfo 接线在 ToolsUi）
 * E4 分卷包聚合预检（命名分组+缺卷检测）
 * E5 webhook 完成通知 payload 构造+脱敏（只留域名；设置入口/发送接线不在本文件，
 *    接线点见 [webhookPayload] 注释）
 *
 * 全部纯函数、无 Android 依赖，单测见 EcologyLogicTest。
 */
object EcologyLogic {

    // ============================================================ E2 Git LFS

    data class LfsPointer(val oidSha256: String?, val sizeBytes: Long?)

    const val LFS_VERSION_LINE = "version https://git-lfs.github.com/spec/v1"

    /**
     * 识别 Git LFS pointer 文本：首行（容忍 BOM/首尾空白/CRLF）必须恰为
     * `version https://git-lfs.github.com/spec/v1`，其后解析 `oid sha256:<64hex>`
     * 与 `size <字节数>`。不是 pointer 返回 null；oid/size 缺失或格式坏时对应字段为 null，
     * 但只要首行命中就仍判定为 pointer（提示用户这不是真文件）。
     */
    fun parseLfsPointer(text: String): LfsPointer? {
        val cleaned = text.removePrefix("\uFEFF")
        val lines = cleaned.lineSequence().map { it.trim() }.toList()
        val first = lines.firstOrNull { it.isNotEmpty() } ?: return null
        if (first != LFS_VERSION_LINE) return null
        var oid: String? = null
        var size: Long? = null
        for (line in lines.drop(1)) {
            when {
                line.startsWith("oid ") -> {
                    val v = line.removePrefix("oid ").trim()
                    val hex = v.removePrefix("sha256:")
                    if (v.startsWith("sha256:") && hex.length == 64 &&
                        hex.all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }
                    ) oid = hex.lowercase()
                }
                line.startsWith("size ") ->
                    size = line.removePrefix("size ").trim().toLongOrNull()?.takeIf { it >= 0 }
            }
        }
        return LfsPointer(oid, size)
    }

    fun isLfsPointer(text: String): Boolean = parseLfsPointer(text) != null

    /** pointer 文件本身只有一百多字节；下载结果异常小且是文本时先查这个。 */
    fun lfsWarning(pointer: LfsPointer, sizeText: String? = null): String {
        val real = pointer.sizeBytes?.let { sizeText ?: "$it 字节" }
        return "这是 Git LFS 指针文件，不是真文件本身" +
            (real?.let { "（真文件应为 $it）" } ?: "") +
            "。多半是直接下到了仓库里的占位文本，要去发布页/Releases 找真文件，" +
            "或用 git lfs 拉取，别拿这个小文本当下载结果。"
    }

    // ============================================================ E4 分卷包

    data class VolumePart(
        val originalName: String,
        /** 去掉卷号后缀后的基名，如 movie（movie.zip.001）/ movie（movie.part1.rar）。 */
        val baseName: String,
        /** 分组族：zip.001 式为 "zip"、裸 .001 为 ""、part 式为 "part.rar"、z01 式为 "z"、r00 式为 "r"。 */
        val family: String,
        val index: Int,
    )

    data class VolumeGroup(
        val baseName: String,
        val family: String,
        val parts: List<VolumePart>,
        /** 1..最大卷号之间缺的卷号。 */
        val missing: List<Int>,
        /** 同一卷号出现多次的卷号（大小写不同名等）。 */
        val duplicateIndices: List<Int>,
    ) {
        val maxIndex: Int get() = parts.maxOfOrNull { it.index } ?: 0
        val presentIndices: List<Int> get() = parts.map { it.index }.distinct().sorted()
        /** 只能说「已见卷号不缺」：最后一卷之后还有没有卷，单看文件名不知道。 */
        val noGapSeen: Boolean get() = missing.isEmpty() && duplicateIndices.isEmpty()

        fun summary(): String {
            val label = if (family.isEmpty()) baseName else "$baseName（$family 分卷）"
            val sb = StringBuilder("$label：已见 ${presentIndices.size} 卷（第 ${presentIndices.joinToString("、")} 卷）")
            if (missing.isNotEmpty()) {
                sb.append("，缺第 ${missing.joinToString("、")} 卷，补齐前解压不了")
            }
            if (duplicateIndices.isNotEmpty()) {
                sb.append("，第 ${duplicateIndices.joinToString("、")} 卷有重名副本，留一份新的")
            }
            if (noGapSeen) {
                sb.append("，已见卷号没缺口；但是否还有第 ${maxIndex + 1} 卷单看文件名不知道，" +
                    "以发布页标注的总卷数为准")
            }
            when (family) {
                "z" -> sb.append("；注意首卷是同名 .zip 本身，不在这组里，别漏下")
                "r" -> sb.append("；注意首卷是同名 .rar 本身，不在这组里，别漏下")
            }
            return sb.toString()
        }
    }

    // movie.part1.rar / movie.part01.rar / movie.part1（卷号 1~4 位）
    private val partRegex = Regex("""^(.+)\.part0*(\d{1,4})(?:\.([A-Za-z0-9]{1,8}))?$""", RegexOption.IGNORE_CASE)
    // movie.zip.001 / movie.7z.002 / movie.rar.001（中段扩展名 + 3 位卷号）
    private val extNumRegex = Regex("""^(.+)\.([A-Za-z0-9]{1,8})\.(\d{3})$""")
    // movie.001 裸三位卷号
    private val bareNumRegex = Regex("""^(.+)\.(\d{3})$""")
    // movie.z01..z99（zip 分卷，首卷通常是 movie.zip 本身，不在此列）
    private val zRegex = Regex("""^(.+)\.z(\d{2})$""", RegexOption.IGNORE_CASE)
    // movie.r00..r99（旧 rar 分卷，首卷通常是 movie.rar 本身）
    private val rRegex = Regex("""^(.+)\.r(\d{2})$""", RegexOption.IGNORE_CASE)

    /** 解析单个文件名的分卷信息；不是分卷命名返回 null。路径只取最后一段。 */
    fun parseVolume(name: String): VolumePart? {
        val file = name.substringAfterLast('/').substringAfterLast('\\').trim()
        if (file.isEmpty()) return null
        partRegex.matchEntire(file)?.let { m ->
            val idx = m.groupValues[2].toIntOrNull() ?: return null
            if (idx < 1) return null
            val ext = m.groupValues[3].lowercase()
            return VolumePart(file, m.groupValues[1], if (ext.isEmpty()) "part" else "part.$ext", idx)
        }
        extNumRegex.matchEntire(file)?.let { m ->
            val idx = m.groupValues[3].toIntOrNull() ?: return null
            if (idx < 1) return null
            // 中段是纯数字（如 app.1.001）多半是版本号不是分卷，交给裸卷号规则也不成立则放弃
            if (m.groupValues[2].all { it.isDigit() }) return null
            return VolumePart(file, m.groupValues[1], m.groupValues[2].lowercase(), idx)
        }
        bareNumRegex.matchEntire(file)?.let { m ->
            val idx = m.groupValues[2].toIntOrNull() ?: return null
            if (idx < 1) return null
            return VolumePart(file, m.groupValues[1], "", idx)
        }
        zRegex.matchEntire(file)?.let { m ->
            val idx = m.groupValues[2].toIntOrNull() ?: return null
            if (idx < 1) return null
            return VolumePart(file, m.groupValues[1], "z", idx)
        }
        rRegex.matchEntire(file)?.let { m ->
            val idx = m.groupValues[2].toIntOrNull() ?: return null
            // r00 是第二卷（首卷 .rar），卷号按 r 后的数字原样记，缺口从 0 起算见 groupVolumes
            return VolumePart(file, m.groupValues[1], "r", idx)
        }
        return null
    }

    /**
     * 把一堆文件名按分卷分组并查缺卷。非分卷文件忽略。
     * 基名大小写不敏感地分组（Movie.zip.001 与 movie.zip.002 同组），
     * 不同族不混（movie.zip.001 与 movie.002 不同组）。
     * r 族缺口从 0 起（r00 是第二卷，缺 r00 也算缺）；z 族从 1 起（z01 是第二卷，
     * 首卷 .zip 不在文件名里，缺口只查 z 卷之间）。
     */
    fun groupVolumes(names: Collection<String>): List<VolumeGroup> {
        val parts = names.mapNotNull { parseVolume(it) }
        return parts.groupBy { it.baseName.lowercase() to it.family }
            .values.map { group ->
                val sorted = group.sortedWith(compareBy({ it.index }, { it.originalName.lowercase() }))
                val present = sorted.map { it.index }.toSet()
                val firstExpected = if (sorted.first().family == "r") 0 else 1
                val max = present.maxOrNull() ?: firstExpected
                val missing = (firstExpected..max).filter { it !in present }
                val duplicates = sorted.groupBy { it.index }
                    .filterValues { it.size > 1 }.keys.sorted()
                VolumeGroup(
                    baseName = sorted.first().baseName,
                    family = sorted.first().family,
                    parts = sorted,
                    missing = missing,
                    duplicateIndices = duplicates,
                )
            }
            .sortedBy { it.baseName.lowercase() }
    }

    // ============================================================ E1 HLS

    enum class HlsKind { MASTER, MEDIA, UNKNOWN }

    data class HlsVariant(
        val uri: String,
        val bandwidth: Long?,
        val resolution: String?,
        val codecs: String?,
    )

    data class HlsPlaylist(
        val kind: HlsKind,
        /** 首个非空行是 #EXTM3U。 */
        val validHeader: Boolean,
        val variants: List<HlsVariant>,
        /** 媒体清单的分片数（主清单为 0，分片在子清单里）。 */
        val segmentCount: Int,
        /** EXTINF 时长总和（秒）；主清单为 0。 */
        val totalDurationSec: Double,
        val targetDurationSec: Int?,
        /** 媒体清单无 EXT-X-ENDLIST = 直播/未完结，边下边涨。 */
        val isLive: Boolean,
        /** EXT-X-KEY 的 METHOD 非 NONE（加密分片，下下来也播不了）。 */
        val encrypted: Boolean,
        /** 前几个分片/子清单地址（已按 baseUrl 解析），只作展示样本。 */
        val sampleUris: List<String>,
    ) {
        fun summary(): String = when (kind) {
            HlsKind.MASTER ->
                "HLS 主清单：${variants.size} 条码率子清单" +
                    (variants.mapNotNull { it.resolution }.takeIf { it.isNotEmpty() }
                        ?.let { "（${it.joinToString("、")}）" } ?: "")
            HlsKind.MEDIA ->
                "HLS 媒体清单：$segmentCount 个分片" +
                    (if (totalDurationSec > 0) "，总时长约 ${formatDuration(totalDurationSec)}" else "") +
                    (if (isLive) "，直播中（无结束标记）" else "") +
                    (if (encrypted) "，分片加密" else "")
            HlsKind.UNKNOWN -> "不像 HLS 清单（缺 #EXTM3U 头或没有分片/子清单）"
        }
    }

    fun formatDuration(sec: Double): String {
        val total = sec.toLong()
        val h = total / 3600
        val m = (total % 3600) / 60
        val s = total % 60
        return if (h > 0) "%d:%02d:%02d".format(h, m, s) else "%d:%02d".format(m, s)
    }

    /** 链接像不像 HLS：路径以 .m3u8 结尾（忽略查询串/锚点），或 Content-Type 是 mpegurl。 */
    fun looksLikeHls(url: String, contentType: String? = null): Boolean {
        if (contentType != null) {
            val ct = contentType.lowercase()
            if ("mpegurl" in ct) return true
        }
        val path = url.substringBefore('?').substringBefore('#')
        return path.endsWith(".m3u8", ignoreCase = true)
    }

    /**
     * 解析 m3u8 文本：区分主/媒体清单，数变体与分片、累时长、查直播与加密。
     * [baseUrl] 给了就把相对分片/子清单地址解析成绝对地址（样本展示用）。
     * 不是清单（无 #EXTM3U）返回 kind=UNKNOWN 的结果，不抛异常。
     */
    fun parseHls(text: String, baseUrl: String? = null): HlsPlaylist {
        val lines = text.removePrefix("\uFEFF").lines().map { it.trim() }
        val firstNonEmpty = lines.firstOrNull { it.isNotEmpty() }
        val validHeader = firstNonEmpty == "#EXTM3U"
        if (!validHeader) {
            return HlsPlaylist(HlsKind.UNKNOWN, false, emptyList(), 0, 0.0, null,
                isLive = false, encrypted = false, sampleUris = emptyList())
        }
        val variants = mutableListOf<HlsVariant>()
        var segmentCount = 0
        var totalDuration = 0.0
        var targetDuration: Int? = null
        var hasEndList = false
        var encrypted = false
        var pendingVariantAttrs: Map<String, String>? = null
        val samples = mutableListOf<String>()
        for (line in lines) {
            when {
                line.isEmpty() -> Unit
                line.startsWith("#EXT-X-STREAM-INF:") ->
                    pendingVariantAttrs = parseHlsAttrs(line.substringAfter(':'))
                line.startsWith("#EXT-X-TARGETDURATION:") ->
                    targetDuration = line.substringAfter(':').trim().toIntOrNull()
                line.startsWith("#EXT-X-ENDLIST") -> hasEndList = true
                line.startsWith("#EXT-X-KEY:") -> {
                    val method = parseHlsAttrs(line.substringAfter(':'))["METHOD"]
                    if (method != null && !method.equals("NONE", ignoreCase = true)) {
                        encrypted = true
                    }
                }
                line.startsWith("#EXTINF:") ->
                    totalDuration += line.substringAfter(':').substringBefore(',')
                        .trim().toDoubleOrNull() ?: 0.0
                line.startsWith("#") -> Unit
                else -> {
                    val resolved = resolveUri(baseUrl, line)
                    if (samples.size < 5) samples += resolved
                    val attrs = pendingVariantAttrs
                    if (attrs != null) {
                        variants += HlsVariant(
                            uri = resolved,
                            bandwidth = attrs["BANDWIDTH"]?.toLongOrNull(),
                            resolution = attrs["RESOLUTION"],
                            codecs = attrs["CODECS"],
                        )
                        pendingVariantAttrs = null
                    } else {
                        segmentCount++
                    }
                }
            }
        }
        val kind = when {
            variants.isNotEmpty() -> HlsKind.MASTER
            segmentCount > 0 -> HlsKind.MEDIA
            else -> HlsKind.UNKNOWN
        }
        return HlsPlaylist(
            kind = kind,
            validHeader = true,
            variants = variants,
            segmentCount = segmentCount,
            totalDurationSec = totalDuration,
            targetDurationSec = targetDuration,
            isLive = kind == HlsKind.MEDIA && !hasEndList,
            encrypted = encrypted,
            sampleUris = samples,
        )
    }

    /** 属性表解析：KEY=VALUE,KEY="带,逗号的值" —— 引号内的逗号不切。 */
    fun parseHlsAttrs(s: String): Map<String, String> {
        val out = linkedMapOf<String, String>()
        var i = 0
        while (i < s.length) {
            val eq = s.indexOf('=', i)
            if (eq < 0) break
            val key = s.substring(i, eq).trim().uppercase()
            var j = eq + 1
            val value: String
            if (j < s.length && s[j] == '"') {
                val end = s.indexOf('"', j + 1)
                if (end < 0) {
                    value = s.substring(j + 1); j = s.length
                } else {
                    value = s.substring(j + 1, end); j = end + 1
                }
            } else {
                var end = s.indexOf(',', j)
                if (end < 0) end = s.length
                value = s.substring(j, end).trim(); j = end
            }
            if (key.isNotEmpty()) out[key] = value
            while (j < s.length && (s[j] == ',' || s[j] == ' ')) j++
            i = j
        }
        return out
    }

    /** 相对地址解析（够 HLS 用）：绝对/协议相对/根相对/目录相对含 ../。 */
    fun resolveUri(baseUrl: String?, ref: String): String {
        val r = ref.trim()
        if (baseUrl.isNullOrBlank()) return r
        if (Regex("""^[A-Za-z][A-Za-z0-9+.-]*:""").containsMatchIn(r)) return r
        val schemeEnd = baseUrl.indexOf("://")
        if (schemeEnd < 0) return r
        val scheme = baseUrl.substring(0, schemeEnd)
        val rest = baseUrl.substring(schemeEnd + 3)
        val authority = rest.substringBefore('/').substringBefore('?').substringBefore('#')
        if (r.startsWith("//")) return "$scheme:$r"
        val basePath = rest.substringAfter('/', "").substringBefore('?').substringBefore('#')
        val merged = if (r.startsWith("/")) {
            r
        } else {
            val dir = if ('/' in basePath) basePath.substringBeforeLast('/') + "/" else ""
            "/$dir$r"
        }
        // 规范化 . 与 .. 段（查询串原样保留）
        val pathPart = merged.substringBefore('?').substringBefore('#')
        val suffix = merged.substring(pathPart.length)
        val stack = mutableListOf<String>()
        for (seg in pathPart.split('/')) {
            when (seg) {
                "", "." -> Unit
                ".." -> if (stack.isNotEmpty()) stack.removeAt(stack.lastIndex)
                else -> stack += seg
            }
        }
        return "$scheme://$authority/" + stack.joinToString("/") + suffix
    }

    /**
     * HLS 明确提示：当前版本只识别不下载，绝不假装能下。
     * 接线点：添加任务/探测到 .m3u8 或 mpegurl 时把这句给用户看。
     */
    fun hlsNotice(playlist: HlsPlaylist? = null): String {
        val head = playlist?.summary()?.plus("。") ?: "这是 HLS（m3u8）流媒体清单。"
        val extra = when {
            playlist?.encrypted == true -> "而且分片是加密的，下下来也播不了。"
            playlist?.isLive == true -> "而且是直播流，没有固定结尾。"
            else -> ""
        }
        return head + extra +
            "当前版本不能直接下载 HLS 分片合并成视频（清单本身只有几 KB，下下来不是视频）。" +
            "要存这个视频，找站点提供的直链/MP4 下载，或用专门的流媒体下载工具。"
    }

    // ============================================================ E3 APK 验真

    data class ApkInfo(
        val fileName: String,
        val sizeBytes: Long,
        /** getPackageArchiveInfo 读到的包名；读不到为 null（多半不是真 APK/已损坏）。 */
        val packageName: String?,
        val versionName: String?,
        val versionCode: Long?,
        val minSdk: Int? = null,
        val targetSdk: Int? = null,
        val label: String? = null,
        /** 文件本身的 SHA-256（小写 hex），没算为 null。 */
        val sha256: String? = null,
        /** 签名证书 SHA-256 摘要（小写 hex），没读到为 null。 */
        val signerSha256: String? = null,
    )

    fun isApkFileName(name: String): Boolean =
        name.substringAfterLast('/').substringAfterLast('\\')
            .endsWith(".apk", ignoreCase = true)

    data class ApkNameGuess(val baseName: String, val versionGuess: String?)

    /**
     * 从文件名猜应用名与版本号（只作展示参考，真包名/版本以包内信息为准）：
     * `BlankDown-v0.2.19-beta.apk` → (BlankDown, 0.2.19)；`app_1.2.3.apk` → (app, 1.2.3)。
     */
    fun parseApkFileName(name: String): ApkNameGuess {
        val file = name.substringAfterLast('/').substringAfterLast('\\')
        val stem = file.removeSuffix(".apk").removeSuffix(".APK")
        val m = Regex("""^(.*?)[-_ ]v?(\d+(?:\.\d+){1,3})(?:[-_ ].*)?$""")
            .matchEntire(stem)
        return if (m != null && m.groupValues[1].isNotBlank()) {
            ApkNameGuess(m.groupValues[1].trim('-', '_', ' '), m.groupValues[2])
        } else {
            ApkNameGuess(stem, null)
        }
    }

    /** 摘要规范化：去冒号/空格转小写，方便和发布页给的指纹比。 */
    fun normalizeDigest(s: String?): String? =
        s?.replace(":", "")?.replace(" ", "")?.trim()?.lowercase()
            ?.takeIf { it.isNotEmpty() && it.all { c -> c in '0'..'9' || c in 'a'..'f' } }

    fun shortDigest(s: String?): String {
        val n = normalizeDigest(s) ?: return "未读到"
        return if (n.length <= 16) n else n.take(8) + "…" + n.takeLast(8)
    }

    /** 版本名数值比较：1.10 > 1.9；非数字段按 0；返回负/0/正。 */
    fun compareVersionNames(a: String, b: String): Int {
        fun parts(v: String) = v.removePrefix("v").removePrefix("V")
            .substringBefore('-').substringBefore('+').split('.')
            .map { seg -> seg.takeWhile { it.isDigit() }.toIntOrNull() ?: 0 }
        val pa = parts(a)
        val pb = parts(b)
        for (i in 0 until maxOf(pa.size, pb.size)) {
            val x = pa.getOrElse(i) { 0 }
            val y = pb.getOrElse(i) { 0 }
            if (x != y) return x.compareTo(y)
        }
        return 0
    }

    enum class ApkVerdict { OK, WARN, BAD }

    data class ApkCheck(val verdict: ApkVerdict, val messages: List<String>)

    /**
     * APK 验真判定（纯逻辑）：包名读不到=坏包；期望包名/哈希/签名对不上=危险；
     * 版本不比已装新、签名没读到=提醒。期望值为空的项不查，不编造结论。
     */
    fun apkCheck(
        info: ApkInfo,
        expectedPackage: String? = null,
        expectedSha256: String? = null,
        installedVersionCode: Long? = null,
        installedSignerSha256: String? = null,
    ): ApkCheck {
        val msgs = mutableListOf<String>()
        var verdict = ApkVerdict.OK
        fun bad(m: String) { msgs += m; verdict = ApkVerdict.BAD }
        fun warn(m: String) {
            msgs += m
            if (verdict == ApkVerdict.OK) verdict = ApkVerdict.WARN
        }
        if (info.packageName.isNullOrBlank()) {
            bad("读不到包名：这多半不是真 APK，或文件已损坏/没下完整，别安装")
            return ApkCheck(verdict, msgs)
        }
        if (info.sizeBytes <= 0) bad("文件大小为 0，没下到东西")
        if (!expectedPackage.isNullOrBlank() && info.packageName != expectedPackage) {
            bad("包名对不上：包里是 ${info.packageName}，期望 $expectedPackage，可能是冒名包")
        }
        val expSha = normalizeDigest(expectedSha256)
        if (expSha != null) {
            val actual = normalizeDigest(info.sha256)
            when {
                actual == null -> warn("没算文件哈希，期望校验和没法比对")
                actual != expSha -> bad("文件 SHA-256 和发布页给的不一致，文件被改过或下坏了，别安装")
                else -> msgs += "文件 SHA-256 与期望一致"
            }
        }
        val instSigner = normalizeDigest(installedSignerSha256)
        val signer = normalizeDigest(info.signerSha256)
        when {
            signer == null -> warn("没读到签名摘要，无法确认是不是原作者签的")
            instSigner != null && signer != instSigner ->
                bad("签名和已装版本不一致：要么换了作者/渠道，要么是冒名包，覆盖安装会被系统拒绝")
            instSigner != null -> msgs += "签名与已装版本一致"
        }
        if (installedVersionCode != null && info.versionCode != null) {
            when {
                info.versionCode < installedVersionCode ->
                    warn("版本比已装的旧（${info.versionCode} < $installedVersionCode），装上去是降级，系统多半拒绝")
                info.versionCode == installedVersionCode ->
                    warn("版本和已装的一样（versionCode ${info.versionCode}），重装没意义")
                else -> msgs += "版本比已装的新（${info.versionCode} > $installedVersionCode）"
            }
        }
        if (msgs.isEmpty()) msgs += "包名/版本/签名都读到了，没发现明显问题（来源是否可信仍要自己判断）"
        return ApkCheck(verdict, msgs)
    }

    /** 验真卡文案行（ToolsUi 直接逐行展示；sizeText 由界面用 fmtSize 传入）。 */
    fun apkCardLines(info: ApkInfo, sizeText: String): List<String> {
        val guess = parseApkFileName(info.fileName)
        val lines = mutableListOf<String>()
        lines += "文件：${info.fileName}（$sizeText）"
        if (guess.versionGuess != null && info.versionName != null &&
            compareVersionNames(guess.versionGuess, info.versionName) != 0
        ) {
            lines += "注意：文件名写的版本 ${guess.versionGuess} 和包内版本 ${info.versionName} 对不上"
        }
        lines += "包名：${info.packageName ?: "读不到"}"
        info.label?.takeIf { it.isNotBlank() }?.let { lines += "应用名：$it" }
        lines += "版本：${info.versionName ?: "未知"}" +
            (info.versionCode?.let { "（versionCode $it）" } ?: "")
        if (info.minSdk != null || info.targetSdk != null) {
            lines += "系统要求：最低 API ${info.minSdk ?: "?"} / 目标 API ${info.targetSdk ?: "?"}"
        }
        lines += "文件 SHA-256：${shortDigest(info.sha256)}"
        lines += "签名摘要：${shortDigest(info.signerSha256)}"
        return lines
    }

    /** 字节数组 SHA-256 小写 hex（签名证书字节用；文件流式哈希在 ToolsUi）。 */
    fun sha256Hex(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(bytes)
            .joinToString("") { "%02x".format(it) }

    // ============================================================ E5 webhook

    /**
     * webhook 完成通知 payload（JSON 字符串，纯构造不发送）。
     *
     * 脱敏口径与远程日志一致：链接只留域名（[hostOf]），不带完整链接/路径/参数/
     * 文件名/账号。文件名默认不带；用户在设置里明确勾了才带（[includeFileName]），
     * 且仍截断。事件名固定 `download_completed` / `download_failed`。
     *
     * 接线点（不在本文件，需设置入口与任务完成回调配合）：
     * 1. 设置页加 webhook 地址输入框+开关，地址存 UiPrefs（只存本机，不进远程日志）；
     * 2. DownloadService 任务转 done/error 时，若开关开且地址合法，
     *    在 IO 线程 POST 本 payload（Content-Type: application/json，超时 10s，不重试轰炸）；
     * 3. 发送失败只记本地日志，不影响下载；地址校验用 [webhookUrlError]。
     */
    fun webhookPayload(
        event: String,
        taskUrl: String,
        sizeBytes: Long,
        elapsedSec: Long,
        success: Boolean,
        fileName: String? = null,
        includeFileName: Boolean = false,
        finishedAtMillis: Long = 0L,
    ): String {
        val fields = linkedMapOf<String, String>()
        fields["event"] = jsonString(event)
        fields["success"] = success.toString()
        fields["host"] = jsonString(hostOf(taskUrl))
        fields["size_bytes"] = sizeBytes.coerceAtLeast(0).toString()
        fields["elapsed_sec"] = elapsedSec.coerceAtLeast(0).toString()
        if (finishedAtMillis > 0) fields["finished_at"] = finishedAtMillis.toString()
        if (includeFileName && !fileName.isNullOrBlank()) {
            fields["file_name"] = jsonString(fileName.take(120))
        }
        fields["app"] = jsonString("BlankDown")
        return fields.entries.joinToString(",", "{", "}") { (k, v) -> "\"$k\":$v" }
    }

    /** 链接只留域名（与 RemoteLogLogic.hostOf 同口径的独立实现，避免纯逻辑反向依赖）。 */
    fun hostOf(url: String): String {
        if (url.startsWith("magnet:", ignoreCase = true)) return "magnet"
        val m = Regex("""^[A-Za-z][A-Za-z0-9+.-]*://(?:[^/@?#]*@)?([^/:?#]+)""")
            .find(url.trim()) ?: return "unknown"
        val host = m.groupValues[1].lowercase()
        if (host.isBlank()) return "unknown"
        val labels = host.split('.')
        if (labels.size <= 2) return host
        return labels.mapIndexed { i, label ->
            if (i < labels.size - 2 && label.length > 20 &&
                label.any { it.isDigit() } && label.any { it.isLetter() }
            ) "*" else label
        }.joinToString(".")
    }

    /** webhook 地址校验：只许 http/https、必须有主机名；返回错误文案，合法返回 null。 */
    fun webhookUrlError(url: String): String? {
        val u = url.trim()
        if (u.isEmpty()) return "地址为空"
        if (!u.startsWith("http://", true) && !u.startsWith("https://", true)) {
            return "只支持 http/https 地址"
        }
        if (hostOf(u) == "unknown") return "地址里没有主机名"
        if (u.any { it == ' ' || it == '\n' || it == '\r' }) return "地址里有空格/换行"
        return null
    }

    fun jsonString(s: String): String = buildString {
        append('"')
        for (c in s) {
            when (c) {
                '"' -> append("\\\"")
                '\\' -> append("\\\\")
                '\n' -> append("\\n")
                '\r' -> append("\\r")
                '\t' -> append("\\t")
                else -> if (c.code < 0x20) append("\\u%04x".format(c.code)) else append(c)
            }
        }
        append('"')
    }
}
