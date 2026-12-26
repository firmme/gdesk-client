# 开发与发布

## 从源码构建

先安装支持 Rust 2024 edition 的 Rust 工具链。在仓库根目录执行：

- Windows：安装 Visual Studio C++ Build Tools、Windows SDK、CMake 和 Ninja，然后运行 powershell -File deploy/windows/build.ps1。
- macOS：安装 Xcode Command Line Tools 和 CMake，然后运行 bash deploy/macos/build.sh。当前脚本目标为 macOS 14 及更新版本。
- Android：参见 [Android 构建文档](apps/android/README.md)。

不需要 OAuth App Secret 即可构建客户端。不要把个人配置、签名密钥和账号凭证提交到仓库。

## 发布流程

1. 统一客户端四个 Cargo.toml、iOS 项目和 AndroidManifest.xml 的版本，递增 versionCode，更新 Cargo.lock。提交并推送已测试的客户端源码。
2. 在需要发布的架构对应 Mac 上运行 bash deploy/macos/build.sh。构建脚本要求当前钥匙串包含与已发布 GDesk 相同的固定签名身份，缺失会报错；本地签名不等于 Apple 公证。将已验证的 GDesk-macOS-*.zip 复制到 Windows 客户端仓库 dist 目录。
3. 在 Windows 使用 PowerShell 7 执行 ./deploy/release.ps1。默认仅在 dist 生成本机可构建的包及 SHA256SUMS，Android 始终要求正式签名，已配置的 Windows 账户会自动加载本机正式密钥。其他构建环境请设置 GDESK_KEYSTORE、GDESK_STORE_PASSWORD、GDESK_KEY_ALIAS、GDESK_KEY_PASSWORD，使用与已发布 APK 一致的私有密钥。勿将密钥或口令提交到仓库。
4. 后端上线并通过跨端登录测试后，使用已登录 GitHub CLI 的发布账号运行 ./deploy/release.ps1 -Draft。发版前核对计划发布的各平台安装包齐全，创建 vX.Y.Z 草稿。核对 tag、签名和校验值后在 GitHub 发布为最新正式版。草稿和预发布版不参与更新。

