#!/bin/bash
# 手工打包 APK（不用 Gradle）：aapt2 + javac + d8 + zipalign + apksigner
# 需要环境变量：ANDROID_SDK（platform-34 + build-tools 34）、JAVA_HOME
set -euo pipefail
cd "$(dirname "$0")/.."
SDK="${ANDROID_SDK:-$HOME/workspace/tools/android/sdk}"
BT="$SDK/build-tools/android-14"
ANDROID_JAR="$SDK/platforms/android-34/android.jar"
export PATH="${JAVA_HOME:-$HOME/workspace/tools/jdk}/bin:$PATH"
OUT=android/build
# 保留旧签名 keystore：同签名才能覆盖升级（删了就装不上旧版）
[ -f "$OUT/debug.keystore" ] && cp "$OUT/debug.keystore" /tmp/blankdown-debug.keystore
rm -rf "$OUT" && mkdir -p "$OUT/classes" "$OUT/lib/arm64-v8a"
[ -f /tmp/blankdown-debug.keystore ] && cp /tmp/blankdown-debug.keystore "$OUT/debug.keystore"

cp target/aarch64-linux-android/release/libliubai_downloader.so "$OUT/lib/arm64-v8a/"
# 图标是二进制、没进仓库：缺失时用脚本现生成（需要 python3 + Pillow）
[ -f android/app/src/main/res/mipmap-xxxhdpi/ic_launcher.png ] || python3 assets/make_icon.py

# 编译 Java 壳
javac -source 17 -target 17 -cp "$ANDROID_JAR" -d "$OUT/classes" \
  android/app/src/main/java/com/liubai/downloader/MainActivity.java
"$BT/d8" --lib "$ANDROID_JAR" --min-api 26 --output "$OUT" $(find "$OUT/classes" -name '*.class')

# 打包资源 + manifest
"$BT/aapt2" compile --dir android/app/src/main/res -o "$OUT/res.zip"
"$BT/aapt2" link -o "$OUT/unsigned.apk" -I "$ANDROID_JAR" \
  --manifest android/app/src/main/AndroidManifest.xml \
  "$OUT/res.zip" \
  --min-sdk-version 26 --target-sdk-version 34

# 塞入 dex 和 so
cd "$OUT"
zip -q unsigned.apk classes.dex
zip -q -0 unsigned.apk lib/arm64-v8a/libliubai_downloader.so
cd ../..

"$BT/zipalign" -f 4 "$OUT/unsigned.apk" "$OUT/aligned.apk"

# 签名：复用 android/debug.keystore（同一签名才能覆盖升级；该文件不进仓库）
KS="android/debug.keystore"
[ -f "$KS" ] || keytool -genkeypair -keystore "$KS" -storepass android -keypass android \
  -alias androiddebugkey -keyalg RSA -keysize 2048 -validity 10000 \
  -dname "CN=BlankDown,O=Liubai,C=CN" >/dev/null 2>&1
"$BT/apksigner" sign --ks "$KS" --ks-pass pass:android --key-pass pass:android \
  --out "$OUT/liubai-downloader.apk" "$OUT/aligned.apk"
"$BT/apksigner" verify "$OUT/liubai-downloader.apk"
ls -la "$OUT/liubai-downloader.apk"
