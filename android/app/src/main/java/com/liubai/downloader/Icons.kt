package com.liubai.downloader

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.PathFillType
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.PathBuilder
import androidx.compose.ui.graphics.vector.path
import androidx.compose.ui.unit.dp

/** 自己画的一套简洁图标（24x24），不引入庞大的图标库。 */
private fun icon(name: String, block: PathBuilder.() -> Unit): ImageVector =
    ImageVector.Builder(name, 24.dp, 24.dp, 24f, 24f).apply {
        path(fill = SolidColor(Color.Black), pathFillType = PathFillType.NonZero, pathBuilder = block)
    }.build()

object BdIcons {
    val Download = icon("download") {
        moveTo(11f, 3f); horizontalLineTo(13f); verticalLineTo(13.17f)
        lineTo(16.59f, 9.58f); lineTo(18f, 11f); lineTo(12f, 17f); lineTo(6f, 11f)
        lineTo(7.41f, 9.58f); lineTo(11f, 13.17f); close()
        moveTo(5f, 19f); horizontalLineTo(19f); verticalLineTo(21f); horizontalLineTo(5f); close()
    }
    val Settings = icon("settings") {
        // 调节滑杆
        moveTo(3f, 6f); horizontalLineTo(13f); verticalLineTo(8f); horizontalLineTo(3f); close()
        moveTo(17f, 6f); horizontalLineTo(21f); verticalLineTo(8f); horizontalLineTo(17f); close()
        moveTo(15f, 4f); horizontalLineTo(17f); verticalLineTo(10f); horizontalLineTo(15f); close()
        moveTo(3f, 11f); horizontalLineTo(7f); verticalLineTo(13f); horizontalLineTo(3f); close()
        moveTo(11f, 11f); horizontalLineTo(21f); verticalLineTo(13f); horizontalLineTo(11f); close()
        moveTo(9f, 9f); horizontalLineTo(11f); verticalLineTo(15f); horizontalLineTo(9f); close()
        moveTo(3f, 16f); horizontalLineTo(15f); verticalLineTo(18f); horizontalLineTo(3f); close()
        moveTo(19f, 16f); horizontalLineTo(21f); verticalLineTo(18f); horizontalLineTo(19f); close()
        moveTo(17f, 14f); horizontalLineTo(19f); verticalLineTo(20f); horizontalLineTo(17f); close()
    }
    val Add = icon("add") {
        moveTo(11f, 5f); horizontalLineTo(13f); verticalLineTo(11f)
        horizontalLineTo(19f); verticalLineTo(13f); horizontalLineTo(13f)
        verticalLineTo(19f); horizontalLineTo(11f); verticalLineTo(13f)
        horizontalLineTo(5f); verticalLineTo(11f); horizontalLineTo(11f); close()
    }
    val Pause = icon("pause") {
        moveTo(7f, 5f); horizontalLineTo(10f); verticalLineTo(19f); horizontalLineTo(7f); close()
        moveTo(14f, 5f); horizontalLineTo(17f); verticalLineTo(19f); horizontalLineTo(14f); close()
    }
    val Play = icon("play") {
        moveTo(8f, 5f); lineTo(19f, 12f); lineTo(8f, 19f); close()
    }
    val Folder = icon("folder") {
        moveTo(3f, 5f); horizontalLineTo(10f); lineTo(12f, 7f); horizontalLineTo(21f)
        verticalLineTo(19f); horizontalLineTo(3f); close()
    }
    val Share = icon("share") {
        moveTo(18f, 16.08f)
        curveTo(17.64f, 16.08f, 17.31f, 16.17f, 17.02f, 16.33f)
        lineTo(8.91f, 11.63f)
        curveTo(8.96f, 11.42f, 9f, 11.21f, 9f, 11f)
        curveTo(9f, 10.79f, 8.96f, 10.58f, 8.91f, 10.37f)
        lineTo(17f, 5.67f)
        curveTo(17.29f, 5.84f, 17.63f, 5.93f, 18f, 5.93f)
        curveTo(19.66f, 5.93f, 21f, 4.59f, 21f, 2.93f)
        curveTo(21f, 1.27f, 19.66f, -0.07f, 18f, -0.07f)
        curveTo(16.34f, -0.07f, 15f, 1.27f, 15f, 2.93f)
        curveTo(15f, 3.14f, 15.04f, 3.35f, 15.09f, 3.56f)
        lineTo(7f, 8.26f)
        curveTo(6.71f, 8.09f, 6.37f, 8f, 6f, 8f)
        curveTo(4.34f, 8f, 3f, 9.34f, 3f, 11f)
        curveTo(3f, 12.66f, 4.34f, 14f, 6f, 14f)
        curveTo(6.37f, 14f, 6.71f, 13.91f, 7f, 13.74f)
        lineTo(15.09f, 18.44f)
        curveTo(15.04f, 18.65f, 15f, 18.86f, 15f, 19.07f)
        curveTo(15f, 20.73f, 16.34f, 22.07f, 18f, 22.07f)
        curveTo(19.66f, 22.07f, 21f, 20.73f, 21f, 19.07f)
        curveTo(21f, 17.41f, 19.66f, 16.08f, 18f, 16.08f)
        close()
    }
    val Delete = icon("delete") {
        moveTo(6f, 19f)
        curveTo(6f, 20.1f, 6.9f, 21f, 8f, 21f)
        horizontalLineTo(16f)
        curveTo(17.1f, 21f, 18f, 20.1f, 18f, 19f)
        verticalLineTo(7f); horizontalLineTo(6f); close()
        moveTo(19f, 4f); horizontalLineTo(15.5f); lineTo(14.5f, 3f)
        horizontalLineTo(9.5f); lineTo(8.5f, 4f); horizontalLineTo(5f)
        verticalLineTo(6f); horizontalLineTo(19f); close()
    }
    val Moon = icon("moon") {
        moveTo(12f, 3f)
        curveTo(7.03f, 3f, 3f, 7.03f, 3f, 12f)
        curveTo(3f, 16.97f, 7.03f, 21f, 12f, 21f)
        curveTo(15.11f, 21f, 17.82f, 19.4f, 19.33f, 17f)
        curveTo(18.36f, 17.64f, 17.2f, 18f, 15.96f, 18f)
        curveTo(12.65f, 18f, 9.96f, 15.31f, 9.96f, 12f)
        curveTo(9.96f, 10.76f, 10.32f, 9.6f, 10.96f, 8.63f)
        curveTo(11.32f, 8.08f, 11.78f, 7.6f, 12.32f, 7.23f)
        curveTo(12.21f, 7.22f, 12.11f, 7.21f, 12f, 7.21f)
        verticalLineTo(3f); close()
    }
    val Sun = icon("sun") {
        moveTo(12f, 7f)
        curveTo(9.24f, 7f, 7f, 9.24f, 7f, 12f)
        curveTo(7f, 14.76f, 9.24f, 17f, 12f, 17f)
        curveTo(14.76f, 17f, 17f, 14.76f, 17f, 12f)
        curveTo(17f, 9.24f, 14.76f, 7f, 12f, 7f)
        close()
        moveTo(11f, 2f); horizontalLineTo(13f); verticalLineTo(5f); horizontalLineTo(11f); close()
        moveTo(11f, 19f); horizontalLineTo(13f); verticalLineTo(22f); horizontalLineTo(11f); close()
        moveTo(2f, 11f); horizontalLineTo(5f); verticalLineTo(13f); horizontalLineTo(2f); close()
        moveTo(19f, 11f); horizontalLineTo(22f); verticalLineTo(13f); horizontalLineTo(19f); close()
        moveTo(4.22f, 5.64f); lineTo(5.64f, 4.22f); lineTo(7.76f, 6.34f); lineTo(6.34f, 7.76f); close()
        moveTo(16.24f, 17.66f); lineTo(17.66f, 16.24f); lineTo(19.78f, 18.36f); lineTo(18.36f, 19.78f); close()
        moveTo(5.64f, 19.78f); lineTo(4.22f, 18.36f); lineTo(6.34f, 16.24f); lineTo(7.76f, 17.66f); close()
        moveTo(18.36f, 5.64f); lineTo(19.78f, 7.06f); lineTo(17.66f, 9.18f); lineTo(16.24f, 7.76f); close()
    }
    val Search = icon("search") {
        moveTo(15.5f, 14f); horizontalLineTo(14.71f); lineTo(14.43f, 13.73f)
        curveTo(15.41f, 12.59f, 16f, 11.11f, 16f, 9.5f)
        curveTo(16f, 5.91f, 13.09f, 3f, 9.5f, 3f)
        curveTo(5.91f, 3f, 3f, 5.91f, 3f, 9.5f)
        curveTo(3f, 13.09f, 5.91f, 16f, 9.5f, 16f)
        curveTo(11.11f, 16f, 12.59f, 15.41f, 13.73f, 14.43f)
        lineTo(14f, 14.71f); verticalLineTo(15.5f); lineTo(19.5f, 21f)
        lineTo(21f, 19.5f); close()
        moveTo(9.5f, 14f)
        curveTo(7.01f, 14f, 5f, 11.99f, 5f, 9.5f)
        curveTo(5f, 7.01f, 7.01f, 5f, 9.5f, 5f)
        curveTo(11.99f, 5f, 14f, 7.01f, 14f, 9.5f)
        curveTo(14f, 11.99f, 11.99f, 14f, 9.5f, 14f)
        close()
    }
    val Back = icon("back") {
        moveTo(15.41f, 7.41f); lineTo(14f, 6f); lineTo(8f, 12f); lineTo(14f, 18f)
        lineTo(15.41f, 16.59f); lineTo(10.83f, 12f); close()
    }
    val Check = icon("check") {
        moveTo(9f, 16.17f); lineTo(4.83f, 12f); lineTo(3.41f, 13.41f)
        lineTo(9f, 19f); lineTo(21f, 7f); lineTo(19.59f, 5.59f); close()
    }
    val File = icon("file") {
        moveTo(14f, 2f); horizontalLineTo(6f)
        curveTo(4.9f, 2f, 4f, 2.9f, 4f, 4f)
        verticalLineTo(20f)
        curveTo(4f, 21.1f, 4.9f, 22f, 6f, 22f)
        horizontalLineTo(18f)
        curveTo(19.1f, 22f, 20f, 21.1f, 20f, 20f)
        verticalLineTo(8f); close()
        moveTo(16f, 18f); horizontalLineTo(8f); verticalLineTo(16f); horizontalLineTo(16f); close()
        moveTo(16f, 14f); horizontalLineTo(8f); verticalLineTo(12f); horizontalLineTo(16f); close()
        moveTo(13f, 9f); verticalLineTo(3.5f); lineTo(18.5f, 9f); close()
    }
    val Magnet = icon("magnet") {
        moveTo(6f, 3f); horizontalLineTo(10f); verticalLineTo(13f)
        curveTo(10f, 14.1f, 10.9f, 15f, 12f, 15f)
        curveTo(13.1f, 15f, 14f, 14.1f, 14f, 13f)
        verticalLineTo(3f); horizontalLineTo(18f); verticalLineTo(13f)
        curveTo(18f, 16.31f, 15.31f, 19f, 12f, 19f)
        curveTo(8.69f, 19f, 6f, 16.31f, 6f, 13f); close()
        moveTo(6f, 3f); horizontalLineTo(10f); verticalLineTo(7f); horizontalLineTo(6f); close()
        moveTo(14f, 3f); horizontalLineTo(18f); verticalLineTo(7f); horizontalLineTo(14f); close()
    }
}
