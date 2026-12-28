# BlankDown R8 保留规则（2026-12-28 试验版）
# JNI：MainActivity.nativeStart 必须与 Rust 核心符号
# Java_com_liubai_downloader_MainActivity_nativeStart 同名，混淆改名即 UnsatisfiedLinkError
#（v0.2.4 internal 改名事故同类）。类名+方法名都保。
-keep class com.liubai.downloader.MainActivity {
    native <methods>;
}
-keepclasseswithmembernames class * {
    native <methods>;
}
