<div align="center">
  <img src="rust/apps/shizhen-desktop/ui/logo.png" width="64" height="64" alt="拾帧图标">
  <h1>拾帧 · 全能下载器</h1>
  <p><strong>YouTube · B 站（哔哩哔哩）· 抖音 · 小红书 · 快手</strong><br>
  粘贴链接或分享文案，下载 4K 视频、整套课程、播客和图集。也支持文件直链、磁力链接和 BT 种子。</p>
  <p><a href="https://github.com/machaoxin0407/shizhen/releases/download/v2.3.0/shizhen-v2.3.0-windows-x64.zip"><strong>⬇ 下载 Windows x64 便携版</strong></a>　·　<a href="#开始使用">首次配置</a>　·　<a href="#支持平台">支持平台</a>　·　<a href="#下载队列">下载队列</a></p>
</div>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/quality-dark.jpg">
  <img src="docs/screenshots/quality-light.jpg" width="100%" alt="拾帧新建下载界面，已选 4K VP9、中文和英文字幕及高清封面，右侧可设置截取时间">
</picture>

<p align="center"><sub>拾帧 v2.0.0 · Windows 实机截图 · 使用本地演示素材</sub></p>

## 选画质、留字幕，或只截取一段

上图选了 **4K** 和中英两份字幕，并把起止时间设为 `00:12.5` 和 `00:27`。这样就能单独保存这段约 14.5 秒的视频。想下载完整视频，点右侧的「重置完整」即可。

- **选编码**　同样是 1080p，可以看清每个选项用的是 H.264、VP9 还是 AV1，按播放设备选择。
- **只听音频**　保留原音轨，或导出为 MP3、FLAC。转成 FLAC 不会恢复有损音源已丢失的细节。
- **批量选集**　整套下载，或只勾选想看的几集。加载下一页时会保留已有选择。

## 支持平台

| 平台 | 可以下载什么 |
| --- | --- |
| **YouTube** | 下载单条视频，或从播放列表批量选集。可选 **4K / 1080p**，也可以只提取原音轨、保存字幕和封面。 |
| **B 站（Bilibili）** | 下载高清视频、分 P 视频和合集。支持保存字幕、封面，还能把 **B 站弹幕转成 ASS 字幕**，离线播放也能看弹幕。 |
| **抖音、快手** | 直接粘贴整段分享文案，自动识别链接，下载短视频或图集。 |
| **小红书、微博** | 保存视频或按张挑选图片，支持下载笔记中的实况视频和背景音乐。 |
| **微信公众号、小宇宙、喜马拉雅** | 保存文章配图、音视频或播客单集，方便离线阅读和收听。 |

更多站点可通过 [yt-dlp](https://github.com/yt-dlp/yt-dlp) 解析。可选画质、音轨、字幕和图文素材以源页面实际提供的内容为准，部分资源需要登录或受地区限制。

| 新建下载 | 搜索支持站点 |
| :---: | :---: |
| [![新建下载首页，可粘贴分享文案或拖入种子文件](docs/screenshots/home.jpg)](docs/screenshots/home.jpg) | [![在支持站点一览中搜索 YouTube，查看播放列表、短视频等解析选项](docs/screenshots/sites.jpg)](docs/screenshots/sites.jpg) |

## 下载队列

多个任务同时下载时，上方曲线显示最近 **60 秒**的总速度。点选一个任务，右侧的「任务检查器」就会显示它的速度、已下载大小和预计剩余时间。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/queue-dark.jpg">
  <img src="docs/screenshots/queue-light.jpg" width="100%" alt="拾帧下载队列，三个文件正在下载，一个正在等待，右侧显示选中任务的传输进度和剩余时间">
</picture>

<p align="center"><sub>本地文件传输演示 · 实际下载速度取决于网络和资源来源</sub></p>

## 网页视频、大文件和磁力链接也能下

- **网页视频识别**　用拾帧的独立窗口打开网页并播放视频，从识别出的媒体源中选择下载。部分 HLS 链接过期后可重新识别，复用已下载的分片。
- **HTTP / HTTPS 文件直链**　支持多线程分块下载和断点续传，适合保存大型文件。
- **磁力链接与 BT 种子**　支持 BT v1、v2 和混合种子。拖入 `.torrent` 文件，按文件名筛选，只下载需要的视频或字幕。

## 开始使用

### Windows x64 便携版 · 免安装

1. 在 [Releases](https://github.com/machaoxin0407/shizhen/releases/tag/v2.3.0) 下载 **shizhen-v2.3.0-windows-x64.zip**，用同页的 SHA256SUMS.txt 核对下载。Source code 是给开发者的源码包。
2. 退出旧版，把 ZIP 完整解压到一个有写入权限的新文件夹，双击「拾帧.exe」。需要 [WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/)。
3. 首次在「新建下载」点击 **获取并校验**，从 GitHub 和 gyan.dev 获取约 139 MiB 的媒体工具。成功后可直接使用。每个文件经过长度和 SHA-256 检查，保存在程序旁的 `engine` 目录。支持[离线配置](docs/ENGINE-SETUP.txt)。
4. 按 **Ctrl + V** 粘贴链接，选择格式，点击「开始下载」。已有用户建议先备份本地记录。便携版免安装，记录和设置仍保存在当前 Windows 用户目录。

使用命令行时，可在解压目录打开 PowerShell，运行 `.\shizhen-cli.exe setup-engines` 完成首次配置，再运行 `.\shizhen-cli.exe doctor --json` 检查。

### 更新拾帧

- **v2.2.0 及以后**　点击左下角版本号，选择「检查更新 → 一键升级并重启」。拾帧会核对发布签名、文件大小和 SHA-256。有任务排队、下载或处理时，先等队列空闲。下载更新和等待期间都可以取消升级。
- **原地升级**　请保留文件名 `拾帧.exe`，把完整便携包放在可写目录。升级保留 `engine`、设置和下载记录，原来的快捷方式也能继续用。替换失败或新版在启动确认前退出时，程序会尝试恢复旧版。
- **从 v2.0.0 或 v2.1.0 升级**　这次请先解压新版到新目录。v2.1.0 也可以在「设置 → 关于与更新」下载并解压。等任务完成，从托盘退出旧版，将原有 `engine` 文件夹完整复制到新目录，再双击新版「拾帧.exe」。同一 Windows 账户会沿用设置和下载记录。
- **只想更新 yt-dlp**　请用「设置 → 高级与引擎 → 更新解析引擎」。应用更新和解析引擎更新各自独立。

觉得拾帧好用？点击标题栏的 **☆ Star** 打开[项目主页](https://github.com/machaoxin0407/shizhen)，再点 GitHub 右上角的 **Star** 即可支持项目。

### 从源码运行（Rust + Tauri 2）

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

单次调用可用 `--json`，需要逐条接收下载进度时用 `--ndjson`。`shizhen-cli.exe mcp` 启动本地标准输入输出服务。它能读取历史、探测文件和发起下载，只应接入可信客户端。[查看命令示例和八个 MCP 工具](rust/crates/shizhen-cli/SKILL.md)

**让 AI 和你共用下载队列**。打开 Windows 桌面端后，Agent 调用 `shizhen_download_media`，解析成功的任务会带着「MCP」标记进入队列，共享并发数和限速。你可以在桌面暂停、继续、取消和定位文件。

- 把 MCP 客户端的启动命令指向与当前 `拾帧.exe` 同目录的 `shizhen-cli.exe`，参数填 `mcp`。更新后重连客户端，确认 `initialize` 返回的版本。
- 默认等待下载完成并返回文件路径。需要立即拿到任务 ID 时，在请求里加 `"waitForCompletion": false`。用 `shizhen_queue_status` 查看进度，用 `shizhen_control_job` 暂停、继续或取消 MCP 任务。
- 两端需要使用同一个数据目录。关闭桌面端后，默认调用仍能独立下载，下次打开拾帧可查看完成记录。独立模式不提供桌面队列控制。

## 隐私与使用边界

剪贴板监听默认关闭。历史记录、链接和偏好保存在本机。请勿向公开 Issue 上传 Cookie、带签名的链接或完整的 `state.json`。[查看数据位置与反馈前的脱敏步骤](docs/PRIVACY.md)

仅保存自己有权下载的内容。拾帧面向点播媒体和文件下载，不提供绕过付费限制或 DRM 的功能，也不用于录制正在进行的直播。

## 许可

拾帧自有源码采用 [MIT](LICENSE) 许可。Rust 依赖、媒体工具和 WebView2 分别遵循各自的许可，详见[第三方组件说明](THIRD-PARTY.md)。
