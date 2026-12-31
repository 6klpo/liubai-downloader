package com.liubai.downloader

import androidx.compose.foundation.Canvas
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
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

/**
 * 分段进度（v0.2.11 改显示）：一条连续进度条按字节位置涂色，
 * 每段之间画一道明显分隔线看清段界，不再一格一段等宽排格子（太死）。
 * 三色（v0.2.13 用户定）：灰色未下载 / 浅蓝色下载中（已下部分浅蓝实色、未下部分淡蓝底）/ 深蓝色下载完，浅蓝与深蓝拉开差距。
 * 计数文字由调用方用 [SegmentCellsLogic.summarize] 显示，不变。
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
    val sorted = segments.sortedBy { it.start }
    val total = sorted.maxOfOrNull { it.end } ?: 0L
    if (sorted.isEmpty() || total <= 0) return
    // v0.2.13 用户定三色：灰色未下载 / 浅蓝色下载中 / 深蓝色下载完
    val doneColor = Color(0xFF1D4ED8) // 深蓝：下载完
    val activeColor = Color(0xFF38BDF8) // 浅蓝：下载中
    val pendingColor = Color(0xFF9CA3AF).copy(alpha = 0.55f) // 灰：未下载
    val dividerColor = pal.text.copy(alpha = 0.35f)
    // C6 双编码：三色之外给读屏一句计数文字，颜色不是唯一信息通道（三色本身不改）
    val summary = SegmentCellsLogic.summarize(sorted)
    Canvas(
        modifier = modifier
            .semantics {
                contentDescription =
                    "分段进度：共 ${summary.total} 段，完成 ${summary.done} 段，" +
                        "下载中 ${summary.active} 段，未下载 ${summary.pending} 段"
            }
            .fillMaxWidth()
            .height(height)
            .clip(RoundedCornerShape(8.dp))
            .background(pendingColor)
            .border(1.dp, pal.line, RoundedCornerShape(8.dp)),
    ) {
        val w = size.width
        val h = size.height
        for (seg in sorted) {
            val len = (seg.end - seg.start).coerceAtLeast(0)
            if (len <= 0) continue
            val x0 = seg.start.toFloat() / total * w
            val x1 = seg.end.toFloat() / total * w
            val state = SegmentCellsLogic.stateOf(seg)
            when (state) {
                SegmentCellsLogic.CellState.DONE ->
                    drawRect(doneColor, Offset(x0, 0f), Size((x1 - x0).coerceAtLeast(1f), h))
                SegmentCellsLogic.CellState.ACTIVE -> {
                    // 未下部分淡蓝底，已下部分浅蓝实色
                    drawRect(activeColor.copy(alpha = 0.18f), Offset(x0, 0f), Size((x1 - x0).coerceAtLeast(1f), h))
                    val frac = (seg.done.toFloat() / len).coerceIn(0f, 1f)
                    if (frac > 0f) {
                        drawRect(activeColor, Offset(x0, 0f), Size(((x1 - x0) * frac).coerceAtLeast(1f), h))
                    }
                }
                SegmentCellsLogic.CellState.PENDING -> Unit // 灰底已画
            }
        }
        // 段界分隔线：每段起点一道明显竖线（首段除外）
        val dividerWidth = 1.5.dp.toPx()
        for (seg in sorted.drop(1)) {
            val x = seg.start.toFloat() / total * w
            drawLine(
                color = dividerColor,
                start = Offset(x, 0f),
                end = Offset(x, h),
                strokeWidth = dividerWidth,
            )
        }
    }
}
