package com.liubai.downloader

/**
 * 剪贴板识别的纯决策逻辑（不碰安卓 API，可单测）。
 *
 * v0.2.10 修真机「复制新链接切回没反应」：旧实现把不在监视扩展名内的链接
 * （如测试文件 10Mb.dat，默认预置里没有 dat）在安卓层静默丢弃，用户分不清
 * 是没识别还是被过滤。现在每种结果都有明确去向：
 * - REPORT：上报核心，走原有「检测到下载链接」提示；
 * - ALREADY_USED：任务列表里已有这个链接，轻提示「已经下过了」；
 * - EXT_BLOCKED：类型不在监视范围，轻提示并给「仍然下载」；
 * - IGNORED_BEFORE：以前点过忽略，轻提示（重新复制说明可能改主意了）；
 * - SELF_COPIED / DUPLICATE / NOT_LINK：静默（自己刚复制的、同一内容重复读到、不是链接）。
 */
object ClipboardLogic {

    enum class Decision { REPORT, ALREADY_USED, EXT_BLOCKED, IGNORED_BEFORE, SELF_COPIED, DUPLICATE, NOT_LINK }

    /** 链接的扩展名（小写，不带点）；磁力/无扩展名返回空串。 */
    fun extensionOf(link: String): String {
        if (link.startsWith("magnet:", ignoreCase = true)) return ""
        val path = link.substringBefore('?').substringBefore('#')
        val lastSegment = path.substringAfterLast('/')
        if (!lastSegment.contains('.')) return ""
        return lastSegment.substringAfterLast('.').lowercase()
    }

    /**
     * 扩展名是否在监视范围（与核心 clipboard_link_allowed 同口径）：
     * 磁力永远放行；exts 为空时看 set 标记——手动设为空 = 全部提示，
     * 还没设过且核心预置没下发 = 先不乱弹（但调用方要给轻提示，不能静默）。
     */
    fun extAllowed(link: String, exts: List<String>, extsSet: Boolean): Boolean =
        extAllowedClean(link, cleanExts(exts), extsSet)

    /** 扩展名表清洗（去点/小写/去空）成集合；批量判断时只清洗一次，别每条链接重洗一遍。 */
    fun cleanExts(exts: List<String>): Set<String> =
        exts.map { it.trim().trimStart('.').lowercase() }.filter { it.isNotEmpty() }.toSet()

    fun extAllowedClean(link: String, cleanExts: Set<String>, extsSet: Boolean): Boolean {
        if (link.startsWith("magnet:", ignoreCase = true)) return true
        if (cleanExts.isEmpty()) return extsSet
        val ext = extensionOf(link)
        return ext.isNotEmpty() && ext in cleanExts
    }

    /**
     * 多链接批量过滤（v0.2.12 修审查问题）：与单链接同口径——
     * 自己复制/忽略过/扩展名不在监视范围/已经下过的都剔掉，去重保序。
     * 去重与「已经下过」都按 ImportPreviewLogic.dedupeKey 判（B8 对齐核心）：
     * 同一磁力的 base32/hex 两种写法、host 大小写/尾点/默认端口差异
     * 不许当成两条新链接重复弹。
     */
    fun filterBatch(
        links: List<String>,
        exts: List<String>,
        extsSet: Boolean,
        knownTaskUrls: Set<String>,
        isSelfCopied: (String) -> Boolean,
        isIgnored: (String) -> Boolean,
    ): List<String> {
        val clean = cleanExts(exts)
        val knownKeys = knownTaskUrls.map { ImportPreviewLogic.dedupeKey(it) }.toSet()
        return links.distinctBy { ImportPreviewLogic.dedupeKey(it) }.filter {
            !isSelfCopied(it) && !isIgnored(it) &&
                ImportPreviewLogic.dedupeKey(it) !in knownKeys &&
                extAllowedClean(it, clean, extsSet)
        }
    }

    /**
     * 一次剪贴板读到的链接该怎么处理。
     * @param link 提取出的链接，null = 剪贴板里没有链接
     * @param lastHandledLink 上一次已处理（上报/提示过）的链接；剪贴板内容没变时重复读到不重复弹。
     *        剪贴板换过别的内容再复制回来，调用方应先把 lastHandledLink 清空再调这里。
     * @param knownTaskUrls 现有任务的链接集合（判断「已经下过了」）
     */
    fun decide(
        link: String?,
        lastHandledLink: String,
        selfCopied: Boolean,
        ignored: Boolean,
        extAllowed: Boolean,
        knownTaskUrls: Set<String>,
    ): Decision {
        if (link.isNullOrEmpty()) return Decision.NOT_LINK
        if (link == lastHandledLink) return Decision.DUPLICATE
        if (selfCopied) return Decision.SELF_COPIED
        // v0.2.13 同一链接只识别一次：提示过/忽略过的直接静默，
        // 且忽略判断排在「已经下过了」前面——旧顺序导致点完「知道了」
        // 下次读到同一链接还反复弹「已经下过了」（真机反馈）。
        if (ignored) return Decision.DUPLICATE
        // 「已经下过」按去重键判：任务里存的是 hex 磁力、剪贴板复制的是
        // base32 写法（或 host 大小写/默认端口不同）也算同一条，不重复弹。
        if (link in knownTaskUrls ||
            ImportPreviewLogic.dedupeKey(link) in
            knownTaskUrls.map { ImportPreviewLogic.dedupeKey(it) }.toSet()
        ) return Decision.ALREADY_USED
        if (!extAllowed) return Decision.EXT_BLOCKED
        return Decision.REPORT
    }
}
