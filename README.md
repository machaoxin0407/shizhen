<div align="center">
  <img src="rust/apps/shizhen-desktop/ui/logo.png" width="88" height="88" alt="拾帧图标">
  <h1>拾帧 · Shizhen</h1>
  <p><strong>从一段分享文案里，挑出你想保存的视频、音轨或几秒片段。</strong></p>
  <p>Windows x64 下载器 · Rust + Tauri 2 · 中文桌面界面 / CLI / MCP</p>
  <p><a href="https://github.com/machaoxin0407/shizhen/releases/download/v2.0.0/shizhen-v2.0.0-windows-x64.zip"><strong>下载 Windows x64 便携版</strong></a> · <a href="docs/BUILD.md">从源码运行</a> · <a href="rust/crates/shizhen-cli/SKILL.md">命令行与 MCP</a> · <a href="docs/PRIVACY.md">隐私说明</a> · <a href="CONTRIBUTING.md">参与开发</a></p>
</div>

## 一条链接，几种存法

复制一条你有权保存的视频链接，按 **Ctrl + V** 粘贴到拾帧。解析完成后，你可以直接保存完整视频，也可以只做下面的一件事。

| 想保存的内容 | 在拾帧里怎么选 |
| --- | --- |
| 一段演示 | 打开「片段截取」，输入 `00:12.500` 到 `00:27`。支持小数秒，实际剪切位置取决于源和处理方式。 |
| 适合设备播放的视频 | 在相同分辨率下比较 H.264、VP9、AV1 等编码。可选项来自当前媒体源。 |
| 一期播客或视频原声 | 选原音轨，或导出为 MP3、FLAC。转成 FLAC 不会恢复有损音源已丢失的细节。 |
| 合集里的几集 | 先全不选，再按需勾选。继续加载下一页时保留已有选择。 |
| 一组图文 | 勾选要保存的图片，按来源提供的内容选择实况视频或背景音乐。 |

## 同一个队列也能处理文件和种子

- **HTTP / HTTPS 直链**支持并发分块和断点续传。服务端限流时，已有较多进度的任务会保留检查点，方便稍后重试。
- **磁力链接与本地 `.torrent`** 支持 BT v1、v2 和混合种子。可按文件名筛选，只下载选中的视频、字幕或其他文件。
- **网页视频识别**通过独立的 WebView2 窗口列出播放时发现的媒体源。部分临时链接过期后可重新识别，匹配到原 HLS 分片时复用已完成的部分。
- **字幕、封面与弹幕**按来源提供。B 站弹幕可转换为 ASS 字幕。

项目为哔哩哔哩、抖音、小红书、快手、微信公众号、微博、小宇宙和喜马拉雅提供分享链接解析逻辑，其他站点可由 [yt-dlp](https://github.com/yt-dlp/yt-dlp) 处理。页面改版、访问权限和地区限制都会影响结果。

## 开始使用

### Windows x64 便携版

1. 在 [Releases](https://github.com/machaoxin0407/shizhen/releases/tag/v2.0.0) 下载 **shizhen-v2.0.0-windows-x64.zip**，用同页的 SHA256SUMS.txt 核对下载。Source code 是给开发者的源码包。
2. 退出旧版，把 ZIP 完整解压到一个有写入权限的新文件夹，双击「拾帧.exe」。需要 [WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/)。
3. 首次在「新建下载」点击 **获取并校验**，从 GitHub 和 gyan.dev 获取约 139 MiB 的媒体工具。成功后可直接使用。每个文件经过长度和 SHA-256 检查，保存在程序旁的 `engine` 目录。支持[离线配置](docs/ENGINE-SETUP.txt)。
4. 粘贴链接、选择格式，点击「开始下载」。已有用户建议先备份本地记录。便携版免安装，记录和设置仍保存在当前 Windows 用户目录。

使用命令行时，可在解压目录打开 PowerShell，运行 `.\shizhen-cli.exe setup-engines` 完成首次配置，再运行 `.\shizhen-cli.exe doctor --json` 检查。

### 从源码运行

请先按[构建指南](docs/BUILD.md)准备 Rust、WebView2 和媒体工具，随后在仓库根目录打开 PowerShell。

```powershell
.\rust\scripts\Build-Local.ps1
$bin = Join-Path $env:LOCALAPPDATA "shizhen-public-target\release"
$env:SHIZHEN_ENGINE_DIR = (Resolve-Path .\engine).Path
& "$bin\shizhen-cli.exe" doctor --json
& "$bin\shizhen.exe"
```

默认下载目录为 `%USERPROFILE%\Downloads\拾帧下载`。如已使用过拾帧，请先退出旧版并备份本地记录。开发测试可以按[隔离运行说明](docs/BUILD.md#隔离运行)使用独立目录。

## 给脚本和桌面助手

无需启动主窗口即可检查媒体、解析链接或查询历史。比如在上面的 PowerShell 会话中，先把文件路径替换为你自己的视频。

```powershell
& "$bin\shizhen-cli.exe" probe "D:\Media\demo.mp4" --json
```

单次调用可用 `--json`，需要逐条接收下载进度时用 `--ndjson`。`shizhen-cli.exe mcp` 启动本地标准输入输出服务。它能读取历史、探测文件和发起下载，只应接入可信客户端。[查看命令示例和六个 MCP 工具](rust/crates/shizhen-cli/SKILL.md)

## 隐私与使用边界

剪贴板监听默认关闭。历史记录、链接和偏好保存在本机。请勿向公开 Issue 上传 Cookie、带签名的链接或完整的 `state.json`。[查看数据位置与反馈前的脱敏步骤](docs/PRIVACY.md)

仅保存自己有权下载的内容。拾帧面向点播媒体和文件下载，不提供绕过付费限制或 DRM 的功能，也不用于录制正在进行的直播。

## 许可

拾帧自有源码采用 [MIT](LICENSE) 许可。Rust 依赖、媒体工具和 WebView2 分别遵循各自的许可，详见[第三方组件说明](THIRD-PARTY.md)。
