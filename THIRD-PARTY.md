# 拾帧 v2.0.0 · 第三方组件

拾帧自有源码采用 [MIT](LICENSE)。本次 Windows x64 便携包包含应用、CLI、WebView2Loader.dll、依赖许可、下述 MPL 组件的源码和用户文档。第三方代码适用各自许可证。

## 随 Windows 包提供

| 内容 | 版本与来源 | 在便携包中的位置 |
| --- | --- | --- |
| Rust crates | [Cargo.lock](https://github.com/machaoxin0407/shizhen/blob/v2.0.0/rust/Cargo.lock)，Windows GNU 目标。清单还涵盖构建期依赖。 | `licenses/components.json` 记录名称、版本、许可表达式、上游源码地址、SHA-256 和相应许可索引。具体文本和版权声明在 `licenses/Rust-dependencies.txt`。 |
| MPL-2.0 组件 | cssparser、cssparser-macros、dtoa-short、option-ext、selectors、Symphonia 及其相关库，共 19 个 Cargo 包。 | `sources/*.crate`，逐包 SHA-256 与 Cargo.lock 核对。 |
| Rust 标准库与运行时 | [Rust](https://github.com/rust-lang/rust) 1.101.0、[MinGW-w64](https://github.com/mingw-w64/mingw-w64/tree/v14.0.0) | `licenses/rust/COPYRIGHT-library.html` 及相邻许可文件，`licenses/MinGW-w64-COPYING.txt`。 |
| WebView2Loader.dll | [Microsoft.Web.WebView2 1.0.3800.47](https://www.nuget.org/packages/Microsoft.Web.WebView2/1.0.3800.47) 的 x64 版本，SHA-256 已同 SDK 核对。浏览器运行时由系统单独提供。 | `licenses/WebView2-1.0.3800.47-LICENSE.txt` 和 `licenses/WebView2-1.0.3800.47-NOTICE.txt`。 |

### 获得 MPL 对应源码

以上 MPL 组件均未修改，源码与二进制在同一个 ZIP 内，无需登记或另行申请。每个 `.crate` 都是 tar.gz 格式，可用 7-Zip 或 `tar -xf` 解开。组件源码按 [Mozilla Public License 2.0](https://www.mozilla.org/en-US/MPL/2.0/) 提供，全文在 `licenses/MPL-2.0.txt`，仓库中也有 [MPL 全文](https://github.com/machaoxin0407/shizhen/blob/v2.0.0/third-party/MPL-2.0.txt)。拾帧的 MIT 许可不改变这些组件的权利和义务。

### 声明文件来源

优先使用对应版本 crate 内的许可与声明。未附独立许可文件的包，采用 MPL 正文或对应上游项目的版权文本，包括 [alloc-stdlib](https://github.com/dropbox/rust-alloc-no-stdlib/tree/0a81fd6928ea3b33c8cd484aa4575d50ffb98012)、[Tauri 插件](https://github.com/tauri-apps/tauri/tree/e8a798648533627cda58889c09ec970a47e56dc8)、[webview2-rs](https://github.com/wravery/webview2-rs/tree/edc2caf886175ccaebe86078c9cfe1ae2a187328) 和 [webview2-com-macros](https://github.com/wravery/webview2-rs/tree/dffa41a8a46d3f5565eefbff2de57d38d399f158)。

## 单独获取的媒体工具

**本仓库和 Windows 发行 ZIP 均不附带以下三个引擎二进制文件。** 用户明确选择首次配置后，应用按随包的 `engines.json` 从上游直接获取，或读取用户准备的本地缓存。程序校验长度和 SHA-256 后写入独立的 `engine` 目录。以下信息适用于初始固定版本，用户自行更新后请按实际版本核对。

| 工具 | 初始版本和来源 | 许可资料 |
| --- | --- | --- |
| yt-dlp | [2026.12.12](https://github.com/yt-dlp/yt-dlp/releases/tag/2026.12.12) | [上游许可说明](https://github.com/yt-dlp/yt-dlp#licensing)。项目源码为 Unlicense，PyInstaller 构建含 GPLv3+ 代码。配置后请查阅 `engine/_internal/THIRD_PARTY_LICENSES.txt`。 |
| FFmpeg | [Gyan Essentials 9.1](https://www.gyan.dev/ffmpeg/builds/)，构建标注 [74e4393595](https://github.com/FFmpeg/FFmpeg/tree/74e4393595) | 本构建启用 GPL 和 version3。配置后保留上游 `engine/ffmpeg-LICENSE.txt`、`engine/ffmpeg-README.txt`。[许可说明](https://ffmpeg.org/legal.html) |
| QuickJS-NG | [v0.19.0](https://github.com/quickjs-ng/quickjs/releases/tag/v0.19.0) | MIT，见 `licenses/QuickJS-NG-MIT.txt`。 |

请分享原始发行 ZIP。若自行再分发配置后的引擎，需要另行核实其相应版本的许可、依赖、补丁、构建脚本与完整对应源码。上述上游链接仅用于溯源。
