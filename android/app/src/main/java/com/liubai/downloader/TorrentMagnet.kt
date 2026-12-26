package com.liubai.downloader

import java.net.URLEncoder
import java.security.MessageDigest

/**
 * 把本地 .torrent 文件转成磁力链接：核心 /api/add 只收 http 直链和磁力，
 * 本地种子文件先在安卓层解析 bencode，取 info 字典原文算 SHA-1 得到 info-hash，
 * 再拼 magnet 链接交给核心（等价于用种子文件添加，peer 靠 DHT/tracker 找）。
 */
object TorrentMagnet {

    /** 解析失败返回 null。 */
    fun fromTorrentBytes(bytes: ByteArray): String? {
        return try {
            val root = Bencode(bytes)
            val (infoStart, infoEnd) = root.findInfoRange() ?: return null
            val infoBytes = bytes.copyOfRange(infoStart, infoEnd)
            val hash = MessageDigest.getInstance("SHA-1").digest(infoBytes)
                .joinToString("") { "%02x".format(it) }
            val name = root.findInfoName(infoStart, infoEnd)
            val dn = if (name.isNullOrEmpty()) "" else "&dn=" + URLEncoder.encode(name, "UTF-8")
            "magnet:?xt=urn:btih:$hash$dn"
        } catch (e: Exception) {
            null
        }
    }

    /** 最小 bencode 扫描器：只定位顶层字典里 info 的原文范围和 info.name。 */
    private class Bencode(private val b: ByteArray) {
        private var pos = 0

        /** 跳过一个值，返回它的 [start, end) 范围。 */
        private fun skipValue(): Pair<Int, Int> {
            val start = pos
            when (b[pos].toInt().toChar()) {
                'i' -> {
                    while (b[pos].toInt().toChar() != 'e') pos++
                    pos++
                }
                'l', 'd' -> {
                    pos++
                    while (b[pos].toInt().toChar() != 'e') skipValue()
                    pos++
                }
                else -> { // 字符串 len:data
                    var len = 0
                    while (b[pos].toInt().toChar() != ':') {
                        len = len * 10 + (b[pos] - '0'.code)
                        pos++
                    }
                    pos++ // ':'
                    pos += len
                }
            }
            return start to pos
        }

        private fun readString(): String {
            var len = 0
            while (b[pos].toInt().toChar() != ':') {
                len = len * 10 + (b[pos] - '0'.code)
                pos++
            }
            pos++
            val s = String(b, pos, len, Charsets.UTF_8)
            pos += len
            return s
        }

        fun findInfoRange(): Pair<Int, Int>? {
            pos = 0
            if (b.isEmpty() || b[0].toInt().toChar() != 'd') return null
            pos = 1
            while (pos < b.size && b[pos].toInt().toChar() != 'e') {
                val key = readString()
                if (key == "info") return skipValue()
                skipValue()
            }
            return null
        }

        fun findInfoName(infoStart: Int, infoEnd: Int): String? {
            pos = infoStart
            if (b[pos].toInt().toChar() != 'd') return null
            pos++
            while (pos < infoEnd && b[pos].toInt().toChar() != 'e') {
                val key = readString()
                if (key == "name") return readString()
                skipValue()
            }
            return null
        }
    }
}
