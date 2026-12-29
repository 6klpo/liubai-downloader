package com.liubai.downloader

import java.net.URLEncoder
import java.security.MessageDigest

/**
 * 把本地 .torrent 文件转成磁力链接并保留种子自带信息：
 * announce / announce-list 的 tracker、url-list 的 webseed、info.private 私有标记
 * 都解析出来，tracker/webseed 既拼进 magnet 的 tr=/ws=，也由 CoreApi.addTorrent
 * 作为独立字段传给核心，不再转磁力就丢。
 * 解析带深度与大小上限，畸形/深嵌套 bencode 直接判失败，不爆栈。
 */
object TorrentMagnet {

    /** .torrent 文件大小上限（种子文件正常几十 KB~几 MB，超了多半不是种子）。 */
    const val MAX_TORRENT_BYTES = 16 * 1024 * 1024

    data class TorrentInfo(
        val magnet: String,
        val name: String?,
        val trackers: List<String>,
        val webseeds: List<String>,
        val isPrivate: Boolean,
    )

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
            val magnet = buildString {
                append("magnet:?xt=urn:btih:").append(hash)
                if (!top.name.isNullOrEmpty()) {
                    append("&dn=").append(URLEncoder.encode(top.name, "UTF-8"))
                }
                for (tr in trackers) append("&tr=").append(URLEncoder.encode(tr, "UTF-8"))
                for (ws in webseeds) append("&ws=").append(URLEncoder.encode(ws, "UTF-8"))
            }
            TorrentInfo(magnet, top.name, trackers, webseeds, top.isPrivate)
        } catch (e: Exception) {
            null
        }
    }

    /** 兼容旧调用：只要磁力链接（已含 tr=/ws=）。 */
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
