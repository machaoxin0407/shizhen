## 拾帧 v2.3.0 · Agent 和桌面端共用下载队列

- MCP 任务在队列和已完成列表显示「MCP」标记。桌面端统一调度下载，共享并发和限速设置。
- 新增 `shizhen_queue_status` 和 `shizhen_control_job`，Agent 可查询进度、暂停、继续和取消 MCP 任务。手动任务不会被这两个工具操作。
- 保留默认等待下载完成并返回文件路径的行为。设置 `waitForCompletion: false` 可以在桌面端接收任务后立即拿到任务 ID。
- 修复独立进程与桌面端同时保存时，下载记录或设置可能相互覆盖的问题。关闭桌面端仍可独立下载，重新打开后可查看完成记录。

**升级后请重连 Agent**。启动命令应指向新版拾帧同目录的 `shizhen-cli.exe`，参数为 `mcp`。请检查客户端有没有固定指向旧版解压目录。桌面队列使用相同数据目录和桌面网络设置。异步入队与实时控制需要桌面端运行。设置 `syncHistory: false` 的任务只在当前会话中保留，退出后无法恢复。

v2.2.0 及以上版本可点击左下角版本号，选择「检查更新 → 一键升级并重启」。先让旧版 MCP 下载结束，并退出占用旧程序的 MCP 会话。已有设置、引擎和下载记录会保留。

首次安装请下载 **shizhen-v2.3.0-windows-x64.zip** 并完整解压。公开版不含引擎，请在启动后点击「获取并校验」。

[MCP 配置和示例](https://github.com/machaoxin0407/shizhen/blob/v2.3.0/rust/crates/shizhen-cli/SKILL.md) · [引擎配置](https://github.com/machaoxin0407/shizhen/blob/v2.3.0/docs/ENGINE-SETUP.txt) · [第三方许可与对应源码](https://github.com/machaoxin0407/shizhen/blob/v2.3.0/THIRD-PARTY.md)
