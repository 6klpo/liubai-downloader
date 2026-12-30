package com.liubai.downloader

import android.graphics.BitmapFactory
import android.net.Uri
import android.widget.VideoView
import androidx.activity.ComponentActivity
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import java.io.File

/**
 * 自定义背景层：图片或视频铺满全屏，上面压一层半透明遮罩保可读性。
 * 视频用系统 VideoView（不加新依赖）：静音、循环，切后台暂停、回前台继续。
 */
@Composable
fun AppBackground(pal: Pal, dark: Boolean) {
    val type = UiPrefs.bgType
    val path = UiPrefs.bgPath
    if (type == 0 || path.isEmpty()) return
    val file = remember(path) { File(path) }
    if (!file.exists()) return
    Box(modifier = Modifier.fillMaxSize()) {
        when (type) {
            1 -> {
                val androidBitmap = remember(path) {
                    try {
                        // 大图先采样缩小，防 OOM；背景不需要原图分辨率
                        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                        BitmapFactory.decodeFile(path, bounds)
                        var sample = 1
                        while (bounds.outWidth / sample > 1440 || bounds.outHeight / sample > 2560) {
                            sample *= 2
                        }
                        BitmapFactory.decodeFile(
                            path,
                            BitmapFactory.Options().apply { inSampleSize = sample },
                        )
                    } catch (e: Exception) {
                        null
                    }
                }
                // v0.2.10 算背景平均亮度，palette 据此切字色/衬底明暗
                LaunchedEffect(androidBitmap) {
                    UiPrefs.bgLuminance = androidBitmap?.let { averageLuminance(it) } ?: -1f
                }
                if (androidBitmap != null) {
                    Image(
                        bitmap = remember(androidBitmap) { androidBitmap.asImageBitmap() },
                        contentDescription = null,
                        modifier = Modifier.fillMaxSize(),
                        contentScale = ContentScale.Crop,
                    )
                }
            }
            2 -> {
                // 视频背景亮度未知：palette 走深衬底+白字的安全档
                LaunchedEffect(path) { UiPrefs.bgLuminance = -1f }
                VideoBackground(file)
            }
        }
        // v0.2.10 全屏遮罩仍薄（保背景通透），可读性靠文字区衬底+强阴影+字色自适应
        Box(
            modifier = Modifier.fillMaxSize()
                .background(pal.bg.copy(alpha = if (dark) 0.10f else 0.06f)),
        )
    }
}

/**
 * 背景图平均亮度（0~1）：网格采样约 32x32 个像素算相对亮度均值。
 * 饱和色（如红色彼岸花）亮度不高，衬底/字色选择要把这点算进去，所以用
 * 0.2126R+0.7152G+0.0722B 的感知权重而不是简单平均。
 */
fun averageLuminance(bitmap: android.graphics.Bitmap): Float {
    return try {
        val stepX = (bitmap.width / 32).coerceAtLeast(1)
        val stepY = (bitmap.height / 32).coerceAtLeast(1)
        var sum = 0.0
        var count = 0
        var y = stepY / 2
        while (y < bitmap.height) {
            var x = stepX / 2
            while (x < bitmap.width) {
                val px = bitmap.getPixel(x, y)
                val r = android.graphics.Color.red(px) / 255.0
                val g = android.graphics.Color.green(px) / 255.0
                val b = android.graphics.Color.blue(px) / 255.0
                sum += 0.2126 * r + 0.7152 * g + 0.0722 * b
                count++
                x += stepX
            }
            y += stepY
        }
        if (count == 0) -1f else (sum / count).toFloat().coerceIn(0f, 1f)
    } catch (e: Exception) {
        -1f
    }
}

@Composable
private fun VideoBackground(file: File) {
    val context = LocalContext.current
    val videoView = remember(file.absolutePath) {
        VideoView(context).apply {
            setVideoURI(Uri.fromFile(file))
            setOnPreparedListener { mp ->
                mp.isLooping = true
                mp.setVolume(0f, 0f) // 静音
                // 减少动画真生效（批A）：停在首帧不循环播放
                if (!UiPrefs.motionReduced(context)) start()
            }
            setOnErrorListener { _, _, _ -> true }
        }
    }
    // 切后台暂停、回前台继续，省电也防后台出声/占解码器
    DisposableEffect(videoView) {
        val activity = context as? ComponentActivity
        val observer = object : DefaultLifecycleObserver {
            override fun onPause(owner: LifecycleOwner) {
                try { videoView.pause() } catch (e: Exception) { }
            }
            override fun onResume(owner: LifecycleOwner) {
                try {
                    if (!UiPrefs.motionReduced(context)) videoView.start()
                } catch (e: Exception) { }
            }
        }
        activity?.lifecycle?.addObserver(observer)
        onDispose {
            activity?.lifecycle?.removeObserver(observer)
            try { videoView.stopPlayback() } catch (e: Exception) { }
        }
    }
    // 动画档位切换立刻生效：切减少动画暂停视频，切回完整动画恢复
    LaunchedEffect(UiPrefs.motionSettingState) {
        try {
            if (UiPrefs.motionReduced(context)) videoView.pause() else videoView.start()
        } catch (e: Exception) { }
    }
    AndroidView(
        factory = { videoView },
        modifier = Modifier.fillMaxSize(),
    )
}
