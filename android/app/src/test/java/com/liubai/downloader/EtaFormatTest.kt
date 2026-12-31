package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * 预计剩余格式化单测（v0.2.20）：真机曾显示「10414016113304小时54分」，
 * 速度趋近 0 时核心 eta 成了天文数字。低速未完成显示「计算中」，
 * 超过 7 天封顶「>7天」，正常值格式不变。
 */
class EtaFormatTest {

    @Test
    fun zeroAndNegativeShowDash() {
        assertEquals("—", fmtEta(0))
        assertEquals("—", fmtEta(-1))
        assertEquals("—", fmtEta(-3600))
        // 已完成时速度为 0 不算「计算中」，仍按 sec 判
        assertEquals("—", fmtEta(0, speedBps = 0.0, finished = true))
    }

    @Test
    fun normalValuesKeepFormat() {
        assertEquals("1秒", fmtEta(1))
        assertEquals("45秒", fmtEta(45))
        assertEquals("1分0秒", fmtEta(60))
        assertEquals("2分5秒", fmtEta(125))
        assertEquals("59分59秒", fmtEta(3599))
        assertEquals("1小时0分", fmtEta(3600))
        assertEquals("1小时1分", fmtEta(3661))
        assertEquals("23小时59分", fmtEta(86399))
        // 速度够快时正常显示，不被低速判定误伤
        assertEquals("1小时0分", fmtEta(3600, speedBps = 1024.0 * 1024))
    }

    @Test
    fun boundarySevenDays() {
        // 604800 = 7 天整：还没超过，原样显示
        assertEquals("167小时59分", fmtEta(604799))
        assertEquals("168小时0分", fmtEta(604800))
        // 超过 7 天封顶
        assertEquals(">7天", fmtEta(604801))
        // 速度够快也封顶：真慢到要下 7 天以上同样不报天文数字
        assertEquals(">7天", fmtEta(604801, speedBps = 1024.0 * 1024))
    }

    @Test
    fun hugeValuesCappedNotAstronomical() {
        // 真机 bug 量级：10414016113304 小时换算成秒（Long 乘法不溢出：约 3.75e16 < 9.22e18）
        assertEquals(">7天", fmtEta(10414016113304L * 3600L))
        assertEquals(">7天", fmtEta(Long.MAX_VALUE))
    }

    @Test
    fun lowSpeedUnfinishedShowsCalculating() {
        assertEquals("计算中", fmtEta(3600, speedBps = 0.0))
        assertEquals("计算中", fmtEta(3600, speedBps = 512.0))
        assertEquals("计算中", fmtEta(3600, speedBps = 1023.9))
        // 核心 eta 为 0 但速度趋零：同样「计算中」，不显示「—」
        assertEquals("计算中", fmtEta(0, speedBps = 0.0))
        // 天文数字 eta + 低速：优先「计算中」
        assertEquals("计算中", fmtEta(10414016113304L * 3600L, speedBps = 1.0))
        // 速度异常值（负数 / NaN）按低速处理
        assertEquals("计算中", fmtEta(3600, speedBps = -1.0))
        assertEquals("计算中", fmtEta(3600, speedBps = Double.NaN))
    }

    @Test
    fun speedThresholdBoundary() {
        // 恰好 1KB/s 不算低速，正常显示
        assertEquals("1小时0分", fmtEta(3600, speedBps = 1024.0))
    }

    @Test
    fun finishedIgnoresLowSpeed() {
        assertEquals("1小时0分", fmtEta(3600, speedBps = 0.0, finished = true))
        // 已完成但 sec 本身超大，仍封顶
        assertEquals(">7天", fmtEta(Long.MAX_VALUE, speedBps = 0.0, finished = true))
    }
}
