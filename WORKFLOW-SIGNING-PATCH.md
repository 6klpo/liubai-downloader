# 云端签名改造（浏览器操作单，2026-12-29）

> **2026-12-31 补注（指纹统一）**：本文下方的 `e7d4a82ee93472998fc33a47b00165cba9dd91916206a9ec08cd1f8c40783966` 是当时本地 debug 包的旧记录，**不是现行发布签名**，不要拿它校验 Release 包。现行发布签名证书 SHA-256 指纹为 `6e625896e01c6459fe846cd64741d05deafd4e4feb87084a6d4a9a7992bb6816`（2026-12-31 用 apksigner 对 v0.2.19 官方云端包实测，CN=BlankDown），与 README / SECURITY.md / Obtainium 钉值一致。本文其余内容为 2026-12-29 历史操作单，保留备查。

现状核实：`.github/workflows/build.yml` 里有 `Generate keystore` 步骤，每次临时生成 debug.keystore，所以云端包签名与本地不一致。签名配置 `android/app/build.gradle.kts` release/debug 均指向 `../debug.keystore`、别名 androiddebugkey（密码已在仓库代码里，是安卓默认 debug 密码）。本地 keystore：`~/workspace/downloader/android/debug.keystore`（2682 字节）。本地包证书 SHA-256：`e7d4a82ee93472998fc33a47b00165cba9dd91916206a9ec08cd1f8c40783966`。

## 浏览器操作（env2 出口，用户身份；需二次验证就停下报告，不要绕）

1. 打开仓库 6klpo/liubai-downloader → Settings → Secrets and variables → Actions。先看已有条目名（只看名字），若已有 `KEYSTORE_BASE64` 不要重复建，报告已存在。
2. 新建 repository secret：Name = `KEYSTORE_BASE64`，Value = 本地 `android/debug.keystore` 文件内容的 base64（单行、无换行）。值只粘进 GitHub 表单，绝不写进聊天、报告、普通文件或日志。
3. 编辑 `.github/workflows/build.yml`：把 `Generate keystore` 整个步骤替换为下面这步（其余不动），提交到 main，提交说明英文如 `Restore signing keystore from Actions secret`：

```yaml
      - name: Restore signing keystore
        env:
          KEYSTORE_BASE64: ${{ secrets.KEYSTORE_BASE64 }}
        run: |
          if [ -z "$KEYSTORE_BASE64" ]; then
            echo "KEYSTORE_BASE64 secret is missing" >&2
            exit 1
          fi
          printf '%s' "$KEYSTORE_BASE64" | base64 -d > android/debug.keystore
          chmod 600 android/debug.keystore
```

4. 提交会自动触发 Build APK。等构建结论；success 后下载产物 liubai-downloader-apk，解出 app-release.apk，用 apksigner verify --print-certs 核对证书 SHA-256 是否等于上面本地指纹。只报一致/不一致、run 号、产物大小、workflow 提交号。
5. 不要创建 Release。
