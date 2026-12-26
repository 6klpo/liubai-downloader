#!/bin/bash
# 安卓原生版打包：Gradle + Kotlin/Compose，Rust 核心 .so 放 jniLibs。
# 前置：先 cargo build --release --target aarch64-linux-android，
#       再把 target/aarch64-linux-android/release/libliubai_downloader.so
#       拷到 android/app/src/main/jniLibs/arm64-v8a/（二进制不进仓库）。
# 需要：JDK 17+、Android SDK（platform 37.2 + build-tools 36）、Gradle 9.x，
#       local.properties 里写 sdk.dir；签名复用 android/debug.keystore（不进仓库）。
set -euo pipefail
cd "$(dirname "$0")"
[ -f app/src/main/jniLibs/arm64-v8a/libliubai_downloader.so ] || {
  echo "缺 Rust 核心 .so，先按上面注释构建并拷贝"; exit 1; }
gradle assembleRelease --console=plain
ls -la app/build/outputs/apk/release/app-release.apk
