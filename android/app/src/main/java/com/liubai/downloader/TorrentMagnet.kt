package com.liubai.downloader

import java.security.MessageDigest

/**
 * 本地 .torrent 入口（批A P0-7）：原始字节整份交给核心（torrent_bytes_b64），
 * 绝不转磁力——转磁力会把 private 种子塞进公开会话（DHT+全局 tracker 照常
 * announce，封号风险），且 tr= 里带 passkey 的私有 tracker 会落进任务 url 持久化。
 * 这里只解析名称/私有标记给确认弹窗看，magnet 只保留裸 btih 供核心路由/去重，
 * 不带 tr=/ws=/dn=。tracker/webseed/private 全部由核心从原始字节自己解析。
 * 解析带深度与大小上限，畸形/深嵌套 bencode 直接判失败，不爆栈。
 */
object TorrentMagnet {

    /**
     * .torrent 文件大小上限。原始字节走 base64 进核心请求体，核心请求体上限
     * 10MB，base64 膨胀 4/3，故种子上限压到 7MiB（编码后约 9.3MB 留余量）。
     */
    const val MAX_TORRENT_BYTES = 7 * 1024 * 1024

    data class TorrentInfo(
        /** 裸磁力（只有 btih）：仅供核心路由/去重，不含 tracker/passkey。 */
        val magnet: String,
        val name: String?,
        val trackers: List<String>,
        val webseeds: List<String>,
        val isPrivate: Boolean,
        /** .torrent 原始字节，添加时整份发核心；不落日志、不进备份。 */
        val rawBytes: ByteArray,
    ) {
        // ByteArray 进 data class 默认按引用比，手动按内容比免得状态判断误判
        override fun equals(other: Any?): Boolean =
            other is TorrentInfo && magnet == other.magnet && name == other.name &&
                isPrivate == other.isPrivate && rawBytes.contentEquals(other.rawBytes)
        override fun hashCode(): Int = magnet.hashCode() * 31 + rawBytes.contentHashCode()
    }

    /** 原始字节 base64（核心 torrent_bytes_b64 字段）；纯函数可单测。 */
    fun base64(bytes: ByteArray): String =
        java.util.Base64.getEncoder().encodeToString(bytes)

    /** 解析失败返回 null。 */
    fun parse(bytes: ByteArray): TorrentInfo? {
        if (bytes.isEmpty() || bytes.size > MAX_TORRENT_BYTES) return null
        return try {
            val root = Bencode(bytes)
            val top = root.parseTop() ?: return null
            val infoRange = top.infoRange ?: return null
            // 直接对原文切片算 SHA-1，不把 info 段整份拷贝出来（大种子能有几 MB）
            val digest = MessageDigest.getInstance("SHA-1")
            digest.update(bytes, infoRange.first, infoRange.second - infoRange.first)
            val hash = digest.digest().joinToString("") { "%02x".format(it) }
            val trackers = top.trackers.distinct()
            val webseeds = top.webseeds.distinct()
            // 裸 btih：tr=/ws= 一律不拼（私有 tracker 的 passkey 不能进任务 url）
            val magnet = "magnet:?xt=urn:btih:$hash"
            TorrentInfo(magnet, top.name, trackers, webseeds, top.isPrivate, bytes)
        } catch (e: Exception) {
            null
        }
    }

    /** 兼容旧调用：只要裸磁力（不含 tracker，添加种子请走原始字节）。 */
    fun fromTorrentBytes(bytes: ByteArray): String? = parse(bytes)?.magnet

    private class TopInfo(
        var infoRange: Pair<Int, Int>? = null,
        var name: String? = null,
        var isPrivate: Boolean = false,
        val trackers: MutableList<String> = mutableListOf(),
        val webseeds: MutableList<String> = mutableListOf(),
    )

    /** 最小 bencode 扫描器：定位 info 原文范围，顺带收集 tracker/webseed/名称/私有标记。 */
    private class Bencode(private val b: ByteArray) {
        private var pos = 0

        private fun peek(): Char {
            if (pos >= b.size) throw IllegalArgumentException("unexpected eof")
            return b[pos].toInt().toChar()
        }

        /** 跳过一个值，返回它的 [start, end) 范围；depth 防深嵌套爆栈。 */
        private fun skipValue(depth: Int = 0): Pair<Int, Int> {
            if (depth > 64) throw IllegalArgumentException("bencode too deep")
            val start = pos
            when (peek()) {
                'i' -> {
                    pos++
                    while (peek() != 'e') pos++
                    pos++
                }
                'l' -> {
                    pos++
                    while (peek() != 'e') skipValue(depth + 1)
                    pos++
                }
                'd' -> {
                    pos++
                    while (peek() != 'e') {
                        readString() // 字典键
                        skipValue(depth + 1)
                    }
                    pos++
                }
                else -> {
                    val len = readLength()
                    if (len < 0 || pos + len > b.size) throw IllegalArgumentException("bad string len")
                    pos += len
                }
            }
            return start to pos
        }

        private fun readLength(): Int {
            var len = 0L
            var digits = 0
            while (peek() != ':') {
                val c = peek()
                if (!c.isDigit()) throw IllegalArgumentException("bad length")
                len = len * 10 + (c - '0')
                if (len > b.size) throw IllegalArgumentException("length overflow")
                pos++
                digits++
            }
            if (digits == 0) throw IllegalArgumentException("empty length")
            pos++ // ':'
            return len.toInt()
        }

        private fun readString(): String {
            val len = readLength()
            if (pos + len > b.size) throw IllegalArgumentException("string overrun")
            val s = String(b, pos, len, Charsets.UTF_8)
            pos += len
            return s
        }

        private fun readInt(): Long {
            if (peek() != 'i') throw IllegalArgumentException("not int")
            pos++
            val start = pos
            while (peek() != 'e') pos++
            val v = String(b, start, pos - start, Charsets.UTF_8).toLong()
            pos++
            return v
        }

        /** 收集一个值里所有字符串（announce-list 是嵌套列表，url-list 可能是串或列表）。 */
        private fun collectStrings(depth: Int = 0, out: MutableList<String>) {
            if (depth > 64) throw IllegalArgumentException("bencode too deep")
            when (peek()) {
                'l' -> {
                    pos++
                    while (peek() != 'e') collectStrings(depth + 1, out)
                    pos++
                }
                'i', 'd' -> skipValue(depth)
                else -> out.add(readString())
            }
        }

        fun parseTop(): TopInfo? {
            pos = 0
            if (b.isEmpty() || peek() != 'd') return null
            pos = 1
            val top = TopInfo()
            while (pos < b.size && peek() != 'e') {
                when (val key = readString()) {
                    "info" -> {
                        val range = skipValue()
                        top.infoRange = range
                        parseInfo(range, top)
                    }
                    "announce" -> {
                        val v = readString()
                        if (v.isNotEmpty()) top.trackers.add(v)
                    }
                    "announce-list" -> collectStrings(out = top.trackers)
                    "url-list" -> collectStrings(out = top.webseeds)
                    else -> skipValue()
                }
            }
            if (top.infoRange == null) return null
            // 只保留像样的 tracker/webseed，过滤垃圾串
            top.trackers.retainAll { it.contains("://") }
            top.webseeds.retainAll { it.startsWith("http://") || it.startsWith("https://") }
            return top
        }

        private fun parseInfo(range: Pair<Int, Int>, top: TopInfo) {
            val saved = pos
            pos = range.first
            if (peek() != 'd') {
                pos = saved
                return
            }
            pos++
            while (pos < range.second && peek() != 'e') {
                when (readString()) {
                    "name", "name.utf-8" -> top.name = readString()
                    "private" -> top.isPrivate = readInt() != 0L
                    else -> skipValue()
                }
            }
            pos = saved
        }
    }
}
