# 参与 BlankDown

BlankDown 是单人维护的测试版项目（开发者：留白 / 6klpo）。欢迎提 Issue 和 PR，先看完这一页能少走弯路。

## 反馈问题（最有用的参与方式）

- 用 Issue 模板提：[报告问题](https://github.com/6klpo/liubai-downloader/issues/new?template=bug_report.yml) / [功能建议](https://github.com/6klpo/liubai-downloader/issues/new?template=feature_request.yml)。提之前先搜一下旧 Issue 有没有同款。
- **安全漏洞不要开公开 Issue**，走 [SECURITY.md](SECURITY.md) 的私密通道。
- Issue 是公开的：不要贴完整下载链接、磁力链接、账号密码、Cookie 或日志原文。链接只写域名，截图先打码（文件名、链接参数、通行证）。
- 下载不动类问题，请写清：应用版本、手机型号与系统（安卓/鸿蒙版本）、链接类型（直链/磁力/.torrent 文件）、是否开了代理/魔法、期望与实际。缺这些基本没法复现。

## 提代码

- **大改动先开 Issue 商量再写**，小修复可以直接 PR。界面大改、换架构这类没商量好的 PR 大概率不会合并，不是针对人，是单人维护接不住。
- 构建方法见 [README 的「构建」节](README.md#构建)，这里不复制命令，免得两处漂移。
- 提交说明用轻量 Conventional Commits：`feat:` / `fix:` / `perf:` / `docs:` / `chore:` 五个前缀（可带 scope，如 `fix(http):`），破坏性变更加 `!`（如 `feat!:`）。描述用中文即可。修 Issue 的提交在正文带 `Fixes #编号`。
- 用户能感知的改动，往 [CHANGELOG.md](CHANGELOG.md) 的 Unreleased 段加一行（中文、写效果不写内部原因）；安全修复进「安全」类。
- **AI 辅助写的代码请在 PR 里声明**（用了什么工具、哪些部分是 AI 写的），并保证你自己真跑过、能解释改动。本项目本身就由 AI 辅助开发，声明不是减分项，藏着才是。
- 下载器不做绕过付费、破解限速、盗链之类的功能，这类 PR 不会合并。

## 使用问题

使用问题也开 Issue，选「功能建议」模板并在标题写清是提问即可。目前没有 Discussions 和交流群。
