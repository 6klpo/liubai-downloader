package com.liubai.downloader

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** v0.2.19 C2/C3/C6：ETA 平滑不往回跳、全选只选可见、状态双编码标签。 */
class TaskUiLogicTest2 {

    // ---- C2 ETA ----
    @Test
    fun etaFirstSampleShownAsIs() {
        val s = TaskUiLogic.EtaSmoother()
        assertEquals(100L, s.update(100, 0))
    }

    @Test
    fun etaSingleSpikeDoesNotJumpBack() {
        val s = TaskUiLogic.EtaSmoother()
        assertEquals(100L, s.update(100, 0))
        // 速度瞬时掉坑原始 ETA 冲到 300：显示只按自然倒数走，不往回跳
        assertEquals(99L, s.update(300, 1_000))
        // 下一秒恢复正常，显示继续平滑下降，不留尖峰尾巴
        val after = s.update(98, 2_000)
        assertTrue("尖峰后应回到 ~98-99，实际 $after", after in 97..99)
    }

    @Test
    fun etaSustainedSlowdownRisesGradually() {
        val s = TaskUiLogic.EtaSmoother()
        s.update(100, 0)
        assertEquals(99L, s.update(300, 1_000)) // 未确认，先不回升
        assertEquals(98L, s.update(300, 2_000))
        val confirmed = s.update(300, 3_000) // 连续 3 个样本确认变慢
        // 允许回升但限步长：最多 prev+10%，绝不一步跳到 300
        assertTrue("确认变慢后应小步回升，实际 $confirmed", confirmed in 99..108)
        val next = s.update(300, 4_000)
        assertTrue("回升应渐进，实际 $next", next > confirmed && next <= 120)
    }

    @Test
    fun etaSpeedSurgeFallsGradually() {
        val s = TaskUiLogic.EtaSmoother()
        s.update(100, 0)
        val shown = s.update(10, 1_000)
        // EWMA：不一秒从 100 跳到 10
        assertTrue("加速应渐降，实际 $shown", shown in 60..85)
    }

    @Test
    fun etaInactiveOrUnknownResets() {
        val s = TaskUiLogic.EtaSmoother()
        s.update(100, 0)
        assertEquals(0L, s.update(100, 1_000, active = false))
        // 重置后首个样本重新直显，不带旧值
        assertEquals(50L, s.update(50, 2_000))
        assertEquals(0L, s.update(0, 3_000))
        assertEquals(30L, s.update(30, 4_000))
    }

    @Test
    fun etaSameSampleRepeatedDoesNotResmooth() {
        val s = TaskUiLogic.EtaSmoother()
        s.update(100, 0)
        val once = s.update(10, 1_000)
        assertEquals(once, s.update(10, 1_000)) // 重组重复调用不重复混合
    }

    @Test
    fun ewmaSpeedAndEtaFromRemaining() {
        assertEquals(1000.0, TaskUiLogic.ewmaSpeed(0.0, 1000.0), 0.001)
        // alpha 0.3：尖峰 10000 只把 1000 拉到 3700
        assertEquals(3700.0, TaskUiLogic.ewmaSpeed(1000.0, 10_000.0), 0.001)
        assertEquals(10L, TaskUiLogic.etaFromRemaining(10_000, 1000.0))
        assertEquals(0L, TaskUiLogic.etaFromRemaining(0, 1000.0))
        assertEquals(0L, TaskUiLogic.etaFromRemaining(10_000, 0.0))
    }

    // ---- C3 全选只选可见 ----
    @Test
    fun selectAllOnlyVisible() {
        val visible = listOf(1L, 2L, 3L)
        assertEquals(setOf(1L, 2L, 3L), TaskUiLogic.selectVisibleOnly(visible))
        // 之前在别的页签选了隐藏项 99，全选当前页后不带进来
        assertEquals(
            setOf(1L, 2L, 3L),
            TaskUiLogic.toggleSelectVisible(setOf(99L, 1L), visible),
        )
    }

    @Test
    fun toggleOffOnlyDeselectsVisible() {
        val visible = listOf(1L, 2L, 3L)
        assertTrue(TaskUiLogic.allVisibleSelected(setOf(1L, 2L, 3L, 99L), visible))
        // 取消全选只摘可见项，隐藏项既有选择保留
        assertEquals(
            setOf(99L),
            TaskUiLogic.toggleSelectVisible(setOf(1L, 2L, 3L, 99L), visible),
        )
        assertFalse(TaskUiLogic.allVisibleSelected(setOf(1L, 2L), visible))
        assertFalse(TaskUiLogic.allVisibleSelected(emptySet(), emptyList()))
        assertEquals(emptySet<Long>(), TaskUiLogic.toggleSelectVisible(emptySet(), emptyList()))
    }

    // ---- C6 状态双编码 ----
    @Test
    fun everyStateHasTextLabel() {
        val cases = mapOf(
            ("downloading" to false) to "下载中",
            ("probing" to false) to "准备中",
            ("queued" to false) to "等待中",
            ("paused" to false) to "已暂停",
            ("done" to false) to "已完成",
            ("error" to false) to "失败",
            ("done" to true) to "做种中",
            ("scheduled" to false) to "定时等待",
        )
        for ((input, label) in cases) {
            assertEquals(label, TaskUiLogic.statusLabel(input.first, input.second))
        }
        // 未知状态也有文字，不留只有颜色的空白
        assertEquals("未知状态", TaskUiLogic.statusLabel("weird", false))
        // 标签互不相同：颜色分不清时文字能分清
        val labels = TaskUiLogic.StatusKind.entries.map { TaskUiLogic.statusLabel(it) }
        assertEquals(labels.size, labels.toSet().size)
    }

    @Test
    fun statusShapesDifferByGroup() {
        assertEquals(
            "circle",
            TaskUiLogic.statusShape(TaskUiLogic.StatusKind.DOWNLOADING),
        )
        assertEquals(
            "square",
            TaskUiLogic.statusShape(TaskUiLogic.StatusKind.PAUSED),
        )
        assertEquals(
            "diamond",
            TaskUiLogic.statusShape(TaskUiLogic.StatusKind.ERROR),
        )
        // 进行中/暂停/失败三组形状两两不同
        val shapes = listOf(
            TaskUiLogic.StatusKind.DOWNLOADING,
            TaskUiLogic.StatusKind.PAUSED,
            TaskUiLogic.StatusKind.ERROR,
        ).map { TaskUiLogic.statusShape(it) }
        assertEquals(3, shapes.toSet().size)
    }
}
