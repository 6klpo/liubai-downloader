package com.liubai.downloader

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

/**
 * 分段进度格子（v0.2.10）：一段一格、格间留缝，数得清到底分了多少段。
 * 旧画法按字节位置连续涂色，段与段糊在一起只能看数字猜。
 * - 每格等宽（按段数分，不按字节），格子数 = 段数，数字对得上；
 * - 三色：已完成（浅蓝实心）/ 下载中（深蓝，按该段完成比例填充）/ 未开始（灰底描边）；
 *   暂停中的半截段按「下载中」色显示填充比例，不另设颜色；
 * - 段数超过 [MAX_CELLS] 时相邻段合并成一格（每格代表约 n 段），保留刻度感，
 *   合并格状态：全完成=已完成，有活跃/半截=下载中，全未开始=未开始。
 */
object SegmentCellsLogic {
    const val MAX_CELLS = 48

    enum class CellState { DONE, ACTIVE, PENDING }

    data class Cell(val state: CellState, val fraction: Float, val segmentCount: Int)

    data class Summary(val total: Int, val done: Int, val active: Int, val pending: Int)

    fun summarize(segments: List<CoreApi.Segment>): Summary {
        var done = 0
        var active = 0
        var pending = 0
        for (seg in segments) {
            when (stateOf(seg)) {
                CellState.DONE -> done++
                CellState.ACTIVE -> active++
                CellState.PENDING -> pending++
            }
        }
        return Summary(segments.size, done, active, pending)
    }

    fun stateOf(seg: CoreApi.Segment): CellState {
        val len = (seg.end - seg.start).coerceAtLeast(0)
        return when {
            len > 0 && seg.done >= len -> CellState.DONE
            seg.active || seg.done > 0 -> CellState.ACTIVE
            else -> CellState.PENDING
        }
    }

    /** 段列表 -> 格子列表（按 start 排序；超上限合并相邻段）。 */
    fun cells(segments: List<CoreApi.Segment>, maxCells: Int = MAX_CELLS): List<Cell> {
        val sorted = segments.sortedBy { it.start }
        if (sorted.isEmpty()) return emptyList()
        val groupSize = (sorted.size + maxCells - 1) / maxCells
        return sorted.chunked(groupSize).map { group ->
            val states = group.map { stateOf(it) }
            val state = when {
                states.all { it == CellState.DONE } -> CellState.DONE
                states.any { it == CellState.ACTIVE } -> CellState.ACTIVE
                states.any { it == CellState.DONE } -> CellState.ACTIVE
                else -> CellState.PENDING
            }
            val totalLen = group.sumOf { (it.end - it.start).coerceAtLeast(0) }
            val doneLen = group.sumOf {
                it.done.coerceIn(0, (it.end - it.start).coerceAtLeast(0))
            }
            val fraction = if (totalLen > 0) {
                (doneLen.toFloat() / totalLen).coerceIn(0f, 1f)
            } else {
                0f
            }
            Cell(state, fraction, group.size)
        }
    }
}

@Composable
fun SegmentCells(
    pal: Pal,
    segments: List<CoreApi.Segment>,
    modifier: Modifier = Modifier,
    height: Dp = 16.dp,
) {
    val cells = SegmentCellsLogic.cells(segments)
    if (cells.isEmpty()) return
    val doneColor = Color(0xFF38BDF8)
    val activeColor = pal.primary
    val pendingColor = pal.chipBg
    Row(
        modifier = modifier.fillMaxWidth().height(height),
        horizontalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        for (cell in cells) {
            Box(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxHeight()
                    .clip(RoundedCornerShape(3.dp))
                    .background(pendingColor)
                    .border(1.dp, pal.line, RoundedCornerShape(3.dp)),
            ) {
                val fill = when (cell.state) {
                    SegmentCellsLogic.CellState.DONE -> 1f
                    SegmentCellsLogic.CellState.ACTIVE -> cell.fraction.coerceAtLeast(0.12f)
                    SegmentCellsLogic.CellState.PENDING -> 0f
                }
                if (fill > 0f) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth(fill)
                            .fillMaxHeight()
                            .background(
                                if (cell.state == SegmentCellsLogic.CellState.DONE) {
                                    doneColor
                                } else {
                                    activeColor
                                },
                            ),
                    )
                }
            }
        }
    }
}
