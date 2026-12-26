# 在 Windows x64 上构建拾帧

下面的命令在仓库根目录、同一个 PowerShell 会话中运行。只编译程序和运行 Rust 单测时可以跳过媒体工具。仓库不依赖旧版 .NET 工程，也没有前端 npm 安装步骤。

## 1. 编译环境

- 安装 [Rust](https://rustup.rs/) 的稳定工具链和对应的 Windows x64 链接器。项目使用 Rust 2024，依赖版本以 `rust/Cargo.lock` 为准。
- 已在 `x86_64-pc-windows-gnu` 工具链上验证。使用 GNU 工具链时让 MinGW-w64 的 `gcc.exe` 和 `windres.exe` 位于 PATH，或将可执行文件放到 `.build\mingw\mingw64\bin`。
- 运行界面需要 [WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/)。Python 3.10+ 用于集成测试。

```powershell
rustc -Vv
$env:CARGO_TARGET_DIR = Join-Path $env:LOCALAPPDATA "shizhen-public-target"
.\rust\scripts\Build-Local.ps1
$bin = Join-Path $env:CARGO_TARGET_DIR "release"
```

脚本从锁文件构建并将 x64 WebView2Loader.dll 放到程序旁。Release 构建使用 Tauri 的 custom-protocol 功能，并对编译器生成的路径做映射。若你设置了自定义 Rust 编译参数，请使用没有这些参数的独立终端。脚本执行受限时，先检查脚本内容并按本机策略处理。

## 2. 准备媒体工具

在本机创建 `engine` 目录。分别从 [yt-dlp Releases](https://github.com/yt-dlp/yt-dlp/releases)、[FFmpeg Windows 构建](https://www.gyan.dev/ffmpeg/builds/) 和 [QuickJS-NG Releases](https://github.com/quickjs-ng/quickjs/releases) 获取 Windows x64 版本并核对上游校验值。集成测试使用带 `_internal` 的 yt-dlp Windows 解压版。务必保留其目录结构，使用干净的上游文件。

```text
engine/
├── yt-dlp.exe
├── _internal/
├── ffmpeg.exe
└── qjs.exe
```

```powershell
$env:SHIZHEN_ENGINE_DIR = (Resolve-Path .\engine).Path
& "$bin\shizhen-cli.exe" doctor --json
& "$bin\shizhen.exe"
```

如果缺少引擎，先检查目录层级和文件名。MCP 客户端也需要能访问该目录，可以在客户端配置中指定环境变量，或把完整 `engine` 目录放在 CLI 旁。

## 隔离运行

测试前退出已有桌面实例，避免单实例机制将链接转交给原窗口。在新的 PowerShell 会话里设置以下变量，再运行程序。

```powershell
$lab = Join-Path $env:TEMP ("shizhen-test-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $lab | Out-Null
$env:SHIZHEN_TEST_HOME = $lab
$env:WEBVIEW2_USER_DATA_FOLDER = Join-Path $lab "webview"
$env:SHIZHEN_ENGINE_DIR = (Resolve-Path .\engine).Path
& "$env:LOCALAPPDATA\shizhen-public-target\release\shizhen.exe"
```

桌面测试模式会把配置和默认下载位置放在测试根目录下，并停用完成后的电源动作。命令行下载请另用 `-o` 指向专用输出目录。结束后关闭测试进程和该终端。

## 3. 生成公开便携包

请使用 Windows x64 GNU 工具链、Rust 标准库文档组件和 Python 3.11+。完成 Release 构建后运行以下命令。打包过程需要本地 Cargo 缓存，下载阶段请保留 .crate 文件。

    python rust/scripts/package_public.py
    # 仅官方维护者执行签名步骤
    .\rust\scripts\Sign-Release.ps1 -Directory .\dist
    python rust/tests/verify_public.py dist/shizhen-v2.2.1-windows-x64.zip --cache engine-cache

按 [引擎清单](../rust/crates/shizhen-engine/engines.json) 准备缓存。验证脚本使用临时目录，检查清单、源包、失败保护、离线安装和 WebView2。公开版不含预装媒体工具，内部打包回归的 ZIP 不能上传。

自行构建可以跳过签名并手动解压使用。正式更新需要签名，并须通过下面的 `packaged_upgrade` 测试。签名脚本读取当前 Windows 用户的 CNG 密钥 `Shizhen.GitHub.Release.v1`，核对内置公钥，再以 ECDSA P-256 和 SHA-256 签署文件名（含版本）、字节数和小写 SHA-256。三项以 UTF-8 编码，每项以 LF 结束。签名用于应用内更新，不提供 EXE 的 Authenticode 签名。请为签名密钥维护独立的加密备份，切勿将私钥或备份加入仓库。更换公钥前需先由原密钥签署过渡版。

打包脚本从 Cargo 工作区读取版本，从更新记录的第一节读取说明，生成 `dist/update.json`。发布正式版时将它与同一次生成的 Windows ZIP、对应源码和 SHA256SUMS.txt 一起上传到 GitHub Release。请先建草稿，核对附件后再标为最新正式版。客户端仅从本仓库最新正式版的附件读取清单。

    $env:SHIZHEN_RELEASE_TEST = (Resolve-Path .\dist).Path
    cargo test --manifest-path rust/Cargo.toml --locked -p shizhen-desktop packaged_upgrade -- --ignored

## 4. 检查与验证

快速检查可在无媒体工具的环境中执行。媒体探测测试在缺少样片时会提前返回。

```powershell
cargo test --workspace --locked --manifest-path rust/Cargo.toml
python -m compileall -q tests rust/tests
```

准备好媒体工具后，运行下列命令。样片由 FFmpeg 本地生成。WebView2 测试需要可交互的 Windows 桌面。

```powershell
$env:PYTHONUTF8 = "1"
.\rust\scripts\Build-Local.ps1 -DebugBuild
Push-Location rust
try { ..\engine\qjs.exe --std tests/check_ui.js } finally { Pop-Location }
python rust/tests/run_core.py
python rust/tests/run_bt.py
python rust/tests/run_sniffer.py
cargo test --workspace --locked --manifest-path rust/Cargo.toml
```

### 内部打包回归

先完成 Release 构建，确保本地 `dist` 里没有同名测试包。脚本遇到已有包会停止，避免覆盖下载记录或用户文件。生成的 ZIP 仅用于本机验证，详见[第三方组件说明](../THIRD-PARTY.md)。

```powershell
.\rust\scripts\Stage-Local.ps1
python rust/tests/verify_release.py
python rust/tests/run_cli_mcp.py
python rust/tests/check_direct_limits.py
python rust/tests/check_bt_pending.py
```

使用 `python rust/tests/desktop_lab.py` 可启动带本地测试任务的桌面实例。脚本会打印隔离目录和本地服务地址。关闭测试窗口后，在该目录创建名为 `stop` 的空文件即可结束服务。
