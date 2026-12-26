## 拾帧 v2.0.0 · Windows x64 便携版与源码

将视频、音轨、图文、HTTP 直链和 BT 任务放进同一个下载队列。可以按编码选择画质、按小数秒截取片段，或者用 CLI 与本地 MCP 服务接入自动化工具。

### 选哪个文件

- **shizhen-v2.0.0-windows-x64.zip** 适合 Windows 用户。解压后运行「拾帧.exe」。需要系统 WebView2 Runtime。
- **shizhen-v2.0.0-source.zip** 提供本版源代码、构建脚本、测试和文档。
- **SHA256SUMS.txt** 列出以上两个 ZIP 的 SHA-256。可在 PowerShell 使用 `Get-FileHash -Algorithm SHA256 文件路径` 核对。

### 第一次使用

请先退出旧版，备份本地记录，解压至新的可写目录。点击「获取并校验」从上游获取约 139 MiB 的 yt-dlp、QuickJS-NG 和 FFmpeg。也支持按包内 ENGINE-SETUP.txt 准备离线缓存。程序沿用当前用户的历史和设置。Windows 可执行文件未进行代码签名。

本包包含 Rust 依赖许可与 19 份 MPL 组件对应源码。媒体工具由用户另行获取。[第三方组件说明](https://github.com/machaoxin0407/shizhen/blob/v2.0.0/THIRD-PARTY.md) · [构建指南](https://github.com/machaoxin0407/shizhen/blob/v2.0.0/docs/BUILD.md)

仅下载有权保存的内容。请勿在公开反馈中提交 Cookie、私有链接或完整状态文件。
