package com.liubai.downloader

/**
 * 上午功课（2026-12-29）四件改进的纯判定逻辑，不依赖安卓 API，单测直接覆盖：
 * 自动打开决策、待自动打开有效期、通知被系统关的判定、划掉任务后要不要拉回服务。
 * 真正的系统调用（通知渠道、闹钟、打开文件）在 DownloadService / SettingsUi 里。
 */

/** 自动打开决策：下完那一刻按开关/文件/前台状态分四路。 */
enum class AutoOpenDecision {
    /** 前台且条件齐：立刻打开/拉安装器。 */
    OPEN_NOW,

    /** 条件齐但不在前台（下拉通知栏、权限框、切界面一瞬）：记待自动打开，
     *  1 分钟内回前台补跳；后台期间只靠完成通知的动作按钮，不硬拉界面。 */
    PENDING,

    /** 对应开关没开：不跳（记日志写清原因，免得和「没触发」混淆）。 */
    SKIP_SWITCH_OFF,

    /** 开关开了但文件不在/是空文件：不跳，记日志。 */
    SKIP_FILE_MISSING,

    /** 给了期望哈希但还没算完（核心异步算）：先不跳，等哈希结果出来再判，
     *  不能赶在校验前把 APK 拉进安装器（哈希门禁 P0-10 真接线）。 */
    SKIP_HASH_PENDING,

    /** 期望哈希对不上：绝不自动打开/安装，记日志并提醒。 */
    SKIP_HASH_MISMATCH,
}

/** 待自动打开有效期：隔太久突然跳界面比不跳更吓人，超时作废。 */
const val PENDING_AUTO_OPEN_WINDOW_MS: Long = 60_000L

fun decideAutoOpen(
    isApk: Boolean,
    autoOpenOnComplete: Boolean,
    autoInstallApk: Boolean,
    fileOk: Boolean,
    isForeground: Boolean,
    hasExpectedHash: Boolean = false,
    hashOk: Boolean? = null,
): AutoOpenDecision {
    val switchOn = if (isApk) autoInstallApk else autoOpenOnComplete
    if (!switchOn) return AutoOpenDecision.SKIP_SWITCH_OFF
    if (!fileOk) return AutoOpenDecision.SKIP_FILE_MISSING
    // 哈希门禁（ToolsLogic.hashGate 同口径）：有期望值时没算完等、对不上拦。
    when (ToolsLogic.hashGate(hasExpectedHash, hashOk, computeFailed = false)) {
        ToolsLogic.HashGate.BLOCK_MISMATCH ->
            return if (hashOk == false) AutoOpenDecision.SKIP_HASH_MISMATCH
            else AutoOpenDecision.SKIP_HASH_PENDING
        ToolsLogic.HashGate.BLOCK_ERROR -> return AutoOpenDecision.SKIP_HASH_MISMATCH
        else -> {}
    }
    return if (isForeground) AutoOpenDecision.OPEN_NOW else AutoOpenDecision.PENDING
}

/** 待自动打开在 expiresAtMillis 之前（含）回前台才补跳，之后作废。 */
fun isPendingAutoOpenValid(nowMillis: Long, expiresAtMillis: Long): Boolean =
    nowMillis <= expiresAtMillis

/** 通知被系统关的原因；null 表示没被关（或渠道还没建、查不到，不误报）。 */
enum class NotificationBlocked {
    /** 应用级通知被关（areNotificationsEnabled 为假）。 */
    APP_DISABLED,

    /** 下载进度渠道重要性被用户改成 NONE，常驻通知进不了通知栏。 */
    CHANNEL_DISABLED,
}

/**
 * 通知自检判定。channelImportance 传渠道重要性（NotificationManager.IMPORTANCE_*，
 * NONE=0）；渠道还没创建时传 null，不算被关——建渠道后再查才有意义。
 * 应用级被关优先报：那种情况下渠道重要性也可能连带显示为 NONE，先修应用级。
 */
fun notificationBlocked(
    appNotificationsEnabled: Boolean,
    channelImportance: Int?,
): NotificationBlocked? = when {
    !appNotificationsEnabled -> NotificationBlocked.APP_DISABLED
    channelImportance != null && channelImportance <= 0 -> NotificationBlocked.CHANNEL_DISABLED
    else -> null
}

/** 从最近任务划掉应用后要不要用闹钟把前台服务拉回来：只有真有活跃任务才拉。 */
fun shouldRestartAfterTaskRemoved(hasActiveTasks: Boolean): Boolean = hasActiveTasks

/**
 * 备份恢复时一条任务该不该重新添加（纯判定，可单测）：
 * - 没下完的（downloading/paused/error/queued/probing/未知状态）照常添加续下；
 * - 已下完的：文件还在就不重复下（旧版无条件重加，卸载重装恢复备份时
 *   已下好的文件会被再下一份/改名多一份）；文件不在了才重新添加，
 *   换手机恢复时文件确实没了、该下回来。
 * - 旧备份没记文件路径（path 为空）：已下完的按「文件还在」处理跳过并计数
 *   告知用户，不冒险重复下；真要重下用户可手动再加。
 */
fun shouldRestoreBackupTask(state: String, path: String?, fileExists: Boolean): Boolean {
    if (state != "done") return true
    if (path.isNullOrEmpty()) return false
    return !fileExists
}
