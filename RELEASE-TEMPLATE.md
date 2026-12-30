# 发版说明模板（复制为 RELEASE-vX.Y.Z-beta.md 再填）

> 用法：发版说明的「改了什么」从 [CHANGELOG.md](CHANGELOG.md) 的 Unreleased 段整段抽取（单一源，不另手写）；下表占位符换成构建/发布后**读回**的具体值，填不出读回值的字段写「未确认」，不照抄上一版数字。没真机测完只能标测试版（预发布）。

# BlankDown vX.Y.Z-beta（测试版）

| 项 | 值 |
|---|---|
| 版本 | vX.Y.Z-beta（测试版，versionCode 【待填】 / versionName X.Y.Z） |
| 提交号 | 【待填：发布提交短哈希】 |
| 构建号 | 【待填：GitHub Actions 构建编号与结论】 |
| 附件 | liubai-downloader.apk（【待填：字节数】）+ liubai-downloader.apk.sha256 |
| SHA-256 | 【待填：附件 sha256，发布后从 Release 读回对账】 |
| 覆盖升级 | 【待确认：签名证书指纹与上一版一致才可直接覆盖升级，构建后核对】 |
| 真机验证 | 【未真机验 / 已验（机型+系统）】，验完挑不出毛病前只标测试版 |

## 改了什么

【从 CHANGELOG.md Unreleased 段抽取，六类：新增/改动/弃用/删除/修复/安全；破坏性变更加粗置顶】

## 自测

【待填：Rust 单测 x passed、Kotlin 单测 x/x、16KB 对齐门禁结论、R8 是否开启——以本版构建实际结果为准】

## 待真机验（未验，不要当已通过）

- 【逐项列：操作 + 看到什么算通过】

## 已知问题

【如实列；没有就删本段，不要留空段】

## 校验与回滚

- 校验：下载后核对 `liubai-downloader.apk.sha256`；构建证明可用 `gh attestation verify liubai-downloader.apk --repo 6klpo/liubai-downloader` 验证。签名证书 SHA-256 指纹见 README「下载与校验」，与已装版本不一致的包不要装。
- 回滚：上一版 Release 链接【待填】；降级安装可能需先卸载，卸载会清应用数据、已下载文件保留。
- 符号存档：本版 CI 的 `blankdown-symbols-<提交号>` artifact（mapping.txt + 未 strip .so）已下载存档【待确认：artifact 只留 90 天，发版时必须另存】。
