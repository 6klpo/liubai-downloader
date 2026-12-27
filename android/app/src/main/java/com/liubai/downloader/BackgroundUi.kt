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
                val bitmap = remember(path) {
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
                        )?.asImageBitmap()
                    } catch (e: Exception) {
                        null
                    }
                }
                if (bitmap != null) {
                    Image(
                        bitmap = bitmap,
                        contentDescription = null,
                        modifier = Modifier.fillMaxSize(),
                        contentScale = ContentScale.Crop,
                    )
                }
            }
            2 -> VideoBackground(file)
        }
        // 遮罩降到薄薄一层：背景要透出来，可读性靠卡片半透明亚克力（palette 里 cardAlpha）
        Box(
            modifier = Modifier.fillMaxSize()
                .background(pal.bg.copy(alpha = if (dark) 0.26f else 0.20f)),
        )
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
                start()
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
                try { videoView.start() } catch (e: Exception) { }
            }
        }
        activity?.lifecycle?.addObserver(observer)
        onDispose {
            activity?.lifecycle?.removeObserver(observer)
            try { videoView.stopPlayback() } catch (e: Exception) { }
        }
    }
    AndroidView(
        factory = { videoView },
        modifier = Modifier.fillMaxSize(),
    )
}
