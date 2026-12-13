# GDesk Client

GDesk 是一款跨设备远程桌面客户端，支持远程操作、文件传输和设备授权。

本仓库公开 Windows、macOS、Android 客户端和共享协议，采用 Apache-2.0。官方协调、中继和管理服务不在本仓库内，客户端发行配置仍使用 GDesk 官方服务。这个仓库不提供服务端自建。

## 从源码构建

先安装支持 Rust 2024 edition 的 Rust 工具链。在仓库根目录执行：

- Windows：安装 Visual Studio C++ Build Tools、Windows SDK、CMake 和 Ninja，然后运行 powershell -File deploy/windows/build.ps1。
- macOS：安装 Xcode Command Line Tools 和 CMake，然后运行 bash deploy/macos/build.sh。当前脚本目标为 macOS 14 及更新版本。
- Android：参见 [Android 构建文档](apps/android/README.md)。

不需要 OAuth App Secret 即可构建客户端。不要把个人配置、签名密钥和账号凭证提交到仓库。

官网：https://gdesk.gblg.fun/