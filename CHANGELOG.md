# 更新日志

本文件是更新说明的**唯一手写源**：每个用户能感知的改动完成时，往下面 Unreleased 段加一行（中文、写效果不写内部原因）；发版时整段改名为版本号+日期、再新建空 Unreleased，并把该段抽进当版 `RELEASE-vX.Y.Z-beta.md` 的「改了什么」，不再三处手写。分类固定六类、按此顺序，无内容的类不写：新增 / 改动 / 弃用 / 删除 / 修复 / 安全。破坏性变更（签名变更、数据迁移、删功能）放「改动/删除」并**加粗置顶**；安全修复必须进「安全」，不许埋进「修复」。

历史版本（v0.2.16-beta 及更早）不在此回填，见仓库根目录的 `RELEASE-v*.md` 与 [GitHub Releases](https://github.com/6klpo/liubai-downloader/releases)。

## [Unreleased]

### 改动

- Release 附件新增 SHA-256 校验和文件（`liubai-downloader.apk.sha256`），下载后可核对包没被换过；核对方法见 README「下载与校验」。

### 安全

- CI 第三方 Action 全部固定完整提交 SHA 并加构建证明（attestation），护住签名密钥所在的构建环境。
