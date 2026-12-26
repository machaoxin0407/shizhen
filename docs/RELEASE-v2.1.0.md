## 拾帧 v2.1.0 · 应用更新与 GitHub Star

在标题栏点 **☆ Star** 直达项目主页。在 GitHub 右上角点 **Star** 就能支持拾帧。

- 点击左下角版本号，或打开「设置 → 关于与更新」，查看正式版和更新说明，也可以前往 GitHub 反馈问题。
- 启动检查默认关闭。开启后 24 小时内最多自动检查一次，不会自动下载。
- 选择保存位置后，拾帧会下载 Windows x64 便携包，校验大小和 SHA-256 并解压到新目录。可取消下载，不会覆盖旧版或重启应用。
- 「高级与引擎」中的更新只维护 yt-dlp。

### 从 v2.0.0 升级

1. 手动下载 **shizhen-v2.1.0-windows-x64.zip**。可用 `Get-FileHash -Algorithm SHA256` 与 `SHA256SUMS.txt` 核对。
2. 等任务完成，从托盘退出旧版，备份本地记录。完整解压 ZIP 到一个新文件夹。
3. 可将旧目录的 `engine` 文件夹完整复制过去，或双击「拾帧.exe」后点击「获取并校验」配置媒体引擎。继续使用同一 Windows 账户即可沿用历史和设置。

首次运行需要 WebView2。公开包不含媒体工具，在线配置约需下载 139 MiB。[离线配置](https://github.com/machaoxin0407/shizhen/blob/v2.1.0/docs/ENGINE-SETUP.txt) · [第三方许可和对应源码](https://github.com/machaoxin0407/shizhen/blob/v2.1.0/THIRD-PARTY.md)

**shizhen-v2.1.0-source.zip** 是对应源码。**update.json** 供拾帧检查新版，普通用户只需下载 Windows ZIP。
