package com.liubai.downloader;

import android.app.Activity;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.os.Environment;
import android.os.Handler;
import android.os.Looper;
import android.webkit.WebView;
import android.webkit.WebViewClient;

import java.io.File;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;

/**
 * 留白下载器安卓壳：Rust 核心在本地起服务，WebView 显示界面。
 * 剪贴板由这里监听（只上报像链接的内容），发给本地服务提示添加。
 */
public class MainActivity extends Activity {
    static {
        System.loadLibrary("liubai_downloader");
    }

    private native void nativeStart(String dataDir, String downloadDir);

    private WebView webView;
    private ClipboardManager clipboard;
    private String lastClip = "";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        File dataDir = getFilesDir();
        File downloadDir = new File(
                Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS),
                "LiubaiDownloads");
        //noinspection ResultOfMethodCallIgnored
        downloadDir.mkdirs();
        nativeStart(dataDir.getAbsolutePath(), downloadDir.getAbsolutePath());

        webView = new WebView(this);
        webView.getSettings().setJavaScriptEnabled(true);
        webView.getSettings().setDomStorageEnabled(true);
        webView.setWebViewClient(new WebViewClient());
        setContentView(webView);

        // 等本地服务起来再加载
        new Handler(Looper.getMainLooper()).postDelayed(
                () -> webView.loadUrl("http://127.0.0.1:17890/"), 800);

        clipboard = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
        if (clipboard != null) {
            clipboard.addPrimaryClipChangedListener(this::reportClipboard);
        }
        handleShareIntent(getIntent());
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        handleShareIntent(intent);
    }

    /** 其他应用分享链接过来时，直接添加下载。 */
    private void handleShareIntent(Intent intent) {
        if (intent == null) return;
        String text = null;
        if (Intent.ACTION_SEND.equals(intent.getAction())) {
            text = intent.getStringExtra(Intent.EXTRA_TEXT);
        } else if (Intent.ACTION_VIEW.equals(intent.getAction())) {
            Uri data = intent.getData();
            if (data != null) text = data.toString();
        }
        if (text != null && looksLikeLink(text.trim())) {
            postJson("/api/add", "{\"url\":" + jsonQuote(text.trim()) + "}");
        }
    }

    private void reportClipboard() {
        try {
            if (!clipboard.hasPrimaryClip()) return;
            ClipData clip = clipboard.getPrimaryClip();
            if (clip == null || clip.getItemCount() == 0) return;
            CharSequence cs = clip.getItemAt(0).coerceToText(this);
            if (cs == null) return;
            String text = cs.toString().trim();
            // 只上报像下载链接的内容，不看其他剪贴板内容
            if (looksLikeLink(text) && !text.equals(lastClip)) {
                lastClip = text;
                postJson("/api/clipboard/report", "{\"text\":" + jsonQuote(text) + "}");
            }
        } catch (Exception ignored) {
        }
    }

    private boolean looksLikeLink(String t) {
        if (t.length() < 10 || t.length() > 4096 || t.contains(" ") || t.contains("\n")) return false;
        return t.startsWith("magnet:?")
                || ((t.startsWith("http://") || t.startsWith("https://")) && t.contains("."));
    }

    private String jsonQuote(String s) {
        return "\"" + s.replace("\\", "\\\\").replace("\"", "\\\"") + "\"";
    }

    private void postJson(String path, String json) {
        new Thread(() -> {
            try {
                HttpURLConnection conn = (HttpURLConnection) new URL("http://127.0.0.1:17890" + path).openConnection();
                conn.setRequestMethod("POST");
                conn.setRequestProperty("Content-Type", "application/json");
                conn.setDoOutput(true);
                conn.setConnectTimeout(3000);
                try (OutputStream os = conn.getOutputStream()) {
                    os.write(json.getBytes(StandardCharsets.UTF_8));
                }
                conn.getResponseCode();
                conn.disconnect();
            } catch (Exception ignored) {
            }
        }).start();
    }

    @Override
    public void onBackPressed() {
        if (webView != null && webView.canGoBack()) {
            webView.goBack();
        } else {
            super.onBackPressed();
        }
    }
}
