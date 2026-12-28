package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** 分段格子单测：一段一格数得清、三色计数对得上、段多合并保留刻度。 */
class SegmentCellsLogicTest {

    private fun seg(start: Long, len: Long, done: Long, active: Boolean) =
        CoreApi.Segment(start, start + len, done, active)

    @Test
    fun oneCellPerSegment() {
        val segments = (0 until 8).map { i ->
            seg(i * 100L, 100, done = if (i < 3) 100 else 0, active = i == 3)
        }
        val cells = SegmentCellsLogic.cells(segments)
        assertEquals(8, cells.size)
        val summary = SegmentCellsLogic.summarize(segments)
        assertEquals(8, summary.total)
        assertEquals(3, summary.done)
        assertEquals(1, summary.active) // 活跃段 done=0 也算下载中
        assertEquals(4, summary.pending)
    }

    @Test
    fun partialPausedCountsAsActive() {
        val segments = listOf(seg(0, 100, 40, active = false))
        assertEquals(
            SegmentCellsLogic.CellState.ACTIVE,
            SegmentCellsLogic.stateOf(segments[0]),
        )
        assertEquals(0.4f, SegmentCellsLogic.cells(segments)[0].fraction, 0.001f)
    }

    @Test
    fun manySegmentsMerge() {
        val segments = (0 until 200).map { i ->
            seg(i * 100L, 100, done = if (i < 100) 100 else 0, active = false)
        }
        val cells = SegmentCellsLogic.cells(segments)
        assertTrue(cells.size <= SegmentCellsLogic.MAX_CELLS)
        assertEquals(200, cells.sumOf { it.segmentCount })
        // 前半全完成、后半未开始，合并后状态仍分得清
        assertEquals(SegmentCellsLogic.CellState.DONE, cells.first().state)
        assertEquals(SegmentCellsLogic.CellState.PENDING, cells.last().state)
    }

    @Test
    fun emptySegmentsNoCells() {
        assertEquals(0, SegmentCellsLogic.cells(emptyList()).size)
        assertEquals(0, SegmentCellsLogic.summarize(emptyList()).total)
    }
}
