package com.liubai.downloader

/**
 * 隐私同意门纯逻辑（批2 P0-5）：三态 + 政策版本。
 * 远程日志默认开是用户拍板，本意是「同意后默认开」——未问/暂不开启时
 * 一条都不记录、不入队、不上传；同意后开关默认开，设置里仍可关。
 * 存量用户（旧弹窗只有「知道了」不算同意）补弹一次，可暂不开启，不反复催。
 */
object PrivacyConsent {
    /** 当前政策版本；政策实质变更时 +1，已同意用户才重问。 */
    const val POLICY_VERSION = 1

    /** 隐私联系邮箱：需用户给专用邮箱，不许编。空 = 未提供，政策里只给 GitHub Issue。 */
    const val CONTACT_EMAIL = ""

    enum class State { UNASKED, GRANTED, DECLINED }

    fun parse(raw: String?): State = when (raw) {
        "granted" -> State.GRANTED
        "declined" -> State.DECLINED
        else -> State.UNASKED
    }

    fun serialize(state: State): String = when (state) {
        State.GRANTED -> "granted"
        State.DECLINED -> "declined"
        State.UNASKED -> "unasked"
    }

    /** 是否需要弹同意门：没问过，或已同意的政策版本低于当前版。暂不开启不重弹。 */
    fun shouldPrompt(state: State, agreedPolicyVersion: Int): Boolean = when (state) {
        State.UNASKED -> true
        State.GRANTED -> agreedPolicyVersion < POLICY_VERSION
        State.DECLINED -> false
    }

    /** 远程日志能不能记录/入队/上传：开关开且已同意当前政策，两条缺一不可。 */
    fun remoteLogAllowed(switchOn: Boolean, state: State, agreedPolicyVersion: Int): Boolean =
        switchOn && state == State.GRANTED && agreedPolicyVersion >= POLICY_VERSION

    /** 上传 User-Agent：只带应用名+版本，不带机型（安卓默认 UA 可能带机型）。 */
    fun uploadUserAgent(versionName: String): String =
        "BlankDown/" + versionName.ifBlank { "unknown" }.replace(Regex("[^A-Za-z0-9._-]"), "")

    /**
     * 应用内隐私政策全文（离线可读，关于页入口）。
     * 口径逐句对代码：脱敏已在批1落地（链接只留域名、文件名/账号/令牌抹除）；
     * 保存期限与服务端日志含不含 IP 未在 Cloudflare 控制台核实，写待核实不写死；
     * 联系邮箱未提供前只给 GitHub Issue 并警告别贴链接/日志原文。
     */
    fun policyText(): String = buildString {
        appendLine("BlankDown 隐私政策（版本 $POLICY_VERSION）")
        appendLine()
        appendLine("一、远程日志（默认开，设置里可关）")
        appendLine("为了改进下载，应用会把每次下载的关键事件脱敏后上传到开发者自己的日志通道：")
        appendLine("· 记什么：事件类型（探测/下载中/暂停/完成/失败）、链接的域名（只记域名）、")
        appendLine("  文件总大小、已下大小、速度、分段/连接数、失败原因（脱敏后）、应用版本、")
        appendLine("  安卓版本与 SDK 号、手机品牌（不记具体机型）。")
        appendLine("· 不记什么：完整链接和参数、文件名、磁力哈希、账号密码、代理密码、")
        appendLine("  Cookie/请求头、手机号、设备唯一标识。错误文本里的链接、文件名、令牌会先抹除再上传。")
        appendLine("· 什么时候传：攒批上传，断网留在本机队列联网补传；关掉开关或撤回同意立刻")
        appendLine("  停止记录、停发还没发出的批次并删本地队列（已经发出的那一批无法追回）。")
        appendLine("· 保存多久：服务端按批保存并自动过期（设计为 30 天，实际期限待核实）；")
        appendLine("  上传通道的平台访问日志是否含 IP 待核实，本政策不承诺「不收集 IP」。")
        appendLine("· 首次启动会先问你：同意开启才开始记录；暂不开启照常下载，不影响任何下载功能。")
        appendLine()
        appendLine("二、剪贴板")
        appendLine("剪贴板识别开着时，应用在前台会看剪贴板里像下载链接的内容并提示添加；")
        appendLine("不是链接的内容不看、不上报。识别到的链接只在本机判断，点下载才建任务。")
        appendLine("静默下载（默认关）开着时识别到链接直接开始下。剪贴板识别和静默下载都能在设置里关。")
        appendLine()
        appendLine("三、权限逐项")
        appendLine("· 通知：显示下载进度和完成/失败提醒。拒绝也能下载，只是通知栏看不到进度。")
        appendLine("· 安装未知应用：只在你点打开/自动安装 APK 时拉起系统安装器，不静默安装。")
        appendLine("· 电池优化豁免/精确闹钟：锁屏保活和定时下载准时开始用，不申请不影响手动下载。")
        appendLine("· 存储：下载文件写到 Download/LiubaiDownloads（或你选的目录），不扫你的其他文件。")
        appendLine()
        appendLine("四、种子/磁力下载的固有暴露")
        appendLine("用种子/磁力下载时，你的 IP 会被同一资源的做种/下载者以及 Tracker 看到，")
        appendLine("这是 BitTorrent 协议本身的工作方式，任何种子下载器都一样。")
        appendLine("私有种子请注意：不要把带通行证（passkey）的磁力/种子分享给别人。")
        appendLine()
        appendLine("五、备份与分享")
        appendLine("导出备份会包含全部下载链接和设置；签名令牌、私有 Tracker 通行证和代理密码")
        appendLine("在导出时已剥除/脱敏，恢复后这类任务可能需要重新添加链接、代理密码需重填。")
        appendLine("分享/复制链接前应用会检查链接是否带通行证并提醒；分享内容只含文件名（可关）和链接，")
        appendLine("不含备注、标签、路径、Cookie。")
        appendLine()
        appendLine("六、联系")
        if (CONTACT_EMAIL.isEmpty()) {
            appendLine("隐私问题先到项目 GitHub 提 Issue：https://github.com/6klpo/liubai-downloader/issues")
            appendLine("注意：Issue 是公开的，不要贴完整下载链接、磁力、账号密码或日志原文，")
            appendLine("链接只写域名，截图先打码。专用隐私邮箱待补充，上架应用市场前必须补上。")
        } else {
            appendLine("隐私问题联系：$CONTACT_EMAIL")
        }
    }
}
